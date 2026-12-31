//! How discovery traffic leaves this device: a query once, an answer for as
//! long as somebody may be waiting for it.
//!
//! The invariants:
//!
//! - **A query is asked once.** It carries `requires_ack = false`, so nobody
//!   acknowledges it, and this device keeps no outbox entry, retry or mesh
//!   hand-off for it. The next query is the recovery, as the next update is
//!   for an ephemeral send (ADR 0032).
//! - **A query goes only to peers a carrier reaches now, linked ones first.**
//!   The devices beyond them are the gossip's to reach: every receiver passes
//!   the query on to its own neighbours. A copy for a peer that is not there
//!   would be handed to every neighbour to carry, and by each of those onward.
//!   A link is known; an online relay only claims to reach everybody, so its
//!   peers get the places the links leave, and one it refuses is not asked
//!   through it again while that verdict stands.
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

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use offline_protocol_core::time::Instant;
use offline_protocol_core::{Message, MessageId, MessagePriority};
use offline_protocol_services::{
    DISCOVERY_QUERY_DEDUP_TTL_SECS, SVC_DISCOVER_QUERY, SVC_DISCOVER_RESPONSE,
};
use offline_protocol_transport::TransportType;
use tracing::debug;

use super::reachability::{Claim, FactSource};
use super::OfflineProtocol;
use crate::Result;

/// How many queries sent through a relay are remembered for its verdict. A
/// round sends at most 20, and a verdict comes back within seconds.
const MAX_AWAITED_QUERY_VERDICTS: usize = 256;

impl OfflineProtocol {
    /// The peers to send a discovery query to, `except` left out: every known
    /// one this device holds a link to, then known ones an infrastructure
    /// carrier may reach, up to `max` in all.
    ///
    /// More than `max` linked peers are all returned, and the service layer
    /// picks among them. Fewer are never displaced: with a relay up, every
    /// peer met in the last half hour counts as reachable, and drawing from
    /// all of them alike left the phone in the room unasked most of the time.
    /// The relay's share is drawn afresh on every call, so asking again
    /// reaches others.
    pub(super) fn discovery_targets(&self, except: Option<&str>, max: usize) -> Vec<String> {
        let links: HashSet<String> = self
            .transport_manager
            .mesh_neighbors()
            .into_iter()
            .map(|neighbor| neighbor.peer_id)
            .collect();
        let (mut targets, others): (Vec<&String>, Vec<&String>) = self
            .known_peers
            .keys()
            .filter(|peer| Some(peer.as_str()) != except)
            .partition(|peer| links.contains(*peer));
        if targets.len() < max {
            let mut others: Vec<&String> = others
                .into_iter()
                .filter(|peer| self.can_reach_recipient(peer))
                .collect();
            let order = RandomState::new();
            others.sort_by_cached_key(|peer| order.hash_one(peer));
            others.truncate(max - targets.len());
            targets.extend(others);
        }
        targets.into_iter().cloned().collect()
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
        if self.awaited_query_verdicts.len() < MAX_AWAITED_QUERY_VERDICTS
            && !self.transport_manager.mesh_can_address(recipient)
        {
            self.awaited_query_verdicts
                .insert(message.id.clone(), (recipient.to_string(), Instant::now()));
        }
        let previous_transport = self.transport_manager.current_transport();
        self.transport_manager.send(&message)?;
        let current_transport = self.transport_manager.current_transport();
        self.emit_transport_switch_event(previous_transport, current_transport)
    }

    /// Records a relay's verdict on a query it could not deliver, as the
    /// verdict handlers do for a frame in the outbox. A query is not in the
    /// outbox, and without this every round asked the same absent peers
    /// again. Returns whether `message_id` was such a query.
    pub(super) fn note_discovery_query_verdict(
        &mut self,
        message_id: &MessageId,
        carrier: Option<TransportType>,
    ) -> bool {
        let Some((peer, _)) = self.awaited_query_verdicts.remove(message_id) else {
            return false;
        };
        if let Some(carrier) = carrier {
            self.reachability.record(
                &peer,
                carrier,
                Claim::Unreachable,
                FactSource::GatewayVerdict,
                Instant::now(),
            );
        }
        true
    }

    /// Forgets the queries no verdict came back for.
    pub(super) fn prune_awaited_query_verdicts(&mut self) {
        let window = StdDuration::from_secs(DISCOVERY_QUERY_DEDUP_TTL_SECS);
        self.awaited_query_verdicts
            .retain(|_, (_, sent_at)| sent_at.elapsed() < window);
    }

    /// Whether `message` is a discovery query or answer. Neither is ever
    /// persisted. A query is not even kept in memory, but releases before
    /// this rule stored both, and one restored from their outbox would be
    /// sent again.
    pub(super) fn is_discovery_frame(message: &Message) -> bool {
        message.content.starts_with(SVC_DISCOVER_QUERY)
            || message.content.starts_with(SVC_DISCOVER_RESPONSE)
    }

    /// Gives up every answer older than the window its query was live in. Run
    /// by the tick, and by a flush for a returning peer, which can come first
    /// when the application was suspended.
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
