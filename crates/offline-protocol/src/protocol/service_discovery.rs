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
//!   through it again until that verdict lapses or the peer is heard from.
//! - **An answer is acknowledged and resent, for the query's own window.** A
//!   provider answers a query id once, so nothing repeats a lost answer, and
//!   gossip gives it no second path. Past the window the asker has asked
//!   again or gone, and an answer that arrived then would name a provider
//!   that may no longer be there.
//! - **Neither outlives the process**, and giving one up is not reported to
//!   the application as a failed message: it never saw the id.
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
use offline_protocol_sealed::EXPIRES_META_KEY;
use offline_protocol_services::{
    DISCOVERY_INITIAL_BROADCAST_MAX, DISCOVERY_QUERY_DEDUP_TTL_SECS, SVC_DISCOVER_QUERY,
    SVC_DISCOVER_RESPONSE,
};
use offline_protocol_transport::TransportType;
use tracing::debug;

use super::reachability::{Claim, FactSource};
use super::OfflineProtocol;
use crate::transport_manager::TransportManager;
use crate::{Error, Result};

/// How many queries sent through a relay are remembered for its verdict. A
/// round sends at most 20, and a verdict comes back within seconds.
const MAX_AWAITED_QUERY_VERDICTS: usize = 256;

/// How many refused peers the presence watch looks out for on discovery's
/// behalf: one round's worth, the latest.
const MAX_WATCHED_REFUSALS: usize = DISCOVERY_INITIAL_BROADCAST_MAX;

/// How far ahead a query left with a relay expires: its window, and as much
/// again for a recipient whose clock runs ahead. An answer to a late one is
/// dropped by the asker all the same.
const RELAYED_QUERY_EXPIRY_MS: i64 = 2 * DISCOVERY_QUERY_DEDUP_TTL_SECS as i64 * 1000;

/// The carriers that route for themselves, the ones that say when they cannot
/// reach a peer first: a refusal is what sends the next round elsewhere.
const INFRASTRUCTURE_BY_ANSWER: [TransportType; 3] = [
    TransportType::Internet,
    TransportType::Reticulum,
    TransportType::Nostr,
];

impl OfflineProtocol {
    /// The peers to send a discovery query to, `except` left out: every one
    /// this device holds a link to, then known ones an infrastructure carrier
    /// may reach, up to `max` in all.
    ///
    /// More than `max` linked peers are all returned, and the service layer
    /// picks among them. Fewer are never displaced: with a relay up, every
    /// peer met in the last half hour counts as reachable, and drawing from
    /// all of them alike left the phone in the room unasked most of the time.
    /// The relay's share is drawn afresh on every call, so asking again
    /// reaches others.
    pub(super) fn discovery_targets(&self, except: &[&str], max: usize) -> Vec<String> {
        // From the links themselves: a quiet neighbour ages out of
        // `known_peers` while its link is up.
        let links: HashSet<String> = self
            .transport_manager
            .mesh_neighbors()
            .into_iter()
            .map(|neighbor| neighbor.peer_id)
            .collect();
        let mut targets: Vec<String> = links
            .iter()
            .filter(|peer| !except.contains(&peer.as_str()) && !self.is_user_blocked(peer))
            .cloned()
            .collect();
        // The service layer picks among them by position, from the query id.
        targets.sort_unstable();
        if targets.len() < max {
            let carriers = self.transport_manager.available_infrastructure_carriers();
            let mut others: Vec<&String> = self
                .known_peers
                .keys()
                .filter(|peer| {
                    !except.contains(&peer.as_str())
                        && !links.contains(*peer)
                        && !self.is_user_blocked(peer)
                        && carriers
                            .iter()
                            .any(|carrier| !self.refused_by(peer, *carrier))
                })
                .collect();
            let order = RandomState::new();
            others.sort_by_cached_key(|peer| order.hash_one(peer));
            others.truncate(max - targets.len());
            targets.extend(others.into_iter().cloned());
        }
        targets
    }

    /// Whether `carrier` has said it cannot reach `peer`, and `peer` has not
    /// been heard from since: one that has is back, and nothing else would say
    /// so before the verdict lapses.
    fn refused_by(&self, peer: &str, carrier: TransportType) -> bool {
        let heard = self.known_peers.get(peer);
        self.reachability
            .unreachable_since(peer, carrier, Instant::now())
            .is_some_and(|refused| heard.is_none_or(|heard| *heard <= refused))
    }

    /// The carrier to ask `peer` over: a link, or one that routes for itself
    /// and has not refused them. Chosen here and not by the transport ranking,
    /// which does not look at the recipient and would go on asking the relay
    /// that refused them while another carrier was up.
    fn query_carrier(&self, peer: &str) -> Option<TransportType> {
        let available = self.transport_manager.available_infrastructure_carriers();
        self.transport_manager.mesh_transport_for(peer).or_else(|| {
            INFRASTRUCTURE_BY_ANSWER
                .into_iter()
                .find(|carrier| available.contains(carrier) && !self.refused_by(peer, *carrier))
        })
    }

    /// Sends one signed discovery query to `recipient`, once.
    pub(super) fn send_discovery_query(
        &mut self,
        recipient: &str,
        content: String,
        priority: MessagePriority,
    ) -> Result<()> {
        self.ensure_running()?;
        let Some(carrier) = self.query_carrier(recipient) else {
            return Err(Error::Other(format!("no carrier to ask {recipient} over")));
        };
        let mut message = self.create_message(recipient, content, Some(priority), None)?;
        message.requires_ack = false;
        self.sign_control_message(&mut message)?;
        self.deduplicator.mark_seen_local(message.id.clone());
        if !TransportManager::is_mesh_transport(carrier) {
            // A relay keeps what it cannot deliver, so a returning peer would
            // get every question it missed, answer it and pass it on. Not on a
            // link, where nothing keeps it and a device that has been offline
            // may have a clock the expiry would not survive.
            let expires_at = Utc::now().timestamp_millis() + RELAYED_QUERY_EXPIRY_MS;
            message
                .metadata
                .insert(EXPIRES_META_KEY.to_string(), expires_at.to_string());
            // Full, the oldest goes: a carrier that never refuses fills this,
            // and the newest is the one whose verdict is still to come.
            if self.awaited_query_verdicts.len() >= MAX_AWAITED_QUERY_VERDICTS {
                let oldest = self
                    .awaited_query_verdicts
                    .iter()
                    .min_by_key(|(_, (_, sent_at))| *sent_at)
                    .map(|(id, _)| id.clone());
                if let Some(oldest) = oldest {
                    self.awaited_query_verdicts.remove(&oldest);
                }
            }
            self.awaited_query_verdicts
                .insert(message.id.clone(), (recipient.to_string(), Instant::now()));
        }
        let previous_transport = self.transport_manager.current_transport();
        self.transport_manager
            .send_via_transport(&message, carrier)?;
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
            // Out of the outbox, a query leaves nothing for the presence watch
            // to look out for, and a peer that came back without a word would
            // go unasked until the verdict lapsed.
            self.refused_query_peers.retain(|refused| *refused != peer);
            if self.refused_query_peers.len() >= MAX_WATCHED_REFUSALS {
                self.refused_query_peers.pop_front();
            }
            self.refused_query_peers.push_back(peer);
        }
        true
    }

    /// The peers whose return discovery is waiting to hear of, for
    /// [`Self::presence_watch_peers`]: refused lately and not heard from since.
    pub(super) fn discovery_watch_peers(&self) -> impl Iterator<Item = &String> {
        self.refused_query_peers.iter().filter(|peer| {
            !self.is_user_blocked(peer)
                && INFRASTRUCTURE_BY_ANSWER
                    .into_iter()
                    .any(|carrier| self.refused_by(peer, carrier))
        })
    }

    /// Forgets the queries no verdict came back for, and the refusals nobody
    /// is waited for over any more.
    pub(super) fn prune_awaited_query_verdicts(&mut self) {
        let window = StdDuration::from_secs(DISCOVERY_QUERY_DEDUP_TTL_SECS);
        self.awaited_query_verdicts
            .retain(|_, (_, sent_at)| sent_at.elapsed() < window);
        let watched: Vec<String> = self.discovery_watch_peers().cloned().collect();
        self.refused_query_peers
            .retain(|peer| watched.contains(peer));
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
    /// beside [`Self::expire_due_messages`], before anything that resends: the
    /// first of them after a suspension would otherwise send the answer.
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
