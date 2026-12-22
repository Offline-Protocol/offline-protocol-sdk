//! What two devices say to each other to open a real-time link (ADR 0040):
//! the `__REALTIME__` frame of `docs/spec/control-messages.md`.
//!
//! The link itself is `offline-protocol-webrtc-direct`'s, which the engine
//! does not depend on. The engine carries a description from one device to
//! the other, sealed in their session, and hands it to whoever runs the link
//! through a [`RealtimeInbox`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

/// The version every frame carries.
pub const REALTIME_FRAME_VERSION: u8 = 1;

/// Frames the inbox holds before the oldest is dropped. Nothing drains it
/// in an application that uses no real-time link.
const INBOX_LIMIT: usize = 32;

/// One side of a link, as it describes itself. The link's own crate checks
/// every field before it is used.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeDescription {
    /// The IP address its socket is bound to.
    pub host: String,
    /// The socket's port.
    pub port: u16,
    /// The SHA-256 hash of its certificate, 64 lowercase hex digits.
    pub certhash: String,
    /// Its ICE username.
    pub ufrag: String,
    /// Its ICE password.
    pub password: String,
}

impl std::fmt::Debug for RealtimeDescription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealtimeDescription")
            .finish_non_exhaustive()
    }
}

/// What a frame says about its link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RealtimeBody {
    /// Opens a link.
    Offer(RealtimeDescription),
    /// Accepts the offer with the same link id.
    Answer(RealtimeDescription),
    /// Declines the offer, or ends the link.
    Close,
}

/// One `__REALTIME__` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RealtimeFrame {
    v: u8,
    link: String,
    #[serde(flatten)]
    body: RealtimeBody,
}

impl RealtimeFrame {
    pub(crate) fn new(link: &str, body: RealtimeBody) -> Self {
        Self {
            v: REALTIME_FRAME_VERSION,
            link: link.to_string(),
            body,
        }
    }

    /// `None` for a frame this version does not read.
    pub(crate) fn parse(text: &str) -> Option<(String, RealtimeBody)> {
        let frame: Self = serde_json::from_str(text).ok()?;
        (frame.v == REALTIME_FRAME_VERSION && is_link_id(&frame.link))
            .then_some((frame.link, frame.body))
    }

    pub(crate) fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// A fresh link id from the operating system's random source.
pub fn new_link_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `text` is 32 lowercase hex digits.
pub fn is_link_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Something the engine tells whoever runs the links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RealtimeSignal {
    /// A frame from `peer`, its authenticated sender.
    Frame {
        /// The peer's canonical address.
        peer: String,
        /// The link it names.
        link: String,
        /// What it says.
        body: RealtimeBody,
    },
    /// The user blocked `peer`: every link and offer of its ends now.
    Blocked {
        /// The peer's canonical address.
        peer: String,
    },
}

/// Signals on their way out of the engine.
///
/// Read without the engine's lock. A link's traffic must not wait for the
/// engine, which may be saving a message to the device.
///
/// A block is never dropped, whatever arrives after it: the link it ends
/// would stay open to a peer the user blocked. Only frames count toward the
/// limit, and one block at most waits for each peer.
#[derive(Clone, Default)]
pub struct RealtimeInbox(Arc<Mutex<VecDeque<RealtimeSignal>>>);

impl RealtimeInbox {
    /// Adds a signal, as the engine does for a frame it decrypted.
    pub fn push(&self, signal: RealtimeSignal) {
        let mut queue = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &signal {
            // It ends every link and offer of its peer's, so nothing that
            // peer sent before it matters any more.
            RealtimeSignal::Blocked { peer: blocked } => queue.retain(|waiting| match waiting {
                RealtimeSignal::Frame { peer, .. } | RealtimeSignal::Blocked { peer } => {
                    peer != blocked
                }
            }),
            RealtimeSignal::Frame { .. } => {
                let is_frame =
                    |waiting: &RealtimeSignal| matches!(waiting, RealtimeSignal::Frame { .. });
                if queue.iter().filter(|waiting| is_frame(waiting)).count() >= INBOX_LIMIT {
                    if let Some(oldest) = queue.iter().position(is_frame) {
                        queue.remove(oldest);
                    }
                }
            }
        }
        queue.push_back(signal);
    }

    /// The oldest signal not yet taken.
    pub fn take(&self) -> Option<RealtimeSignal> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description() -> RealtimeDescription {
        RealtimeDescription {
            host: "192.168.1.4".to_string(),
            port: 4000,
            certhash: "ab".repeat(32),
            ufrag: "u".repeat(16),
            password: "secretsecret".to_string(),
        }
    }

    /// The bytes another implementation writes.
    #[test]
    fn frames_are_pinned() {
        let link = "0".repeat(32);
        let offer = RealtimeFrame::new(&link, RealtimeBody::Offer(description()));
        let text = offer.encode().expect("encodes");
        assert_eq!(
            text,
            format!(
                "{{\"v\":1,\"link\":\"{link}\",\"kind\":\"offer\",\"host\":\"192.168.1.4\",\
                 \"port\":4000,\"certhash\":\"{}\",\"ufrag\":\"{}\",\
                 \"password\":\"secretsecret\"}}",
                "ab".repeat(32),
                "u".repeat(16)
            )
        );
        assert_eq!(
            RealtimeFrame::parse(&text),
            Some((link.clone(), RealtimeBody::Offer(description())))
        );
        let close = RealtimeFrame::new(&link, RealtimeBody::Close);
        assert_eq!(
            close.encode().expect("encodes"),
            format!("{{\"v\":1,\"link\":\"{link}\",\"kind\":\"close\"}}")
        );
    }

    #[test]
    fn another_version_or_a_bad_link_id_is_not_read() {
        let link = "0".repeat(32);
        let read = |v: u8, link: &str| {
            RealtimeFrame::parse(&format!(
                "{{\"v\":{v},\"link\":\"{link}\",\"kind\":\"close\"}}"
            ))
        };
        assert!(read(1, &link).is_some());
        assert!(read(2, &link).is_none());
        assert!(read(1, "short").is_none());
        assert!(read(1, &"G".repeat(32)).is_none());
    }

    #[test]
    fn debug_output_hides_the_password() {
        let body = RealtimeBody::Offer(description());
        assert!(!format!("{body:?}").contains("secret"));
    }

    fn close_from(peer: &str) -> RealtimeSignal {
        RealtimeSignal::Frame {
            peer: peer.to_string(),
            link: "0".repeat(32),
            body: RealtimeBody::Close,
        }
    }

    fn blocked(peer: &str) -> RealtimeSignal {
        RealtimeSignal::Blocked {
            peer: peer.to_string(),
        }
    }

    fn drain(inbox: &RealtimeInbox) -> Vec<RealtimeSignal> {
        std::iter::from_fn(|| inbox.take()).collect()
    }

    #[test]
    fn an_inbox_nobody_reads_stays_small_and_keeps_the_newest() {
        let inbox = RealtimeInbox::default();
        for n in 0..INBOX_LIMIT + 5 {
            inbox.push(close_from(&n.to_string()));
        }
        let left = drain(&inbox);
        assert_eq!(left.len(), INBOX_LIMIT);
        assert_eq!(left[0], close_from("5"));
    }

    /// Dropped, it would leave the blocked peer's link open.
    #[test]
    fn a_block_is_never_dropped_for_frames() {
        let inbox = RealtimeInbox::default();
        inbox.push(close_from("carol"));
        inbox.push(blocked("mallory"));
        for _ in 0..INBOX_LIMIT * 2 {
            inbox.push(close_from("bob"));
        }
        let left = drain(&inbox);
        assert_eq!(left.len(), INBOX_LIMIT + 1);
        assert_eq!(left[0], blocked("mallory"));
    }

    #[test]
    fn a_block_replaces_everything_waiting_from_its_peer() {
        let inbox = RealtimeInbox::default();
        for _ in 0..INBOX_LIMIT * 2 {
            inbox.push(blocked("mallory"));
            inbox.push(close_from("mallory"));
        }
        inbox.push(close_from("bob"));
        inbox.push(blocked("mallory"));
        assert_eq!(drain(&inbox), [close_from("bob"), blocked("mallory")]);
    }
}
