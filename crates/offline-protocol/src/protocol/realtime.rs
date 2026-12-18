//! The engine's half of a real-time link (ADR 0040): it carries each side's
//! description to the other, sealed in their confirmed 1:1 session, and
//! never sees the link's traffic.
//!
//! The invariant is the fast link's: a frame is sealed with the strict
//! encryptor and sent once over a live direct link, or not at all. A
//! description names a socket that is open now, so one that waited in a
//! queue would describe nothing.

use offline_protocol_core::MessagePriority;
use tracing::debug;

use super::prefixes::internal_prefixes;
use super::OfflineProtocol;
use crate::realtime::{is_link_id, RealtimeBody, RealtimeFrame, RealtimeInbox, RealtimeSignal};
use crate::{Error, Event, Result};

impl OfflineProtocol {
    /// Says this build can run real-time links, so key packages advertise
    /// them, and returns where their signals arrive. Until it is called,
    /// nothing is advertised and every frame is consumed and dropped.
    pub fn enable_realtime(&mut self) -> RealtimeInbox {
        self.realtime_enabled = true;
        self.realtime_inbox.clone()
    }

    /// Sends one step of the link `link` to `peer`.
    ///
    /// # Errors
    ///
    /// When this build runs no links, the peer is blocked or has not
    /// advertised them, or there is no confirmed session or live direct link.
    pub fn send_realtime_signal(
        &mut self,
        peer: &str,
        link: &str,
        body: RealtimeBody,
    ) -> Result<()> {
        if !self.realtime_enabled {
            return Err(Error::InvalidState(
                "this build runs no real-time links".to_string(),
            ));
        }
        if !is_link_id(link) {
            return Err(Error::InvalidArgument(
                "a link id is 32 lowercase hex digits".to_string(),
            ));
        }
        if self.is_user_blocked(peer) {
            return Err(Error::UserBlocked(peer.to_string()));
        }
        if !self.peer_realtime.contains(peer) {
            return Err(Error::InvalidArgument(format!(
                "{peer} has not advertised real-time links"
            )));
        }
        if !self.confirmed_sessions.contains(peer) {
            return Err(Error::InvalidState(format!(
                "a real-time link needs a confirmed session with {peer}"
            )));
        }
        let transport = self.direct_link_to(peer)?;
        let frame = RealtimeFrame::new(link, body)
            .encode()
            .map_err(|err| Error::InvalidState(err.to_string()))?;
        let content = format!("{}{frame}", internal_prefixes::REALTIME);
        let sealed = self.encrypt_content_for_recipient_strict(peer, &content)?;
        let mut message = self.create_message(peer, sealed, Some(MessagePriority::High), None)?;
        message.requires_ack = false;
        self.deduplicator.mark_seen_local(message.id.clone());
        if let Err(err) = self
            .transport_manager
            .send_via_transport(&message, transport)
        {
            self.transport_manager.record_retry_failure(transport);
            return Err(err);
        }
        Ok(())
    }

    /// A frame decrypted in the 1:1 session with `sender`. `plaintext` still
    /// carries the prefix.
    pub(crate) fn handle_realtime_frame(&mut self, sender: &str, plaintext: &str) {
        if !self.realtime_enabled || self.is_user_blocked(sender) {
            return;
        }
        let parsed = plaintext
            .strip_prefix(internal_prefixes::REALTIME)
            .and_then(RealtimeFrame::parse);
        let Some((link, body)) = parsed else {
            debug!(sender = %sender, "Dropping a real-time frame this version does not read");
            return;
        };
        let offered = matches!(body, RealtimeBody::Offer(_));
        let linked_device = offered && self.is_linked_device(sender);
        // Before the event, so whoever accepts on hearing it finds the offer.
        self.realtime_inbox.push(RealtimeSignal::Frame {
            peer: sender.to_string(),
            link: link.clone(),
            body,
        });
        if offered {
            self.emit_event(Event::RealtimeLinkOffered {
                peer_id: sender.to_string(),
                link_id: link,
                linked_device,
            });
        }
    }

    /// The user blocked `peer`: its links end, with nothing sent to it.
    pub(crate) fn end_realtime_with_blocked(&mut self, peer: &str) {
        if self.realtime_enabled {
            self.realtime_inbox.push(RealtimeSignal::Blocked {
                peer: peer.to_string(),
            });
        }
    }
}
