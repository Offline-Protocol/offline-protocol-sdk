//! Common helper functions shared by all platform-bridged transports.
//!
//! These functions encapsulate the identical logic used by BLE, WiFi Direct,
//! Internet, and any future transport implementations. Each transport delegates
//! to these helpers from its own `pub fn` methods, keeping the per-transport
//! boilerplate to one-liner delegation calls.

use crate::constants::DEFAULT_MAX_MESSAGE_SIZE;
use crate::{Error, Result, TransportMetrics};
use offline_protocol_core::{Message, MutexExt, WireCodec, WIRE_V1_MAGIC};
use offline_protocol_sealed::ACK_FOR_KEY;
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

/// How many direct frames leave in a row while a carried frame is waiting.
/// After that many the oldest carried frame goes next, so whenever both
/// classes are waiting at least one frame in `DIRECT_FRAMES_PER_CARRIED + 1`
/// is a carried one, and a direct frame waits behind at most one carried
/// frame however long the carried backlog is.
pub(crate) const DIRECT_FRAMES_PER_CARRIED: u16 = 16;

/// The outbound queue of a link-local carrier (Bluetooth LE, Wi-Fi Direct),
/// one entry per frame keyed by the peer it is written to.
///
/// Frames are held in three classes, each first in first out within itself:
/// acknowledgements, frames addressed to the peer they are queued for
/// (direct), and frames that peer only carries for someone else (carried: a
/// queue key that is not the message's recipient). The order is decided when
/// a frame leaves, not when it is queued. The fragments of a frame already
/// being written are past this queue and are never overtaken.
///
/// - **Acknowledgements first.** An acknowledgement is what stops its
///   sender's retry timer. Queued behind data on a link carrying less than it
///   is offered, it arrived after that timer had fired, and each resend it
///   provoked cost the receiver another acknowledgement on the same saturated
///   link: in the 2026-10-19 volume test the acknowledgement round trip
///   reached 196 seconds against a 10-second timeout.
/// - **Direct before carried.** Every resend of a message for a recipient
///   nobody can reach hands a copy to each neighbour. With one member of a
///   group out of range for two days, those copies filled the queue to the
///   phone beside it, and a chat message between the two waited behind them
///   for more than eight minutes (issue #782). A carried frame is a best
///   effort toward someone else; the neighbour itself is waiting for a
///   direct frame.
/// - **Carried frames still drain, at a share of the link.** After
///   [`DIRECT_FRAMES_PER_CARRIED`] direct frames sent while a carried frame
///   waits, the oldest carried frame goes next. Without that a link always
///   busy with direct traffic would never send a frame it carries, and the
///   mesh would silently stop working through that device. The rule is a
///   share of what leaves, never a count kept on each queued frame: a count
///   per frame is worn down for a whole backlog at once, after which every
///   direct frame waited behind all of it again. Acknowledgements are not
///   counted: there is one per frame received, so their rate is bounded by
///   the peer's own sending.
/// - **One carried copy per frame and peer.** A carried frame queued again
///   for the same peer under the same message id (the next resend generation
///   of a frame still waiting) replaces the waiting copy in its place instead
///   of queueing a second one. The newest bytes go out, at the oldest copy's
///   turn. Without it every resend to an absent member added another copy,
///   and the backlog grew with the resend count rather than with the number
///   of frames.
#[derive(Debug, Default)]
pub(crate) struct SendQueue {
    acknowledgements: VecDeque<(String, Message)>,
    direct: VecDeque<(String, Message)>,
    carried: VecDeque<(String, Message)>,
    /// The `(peer, message id)` of every carried entry, so a repeat is found
    /// without walking the backlog.
    carried_ids: HashSet<(String, String)>,
    /// Direct frames sent since the last carried frame while one was waiting.
    directs_since_carried: u16,
}

impl SendQueue {
    /// Queues `message` to be written to the peer `key`, in its class.
    pub(crate) fn push(&mut self, key: String, message: Message) {
        if message.metadata.contains_key(ACK_FOR_KEY) {
            self.acknowledgements.push_back((key, message));
        } else if key == message.recipient.as_str() {
            self.direct.push_back((key, message));
        } else {
            let id = (key, message.id.as_str());
            if self.carried_ids.contains(&id) {
                if let Some(waiting) = self
                    .carried
                    .iter_mut()
                    .find(|(queued_key, queued)| *queued_key == id.0 && queued.id == message.id)
                {
                    waiting.1 = message;
                    return;
                }
            }
            self.carried.push_back((id.0.clone(), message));
            self.carried_ids.insert(id);
        }
    }

    /// Whether the next data frame is a carried one.
    fn carried_turn(
        direct_waiting: bool,
        carried_waiting: bool,
        directs_since_carried: u16,
    ) -> bool {
        carried_waiting && (!direct_waiting || directs_since_carried >= DIRECT_FRAMES_PER_CARRIED)
    }

    /// Takes the next frame to write.
    pub(crate) fn pop_front(&mut self) -> Option<(String, Message)> {
        if let Some(acknowledgement) = self.acknowledgements.pop_front() {
            return Some(acknowledgement);
        }
        if Self::carried_turn(
            !self.direct.is_empty(),
            !self.carried.is_empty(),
            self.directs_since_carried,
        ) {
            self.directs_since_carried = 0;
            let (key, message) = self.carried.pop_front()?;
            self.carried_ids.remove(&(key.clone(), message.id.as_str()));
            return Some((key, message));
        }
        let next = self.direct.pop_front()?;
        if !self.carried.is_empty() {
            self.directs_since_carried = self.directs_since_carried.saturating_add(1);
        }
        Some(next)
    }

    /// Drops every queued copy of the frame `message_id`, for whichever peer
    /// it waits, direct or carried. Returns whether one was waiting.
    pub(crate) fn withdraw(&mut self, message_id: &str) -> bool {
        let before = self.len();
        self.direct
            .retain(|(_, message)| message.id.as_str() != message_id);
        self.carried
            .retain(|(_, message)| message.id.as_str() != message_id);
        // With its queue entry gone, an id left here would make the next copy
        // for that peer search for a waiting frame that is not there.
        self.carried_ids.retain(|(_, id)| id != message_id);
        self.len() != before
    }

    /// The queued frames in the order they will be written if nothing more
    /// is queued.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Message)> {
        let mut data = Vec::with_capacity(self.direct.len() + self.carried.len());
        let (mut direct, mut carried) = (self.direct.iter(), self.carried.iter());
        let (mut direct_left, mut carried_left) = (self.direct.len(), self.carried.len());
        let mut since = self.directs_since_carried;
        while direct_left + carried_left > 0 {
            let next = if Self::carried_turn(direct_left > 0, carried_left > 0, since) {
                since = 0;
                carried_left -= 1;
                carried.next()
            } else {
                direct_left -= 1;
                if carried_left > 0 {
                    since = since.saturating_add(1);
                }
                direct.next()
            };
            data.extend(next);
        }
        self.acknowledgements
            .iter()
            .chain(data)
            .map(|(key, message)| (key, message))
    }

    pub(crate) fn len(&self) -> usize {
        self.acknowledgements.len() + self.direct.len() + self.carried.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn clear(&mut self) {
        self.acknowledgements.clear();
        self.direct.clear();
        self.carried.clear();
        self.carried_ids.clear();
        self.directs_since_carried = 0;
    }
}

/// Drops every copy of `message_id` from a plain send queue, for the carriers
/// that do not use [`SendQueue`]. Returns whether one was waiting.
pub(crate) fn withdraw_from(queue: &mut VecDeque<Message>, message_id: &str) -> bool {
    let before = queue.len();
    queue.retain(|message| message.id.as_str() != message_id);
    queue.len() != before
}

/// Queues a received message.
pub fn on_message_received(receive_queue: &Mutex<VecDeque<Message>>, message: Message) {
    receive_queue.lock_or_recover().push_back(message);
}

/// Sets the transport peer identity on a message and queues it.
/// Drops the message (with a warning) if the peer_id is invalid.
pub fn on_message_received_from(
    receive_queue: &Mutex<VecDeque<Message>>,
    mut message: Message,
    peer_id: String,
) {
    if let Err(e) = message.set_transport_peer_id(peer_id) {
        tracing::warn!(
            error = %e,
            message_id = %message.id,
            "Dropping message: transport provided invalid peer_id"
        );
        return;
    }
    receive_queue.lock_or_recover().push_back(message);
}

/// Deserialises raw bytes into a message and queues it.
/// Returns `Err` only for oversized payloads; malformed data is silently dropped.
pub fn on_data_received(receive_queue: &Mutex<VecDeque<Message>>, data: Vec<u8>) -> Result<()> {
    if data.len() > DEFAULT_MAX_MESSAGE_SIZE {
        return Err(Error::MessageTooLarge(data.len(), DEFAULT_MAX_MESSAGE_SIZE));
    }
    match deserialize_message(&data) {
        Ok(message) => {
            receive_queue.lock_or_recover().push_back(message);
            Ok(())
        }
        Err(e) => {
            tracing::warn!(error = %e, "Error deserializing message, dropping bad data");
            Ok(())
        }
    }
}

/// Deserialises raw bytes, sets the transport peer identity, and queues the message.
/// Returns `Err` for oversized payloads or invalid peer_id; malformed data is silently dropped.
pub fn on_data_received_from(
    receive_queue: &Mutex<VecDeque<Message>>,
    data: Vec<u8>,
    peer_id: String,
) -> Result<()> {
    if data.len() > DEFAULT_MAX_MESSAGE_SIZE {
        return Err(Error::MessageTooLarge(data.len(), DEFAULT_MAX_MESSAGE_SIZE));
    }
    match deserialize_message(&data) {
        Ok(mut message) => {
            message.set_transport_peer_id(peer_id)?;
            receive_queue.lock_or_recover().push_back(message);
            Ok(())
        }
        Err(e) => {
            tracing::warn!(error = %e, "Error deserializing message, dropping bad data");
            Ok(())
        }
    }
}

/// Strips confidential media-metadata fields before a message hits any
/// cleartext wire encoding.
///
/// The `Message` fields outside `content` travel hop-visible: relays and
/// every mesh hop can read them. `MediaMetadata::encryption_key`/`iv` grant
/// access to cloud-stored media, so they must only ever travel inside the
/// end-to-end-sealed payload (`__MLS_ENC__` content / the sealed media
/// envelope) — this chokepoint guarantees that no send path, present or
/// future (direct sends, forwards, pending-queue flushes, relaying), can
/// leak them in cleartext. Borrows in the common case; clones only when a
/// secret is actually present.
fn sanitize_for_wire(message: &Message) -> std::borrow::Cow<'_, Message> {
    match &message.media_metadata {
        Some(meta) if meta.has_secrets() => {
            let mut clean = message.clone();
            clean.media_metadata = Some(meta.without_secrets());
            std::borrow::Cow::Owned(clean)
        }
        _ => std::borrow::Cow::Borrowed(message),
    }
}

/// Serialises a message to JSON bytes (the legacy, universally-understood wire
/// encoding and the permanent interoperability floor). Confidential media
/// fields are stripped first (see [`sanitize_for_wire`]).
pub fn serialize_message(message: &Message) -> Result<Vec<u8>> {
    serde_json::to_vec(sanitize_for_wire(message).as_ref())
        .map_err(|e| Error::SerializationError(format!("Failed to serialize message: {}", e)))
}

/// Serialises a message using the codec selected on the message
/// ([`Message::wire_codec`]): binary wire v1 when the recipient is known to
/// support it, JSON otherwise. Mesh transports call this; the internet transport
/// keeps [`serialize_message`] (JSON) because its relay bridge treats the payload
/// as UTF-8 text. Both arms strip confidential media fields (see
/// [`sanitize_for_wire`]).
pub fn serialize_message_with(message: &Message) -> Result<Vec<u8>> {
    match message.wire_codec() {
        WireCodec::BinaryV1 => sanitize_for_wire(message)
            .to_wire_v1_bytes()
            .map_err(Error::from),
        WireCodec::Json => serialize_message(message),
    }
}

/// Deserialises a message, auto-detecting the wire codec from the first byte.
///
/// A leading [`WIRE_V1_MAGIC`] (`0xF5`) selects the binary codec; every other
/// input falls through to the JSON decoder unchanged. JSON documents begin with
/// `{` (`0x7B`) and `0xF5` is an invalid UTF-8/JSON leading byte, so the two
/// encodings can never be confused and no negotiation is needed to decode.
pub fn deserialize_message(data: &[u8]) -> Result<Message> {
    if data.first() == Some(&WIRE_V1_MAGIC) {
        return Message::from_wire_v1_bytes(data).map_err(Error::from);
    }
    serde_json::from_slice(data)
        .map_err(|e| Error::SerializationError(format!("Failed to deserialize message: {}", e)))
}

/// Stores an opaque platform handle.
pub fn set_platform_handle(handle_lock: &Mutex<Option<usize>>, handle: usize) {
    *handle_lock.lock_or_recover() = Some(handle);
}

/// Retrieves the stored platform handle.
pub fn platform_handle(handle_lock: &Mutex<Option<usize>>) -> Option<usize> {
    *handle_lock.lock_or_recover()
}

/// Recalculates `delivery_ratio` and `drop_rate` from the current success/failure counts.
pub fn recalculate_delivery_ratios(metrics: &mut TransportMetrics) {
    let total = metrics.success_count + metrics.failure_count;
    if total > 0 {
        let ratio = metrics.success_count as f32 / total as f32;
        metrics.delivery_ratio = Some(ratio.clamp(0.0, 1.0));
        metrics.drop_rate = Some((1.0 - ratio).clamp(0.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use offline_protocol_core::{AppId, UserId};
    use offline_protocol_sealed::RESEND_META_KEY;

    fn sample() -> Message {
        Message::new(
            UserId::new("alice").unwrap(),
            UserId::new("bob").unwrap(),
            AppId::new("app").unwrap(),
            "hello",
        )
    }

    #[test]
    fn deserialize_dispatches_binary_frames_by_magic() {
        let m = sample();
        let bytes = m.to_wire_v1_bytes().unwrap();
        assert_eq!(bytes[0], WIRE_V1_MAGIC);
        let decoded = deserialize_message(&bytes).unwrap();
        assert_eq!(decoded.id, m.id);
        assert_eq!(decoded.content, "hello");
    }

    #[test]
    fn deserialize_still_reads_json_frames() {
        let m = sample();
        let bytes = serialize_message(&m).unwrap();
        assert_eq!(bytes[0], b'{');
        let decoded = deserialize_message(&bytes).unwrap();
        assert_eq!(decoded.id, m.id);
    }

    #[test]
    fn binary_frame_is_smaller_than_json_frame() {
        let m = sample();
        assert!(m.to_wire_v1_bytes().unwrap().len() < serialize_message(&m).unwrap().len());
    }

    #[test]
    fn deserialize_rejects_garbage_that_is_neither_json_nor_v1() {
        // First byte is not 0xF5 and the payload is not valid JSON, so it is
        // reported as an error (callers drop such frames).
        assert!(deserialize_message(&[0xFE, 0x01, 0x02]).is_err());
    }

    #[test]
    fn binary_frame_reconstructs_base64_content_tail_exactly() {
        // MLS-envelope-shaped content: prefix + long canonical-base64 tail.
        // The v1 encoder carries the tail raw (ext TLV tag 1); the decoded
        // message must be byte-identical and the frame clearly smaller than
        // the JSON encoding of the same message.
        let mut m = sample();
        m.content = format!("__MLS_ENC__{}", "QUJD".repeat(30));
        m.set_wire_codec(WireCodec::BinaryV1);
        let bytes = serialize_message_with(&m).unwrap();
        assert_eq!(bytes[0], WIRE_V1_MAGIC);
        let decoded = deserialize_message(&bytes).unwrap();
        assert_eq!(decoded.content, m.content);
        assert!(bytes.len() * 2 < serialize_message(&m).unwrap().len());
    }

    fn sample_with_media_secrets() -> Message {
        let mut m = sample();
        m.media_metadata = Some(offline_protocol_core::MediaMetadata {
            mime_type: "image/jpeg".into(),
            file_name: "x.jpg".into(),
            file_size: 10,
            duration_ms: None,
            width: None,
            height: None,
            thumbnail_base64: None,
            media_id: Some("m1".into()),
            download_url: Some("https://cdn.example/m1".into()),
            thumbnail_url: None,
            encryption_key: Some("VEhFLVNFQ1JFVC1LRVk".into()),
            iv: Some("VEhFLVNFQ1JFVC1JVg".into()),
            ciphertext_hash: Some("aGFzaA==".into()),
            sticker_provider: None,
            sticker_remote_id: None,
            sticker_kind: None,
        });
        m
    }

    #[test]
    fn wire_encodings_never_carry_media_secrets() {
        // The invariant on MediaMetadata::encryption_key: secret material
        // must never appear in a cleartext wire frame, on either codec.
        // Non-secret metadata (URLs, hashes) must survive untouched.
        let mut m = sample_with_media_secrets();

        for codec in [WireCodec::Json, WireCodec::BinaryV1] {
            m.set_wire_codec(codec);
            let bytes = serialize_message_with(&m).unwrap();

            let haystack = String::from_utf8_lossy(&bytes).into_owned();
            assert!(
                !haystack.contains("VEhFLVNFQ1JFVC1LRVk")
                    && !haystack.contains("VEhFLVNFQ1JFVC1JVg"),
                "{codec:?} frame must not contain key material"
            );

            let meta = deserialize_message(&bytes).unwrap().media_metadata.unwrap();
            assert!(meta.encryption_key.is_none(), "{codec:?}");
            assert!(meta.iv.is_none(), "{codec:?}");
            assert_eq!(meta.download_url.as_deref(), Some("https://cdn.example/m1"));
            assert_eq!(meta.ciphertext_hash.as_deref(), Some("aGFzaA=="));
            assert_eq!(meta.media_id.as_deref(), Some("m1"));
        }

        // The in-memory message is untouched — stripping happens on the
        // serialized copy only.
        assert!(m.media_metadata.as_ref().unwrap().has_secrets());

        // serialize_message (the direct JSON entry the internet transport
        // uses) applies the same strip.
        let bytes = serialize_message(&m).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("VEhFLVNFQ1JFVC1LRVk"));
    }

    #[test]
    fn serialize_message_with_honors_stamped_codec() {
        let mut m = sample();
        // Default (unstamped) is JSON.
        assert_eq!(serialize_message_with(&m).unwrap()[0], b'{');
        // Stamped binary -> a v1 frame that round-trips through the decoder.
        m.set_wire_codec(WireCodec::BinaryV1);
        let bytes = serialize_message_with(&m).unwrap();
        assert_eq!(bytes[0], WIRE_V1_MAGIC);
        assert_eq!(deserialize_message(&bytes).unwrap().id, m.id);
    }

    fn queued_to(recipient: &str) -> Message {
        Message::new(
            UserId::new("alice").unwrap(),
            UserId::new(recipient).unwrap(),
            AppId::new("app").unwrap(),
            "hi",
        )
    }

    fn acknowledgement_to(recipient: &str) -> Message {
        let mut message = queued_to(recipient);
        message
            .metadata
            .insert(ACK_FOR_KEY.to_string(), message.id.as_str());
        message
    }

    fn order(queue: &SendQueue) -> Vec<String> {
        queue
            .iter()
            .map(|(_, message)| message.id.as_str())
            .collect()
    }

    #[test]
    fn frames_leave_as_acknowledgements_then_direct_then_carried_each_in_order() {
        let mut queue = SendQueue::default();
        let carried = [queued_to("carol"), queued_to("dave")];
        let direct = [queued_to("bob"), queued_to("bob")];
        let acks = [acknowledgement_to("bob"), acknowledgement_to("carol")];

        queue.push("bob".into(), carried[0].clone());
        queue.push("bob".into(), direct[0].clone());
        queue.push("bob".into(), carried[1].clone());
        queue.push("bob".into(), acks[0].clone());
        queue.push("bob".into(), direct[1].clone());
        // An acknowledgement we carry for someone else still goes first:
        // it stops a retry timer wherever its sender is.
        queue.push("bob".into(), acks[1].clone());

        let expected: Vec<String> = [&acks[0], &acks[1], &direct[0], &direct[1]]
            .into_iter()
            .chain(&carried)
            .map(|message| message.id.as_str())
            .collect();
        assert_eq!(order(&queue), expected);

        let (key, first) = queue.pop_front().unwrap();
        assert_eq!((key.as_str(), first.id), ("bob", acks[0].id.clone()));
        assert_eq!(queue.len(), 5);
    }

    #[test]
    fn a_carried_frame_goes_after_a_bounded_run_of_direct_frames() {
        let mut queue = SendQueue::default();
        let carried = queued_to("carol");
        queue.push("bob".into(), carried.clone());

        // Direct frames keep arriving as fast as the link drains them. Each
        // goes first until a full run has left while the carried frame waited;
        // then the carried frame is next, ahead of the next direct frame.
        for _ in 0..DIRECT_FRAMES_PER_CARRIED {
            queue.push("bob".into(), queued_to("bob"));
            let (_, sent) = queue.pop_front().unwrap();
            assert_ne!(sent.id, carried.id, "a direct frame goes first");
        }
        let late = queued_to("bob");
        queue.push("bob".into(), late.clone());
        assert_eq!(order(&queue), vec![carried.id.as_str(), late.id.as_str()]);

        // An acknowledgement is not bounded: it still goes first.
        let ack = acknowledgement_to("bob");
        queue.push("bob".into(), ack.clone());
        assert_eq!(queue.pop_front().unwrap().1.id, ack.id);
        assert_eq!(queue.pop_front().unwrap().1.id, carried.id);
        assert_eq!(queue.pop_front().unwrap().1.id, late.id);
        assert!(queue.is_empty());
    }

    /// The #782 shape at scale: a deep backlog of carried copies and a chat
    /// far longer than one run. A count kept on each queued frame was worn
    /// down for the whole backlog by the first run, and the next chat message
    /// queued behind every carried frame.
    #[test]
    fn a_direct_frame_waits_behind_at_most_one_carried_frame_however_deep_the_backlog() {
        let mut queue = SendQueue::default();
        for n in 0..1000 {
            queue.push("bob".into(), queued_to(&format!("member{n}")));
        }

        for sent in 0..=(5 * usize::from(DIRECT_FRAMES_PER_CARRIED)) {
            let chat = queued_to("bob");
            queue.push("bob".into(), chat.clone());
            let ahead = order(&queue)
                .iter()
                .position(|id| *id == chat.id.as_str())
                .unwrap();
            assert!(
                ahead <= 1,
                "chat message {sent} had {ahead} frames ahead of it"
            );

            let mut carried_sent = 0;
            loop {
                let (_, next) = queue.pop_front().unwrap();
                if next.id == chat.id {
                    break;
                }
                carried_sent += 1;
            }
            assert!(carried_sent <= 1);
        }
        // Five full runs of direct frames each let exactly one carried frame
        // out, the fifth just ahead of the last chat message.
        assert_eq!(queue.len(), 1000 - 5);
    }

    #[test]
    fn direct_frames_sent_with_nothing_carried_earn_no_turn_for_a_later_carried_frame() {
        let mut queue = SendQueue::default();
        for _ in 0..(2 * DIRECT_FRAMES_PER_CARRIED) {
            queue.push("bob".into(), queued_to("bob"));
            queue.pop_front();
        }
        let carried = queued_to("carol");
        queue.push("bob".into(), carried.clone());
        let direct = queued_to("bob");
        queue.push("bob".into(), direct.clone());

        assert_eq!(order(&queue), vec![direct.id.as_str(), carried.id.as_str()]);
    }

    #[test]
    fn a_resend_of_a_waiting_carried_frame_replaces_it_in_its_place() {
        let mut queue = SendQueue::default();
        let first = queued_to("carol");
        let other = queued_to("dave");
        queue.push("bob".into(), first.clone());
        queue.push("bob".into(), other.clone());

        // The next resend generation: the same message id, different bytes.
        let mut resend = first.clone();
        resend
            .metadata
            .insert(RESEND_META_KEY.to_string(), "2".to_string());
        queue.push("bob".into(), resend.clone());
        // The same frame for another neighbour is a separate copy.
        queue.push("erin".into(), first.clone());

        assert_eq!(queue.len(), 3);
        let (key, sent) = queue.pop_front().unwrap();
        assert_eq!((key.as_str(), &sent.id), ("bob", &first.id));
        assert_eq!(
            sent.metadata.get(RESEND_META_KEY).map(String::as_str),
            Some("2"),
            "the newest generation goes out"
        );
        assert_eq!(queue.pop_front().unwrap().1.id, other.id);
        assert_eq!(queue.pop_front().unwrap().0, "erin");

        // Once sent, the same frame queues again as a new copy.
        queue.push("bob".into(), first.clone());
        assert_eq!(queue.len(), 1);
        queue.clear();
        assert!(queue.is_empty());
    }

    #[test]
    fn the_listed_order_is_the_order_frames_leave_in() {
        let mut queue = SendQueue::default();
        queue.push("bob".into(), acknowledgement_to("bob"));
        for n in 0..40 {
            let recipient = if n % 3 == 0 {
                "bob".to_string()
            } else {
                format!("m{n}")
            };
            queue.push("bob".into(), queued_to(&recipient));
        }
        for _ in 0..DIRECT_FRAMES_PER_CARRIED {
            queue.push("bob".into(), queued_to("bob"));
        }
        let listed = order(&queue);
        let sent: Vec<String> = std::iter::from_fn(|| queue.pop_front())
            .map(|(_, message)| message.id.as_str())
            .collect();
        assert_eq!(listed, sent);
    }

    /// Every copy goes, direct and carried, and nothing else does. The id
    /// index goes with them, so the same frame can be queued again.
    #[test]
    fn withdrawing_a_frame_drops_every_copy_and_no_other_frame() {
        let (gone, kept) = (sample(), sample());
        let mut queue = SendQueue::default();
        for message in [&gone, &kept] {
            queue.push("bob".to_string(), message.clone());
            queue.push("carol".to_string(), message.clone());
        }

        assert!(queue.withdraw(&gone.id.as_str()));
        assert!(!queue.withdraw(&gone.id.as_str()), "nothing is left of it");
        assert_eq!(queue.len(), 2);
        assert!(queue.iter().all(|(_, message)| message.id == kept.id));

        queue.push("carol".to_string(), gone.clone());
        assert_eq!(queue.len(), 3);
    }

    /// Every carrier that queues must drop a withdrawn frame: one that kept
    /// the trait's default would still send a message the application was told
    /// is cancelled.
    #[test]
    fn every_queueing_transport_withdraws() {
        use crate::ble::{BleTransport, PeerDevice};
        use crate::{Transport, TransportStatus};

        // A derived address, which Nostr requires of a recipient.
        let bob = offline_protocol_sealed::derive_address(&[7u8; 32])
            .unwrap()
            .to_string();
        let message = || {
            Message::new(
                UserId::new("alice").unwrap(),
                UserId::new(bob.clone()).unwrap(),
                AppId::new("app").unwrap(),
                "hello",
            )
        };
        let ble = BleTransport::new("alice");
        ble.on_status_changed(TransportStatus::Available);
        ble.on_peer_discovered(PeerDevice {
            device_id: bob.clone(),
            address: "aa".to_string(),
            rssi: -50,
            last_seen: offline_protocol_core::time::SystemTime::now(),
            connected: true,
        });
        let wifi = crate::wifi_direct::WifiDirectTransport::new("alice");
        wifi.on_status_changed(TransportStatus::Available);
        wifi.on_peer_connected(bob.clone());
        let internet = crate::internet::InternetTransport::new("alice");
        let reticulum = crate::reticulum::ReticulumTransport::new("alice");
        let nostr = crate::nostr::NostrTransport::new(bob.clone()).unwrap();
        let transports: [&dyn Transport; 5] = [&ble, &wifi, &internet, &reticulum, &nostr];
        for transport in transports {
            let name = transport.transport_type();
            transport.on_status_changed(TransportStatus::Available);
            let (gone, kept) = (message(), message());
            transport.send(&gone).unwrap();
            transport.send(&kept).unwrap();
            assert!(transport.withdraw(&gone.id.as_str()), "{name}");
            assert!(!transport.withdraw(&gone.id.as_str()), "{name}");
            assert_eq!(transport.metrics().queue_depth, 1, "{name}");
            assert!(transport.withdraw(&kept.id.as_str()), "{name}");
        }
    }
}
