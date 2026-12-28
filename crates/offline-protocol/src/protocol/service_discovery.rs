//! How discovery traffic leaves this device: a query once, an answer for as
//! long as somebody may be waiting for it.
//!
//! The invariants:
//!
//! - **A query is asked once.** It carries `requires_ack = false`, so nobody
//!   acknowledges it, and this device keeps no outbox entry, retry or mesh
//!   hand-off for it. The next query is the recovery, as the next update is
//!   for an ephemeral send (ADR 0032).
//! - **A query goes only to peers a carrier reaches now.** The devices beyond
//!   them are the gossip's to reach: every receiver passes the query on to
//!   its own neighbours. A copy for a peer that is not there would be handed
//!   to every neighbour to carry, and by each of those onward.
//! - **An answer is acknowledged and resent, for the query's own window.** A
//!   provider answers a query id once, so nothing repeats a lost answer, and
//!   gossip gives it no second path. Past the window the asker has asked
//!   again or gone, and an answer that arrived then would name a provider
//!   that may no longer be there.
//! - **Neither outlives the process**, and neither is reported to the
//!   application as a message: it never saw the id.
//!
//! Queries used to travel as ordinary internal messages: stored,
//! acknowledged, retried, and offered to the neighbours again on every resend
//! to a peer that had left. An application that asked every 8 seconds, with
//! some of the peers it had met gone, held 53 and 73 of them on two phones,
//! and a message between the two waited 3 min 40 s behind them.

use chrono::{DateTime, Utc};
use offline_protocol_core::{Message, MessageId, MessagePriority};
use offline_protocol_services::{
    DISCOVERY_QUERY_DEDUP_TTL_SECS, SVC_DISCOVER_QUERY, SVC_DISCOVER_RESPONSE,
};
use tracing::debug;

use super::OfflineProtocol;
use crate::Result;

impl OfflineProtocol {
    /// The peers a discovery query may be sent to: every known one a carrier
    /// reaches now, `except` left out.
    pub(super) fn discovery_targets(&self, except: Option<&str>) -> Vec<String> {
        self.known_peers
            .keys()
            .filter(|peer| Some(peer.as_str()) != except && self.can_reach_recipient(peer))
            .cloned()
            .collect()
    }

    /// Sends one signed discovery query to `recipient`, once.
    pub(super) fn send_discovery_query(
        &mut self,
        recipient: &str,
        content: String,
        priority: MessagePriority,
    ) -> Result<()> {
        self.ensure_running()?;
        let mut message = self.create_message(recipient, content, Some(priority), None)?;
        message.requires_ack = false;
        self.sign_control_message(&mut message)?;
        self.deduplicator.mark_seen_local(message.id.clone());
        let previous_transport = self.transport_manager.current_transport();
        self.transport_manager.send(&message)?;
        let current_transport = self.transport_manager.current_transport();
        self.emit_transport_switch_event(previous_transport, current_transport)
    }

    /// Whether `message` is a discovery query or answer. Neither is ever
    /// persisted. A query is not even kept in memory, but releases before
    /// this rule stored both, and one restored from their outbox would be
    /// sent again.
    pub(super) fn is_discovery_frame(message: &Message) -> bool {
        message.content.starts_with(SVC_DISCOVER_QUERY)
            || message.content.starts_with(SVC_DISCOVER_RESPONSE)
    }

    /// Gives up every answer older than the window its query was live in.
    pub(super) fn drop_stale_discovery_answers(&mut self, now: DateTime<Utc>) {
        let window = chrono::Duration::seconds(DISCOVERY_QUERY_DEDUP_TTL_SECS as i64);
        let stale: Vec<MessageId> = self
            .outbox
            .iter()
            .filter(|(_, entry)| {
                Self::is_discovery_frame(&entry.message) && now - entry.first_sent_at >= window
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            debug!(message_id = %id, "Dropping a discovery answer nobody took in time");
            self.forget_outbound_message(&id);
            self.mesh_resend_generations.remove(&id);
            self.transport_manager.withdraw(&id.as_str());
        }
    }
}
