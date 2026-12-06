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
use std::collections::VecDeque;
use std::sync::Mutex;

/// How many direct frames may be queued ahead of one carried frame before
/// it stops giving way. Past this a carried frame holds its place, so a
/// steady stream of direct frames (a file to the neighbour, a chat burst)
/// delays a frame we carry for someone else by at most this many frames
/// instead of forever.
pub(crate) const MAX_CARRIED_OVERTAKES: u16 = 16;

/// The class a queued frame is sent in, highest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendClass {
    /// Carries `ack_for`: it stops its sender's retry timer.
    Acknowledgement,
    /// Addressed to the peer it is queued for.
    Direct,
    /// Queued for a peer that only carries it toward its recipient: our own
    /// frame handed to the mesh, or someone else's frame we forward.
    Carried,
}

#[derive(Debug)]
struct QueuedSend {
    key: String,
    message: Message,
    class: SendClass,
    /// How many direct frames have been queued ahead of this one since it
    /// was queued. Counted for carried frames only.
    overtaken: u16,
}

/// The outbound queue of a link-local carrier (Bluetooth LE, Wi-Fi Direct),
/// one entry per frame keyed by the peer it is written to.
///
/// Frames leave in three classes, each first in first out within itself:
/// acknowledgements, then frames addressed to the peer they are queued for,
/// then frames that peer only carries for someone else (a queue key that is
/// not the message's recipient). The fragments of a frame already being
/// written are past this queue and are never overtaken.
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
/// - **Carried frames still drain.** A carried frame gives way to at most
///   [`MAX_CARRIED_OVERTAKES`] direct frames and then holds its place. Without
///   the bound a link that is always busy with direct traffic would never
///   send a frame it carries, and the mesh would silently stop working
///   through that device. Acknowledgements are not counted: there is one per
///   frame received, so their rate is bounded by the peer's own sending.
#[derive(Debug, Default)]
pub(crate) struct SendQueue {
    entries: VecDeque<QueuedSend>,
}

impl SendQueue {
    /// Queues `message` to be written to the peer `key`, in its class.
    pub(crate) fn push(&mut self, key: String, message: Message) {
        let class = if message.metadata.contains_key(ACK_FOR_KEY) {
            SendClass::Acknowledgement
        } else if key == message.recipient.as_str() {
            SendClass::Direct
        } else {
            SendClass::Carried
        };
        let at = match class {
            // Behind earlier acknowledgements, ahead of everything else.
            SendClass::Acknowledgement => self
                .entries
                .iter()
                .position(|queued| queued.class != SendClass::Acknowledgement)
                .unwrap_or(self.entries.len()),
            // Behind every frame it may not pass: an acknowledgement, an
            // earlier direct frame, or a carried frame that has given way
            // enough. The carried frames it passes are all behind that point.
            SendClass::Direct => self
                .entries
                .iter()
                .rposition(|queued| {
                    queued.class != SendClass::Carried || queued.overtaken >= MAX_CARRIED_OVERTAKES
                })
                .map_or(0, |last| last + 1),
            SendClass::Carried => self.entries.len(),
        };
        if class == SendClass::Direct {
            for passed in self.entries.range_mut(at..) {
                passed.overtaken = passed.overtaken.saturating_add(1);
            }
        }
        self.entries.insert(
            at,
            QueuedSend {
                key,
                message,
                class,
                overtaken: 0,
            },
        );
    }

    /// Takes the next frame to write.
    pub(crate) fn pop_front(&mut self) -> Option<(String, Message)> {
        self.entries
            .pop_front()
            .map(|queued| (queued.key, queued.message))
    }

    /// The queued frames in the order they will be written.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Message)> {
        self.entries
            .iter()
            .map(|queued| (&queued.key, &queued.message))
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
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
    fn a_carried_frame_gives_way_to_a_bounded_number_of_direct_frames() {
        let mut queue = SendQueue::default();
        let carried = queued_to("carol");
        queue.push("bob".into(), carried.clone());

        // Direct frames keep arriving as fast as the link drains them. Each
        // pass is counted, and once the bound is reached the carried frame
        // holds its place: the next direct frame queues behind it.
        for _ in 0..MAX_CARRIED_OVERTAKES {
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
    }

    #[test]
    fn a_direct_frame_passes_only_the_carried_frames_still_giving_way() {
        let mut queue = SendQueue::default();
        let worn = queued_to("carol");
        queue.push("bob".into(), worn.clone());
        for _ in 0..MAX_CARRIED_OVERTAKES {
            queue.push("bob".into(), queued_to("bob"));
            queue.pop_front();
        }
        // Queued after the first one stopped giving way: this one has not
        // given way yet, so a direct frame still passes it but not the first.
        let fresh = queued_to("dave");
        queue.push("bob".into(), fresh.clone());
        let direct = queued_to("bob");
        queue.push("bob".into(), direct.clone());

        assert_eq!(
            order(&queue),
            vec![worn.id.as_str(), direct.id.as_str(), fresh.id.as_str()]
        );
        queue.clear();
        assert!(queue.is_empty());
    }
}
