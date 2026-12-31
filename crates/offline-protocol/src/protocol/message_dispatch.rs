//! Message dispatch handlers for internal protocol messages.

use super::session::{Corroboration, SESSION_CORROBORATED};
use super::{
    base64_decode, internal_prefixes, lock_shared_state, ConnectionAcceptedPayload,
    ConnectionRejectedPayload, ConnectionRequestPayload, GroupCreatedPayload, GroupErrorPayload,
    GroupInfoPayload, GroupMemberAddedPayload, GroupMemberRemovedPayload,
    GroupMessageReceivedPayload, InternalMessageResult, KeyPackagePayload, OfflineProtocol,
    PeerCapabilities, PresencePayload, ReadReceiptPayload, ReceivedKeyPackage,
    TypingIndicatorPayload, UserGroupsPayload, DATA_CUSTODY_V1, DATA_GROUP_BLOB_V1, DATA_GROUP_V1,
    DATA_INTEREST_V1, DATA_MEDIA_V1, DATA_SYNC_V1, DATA_TOMBSTONE_V1, MAX_KEY_PACKAGE_LIFETIME_MS,
    MAX_KEY_PACKAGE_SENT_TO, MAX_PENDING_KEY_PACKAGES, MAX_READ_RECEIPT_IDS,
    MLS_ENVELOPE_COMPACT_V1, RICH_PAYLOAD_V1,
};
use crate::events::{DecryptionFailureCode, Event, SecurityWarningCode};
use crate::mls_observability::{DecryptionFailureKind, MlsErrorCategory, MlsOperationContext};
use crate::SessionStateError;
use chrono::Utc;
use offline_protocol_core::{Message, MessagePriority};
use offline_protocol_mls::{EncryptedMessage, WelcomeMessage};
use offline_protocol_sealed::{SessionCorroboration, SVC_SEALED_V1, SVC_SUB_V1};
use offline_protocol_services::{
    is_subscription_frame, MeshServices, ServiceAction, DISCOVERY_GOSSIP_MAX_FANOUT,
    SVC_DISCOVER_QUERY, SVC_MESSAGE_PREFIX, SVC_REQUEST, SVC_RESPONSE,
};
use offline_protocol_transport::TransportType;
use tracing::{debug, error, info, warn};

/// Renders wire-supplied text for a device log, bounded.
///
/// The relay-answer frames this module handles are accepted unsigned, so any
/// text they carry is attacker-chosen and attacker-sized. The classification
/// at the emit site keeps that text off events; this keeps the one remaining
/// diagnostic use — the local `warn!` — from being a place to dump megabytes.
fn bounded_wire_text(text: &str) -> String {
    const MAX_LOGGED_WIRE_TEXT_BYTES: usize = 200;

    if text.len() <= MAX_LOGGED_WIRE_TEXT_BYTES {
        return text.to_string();
    }
    // `str::get(..n)` yields `None` mid-codepoint, and the usual
    // `.unwrap_or(text)` fallback would then log the whole untruncated
    // string — so walk back to a boundary rather than fall back.
    let end = (0..=MAX_LOGGED_WIRE_TEXT_BYTES)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    format!("{}… (truncated)", &text[..end])
}

impl OfflineProtocol {
    /// Handles an incoming MLS key package message.
    ///
    /// `signed` is the security gate's verdict on this specific frame (see
    /// [`ControlGateOutcome::Proceed`]). It gates **only** `nostr_pubkey` and
    /// `svc_versions`: the first is consumed as a destination key rather than
    /// as a feature hint, and the second decides whether a service body is
    /// readable by every hop. See the comments at those uses for why each
    /// earns a separate trust level from the capability lists around them.
    ///
    /// `freshness` gates **only** the two fields here that destroy state,
    /// `session_reset` and `no_session`: `Some(stamp)` when the frame's signature covers
    /// that timestamp and this node checked it, `None` otherwise. It is an
    /// option rather than a flag beside a number so that the stamp is
    /// unreachable in exactly the case where trusting it would be a bug — on
    /// the older payload the timestamp is outside the signature, and a peer's
    /// replay watermark must never be moved by a value an attacker can
    /// rewrite. See the comment at that use.
    ///
    /// [`ControlGateOutcome::Proceed`]: super::ControlGateOutcome
    pub(crate) fn handle_key_package_message(
        &mut self,
        sender: &str,
        data: &str,
        signed: bool,
        freshness: Option<i64>,
    ) {
        if let Ok(payload) = serde_json::from_str::<KeyPackagePayload>(data) {
            debug!(sender = %sender, session_reset = %payload.session_reset, "Received key package");

            // Record whether this peer can decode our binary wire frames, so the
            // transport manager may stamp binary for messages addressed to them.
            // Gated by our own config: with the codec disabled we neither
            // advertise nor record capability, so both directions stay on JSON.
            if self.config.transport.binary_wire_enabled {
                self.transport_manager.mark_peer_binary_wire(
                    sender,
                    payload
                        .wire_versions
                        .contains(&offline_protocol_core::WIRE_VERSION_V1),
                );
            }

            // Record whether this peer parses the compact MLS envelope, so
            // `seal_encrypted_content` may emit it for messages encrypted to
            // them. Same shape as the binary-wire capability above: gated by
            // our own config so a kill switch stops both directions, and
            // removed when a fresh key package no longer advertises it (peer
            // downgrade). Bounded like `key_package_sent_to` — the set is
            // keyed by the wire-claimed sender, and forgetting a peer only
            // costs a fallback to the JSON envelope.
            if self.config.encryption.compact_envelope_enabled
                && payload.env_versions.contains(&MLS_ENVELOPE_COMPACT_V1)
            {
                if !self.peer_compact_envelope.contains(sender)
                    && self.peer_compact_envelope.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_compact_envelope.clear();
                }
                self.peer_compact_envelope.insert(sender.to_string());
            } else {
                self.peer_compact_envelope.remove(sender);
            }

            // Record whether this peer parses the sealed rich payload, so the
            // send path may seal rich extras for messages encrypted to them.
            // Same shape as the compact-envelope capability above: gated by
            // our own config so the kill switch stops both directions,
            // removed when a fresh key package no longer advertises it (peer
            // downgrade), and bounded like `key_package_sent_to`. Forgetting
            // a peer only costs silently dropped rich extras — never a
            // cleartext fallback.
            if self.config.encryption.rich_payload_enabled
                && payload.rich_versions.contains(&RICH_PAYLOAD_V1)
            {
                if !self.peer_rich_payload.contains(sender)
                    && self.peer_rich_payload.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_rich_payload.clear();
                }
                self.peer_rich_payload.insert(sender.to_string());
            } else {
                self.peer_rich_payload.remove(sender);
            }

            // Record whether this peer verifies the freshness-bound control
            // payload, so frames addressed to them are signed under it. Same
            // shape as the capabilities above, and the same downgrade
            // semantics: a fresh key package that stops advertising it moves
            // us back to the older payload for that peer.
            //
            // That downgrade is safe *here* and would not be on the accept
            // side, which is why the two are different sets. Signing the older
            // payload at a peer costs freshness on frames we send them, and
            // they still refuse ours if they hold us to the newer one;
            // *accepting* the older payload from a peer that has proved
            // otherwise is the replay this whole change closes, and
            // `control_freshness_peers` has no path that clears it.
            if payload
                .ctrl_versions
                .contains(&offline_protocol_sealed::CTRL_SIGN_V2)
            {
                if !self.peer_ctrl_freshness.contains(sender)
                    && self.peer_ctrl_freshness.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_ctrl_freshness.clear();
                }
                self.peer_ctrl_freshness.insert(sender.to_string());
            } else {
                self.peer_ctrl_freshness.remove(sender);
            }

            // Record whether this peer routes a sealed service frame, so a
            // request or response addressed to them may travel inside
            // `__MLS_ENC__`. Same shape as the lists above, with one
            // difference: honoured only from a signed key package, like
            // `nostr_pubkey` below, because this list sits beside a
            // confidentiality decision rather than a rendering one. The gate
            // refuses unsigned key packages today, so the check costs a branch
            // and keeps the posture from depending on that staying true.
            //
            // This is the advertised half only, and the removal below is
            // what a replayed older key package can reach. A peer that has
            // sent us a sealed service frame stays in
            // `svc_sealed_proved_peers`, which nothing here touches, and the
            // send path seals on either set.
            // Entry 2: subscription frames. Only from a signed key package,
            // like entry 1; a replayed older one can only make subscribing
            // fail at the call, never send a frame in the clear, because
            // subscription frames have no plaintext form.
            if signed && self.config.service_subscriptions.enabled {
                self.record_svc_sub_advertisement(
                    sender,
                    payload.svc_versions.contains(&SVC_SUB_V1),
                );
            }
            let advertises_svc_sealed = signed && payload.svc_versions.contains(&SVC_SEALED_V1);
            if self.config.encryption.encrypt_service_messages && advertises_svc_sealed {
                self.record_svc_sealed_peer(sender);
            } else {
                self.peer_svc_sealed.remove(sender);
            }

            // Record whether this peer reads an `undecryptable` ACK as "not
            // delivered", so a frame of theirs that can never decrypt may be
            // answered with one. Same shape as the capabilities above; not
            // gated on our config, since what it gates is our reply to them.
            // Forgetting a peer costs the old behaviour: no answer at all.
            if payload
                .ack_versions
                .contains(&offline_protocol_sealed::ACK_UNDECRYPTABLE_V1)
            {
                if !self.peer_undecryptable_ack.contains(sender)
                    && self.peer_undecryptable_ack.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_undecryptable_ack.clear();
                }
                self.peer_undecryptable_ack.insert(sender.to_string());
            } else {
                self.peer_undecryptable_ack.remove(sender);
            }
            if payload
                .ack_versions
                .contains(&offline_protocol_sealed::ACK_COALESCED_V1)
            {
                if !self.peer_coalesced_ack.contains(sender)
                    && self.peer_coalesced_ack.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_coalesced_ack.clear();
                }
                self.peer_coalesced_ack.insert(sender.to_string());
            } else {
                self.peer_coalesced_ack.remove(sender);
            }
            // Record whether this peer routes fast-link frames (ADR 0038).
            // Same shape again, and like the ACK lists not gated on our
            // config: it says what the peer parses.
            if payload
                .link_versions
                .contains(&offline_protocol_sealed::FAST_LINK_V1)
            {
                if !self.peer_fast_link.contains(sender)
                    && self.peer_fast_link.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_fast_link.clear();
                }
                self.peer_fast_link.insert(sender.to_string());
            } else {
                self.peer_fast_link.remove(sender);
            }
            // And whether it runs real-time links (ADR 0040).
            if payload
                .link_versions
                .contains(&offline_protocol_sealed::REALTIME_V1)
            {
                if !self.peer_realtime.contains(sender)
                    && self.peer_realtime.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_realtime.clear();
                }
                self.peer_realtime.insert(sender.to_string());
            } else {
                self.peer_realtime.remove(sender);
            }

            // Record whether this peer replicates documents, so the data
            // layer may push `__DATA_V1__` frames to them. Same shape again:
            // gated by our own kill switch, removed when a fresh key package
            // stops advertising it, bounded like `key_package_sent_to`.
            // Forgetting a peer stops replication until the next exchange and
            // never falls back to anything unsealed.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_SYNC_V1) {
                if !self.peer_data_sync.contains(sender)
                    && self.peer_data_sync.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.forget_every_data_sync_peer();
                }
                self.peer_data_sync.insert(sender.to_string());
            } else {
                self.forget_data_sync_peer(sender);
            }

            // The group entry is recorded independently of the 1:1 one,
            // because a peer can honestly advertise the first without the
            // second: an install from before group spaces replicates 1:1
            // perfectly well and would render a group sync frame to its
            // user as literal `__DATA_V1__` text. Collapsing the two into
            // one flag is exactly how that frame gets sent.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_GROUP_V1) {
                if !self.peer_data_group.contains(sender)
                    && self.peer_data_group.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_data_group.clear();
                }
                self.peer_data_group.insert(sender.to_string());
            } else {
                self.peer_data_group.remove(sender);
            }

            // The media entry is recorded independently of both, and the
            // trap it avoids is the loudest of the three: a peer that
            // replicates but does not speak this entry surfaces a
            // data-purposed transfer to its user as a received file, so a
            // snapshot sent to one arrives in somebody's photo roll.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_MEDIA_V1) {
                if !self.peer_data_media.contains(sender)
                    && self.peer_data_media.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_data_media.clear();
                }
                self.peer_data_media.insert(sender.to_string());
            } else {
                // Only the capability is dropped here. Fetches already put
                // to this peer are left to their own expiry rather than
                // ended, which is the opposite of what losing replication
                // does and is deliberate: the record that bounds a fetch is
                // also the record that admits its bytes, so ending it while
                // a key package refreshes mid-carriage would discard a blob
                // that is still crossing. The wait is bounded either way,
                // and the timeout is the surface that ends this one.
                self.peer_data_media.remove(sender);
            }

            // Removals. A peer without this entry is not mishandled by
            // sending it anyway; the set exists so an offer toward one stays
            // as small as it was before removals existed.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_TOMBSTONE_V1) {
                if !self.peer_data_tombstones.contains(sender)
                    && self.peer_data_tombstones.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_data_tombstones.clear();
                }
                self.peer_data_tombstones.insert(sender.to_string());
            } else {
                self.peer_data_tombstones.remove(sender);
            }

            // Interest, on the same terms: the set decides whether a narrowed
            // space says so on the wire, never whether the narrowing holds.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_INTEREST_V1) {
                if !self.peer_data_interest.contains(sender)
                    && self.peer_data_interest.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_data_interest.clear();
                }
                self.peer_data_interest.insert(sender.to_string());
            } else {
                self.peer_data_interest.remove(sender);
            }

            // Attachment bytes inside a group. Direct knowledge evicts the
            // inviter's attestation here exactly as it does for the group
            // capability: a key package from the peer itself is the better
            // source, in either direction.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_GROUP_BLOB_V1) {
                if !self.peer_data_group_blob.contains(sender)
                    && self.peer_data_group_blob.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_data_group_blob.clear();
                }
                self.peer_data_group_blob.insert(sender.to_string());
            } else {
                self.peer_data_group_blob.remove(sender);
            }
            self.peer_data_group_blob_attested.remove(sender);

            // Whether this peer parses a custody receipt, so a deposit of
            // theirs this device takes on may be answered. Gates the receipt
            // only: a deposit is judged by the quotas, never by this entry.
            // Same shape as the sets above: gated by our own data switch,
            // removed when a fresh key package stops advertising it.
            if self.config.data.enabled && payload.data_versions.contains(&DATA_CUSTODY_V1) {
                if !self.peer_data_custody.contains(sender)
                    && self.peer_data_custody.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.peer_data_custody.clear();
                }
                self.peer_data_custody.insert(sender.to_string());
            } else {
                self.peer_data_custody.remove(sender);
            }

            // Direct knowledge is authoritative for the group capability
            // too: a key package from the peer itself evicts whatever an
            // inviter attested about them, in either direction. The durable
            // side happens below — `from_advertised` never carries an
            // attested field, so persisting the fresh advertisement drops
            // it from the record as well.
            self.peer_data_group_attested.remove(sender);

            // A direct key package is authoritative for this peer: drop any
            // inviter-attested rich entry (the durable side happens below —
            // `from_advertised` never carries the attested field, and an
            // all-empty advertisement deletes the record outright), so a
            // stale or forged attestation cannot outlive real contact.
            self.peer_rich_attested.remove(sender);

            // Persist the raw advertised end-to-end capabilities so they
            // survive restarts: the cached key package persisted below is
            // deleted once a session is established, but the capability must
            // outlive it — a rich send right after relaunch would otherwise
            // silently drop its extras until the next live exchange. Raw
            // versions rather than the config-gated subset (the kill
            // switches gate the recording above, restore, and send — not
            // knowledge). A package advertising nothing deletes the record:
            // the durable side of the downgrade semantics above.
            // Record the peer's Nostr key so gift wraps to them are sealed to a
            // key only their install holds, rather than to the publicly
            // computable bootstrap key. Unlike the capability flags above this
            // is not gated on our own config: it is a destination address, and
            // the transport's own kill switch already decides whether anything
            // is sealed at all. Gating it here would instead mean a device that
            // toggles sealing off and back on keeps addressing bootstrap keys
            // until every peer happens to re-exchange.
            //
            // SECURITY: it *is* gated on the frame carrying a valid signature,
            // and that is the one thing separating it from the capability lists
            // above. Those are feature hints — a wrong value costs a fallback.
            // This is a public key we then seal envelope metadata *to*, so a
            // wrong value hands that metadata to whoever supplied it, readable
            // off a public relay, passively, forever. Nothing is lost by
            // requiring a signature: a key package can only be produced once MLS
            // is initialized, and `send_key_package_to` signs unconditionally in
            // that state, so every genuine package carrying this field is
            // signed. An unsigned one must not be able to *clear* it either —
            // that would be a downgrade to the bootstrap key on demand — so the
            // stored value is carried forward rather than overwritten.
            //
            // The `signed` check is now belt-and-braces rather than the load-
            // bearing gate it was: `security_gate_control_message` refuses
            // unsigned control traffic outright, so this handler is unreachable
            // with `signed == false`. It is kept because the cost is a branch
            // and the failure it guards against is silent and permanent — and
            // because the one prefix class that *is* admitted unsigned (the
            // relay's own answers) is data this check would correctly distrust
            // if a future edit ever routed one here.
            let advertised_nostr_pubkey = if signed {
                payload.nostr_pubkey.clone()
            } else {
                if payload.nostr_pubkey.is_some() {
                    debug!(
                        sender = %sender,
                        "Ignoring nostr_pubkey from an unsigned key package"
                    );
                }
                self.load_peer_capabilities_record(sender)
                    .and_then(|caps| caps.nostr_pubkey)
            };

            self.transport_manager
                .mark_peer_nostr_pubkey(sender, advertised_nostr_pubkey.as_deref());

            let caps = PeerCapabilities::from_advertised(
                &payload,
                if signed { &payload.svc_versions } else { &[] },
                advertised_nostr_pubkey.as_deref(),
            );
            if caps.is_any() {
                self.persist_peer_capabilities(sender, &caps);
            } else {
                self.delete_peer_capabilities_from_storage(sender);
            }

            // If the sender has reset their session (e.g. after unblocking us),
            // we must discard our stale local session so both sides converge on
            // a fresh MLS group.
            //
            // Gated on the frame's age being *established*, not merely on its
            // signature being valid. This is the destructive directive issue
            // 403 named: a signature that states no freshness makes a captured
            // reset frame a repeatable way to tear down a live session, and
            // every teardown it earns is a session the pair has to rebuild.
            // A frame under the older payload is still accepted, still
            // refreshes capabilities, and simply does not get to do this.
            //
            // The switch is read here rather than folded into
            // `freshness_bound`, so that an operator who turns freshness
            // enforcement off gets back the *whole* pre-403 behaviour
            // including this, rather than a half state where resets silently
            // stop working.
            //
            // The third clause is what keeps this from breaking healing. A
            // driven rekey *is* a reset, so a peer whose resets are ignored is
            // a peer this node can no longer heal a forked session with, and
            // post-compromise security stops arriving. Holding a peer to a
            // payload they have never shown they can produce would do exactly
            // that to every install that has not upgraded. So the bar is the
            // ratchet, not the frame: a peer that has proved it signs the
            // freshness-bound payload must use it here, and a peer that has
            // not is where they always were. Their exposure closes by itself
            // on their first freshness-bound frame.
            let reset_admissible = freshness.is_some()
                || !self.config.security.control_freshness_enforced
                || !self.signs_freshness_bound_control(sender);
            if payload.session_reset && !reset_admissible {
                warn!(
                    sender = %sender,
                    "Ignoring a session reset on a control frame whose age is not established; \
                     the peer re-sends a fresh one if the reset was real"
                );
            }

            // Inside the window, a captured reset is still spendable: thirty
            // days is a bound on replay, not an end to it, and the receive
            // deduplicator forgets a message id after an hour. So a frame
            // whose age *is* established is additionally required to be newer
            // than the last reset acted on from this peer, which is what makes
            // one recording good for exactly one teardown rather than one an
            // hour for a month.
            //
            // Only for a frame whose stamp is signed. On the older payload the
            // timestamp is attacker-rewritable, so consulting it would let
            // anyone park the mark at `i64::MAX` and permanently deny this
            // peer the ability to heal a forked session.
            let reset_unspent = freshness.is_none_or(|stamp| self.reset_is_unspent(sender, stamp));
            if payload.session_reset && reset_admissible && !reset_unspent {
                warn!(
                    sender = %sender,
                    "Ignoring a session reset already acted on; the frame is a replay of one \
                     this node has spent"
                );
            }
            if payload.session_reset && reset_admissible && reset_unspent {
                if let Some(stamp) = freshness {
                    // Before the teardown, never after: the teardown is
                    // followed by a fresh session, so a crash in between
                    // leaves this frame able to destroy the replacement too.
                    self.record_reset_spent(sender, stamp);
                }
                if self.has_mls_session(sender).unwrap_or(false) {
                    info!(sender = %sender, "Session reset requested — deleting stale local session");
                    self.drop_session_for_reset(sender);
                }
            }

            // The sender holds no session with us. Answered under the same
            // two rules as a reset, since it can end in the same teardown.
            if payload.no_session && signed {
                self.answer_peer_without_session(
                    sender,
                    &payload.key_package_data,
                    freshness,
                    reset_unspent,
                );
            }

            let now_ms = Utc::now().timestamp_millis() as u64;
            // Clamp the peer-supplied lifetime to `MAX_KEY_PACKAGE_LIFETIME_MS`.
            // It is an unauthenticated wire field that becomes the eviction sort
            // key (soonest-to-expire) for `pending_key_packages`; without a
            // ceiling a flood of forged senders claiming a maximal lifetime
            // would pin their entries as latest-to-expire and preferentially
            // evict legitimate peers. A legacy sender omitting the field (0)
            // falls back to the same default. This only bounds the *cached*
            // expiry. The package's own validity window is judged where the
            // package is admitted, by `verify_lifetime_bound` against
            // `MAX_ACCEPTED_KEY_PACKAGE_LIFETIME`, and it has to be: OpenMLS
            // checks only that *now* falls inside that window and never how
            // wide it is, so a package claiming a century passes validation on
            // every day of the century (issue 396).
            let lifetime_ms = if payload.remaining_lifetime_ms > 0 {
                payload
                    .remaining_lifetime_ms
                    .min(MAX_KEY_PACKAGE_LIFETIME_MS)
            } else {
                MAX_KEY_PACKAGE_LIFETIME_MS
            };
            let local_expires_at_ms = now_ms.saturating_add(lifetime_ms);
            let pkg = ReceivedKeyPackage {
                key_package_data: payload.key_package_data,
                local_expires_at_ms,
            };
            // SECURITY (resource exhaustion): `pending_key_packages` is keyed by
            // the wire-claimed `sender`, and every insert also writes a durable
            // entry via `persist_peer_key_package` (iOS Keychain / Android
            // Keystore). Under the default config an unpinned peer can flood
            // distinct forged senders, so bound the map exactly like
            // `known_peers`: at capacity, evict the soonest-to-expire entry and
            // drop its persisted copy before inserting, so neither memory nor
            // durable storage grows without bound or survives a reboot
            // re-inflated. A refreshed existing peer (already present) never
            // triggers eviction.
            if !self.pending_key_packages.contains_key(sender)
                && self.pending_key_packages.len() >= MAX_PENDING_KEY_PACKAGES
            {
                if let Some(victim) = self
                    .pending_key_packages
                    .iter()
                    .min_by_key(|(_, p)| p.local_expires_at_ms)
                    .map(|(id, _)| id.clone())
                {
                    debug!(
                        peer_id = %sender,
                        evicted = %victim,
                        cap = MAX_PENDING_KEY_PACKAGES,
                        "Pending key packages at capacity, evicting soonest-to-expire"
                    );
                    self.pending_key_packages.remove(&victim);
                    self.delete_peer_key_package_from_storage(&victim);
                    // Evict the victim's capability record with its key
                    // package, tying the durable capability count to the same
                    // flood bound — but only for victims without an
                    // established session. Session peers DO land in this map:
                    // a package re-advertised by a peer that restarted (its
                    // in-memory key_package_sent_to cleared) is inserted
                    // above but never consumed, because auto-establish sees
                    // the existing session and leaves it. They are exactly
                    // the population whose capabilities must survive
                    // restarts, so letting a forged-sender flood delete their
                    // records would reopen the silent rich-degrade window
                    // (#200) after the next relaunch. A non-session victim's
                    // record is as recoverable as its key package: the peer
                    // re-advertises on the next exchange.
                    let victim_has_session = self
                        .mls_manager
                        .as_ref()
                        .and_then(|mls| mls.read().ok())
                        .map(|manager| manager.has_session(&victim).unwrap_or(false))
                        .unwrap_or(false);
                    if !victim_has_session {
                        self.delete_peer_capabilities_from_storage(&victim);
                    }
                }
            }
            self.pending_key_packages
                .insert(sender.to_string(), pkg.clone());
            self.persist_peer_key_package(sender, &pkg);

            // Send our key package back if auto_key_exchange is enabled.
            //
            // Not yet to a sender only the mesh reaches. The Welcome built
            // below is all that sender needs to join, and a package sent back
            // first would make each side build a group of its own for the
            // tiebreak to discard, every frame of both crossing each device in
            // between. The fresh package a new session sends for group invites
            // still goes, after the Welcome.
            let exchanges_keys = self.exchanges_keys_with(sender);
            if exchanges_keys
                && !self.key_package_sent_to.contains_key(sender)
                && self.can_reach_recipient(sender)
            {
                let _ = self.send_key_package_to(sender, false);
            }

            // Auto-establish the session now that we have the peer's key
            // package. This avoids waiting until the first send attempt.
            if (self.config.encryption.auto_key_exchange || self.is_linked_device(sender))
                && self.mls_manager.is_some()
            {
                match self.establish_secure_session(sender) {
                    Ok(Some(_)) => {
                        info!(sender = %sender, "Auto-established secure session after key package exchange");
                        // The session is built on this frame, so a directive
                        // older than it predates the session. A session the
                        // send path builds later from the cached package
                        // records nothing (ADR 0033, Residual).
                        if let Some(stamp) = freshness {
                            self.note_session_frame_stamp(sender, stamp);
                        }
                    }
                    Ok(None) => {
                        // A session already exists. If it is unconfirmed and
                        // its sender is a peer only the mesh reaches, the
                        // package is the peer saying it holds no session, so
                        // our Welcome never arrived: re-arm it. A neighbour
                        // gets this from rediscovery and a relay peer from
                        // presence, but a peer two hops away produces
                        // neither, so without it a Welcome that expired while
                        // the path was down (300 s) was never sent again, the
                        // peer's re-pushes were all answered with nothing,
                        // and its waiting message sat out its seven days.
                        // No-op unless the Welcome has stalled or expired.
                        if !self.can_reach_recipient(sender) {
                            self.rearm_welcome_for_peer(sender, "key_package_received");
                        }
                    }
                    Err(e) => {
                        debug!(sender = %sender, error = %e, "Auto-establish deferred (session not ready yet)");
                    }
                }
            }
        }
    }

    /// Drops this side's session with `sender` for a peer that has let go of
    /// its own, keeping what the rebuilt session will need.
    fn drop_session_for_reset(&mut self, sender: &str) {
        if let Err(e) = self.manual_mls_delete_session(sender) {
            debug!(sender = %sender, error = %e, "No MLS session to clean up for session reset");
        }
        // The outbound pending queue is deliberately KEPT. `PendingMessage`
        // holds original plaintext and is sealed at flush time by
        // `prepare_outbound_content` against whatever session is current then,
        // so these entries are not bound to the epoch we just discarded, and
        // the reset is precisely what produces the session they will seal
        // against. Dropping them here destroyed messages the app had been
        // handed ids for, and a re-key is remotely triggerable (see
        // `schedule_session_rekey`), which made that reachable by an injected
        // frame.
        //
        // Drain the inbound pending decryption queue though: unlike the
        // outbound side those really are ciphertexts sealed to the session just
        // deleted, so they can never decrypt. Their persisted records go too:
        // left on disk, the next launch restores them and drains them into the
        // replacement session as spurious decrypt failures.
        self.discard_pending_decryption_for_peer(sender);
        // Allow fresh key exchange
        self.key_package_sent_to.remove(sender);
    }

    /// Answers a key package from a peer that holds no session with us.
    ///
    /// Invariant: a pair where one side holds a session and the other none
    /// is rebuilt, never left. The side without one cannot read anything
    /// this side seals, and this side never re-enters the desync path,
    /// because the other side sends nothing sealed.
    ///
    /// When our retained Welcome was built on the package the peer is
    /// offering, the peer has not processed it and still can, so it is sent
    /// again: tearing down here would destroy a replacement whose Welcome
    /// is merely in flight. Otherwise our session is one the peer will never
    /// hold, and it is dropped as for a reset; the caller then builds a new
    /// one from the package. Only the teardown spends the frame's stamp.
    ///
    /// Only the teardown needs the frame's age to be established
    /// (`freshness`) and newer than the session (`unspent`): resending a
    /// Welcome destroys nothing, while without a stamp the spent mark could
    /// not refuse a recording, and every first-contact push carries the flag.
    fn answer_peer_without_session(
        &mut self,
        peer_id: &str,
        key_package_data: &[u8],
        freshness: Option<i64>,
        unspent: bool,
    ) {
        if !self.has_mls_session(peer_id).unwrap_or(false) {
            return;
        }
        let retained = self.welcome_lifecycles.get(peer_id).and_then(|record| {
            record
                .welcome_message
                .content
                .strip_prefix(internal_prefixes::WELCOME)
                .and_then(|body| serde_json::from_str::<WelcomeMessage>(body).ok())
        });
        // Only a definite "no" tears down. A comparison that fails (the
        // package refused for its validity window under clock skew, a
        // poisoned lock) cannot tell, and tearing down a session whose
        // Welcome the peer could still join would leave neither side one.
        let still_joinable = match retained {
            None => false,
            Some(welcome) => match self.mls_manager.as_ref().map(|mls| {
                mls.read()
                    .ok()
                    .map(|manager| manager.welcome_targets_key_package(&welcome, key_package_data))
            }) {
                Some(Some(Ok(targets))) => targets,
                _ => {
                    debug!(sender = %peer_id, "Cannot compare our Welcome with the peer's package, keeping our session");
                    return;
                }
            },
        };
        if still_joinable {
            info!(sender = %peer_id, "Peer holds no session and can still join ours, re-sending the Welcome");
            self.resend_welcome(peer_id, "peer_holds_no_session", true);
            return;
        }
        let Some(stamp) = freshness.filter(|_| unspent) else {
            debug!(sender = %peer_id, "Not dropping our session on an unstamped or spent no_session frame");
            return;
        };
        if self.no_session_predates_session(peer_id, stamp) {
            debug!(sender = %peer_id, "Not dropping our session on a no_session frame older than the one that built it");
            return;
        }
        self.record_reset_spent(peer_id, stamp);
        info!(sender = %peer_id, "Peer holds no session we can reach, deleting ours to rebuild");
        self.drop_session_for_reset(peer_id);
    }

    /// Handles a session confirmation probe message.
    ///
    /// A probe carrying a corroboration confirms only when the tag matches,
    /// because a peer holding a group of its own for this slot would
    /// otherwise confirm ours, and the pair would then fail every frame as an
    /// ordinary decrypt failure that nothing heals. A mismatch is a split,
    /// but a probe is never acted on directly: it may be stale or replayed,
    /// so the greater side asks with a challenge of its own instead. An empty
    /// body is an older peer, under the plaintext rules it always had. Every
    /// probe is answered with this side's tag over the prober's nonce, which
    /// is how the prober learns of a split.
    pub(crate) fn handle_session_confirm_probe(&mut self, sender: &str, content: &str) {
        let sender_owned = sender.to_string();
        match self.has_mls_session(&sender_owned) {
            Ok(true) => {
                let theirs = SessionCorroboration::parse(
                    content
                        .strip_prefix(internal_prefixes::SESSION_CONFIRM_PROBE)
                        .unwrap_or_default(),
                );
                self.apply_session_corroboration(
                    &sender_owned,
                    theirs.as_ref(),
                    "confirmation_probe_received",
                );

                let Some(answer) = self.session_answer_body(&sender_owned, theirs.as_ref()) else {
                    debug!(
                        sender = %sender_owned,
                        "Cannot corroborate our session; not answering the probe"
                    );
                    return;
                };
                let ack = format!("{}{}", internal_prefixes::SESSION_CONFIRM_ACK, answer);
                if let Err(err) =
                    self.send_internal_message(&sender_owned, ack, MessagePriority::High)
                {
                    warn!(
                        sender = %sender_owned,
                        error = %err,
                        "Failed to send session confirmation ack"
                    );
                }
            }
            Ok(false) => {
                debug!(
                    sender = %sender_owned,
                    "Ignoring confirmation probe without local MLS session"
                );
            }
            Err(err) => {
                warn!(
                    sender = %sender_owned,
                    error = %err,
                    "Failed to validate local MLS session for confirmation probe"
                );
            }
        }
    }

    /// Handles a session confirmation acknowledgment message, under the same
    /// corroboration rules as a probe, except that a split shown by an
    /// answer to one of this side's live challenges may be healed.
    pub(crate) fn handle_session_confirm_ack(&mut self, sender: &str, content: &str) {
        let sender_owned = sender.to_string();
        match self.has_mls_session(&sender_owned) {
            Ok(true) => {
                let theirs = SessionCorroboration::parse(
                    content
                        .strip_prefix(internal_prefixes::SESSION_CONFIRM_ACK)
                        .unwrap_or_default(),
                );
                self.apply_session_corroboration(
                    &sender_owned,
                    theirs.as_ref(),
                    "confirmation_ack_received",
                );
            }
            Ok(false) => {
                debug!(
                    sender = %sender_owned,
                    "Ignoring confirmation ack without local MLS session"
                );
            }
            Err(err) => {
                warn!(
                    sender = %sender_owned,
                    error = %err,
                    "Failed to validate local MLS session for confirmation ack"
                );
            }
        }
    }

    /// Confirms, heals or ignores on a probe or acknowledgement's
    /// corroboration. `plaintext_source` is the confirmation source an older
    /// peer's empty body is held to, and also says which frame this is: only
    /// an acknowledgement can answer a challenge.
    fn apply_session_corroboration(
        &mut self,
        peer_id: &str,
        theirs: Option<&SessionCorroboration>,
        plaintext_source: &str,
    ) {
        // Asked before the comparison, so any answer retires the challenge.
        let answered = plaintext_source == "confirmation_ack_received"
            && theirs.is_some_and(|theirs| self.answers_live_challenge(peer_id, &theirs.nonce));
        let source = match self.corroborate_session(peer_id, theirs) {
            Corroboration::Agrees => SESSION_CORROBORATED,
            Corroboration::Absent => plaintext_source,
            Corroboration::Split => {
                self.heal_split_session(peer_id, answered);
                return;
            }
            Corroboration::Inconclusive => {
                debug!(
                    sender = %peer_id,
                    "Not confirming on a corroboration this side cannot compare"
                );
                return;
            }
        };
        if !self.can_confirm_from_source(peer_id, source) {
            debug!(
                sender = %peer_id,
                source_event = %source,
                "Skipping confirmation until welcome send is at least attempted"
            );
            return;
        }
        match self.confirm_session_state(peer_id, source) {
            Ok(_) => {
                let _ = self.flush_pending_messages(peer_id);
                self.process_pending_decryption(peer_id);
            }
            Err(err) => {
                warn!(
                    sender = %peer_id,
                    error = %err,
                    source_event = %source,
                    "Failed to persist session confirmation"
                );
            }
        }
    }

    /// Handles an MLS welcome message (session invitation).
    ///
    /// `freshness` is the frame's signed stamp when its age was established,
    /// as for a key package; a Welcome that builds our session moves the spent
    /// mark with it (`note_session_frame_stamp`).
    pub(crate) fn handle_welcome_message(
        &mut self,
        sender: &str,
        data: &str,
        freshness: Option<i64>,
    ) {
        if let Ok(welcome) = serde_json::from_str::<WelcomeMessage>(data) {
            // Security: honest peers always set `inviter_id` to their own id
            // (see `SessionManager::create_session`), and the payload field is
            // used downstream as a storage key. Reject Welcomes whose claimed
            // inviter disagrees with the transport-level sender.
            if welcome.inviter_id != sender {
                error!(
                    sender = %sender,
                    inviter_id = %welcome.inviter_id,
                    "SECURITY: Welcome inviter_id does not match transport sender, dropping"
                );
                return;
            }
            debug!(sender = %sender, group_id = %welcome.group_id, "Received welcome message");

            // Track if we need to flush pending messages and process pending decryption
            let mut should_flush = false;
            // Owner side of a both-create race kept its own group; it must await a
            // group-aware decrypt before confirming (see below).
            let mut owner_keep = false;
            // Adopter side: on a Welcome RETRANSMIT for a group we already adopted,
            // re-send the encrypted confirm so a lost first confirm is retried in
            // lockstep with the owner's retransmission until it converges.
            let mut resend_confirm_on_retransmit = false;
            // Adopter side: the remote Welcome replaced a group of our own.
            let mut adopted_over_ours = false;
            let sender_owned = sender.to_string();
            let group_id = welcome.group_id.as_str().to_string();
            let is_session = group_id.starts_with("session:");
            let mut error_reason: Option<String> = None;
            // Collected under the MLS lock, emitted after it drops.
            let mut unproven_leaf_session = false;
            // The `secure_session_failed` reason for a refused-identity Welcome.
            //
            // Hand-written rather than `MlsError::privacy_safe_reason`, which
            // would also be safe: this one describes the refusal in the app's
            // terms — a session invite was declined — where the generic
            // classification speaks about ratchet-tree leaves. Both are
            // identifier-free, and so is every other arm that fills
            // `error_reason` now: `reason` is shipped verbatim by the telemetry
            // scrubber, which hashes only `peer_id` (see `scrub_event.rs`), so
            // anything rendered into one reaches a sink running
            // `scrub_ids: true` in the clear. The full error stays in the
            // `warn!` at each refusal site.
            const UNPROVEN_LEAF_SESSION_REASON: &str =
                "Session invite declined: it carried an identity claim this device could not \
                 verify";
            // Receiver-side convergence instrumentation: prove the Welcome
            // actually reassembled and reached MLS handling on THIS device.
            // (Absent in logs => the Welcome never fully arrived — a transport
            // problem; present => the problem is in adoption/confirm, not
            // transport.) Emitted before taking the MLS lock.
            let mut had_existing = false;
            // NB: keep `detail` free of raw identifiers — the telemetry scrubber
            // only hashes the named `peer_id` field, so anything embedded here
            // ships in cleartext. `group_id` is `session:<localId>:<peerId>`, so
            // it is deliberately omitted; the (hashed) peer_id already identifies
            // the pair and `is_session` is the only non-identifying bit of value.
            self.emit_event(Event::convergence_diag(
                "welcome_received".to_string(),
                sender_owned.clone(),
                format!("is_session={}", is_session),
            ));

            if let Some(mls) = self.mls_manager.clone() {
                if let Ok(manager) = mls.read() {
                    let has_existing = manager.has_session(sender).unwrap_or(false);
                    had_existing = has_existing;

                    if has_existing {
                        // Both sides created a session and exchanged Welcomes.
                        // Deterministic tiebreaker: the device with the
                        // *greater* id adopts the remote Welcome; the other
                        // keeps its own session. This guarantees both devices
                        // converge on the same MLS group.
                        let local_id: &str = &self.local_id;
                        let local_adopts = self.gives_way_to(sender);
                        if local_adopts {
                            info!(
                                sender = %sender,
                                local_id = %local_id,
                                "Welcome-wins tiebreaker: adopting remote Welcome (local > remote)"
                            );
                            match manager.replace_session_with_welcome(&welcome) {
                                Ok(_) => {
                                    info!(sender = %sender, "Replaced session with remote Welcome");
                                    should_flush = true;
                                    adopted_over_ours = true;
                                }
                                Err(e) => {
                                    // A forged ratchet tree is tested for *before* the
                                    // duplicate check below, and the order is the whole
                                    // point: `join_group_replacing` refuses
                                    // non-destructively, so our existing session survives
                                    // and the refusal would otherwise read as a harmless
                                    // retransmit. It is the opposite — this is the
                                    // "accuses someone you are already in a room with"
                                    // case the warning exists for, and reaching it needs
                                    // only that we already hold a session with the peer
                                    // (either half of a both-create race, or any
                                    // re-invite).
                                    let unproven_leaf = matches!(
                                        e,
                                        offline_protocol_mls::MlsError::LeafAddressMismatch { .. }
                                            | offline_protocol_mls::MlsError::UnsupportedSender { .. }
                                    );
                                    if unproven_leaf {
                                        warn!(error = %e, sender = %sender, "Refused a Welcome carrying an unprovable identity");
                                        unproven_leaf_session = true;
                                        error_reason =
                                            Some(UNPROVEN_LEAF_SESSION_REASON.to_string());
                                    }
                                    // Non-destructive adopt: if our session survived, the
                                    // staging failure is a retransmitted Welcome we already
                                    // adopted (the one-time key package is consumed). It is a
                                    // harmless duplicate — drop it instead of erroring/bricking.
                                    else if manager.has_session(sender).unwrap_or(false) {
                                        debug!(
                                            error = %e,
                                            sender = %sender,
                                            "Duplicate Welcome after adopt; already converged, ignoring"
                                        );
                                        // Owner is still retransmitting → it hasn't
                                        // decrypted our adoption proof yet. Re-send it.
                                        resend_confirm_on_retransmit = true;
                                    } else {
                                        warn!(error = %e, sender = %sender, "Failed to replace session");
                                        error_reason = Some(e.privacy_safe_reason().to_string());
                                    }
                                }
                            }
                        } else if self.welcome_lifecycles.contains_key(sender)
                            && !self.confirmed_sessions.contains(sender)
                        {
                            info!(
                                sender = %sender,
                                local_id = %local_id,
                                "Welcome-wins tiebreaker: keeping local session (local < remote); \
                                 awaiting group-aware decrypt before confirming our Welcome"
                            );
                            // Genuine both-create owner that is NOT yet converged: we
                            // created our OWN group for this peer AND sent a Welcome (hence
                            // an outbound welcome lifecycle exists) and have not yet
                            // confirmed. Keep our group, but do NOT confirm our outbound
                            // Welcome merely because we received the peer's — that is no
                            // proof they adopted ours. Keep retransmitting until a decrypt
                            // proves they adopted our group. The `!confirmed` guard is
                            // load-bearing: once converged, a late Welcome retransmit must
                            // NOT re-arm (and re-persist) `both_create_awaiting_decrypt` on
                            // an already-confirmed session — that stale, persisted gate
                            // would later block confirmation on a re-pair where this device
                            // adopts, stranding it. A converged owner falls through to the
                            // resend-confirm branch instead.
                            owner_keep = true;
                        } else {
                            // Either (a) the adopter: we have no outbound welcome lifecycle
                            // for this peer, so we never created our own group — we joined
                            // THEIR group via an earlier Welcome, and this is the owner
                            // re-sending its Welcome because it has not yet observed our
                            // confirm; or (b) an already-converged owner whose `!confirmed`
                            // guard above sent it here. In both cases re-send the encrypted
                            // confirm so a lost confirm self-heals in lockstep with the
                            // owner's retransmission. Critically, do NOT enter owner_keep:
                            // for the adopter, gating on decrypt here (plus poisoning
                            // both_create_awaiting_decrypt) would suppress our confirm and
                            // strand the owner in Pending forever — the convergence bug.
                            debug!(
                                sender = %sender,
                                local_id = %local_id,
                                "Welcome retransmit for an already-adopted/converged session; re-sending encrypted confirm"
                            );
                            resend_confirm_on_retransmit = true;
                        }
                    } else {
                        match manager.join_session(&welcome) {
                            Ok(_) => {
                                info!(sender = %sender, "Joined MLS session via Welcome");
                                should_flush = true;
                            }
                            Err(e) => {
                                warn!(error = %e, sender = %sender, "Failed to join MLS session");
                                // A forged ratchet tree is the one join failure
                                // that is an accusation rather than a fault, and
                                // a session Welcome is still a Welcome. Without
                                // this it would surface only as
                                // `secure_session_failed`, which apps reasonably
                                // read as "retry later" rather than "this peer
                                // built a leaf around someone else's name".
                                // Unthrottled, unlike the group sites: staging a
                                // Welcome consumes a one-time key package, so the
                                // rate is bounded by key material the peer has to
                                // spend.
                                if matches!(
                                    e,
                                    offline_protocol_mls::MlsError::LeafAddressMismatch { .. }
                                        | offline_protocol_mls::MlsError::UnsupportedSender { .. }
                                ) {
                                    unproven_leaf_session = true;
                                    // Identifier-free, for the reason
                                    // `UNPROVEN_LEAF_SESSION_REASON` documents.
                                    error_reason = Some(UNPROVEN_LEAF_SESSION_REASON.to_string());
                                } else {
                                    // Classified, never rendered. "Every other
                                    // join failure is a fault rather than an
                                    // accusation and names nobody" was the
                                    // premise this arm used to run on, and it
                                    // was false: a Welcome refused for naming
                                    // the wrong session slot, or for embedding
                                    // a group id that disagrees with the slot
                                    // it arrived under, renders both a slot
                                    // (two addresses, one of them possibly a
                                    // third party's) and a string its sender
                                    // chose — the latter unbounded, since the
                                    // embedded id is lossy UTF-8 over raw
                                    // GroupContext bytes (#346).
                                    error_reason = Some(e.privacy_safe_reason().to_string());
                                }
                            }
                        }
                    }
                }
            }

            // Placed after the MLS lock release, and deliberately not gated on
            // the join succeeding: a peer that sent us a well-formed Welcome
            // naming itself as inviter runs MLS whether or not *we* managed to
            // adopt it. Gating on success would leave the plaintext gate open
            // for exactly the peers whose handshake is failing.
            self.mark_encryption_capable(&sender_owned);
            // A Welcome we joined or adopted built our session, so a directive
            // older than it predates the session. Not any other Welcome: the
            // mark is durable, and a peer clock that ran fast and was set back
            // would otherwise lock that peer's resets out until it caught up.
            if should_flush {
                if let Some(stamp) = freshness {
                    self.note_session_frame_stamp(&sender_owned, stamp);
                }
            }

            // Our own outbound Welcome named a group we just gave up, built on
            // a package of the peer's that it never processed and so still
            // offers. Kept, it was taken as the session the peer could join: a
            // `no_session` push from the peer, after a lost reset, was
            // answered with this dead Welcome and the pair split again.
            if adopted_over_ours {
                self.welcome_lifecycles.remove(&sender_owned);
                if let Err(err) = self.clear_welcome_lifecycle_entry(&sender_owned) {
                    warn!(
                        sender = %sender_owned,
                        error = %err,
                        "Failed to clear the Welcome lifecycle of an abandoned group"
                    );
                }
            }

            // Owner side of a both-create race: record that this peer must prove
            // it adopted our group via a group-aware decrypt before we confirm
            // (and stop retransmitting). A plaintext probe/ack is not sufficient.
            if owner_keep {
                self.mark_both_create_awaiting_decrypt(&sender_owned);
            }

            // Receiver-side convergence instrumentation: which branch did this
            // device take, and did adoption succeed? Decisive for the owner
            // (iOS) side, which otherwise emits NOTHING on the owner_keep /
            // resend_confirm / no-mls paths. Emitted after the MLS lock release.
            {
                let branch = if should_flush {
                    "adopted"
                } else if owner_keep {
                    "owner_keep"
                } else if resend_confirm_on_retransmit {
                    "resend_confirm"
                } else if error_reason.is_some() {
                    "join_failed"
                } else {
                    "no_mls"
                };
                // `err_present` is a bool, not the raw error string: MLS error
                // text can carry group/peer identifiers and `detail` is not
                // scrubbed. The `join_failed` branch already flags the failure,
                // and the scrubbed `SecureSessionFailed` event carries the reason.
                self.emit_event(Event::convergence_diag(
                    "welcome_branch".to_string(),
                    sender_owned.clone(),
                    format!(
                        "had_existing={} branch={} err_present={}",
                        had_existing,
                        branch,
                        error_reason.is_some()
                    ),
                ));
            }

            // Confirm session and process queued items after releasing the MLS lock
            if should_flush {
                match self.confirm_session_state(&sender_owned, "welcome_received") {
                    Ok(_) => {
                        // Flush pending outgoing messages
                        let _ = self.flush_pending_messages(&sender_owned);

                        // Process any encrypted messages that arrived before the Welcome
                        self.process_pending_decryption(&sender_owned);

                        self.emit_mls_session_ready(
                            &sender_owned,
                            &group_id,
                            MlsOperationContext::Welcome,
                        );

                        // Send a fresh key package so the peer has one available
                        // for group invites (the original was consumed during
                        // session establishment on their side).
                        if self.config.encryption.enabled {
                            let _ = self.send_key_package_to(&sender_owned, false);
                        }

                        // Proactively prove to the peer that we adopted ITS group.
                        // The peer may be the both-create "owner", which confirms ONLY
                        // on a group-aware decrypt from us (a plaintext probe/ack is
                        // rejected by `can_confirm_from_source`); our session is
                        // confirmed locally just above, so we can encrypt now. Without
                        // this, a passive owner with no traffic to send never decrypts
                        // anything from us, stays Pending, and the 1:1 connection never
                        // completes. The marker is consumed on receipt (never shown).
                        if is_session && self.config.encryption.enabled {
                            self.send_session_confirm_encrypted(&sender_owned);
                        }

                        // Emit secure session established event
                        if let Ok(state) = lock_shared_state(&self.shared_state) {
                            state.emit_event(Event::secure_session_established(
                                sender_owned.clone(),
                                group_id,
                                is_session,
                                false, // initiated_by_local is false - we received the Welcome
                            ));
                        }
                    }
                    Err(e) => {
                        // Same rule as the refusal arms above, reached by a
                        // different route: the storage layer interpolates the
                        // record's id into its error, so the rendering names
                        // the peer. It goes to the log; the event gets a fixed
                        // string, and the peer is already in the (hashed)
                        // `peer_id` beside it.
                        warn!(
                            error = %e,
                            sender = %sender_owned,
                            "Failed to persist session confirmation after Welcome"
                        );
                        if let Ok(state) = lock_shared_state(&self.shared_state) {
                            state.emit_event(Event::secure_session_failed(
                                sender_owned.clone(),
                                "Failed to persist session confirmation".to_string(),
                            ));
                        }
                    }
                }
            } else if let Some(reason) = error_reason {
                // Emit secure session failed event
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::secure_session_failed(sender_owned.clone(), reason));
                }
            }

            if unproven_leaf_session {
                self.emit_security_warning(
                    &sender_owned,
                    SecurityWarningCode::GroupLeafIdentityUnproven,
                    // Identifier-free: a `SecurityWarning`'s `reason` is not
                    // scrubbed (only `peer_id` is hashed), and the error names
                    // the impersonated address. The full error is in the
                    // `warn!` at the refusal site and in `secure_session_failed`.
                    "Session invite declined: it carried an identity claim this device could \
                     not verify, so messages in this session could not be reliably attributed"
                        .to_string(),
                );
            }

            // Retransmit case: we already adopted the owner's group (session
            // confirmed earlier), but it is still retransmitting its Welcome
            // because it has not decrypted our adoption proof. Re-send the
            // encrypted confirm in lockstep so a lost confirm self-heals. (The
            // owner stops retransmitting — and we stop re-sending — once it
            // confirms via decrypt.)
            if resend_confirm_on_retransmit && is_session && self.config.encryption.enabled {
                self.send_session_confirm_encrypted(&sender_owned);
            }

            // A session Welcome we kept our own session over was built on a
            // package of ours, so the peer spent it and holds none of ours for
            // a later group invite. A side that adopts or joins sends a fresh
            // package (above); the side that keeps must too, whether it is
            // still awaiting the peer's proof or has already confirmed.
            // Without this, a pair whose packages crossed (each built a
            // session from the other's before either Welcome arrived, which a
            // device carrying both directions makes common, since it forwards
            // each frame after its own jitter) left the adopter with no
            // package for the keeper: its invites failed with no key package
            // for as long as the session lived, because our reciprocation on
            // its packages is gated on reaching it directly. The pool hands
            // the peer its live package again, so a repeat on a retransmitted
            // Welcome mints no key material, and the peer holds a session, so
            // the package builds no rival group there.
            if (owner_keep || resend_confirm_on_retransmit)
                && is_session
                && self.config.encryption.enabled
            {
                let _ = self.send_key_package_to(&sender_owned, false);
            }
        }
    }

    /// Parses an `__MLS_ENC__` payload in either envelope form.
    ///
    /// The legacy envelope is a JSON object; the compact envelope (negotiated
    /// via `env_versions` in the key package) is base64 of
    /// [`EncryptedMessage::to_bytes`]. base64's alphabet has no `{`, so the
    /// first byte disambiguates. Parsing is never capability-gated: whatever a
    /// peer chose to send, we try to read. The compact branch keeps a JSON
    /// fallback after decoding, covering any sender that base64-wrapped the
    /// JSON form (the `EncryptedMessage::from_base64` layout). Trying compact
    /// first is safe: base64-wrapped JSON starts with `{"`, whose bytes read
    /// as a group_id length far above `from_bytes`'s 4 KB cap, so it is
    /// rejected deterministically and falls through to the JSON parse.
    pub(super) fn parse_encrypted_payload(data: &str) -> Option<EncryptedMessage> {
        if data.starts_with('{') {
            return serde_json::from_str::<EncryptedMessage>(data).ok();
        }
        let bytes = base64_decode(data).ok()?;
        EncryptedMessage::from_bytes(&bytes)
            .ok()
            .or_else(|| serde_json::from_slice::<EncryptedMessage>(&bytes).ok())
    }

    /// Handles an encrypted MLS message, returning the decrypted result.
    pub(crate) fn handle_encrypted_message(
        &mut self,
        sender: &str,
        data: &str,
        message: &Message,
        arrival_transport: Option<TransportType>,
    ) -> Option<InternalMessageResult> {
        if let Some(encrypted) = Self::parse_encrypted_payload(data) {
            // Track state to update after releasing MLS lock
            enum DecryptResult {
                Success {
                    text: String,
                    sender: String,
                    group_id: String,
                },
                Empty,
                NonUtf8Plaintext,
                SessionNotReady {
                    sender: String,
                },
                SessionDesync {
                    sender: String,
                },
                Failed {
                    sender: String,
                    group_id: String,
                    kind: DecryptionFailureKind,
                    /// The OpenMLS failure's fixed name, when MLS gave one
                    /// (`MlsError::decryption_detail`).
                    detail: Option<&'static str>,
                    /// Whether the sender can still recover this message by
                    /// resending it. True for a genuine crypto/transport
                    /// failure while crypto recovery is enabled: the ACK is
                    /// withheld so the sender keeps retrying, and Tier 2
                    /// re-seals each resend against a live ratchet generation.
                    /// False for the permanent classes and for the whole
                    /// recovery-disabled fall-through, which drop and ACK.
                    retriable: bool,
                },
                SecurityRejected,
                SessionSlotMismatch,
                MlsNotInitialized,
            }

            let result = if let Some(mls) = self.mls_manager.clone() {
                if let Ok(manager) = mls.read() {
                    match manager.decrypt(&encrypted, sender) {
                        Ok(Some(plaintext)) => match String::from_utf8(plaintext) {
                            Ok(text) => {
                                debug!(sender = %sender, "Decrypted message successfully");
                                DecryptResult::Success {
                                    text,
                                    sender: sender.to_string(),
                                    group_id: encrypted.group_id.as_str().to_string(),
                                }
                            }
                            Err(_) => {
                                warn!(
                                    sender = %sender,
                                    "Decrypted payload is not valid UTF-8, rejecting"
                                );
                                DecryptResult::NonUtf8Plaintext
                            }
                        },
                        Ok(None) => {
                            warn!(sender = %sender, "Decryption returned empty");
                            DecryptResult::Empty
                        }
                        Err(offline_protocol_mls::MlsError::SenderIdentityMismatch {
                            claimed,
                            authenticated,
                        }) => {
                            error!(
                                sender = %sender,
                                claimed = %claimed,
                                authenticated = %authenticated,
                                "SECURITY: wire sender does not match MLS-authenticated sender, rejecting message"
                            );
                            DecryptResult::SecurityRejected
                        }
                        Err(offline_protocol_mls::MlsError::SessionIdentityMismatch {
                            expected,
                            found,
                        }) => {
                            // The envelope named another pair's session slot.
                            // Handled here rather than through
                            // `SessionStateError` so it can never be classified
                            // as recoverable: this is the one check that covers
                            // the pre-authentication failure paths (notably the
                            // desync classification, which OpenMLS reaches
                            // before any AEAD), so routing it anywhere that
                            // queues or re-keys would defeat its purpose.
                            error!(
                                sender = %sender,
                                expected = %expected,
                                found = %found,
                                "SECURITY: encrypted envelope names a group that is not the claimed sender's session, rejecting"
                            );
                            DecryptResult::SessionSlotMismatch
                        }
                        Err(
                            ref e @ (offline_protocol_mls::MlsError::LeafAddressMismatch { .. }
                            | offline_protocol_mls::MlsError::UnsupportedSender { .. }),
                        ) => {
                            // Reachable here because an `__MLS_ENC__` envelope
                            // may name a `group:` id, which routes this path
                            // into group decrypt — so the group handler's
                            // interception does not cover it. Intercepted for
                            // the same reason as the two arms above: both
                            // classify as `SessionStateError::Unknown`, whose
                            // terminal disposition is drop-*and-ACK*, and an
                            // ACK tells an injector their target is live and
                            // processing their frames.
                            error!(
                                sender = %sender,
                                error = %e,
                                "SECURITY: group leaf does not prove the identity it claims, rejecting message"
                            );
                            DecryptResult::SecurityRejected
                        }
                        Err(e) => {
                            let session_state_error = SessionStateError::from(&e);
                            match session_state_error {
                                SessionStateError::SessionNotReady
                                | SessionStateError::GroupNotFound => {
                                    info!(
                                        sender = %sender,
                                        error_code = session_state_error.code(),
                                        "Encrypted message received before session ready, queuing"
                                    );
                                    debug!(
                                        sender = %sender,
                                        error = %e,
                                        error_code = session_state_error.code(),
                                        "Queued encrypted message due to session state classification"
                                    );
                                    DecryptResult::SessionNotReady {
                                        sender: sender.to_string(),
                                    }
                                }
                                SessionStateError::NotInitialized => {
                                    warn!(
                                        sender = %sender,
                                        error = %e,
                                        error_code = session_state_error.code(),
                                        "MLS decrypt attempted before initialization"
                                    );
                                    DecryptResult::MlsNotInitialized
                                }
                                SessionStateError::SessionDesync
                                    if self.config.encryption.crypto_recovery_enabled =>
                                {
                                    info!(
                                        sender = %sender,
                                        error_code = session_state_error.code(),
                                        "Encrypted message failed to decrypt due to epoch desync, re-keying"
                                    );
                                    DecryptResult::SessionDesync {
                                        sender: sender.to_string(),
                                    }
                                }
                                // A genuine crypto/transport failure: an AEAD or
                                // authentication failure, a discarded past
                                // ratchet generation, a malformed frame. The
                                // ciphertext as it stands is undecryptable, but
                                // the *message* is not lost — Tier 2 re-seals
                                // every resend against the peer's current
                                // session, so the sender's next attempt carries
                                // a fresh generation that can decrypt. Answer
                                // `undecryptable` rather than "delivered" (the
                                // receive loop's `Undecryptable` arm) so the
                                // sender pulls that lever, exactly like the
                                // desync path above.
                                //
                                // What this must NOT do is re-key. Desync stays
                                // its own class precisely because re-keying on
                                // AEAD failures is a re-key-storm vector (see
                                // `test_corrupt_ciphertext_is_not_classified_as_session_desync`);
                                // this arm changes only the ACK disposition.
                                SessionStateError::TransportFailure
                                | SessionStateError::CryptoFailure
                                    if self.config.encryption.crypto_recovery_enabled =>
                                {
                                    let kind = DecryptionFailureKind::from_mls_error(&e);
                                    warn!(
                                        sender = %sender,
                                        error = %e,
                                        error_code = session_state_error.code(),
                                        "Failed to decrypt message; withholding the delivery ACK so the sender can re-seal"
                                    );
                                    DecryptResult::Failed {
                                        sender: sender.to_string(),
                                        group_id: encrypted.group_id.as_str().to_string(),
                                        kind,
                                        detail: e.decryption_detail(),
                                        retriable: true,
                                    }
                                }
                                // Epoch desync or a crypto/transport failure with
                                // recovery disabled, or a permanently-doomed
                                // frame: drop and ACK. `Unknown` is deliberately
                                // never retriable — it covers refusals that can
                                // never become decryptable no matter how often
                                // the sender resends (`CommitNotAuthorized`,
                                // `SessionIdentityMismatch`; see the disposition
                                // notes on `SessionStateError`'s `MlsError`
                                // conversion), so retries would be pure waste.
                                SessionStateError::SessionDesync
                                | SessionStateError::TransportFailure
                                | SessionStateError::CryptoFailure
                                | SessionStateError::Unknown => {
                                    let kind = DecryptionFailureKind::from_mls_error(&e);
                                    warn!(
                                        sender = %sender,
                                        error = %e,
                                        error_code = session_state_error.code(),
                                        "Failed to decrypt message"
                                    );
                                    DecryptResult::Failed {
                                        sender: sender.to_string(),
                                        group_id: encrypted.group_id.as_str().to_string(),
                                        kind,
                                        detail: e.decryption_detail(),
                                        retriable: false,
                                    }
                                }
                            }
                        }
                    }
                } else {
                    DecryptResult::MlsNotInitialized
                }
            } else {
                DecryptResult::MlsNotInitialized
            };

            // Now handle the result without holding the MLS lock
            match result {
                DecryptResult::Success {
                    text,
                    sender: sender_owned,
                    group_id,
                } => {
                    // A proactive adopter confirm carries no user payload — its only
                    // job is to BE a group-aware decrypt so we (the owner) can confirm.
                    // Confirm as normal below, then consume it so it never surfaces as
                    // a chat message.
                    let is_session_confirm = text == internal_prefixes::SESSION_CONFIRM_ENCRYPTED;
                    // Convergence instrumentation: a group-aware decrypt landed.
                    // This is exactly what the both-create owner waits on to
                    // confirm its own Welcome — seeing it (with is_confirm=true)
                    // means the adopter's proof arrived and decrypted.
                    // `group_id` (= `session:<localId>:<peerId>`) is omitted: it
                    // would leak both ids in cleartext through the unscrubbed
                    // `detail`. The hashed `peer_id` already identifies the pair.
                    self.emit_event(Event::convergence_diag(
                        "decrypt_success".to_string(),
                        sender_owned.clone(),
                        format!("is_confirm={}", is_session_confirm),
                    ));
                    // A service request or response sealed in this 1:1
                    // session. Handled only after the confirm below, so a reply
                    // the service layer sends from inside the handler (the
                    // automatic `not_found`) finds the session confirmed and is
                    // sealed too; handled before it, the owner's first decrypt
                    // from this peer would answer in plaintext.
                    let mut text = text;
                    //
                    // Request and response only, the two frames a sender
                    // seals. Discovery is never sealed: routing a sealed query
                    // would have us forward it onward as plaintext gossip, so
                    // any other service frame found here is dropped, and like
                    // every service frame it never surfaces as a message.
                    let in_session = group_id.starts_with("session:");
                    // Subscription frames (ADR 0035) are sealed-only, and this
                    // is the one place they are routed from.
                    let sealed_service_frame = (in_session
                        && (text.starts_with(SVC_REQUEST)
                            || text.starts_with(SVC_RESPONSE)
                            || is_subscription_frame(&text)))
                    .then(|| std::mem::take(&mut text));
                    let unroutable_service_frame = sealed_service_frame.is_none()
                        && in_session
                        && text.starts_with(SVC_MESSAGE_PREFIX);
                    if unroutable_service_frame {
                        debug!(
                            sender = %sender_owned,
                            "Dropping a sealed service frame that is not a request or response"
                        );
                    }
                    // A fast-link frame from a group plaintext never reaches
                    // here; from this session it is routed below, after the
                    // confirm, and never surfaced.
                    let fast_link_frame = (in_session
                        && text.starts_with(internal_prefixes::FAST_LINK))
                    .then(|| std::mem::take(&mut text));
                    let stray_fast_link_frame =
                        !in_session && text.starts_with(internal_prefixes::FAST_LINK);
                    // A real-time frame, on the same terms.
                    let realtime_frame = (in_session
                        && text.starts_with(internal_prefixes::REALTIME))
                    .then(|| std::mem::take(&mut text));
                    let stray_realtime_frame =
                        !in_session && text.starts_with(internal_prefixes::REALTIME);
                    let surfaced = if is_session_confirm
                        || sealed_service_frame.is_some()
                        || unroutable_service_frame
                        || fast_link_frame.is_some()
                        || stray_fast_link_frame
                        || realtime_frame.is_some()
                        || stray_realtime_frame
                    {
                        Some(InternalMessageResult::Consumed)
                    } else if let Some(body) = text.strip_prefix(internal_prefixes::DATA_V1) {
                        // A document sync frame. Consumed either way, and
                        // never deferred for anything the data layer decides:
                        // deferral is reserved for "the session will be ready
                        // and this same ciphertext will then work", so using
                        // it for a corrupt blob or a switched-off layer would
                        // spend the sender's whole retry budget on a frame
                        // that can never be accepted. A frame that arrives
                        // before the session is ready never reaches here at
                        // all — it queues undecrypted, like every other
                        // sealed body, and lands here when the drain runs.
                        #[cfg(feature = "data")]
                        {
                            let body = body.to_string();
                            self.handle_data_sync_frame(&sender_owned, &body);
                        }
                        #[cfg(not(feature = "data"))]
                        {
                            let _ = body;
                        }
                        Some(InternalMessageResult::Consumed)
                    } else {
                        Some(InternalMessageResult::Decrypted(text))
                    };
                    self.confirm_session_from_successful_decrypt(&sender_owned, &group_id);
                    if let Some(frame) = sealed_service_frame {
                        self.handle_sealed_service_frame(&sender_owned, &frame, message);
                    }
                    if let Some(frame) = fast_link_frame {
                        if self.draining_pending_decryption {
                            debug!(
                                sender = %sender_owned,
                                "Dropping a fast-link frame that waited for the session"
                            );
                        } else {
                            self.handle_fast_link_frame(&sender_owned, &frame);
                        }
                    }
                    if let Some(frame) = realtime_frame {
                        // One that waited for the session names a socket
                        // from before it.
                        if !self.draining_pending_decryption {
                            self.handle_realtime_frame(&sender_owned, &frame);
                        }
                    }
                    surfaced
                }
                DecryptResult::Empty => {
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        state.emit_event(Event::message_decryption_failed(
                            message.id.clone(),
                            sender.to_string(),
                            DecryptionFailureCode::InvalidCiphertext,
                            "Failed to decrypt MLS message (empty plaintext)".to_string(),
                        ));
                    }
                    Some(InternalMessageResult::Consumed)
                }
                DecryptResult::NonUtf8Plaintext => {
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        state.emit_event(Event::message_decryption_failed(
                            message.id.clone(),
                            sender.to_string(),
                            DecryptionFailureCode::InvalidPayload,
                            "Decrypted payload is not valid UTF-8".to_string(),
                        ));
                    }
                    Some(InternalMessageResult::Consumed)
                }
                DecryptResult::SessionNotReady {
                    sender: sender_owned,
                } => {
                    self.emit_mls_session_missing(
                        Some(&sender_owned),
                        Some(encrypted.group_id.as_str()),
                        MlsOperationContext::SessionLookup,
                        MlsErrorCategory::SessionStateMissing,
                    );
                    self.enqueue_pending_decryption_via(&sender_owned, message, arrival_transport);
                    // Deferred, NOT Consumed: the message is queued but not
                    // delivered, so the receive loop must skip the ACK and
                    // unmark the id — otherwise the sender counts it delivered
                    // and never retries, and a queue eviction becomes silent
                    // loss. The queued copy is surfaced — and the ACK sent on the
                    // recorded arrival transport — when the session confirms and
                    // `process_pending_decryption` drains it.
                    Some(InternalMessageResult::Deferred)
                }
                DecryptResult::SessionDesync {
                    sender: sender_owned,
                } => {
                    // The session exists but is out of epoch sync (the two sides
                    // diverged). Trigger a rate-limited re-key to heal the channel
                    // for future traffic, and return Undecryptable so the receive
                    // loop unmarks the id and answers `undecryptable` instead of
                    // "delivered": the sender's ACK was a lie before (message
                    // dropped, sender told "delivered").
                    //
                    // We deliberately do NOT enqueue: unlike the not-yet-ready
                    // case, this ciphertext is sealed to the now-dead epoch and
                    // can never decrypt after the re-key, so queuing it would only
                    // waste memory until TTL. Recovery of *this* message depends
                    // on the sender re-sending it re-sealed against the rebuilt
                    // session (a sender-side change); until then the sender's
                    // retries surface an honest undeliverable instead of silent
                    // loss, which is strictly better than the lying ACK.
                    self.schedule_session_rekey(&sender_owned);
                    Some(InternalMessageResult::Undecryptable)
                }
                DecryptResult::Failed {
                    sender: sender_owned,
                    group_id,
                    kind,
                    detail,
                    retriable,
                } => {
                    self.emit_mls_decryption_failed(
                        &sender_owned,
                        Some(&group_id),
                        kind,
                        MlsOperationContext::Receive,
                    );
                    // The app's split-brain heuristics need to tell a stale
                    // frame (sealed before this session existed) from a live
                    // one; only a 1:1 session has a single establishment time.
                    let session_established_at_ms = if group_id.starts_with("session:") {
                        self.mls_manager
                            .as_ref()
                            .and_then(|mls| mls.read().ok())
                            .and_then(|manager| {
                                manager
                                    .session_established_at_ms(&sender_owned)
                                    .ok()
                                    .flatten()
                            })
                    } else {
                        None
                    };
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        // On the retriable path this event is **advisory, not
                        // terminal**: the frame is never delivery-ACKed (and is
                        // answered `undecryptable` when it came over the relay),
                        // so the sender re-seals the message under its current
                        // session, and a resend that still fails reports again. The sender's retry ladder settles it
                        // as an honest `MessageFailed` if it never decrypts.
                        let cause = match detail {
                            Some(detail) => format!("{kind:?}, {detail}"),
                            None => format!("{kind:?}"),
                        };
                        let reason = if retriable {
                            format!(
                                "Failed to decrypt MLS message ({cause}); not delivery-ACKed, so the sender can re-seal it"
                            )
                        } else {
                            format!("Failed to decrypt MLS message ({cause})")
                        };
                        state.emit_event(Event::message_decryption_failed_for_frame(
                            message.id.clone(),
                            sender_owned.clone(),
                            Self::decryption_failure_code_from_kind(kind),
                            reason,
                            encrypted.timestamp_ms,
                            session_established_at_ms,
                        ));
                    }
                    if group_id.starts_with("session:") {
                        // A pair holding two groups for its slot fails here on
                        // every frame and never as a desync: ask whether that
                        // is what this is. Whether or not crypto recovery is
                        // on, because asking destroys nothing and a split with
                        // recovery off would otherwise never be found.
                        self.request_session_corroboration(&sender_owned);
                    }
                    if retriable {
                        // Not enqueued: like a desync, this ciphertext is dead.
                        // OpenMLS consumed the ratchet generation on the
                        // failed attempt, so a queued copy could never drain.
                        // Recovery is the sender's re-sealed resend, not this
                        // frame.
                        Some(InternalMessageResult::Undecryptable)
                    } else {
                        Some(InternalMessageResult::Consumed)
                    }
                }
                DecryptResult::SecurityRejected => {
                    // Spoofed sender: the MLS credential proves the message came
                    // from a different member than the wire envelope claims. Do
                    // not surface, do not ACK (handled by SecurityRejected).
                    Some(InternalMessageResult::SecurityRejected)
                }
                DecryptResult::SessionSlotMismatch => {
                    self.emit_security_warning(
                        sender,
                        SecurityWarningCode::SessionSenderGroupMismatch,
                        "Encrypted envelope MLS group does not match the claimed sender's session",
                    );
                    Some(InternalMessageResult::SecurityRejected)
                }
                DecryptResult::MlsNotInitialized => {
                    self.emit_mls_decryption_failed(
                        sender,
                        Some(encrypted.group_id.as_str()),
                        DecryptionFailureKind::NotInitialized,
                        MlsOperationContext::Receive,
                    );
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        state.emit_event(Event::message_decryption_failed(
                            message.id.clone(),
                            sender.to_string(),
                            DecryptionFailureCode::NotInitialized,
                            "Failed to decrypt MLS message (not initialized)".to_string(),
                        ));
                    }
                    Some(InternalMessageResult::Consumed)
                }
            }
        } else {
            // The envelope did not parse at all — neither JSON nor a compact
            // binary/base64 form. This is the pre-decrypt sibling of the hard
            // decrypt failure above: in-transit corruption a few bytes earlier
            // (in the envelope encoding rather than the MLS ciphertext), or
            // injected garbage. Both point the same way — the sender's resend
            // carries a fresh encoding that *would* parse, and for an injector
            // silence reveals less than an ACK — so withhold the ACK rather
            // than confirm delivery of a frame we dropped.
            //
            // Deliberately does NOT enqueue: an unparseable frame can never
            // become parseable, so a queued copy could never drain. Recovery is
            // the resend, exactly as for a spent ratchet generation.
            //
            // Unreachable from the pending-queue drain: a queued frame parsed
            // successfully at receipt and parsing is deterministic, so the
            // drain can never land here.
            warn!(sender = %sender, "Invalid encrypted payload");
            let retriable = self.config.encryption.crypto_recovery_enabled;
            if let Ok(state) = lock_shared_state(&self.shared_state) {
                // Advisory and per-attempt on the retriable path, like the
                // hard-failure arm above: the sender resends, and each resend
                // that still fails to parse reports again, bounded by the
                // sender's ACK retry budget.
                let reason = if retriable {
                    "Invalid encrypted payload; not acknowledged, so the sender's resend can still deliver it".to_string()
                } else {
                    "Invalid encrypted payload".to_string()
                };
                state.emit_event(Event::message_decryption_failed(
                    message.id.clone(),
                    sender.to_string(),
                    DecryptionFailureCode::InvalidPayload,
                    reason,
                ));
            }
            if retriable {
                Some(InternalMessageResult::Deferred)
            } else {
                Some(InternalMessageResult::Consumed)
            }
        }
    }

    /// Attempts to confirm the sender's session off the back of a successful
    /// group-aware decrypt (text or media chunk). No-op when confirmation is
    /// gated or already recorded.
    pub(super) fn confirm_session_from_successful_decrypt(&mut self, sender: &str, group_id: &str) {
        // Only a decrypt in the 1:1 group says anything about the 1:1 session.
        // A multi-party group decrypt from the same peer proves nothing about
        // it: confirming on one let a pair that shares a group confirm a
        // split 1:1 session, past even the both-create owner's gate, and
        // retiring the challenge on one held a heal off for as long as the
        // pair kept talking in the group.
        if !group_id.starts_with("session:") {
            return;
        }
        // The groups agree now, so any challenge out was answered: an answer
        // sealed under an older group of the peer's and delivered late must
        // not find it live.
        self.corroboration_challenges.remove(sender);
        if !self.can_confirm_from_source(sender, "decrypt_success") {
            debug!(
                sender = %sender,
                "Skipping decrypt-based confirmation until welcome send is at least attempted"
            );
            return;
        }
        match self.confirm_session_state(sender, "decrypt_success") {
            Ok(true) => {
                info!(sender = %sender, "Session confirmed via successful decryption");
                // NOTE: we deliberately do NOT clear the re-key rate limit here.
                // A genuine re-fork and a replayed old-epoch frame are
                // indistinguishable at this layer, so resetting the floor on a
                // healed decrypt would let an attacker landing one legit decrypt
                // between replays force ~one teardown per inbound message. The
                // floor lapses on its own after REKEY_INTERVAL_SECS; see
                // `schedule_session_rekey`.
                let _ = self.flush_pending_messages(sender);
                // Drain any messages that were queued while the session was not
                // ready. Historically the pending-decryption queue was only
                // drained on explicit session-confirmation events (Welcome,
                // confirm probe/ack); a session that became usable purely via a
                // live decrypt — the both-create owner, or an in-band
                // `__MLS_ENC__` that decrypted first — left earlier queued
                // messages stranded until TTL eviction. Draining here makes any
                // successful decrypt a drain trigger.
                self.process_pending_decryption(sender);
                self.emit_mls_session_ready(sender, group_id, MlsOperationContext::Receive);

                // Surface the app-facing established event for the
                // both-create owner. `can_confirm_from_source` restricts a
                // `both_create_awaiting_decrypt` owner to confirm ONLY via a
                // group-aware decrypt (a plaintext probe/ack is rejected), so
                // this is its sole convergence path — and the one place it can
                // tell the app the session exists. `confirm_session_state`
                // deliberately skips emission for `decrypt_success` (it does
                // not know the group id), deferring to this call site exactly
                // as the Welcome-receive path above does for the adopter.
                // Without this the owner has a fully working 1:1 session (it
                // sends and receives) but the app never receives
                // `secure_session_established`, so UI gated on a known secure
                // session — e.g. the demo's group-creation contact list —
                // silently excludes the peer. Reaching `Ok(true)` here implies
                // we own the 1:1 group (an adopter would already be Confirmed
                // via `welcome_received` and return `Ok(false)`), so
                // `initiated_by_local` is true.
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::secure_session_established(
                        sender.to_string(),
                        group_id.to_string(),
                        true,
                        true,
                    ));
                }
            }
            Ok(false) => {}
            Err(e) => {
                warn!(
                    sender = %sender,
                    error = %e,
                    "Failed to persist session confirmation after decrypt"
                );
            }
        }
    }

    /// Handles a connection request message.
    ///
    /// A request carrying a device link proof (ADR 0042) is the device
    /// linking path's, not the application's: it is judged there and never
    /// surfaces as `connection_request_received`, because the application
    /// asked to link a device, not to be asked about a contact.
    pub(crate) fn handle_connection_request(&mut self, sender: &str, data: &str, signed: bool) {
        if let Ok(payload) = serde_json::from_str::<ConnectionRequestPayload>(data) {
            if let Some(request) = payload.device_link.as_ref() {
                self.handle_device_link_request(
                    sender,
                    request,
                    payload.key_package,
                    payload.timestamp_ms,
                    signed,
                );
                return;
            }
            info!(sender = %sender, sender_name = %payload.sender_name, "Received connection request");
            if let Ok(state) = lock_shared_state(&self.shared_state) {
                state.emit_event(Event::connection_request_received(
                    sender.to_string(),
                    payload.sender_name,
                    payload.timestamp_ms,
                    payload.key_package,
                    payload.initial_message,
                    payload.metadata,
                ));
            }
        } else {
            warn!(sender = %sender, "Failed to parse connection request payload");
        }
    }

    /// Handles a connection accepted message.
    pub(crate) fn handle_connection_accepted(&mut self, sender: &str, data: &str) {
        // The peer answered, so any request we still track toward them is
        // settled — drop it (keyed by recipient: the frame carries no
        // request id) so a later stale unreachable signal cannot fire a
        // false ConnectionRequestUndeliverable. Before the parse: the
        // authenticated frame itself is the proof, even if malformed.
        self.pending_connection_requests
            .retain(|_, p| p.recipient != sender);
        if let Ok(payload) = serde_json::from_str::<ConnectionAcceptedPayload>(data) {
            info!(sender = %sender, accepted_by_name = %payload.accepted_by_name, "Connection request accepted");
            if let Ok(state) = lock_shared_state(&self.shared_state) {
                state.emit_event(Event::connection_accepted(
                    sender.to_string(),
                    payload.accepted_by_name,
                    payload.timestamp_ms,
                    payload.key_package,
                ));
            }
        } else {
            warn!(sender = %sender, "Failed to parse connection accepted payload");
        }
    }

    /// Handles a connection rejected message.
    ///
    /// A rejection naming a device link request (ADR 0042) answers that
    /// request alone: it settles no contact request and is never reported
    /// as `connection_rejected`. Anything after the prefix that does not
    /// parse is read as an ordinary rejection, as every build before the
    /// payload did.
    pub(crate) fn handle_connection_rejected(&mut self, sender: &str, data: &str) {
        let payload = if data.is_empty() {
            ConnectionRejectedPayload::default()
        } else {
            serde_json::from_str(data).unwrap_or_default()
        };
        if let Some(tag) = payload.device_link.as_deref() {
            self.take_device_link_refusal(sender, tag);
            return;
        }
        // Same settlement rule as handle_connection_accepted: the peer
        // answered, so the tracked request toward them is resolved.
        self.pending_connection_requests
            .retain(|_, p| p.recipient != sender);
        info!(sender = %sender, "Connection request rejected");
        if let Ok(state) = lock_shared_state(&self.shared_state) {
            state.emit_event(Event::connection_rejected(sender.to_string()));
        }
    }

    /// Handles a connection cancelled message.
    pub(crate) fn handle_connection_cancelled(&mut self, sender: &str) {
        info!(sender = %sender, "Connection request cancelled");
        if let Ok(state) = lock_shared_state(&self.shared_state) {
            state.emit_event(Event::connection_request_cancelled(sender.to_string()));
        }
    }

    /// Handles a presence update message.
    pub(crate) fn handle_presence_message(&mut self, sender: &str, data: &str) {
        if let Ok(payload) = serde_json::from_str::<PresencePayload>(data) {
            if payload.timestamp_ms < 0 {
                warn!("Dropping presence update with negative timestamp");
            } else {
                debug!(sender = %sender, status = ?payload.status, "Received presence update");
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::presence_updated(
                        sender.to_string(),
                        payload.status,
                        payload.timestamp_ms,
                    ));
                }
            }
        } else {
            warn!("Failed to parse Presence payload");
        }
    }

    /// Handles a typing indicator message.
    pub(crate) fn handle_typing_indicator(&mut self, sender: &str, data: &str) {
        if let Ok(payload) = serde_json::from_str::<TypingIndicatorPayload>(data) {
            if payload.timestamp_ms < 0 {
                warn!("Dropping typing indicator with negative timestamp");
            } else if payload.conversation_id.is_empty() {
                warn!("Dropping typing indicator with empty conversation_id");
            } else {
                debug!(sender = %sender, is_typing = %payload.is_typing, "Received typing indicator");
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::typing_indicator_received(
                        sender.to_string(),
                        payload.conversation_id,
                        payload.is_typing,
                        payload.timestamp_ms,
                    ));
                }
            }
        } else {
            warn!("Failed to parse TypingIndicator payload");
        }
    }

    /// Handles a read receipt message.
    pub(crate) fn handle_read_receipt(&mut self, sender: &str, data: &str) {
        if let Ok(payload) = serde_json::from_str::<ReadReceiptPayload>(data) {
            if payload.timestamp_ms < 0 {
                warn!("Dropping read receipt with negative timestamp");
            } else if payload.message_ids.is_empty() {
                warn!("Dropping read receipt with empty message_ids");
            } else if payload.message_ids.len() > MAX_READ_RECEIPT_IDS {
                warn!(
                    count = payload.message_ids.len(),
                    "Dropping read receipt exceeding max message_ids"
                );
            } else {
                debug!(sender = %sender, count = %payload.message_ids.len(), "Received read receipt");
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::read_receipt_received(
                        sender.to_string(),
                        payload.message_ids,
                        payload.timestamp_ms,
                    ));
                }
            }
        } else {
            warn!("Failed to parse ReadReceipt payload");
        }
    }

    /// Handles group relay messages (GROUP_CREATED through GROUP_ERROR).
    ///
    /// `arrival_transport` is the transport the frame was received on, when
    /// known. Relay-server answers are only trusted from the Internet path.
    pub(crate) fn handle_group_relay_message(
        &mut self,
        sender: &str,
        content: &str,
        arrival_transport: Option<TransportType>,
    ) {
        if let Some(data) = content.strip_prefix(internal_prefixes::GROUP_CREATED) {
            if let Ok(payload) = serde_json::from_str::<GroupCreatedPayload>(data) {
                info!(group_id = %payload.group_id, "Group created");
                // The relay only answers GroupCreated on the connection that
                // sent CreateGroup, so for a locally-tracked group this is the
                // positive registration acknowledgment that `relay_synced`
                // requires (enqueueing the registration frame proves nothing —
                // see try_relay_register_group). Only now may
                // send_group_message take the O(1) relay-broadcast path.
                //
                // The ack must also have arrived over the Internet transport
                // AND answer a registration we actually sent: any mesh peer
                // can craft a `__GROUP_CREATED__` frame, and the relay
                // forwards peer message content verbatim, so an internet
                // peer can too. A spoofed sync flag would route broadcasts
                // into a relay that never registered the group —
                // unrecoverable content loss on a store-less relay. The
                // pending-registration correlation narrows acceptance to the
                // window where the relay's genuine answer is due. (The
                // group_created app event below is unchanged: spoofing it is
                // cosmetic, gating it would hide legitimate relay answers
                // from apps on unusual topologies.)
                if arrival_transport == Some(TransportType::Internet)
                    && self.group_mesh.members.contains_key(&payload.group_id)
                    && self
                        .group_mesh
                        .relay_register_pending
                        .remove(&payload.group_id)
                        .is_some()
                {
                    self.group_mesh
                        .relay_synced
                        .insert(payload.group_id.clone());
                    // Emitted on the pending-consumed transition, NOT on the
                    // set insert: an idempotent re-registration ack (post
                    // membership change) finds the group already in
                    // `relay_synced`, and apps awaiting that re-sync ack
                    // (`ensure_group_registered`) must still hear it.
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        state.emit_event(Event::group_relay_sync_changed(
                            payload.group_id.clone(),
                            true,
                            "registered",
                        ));
                    }
                }
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::group_created(payload.group_id, payload.name));
                }
            } else {
                warn!("Failed to parse GroupCreated payload");
            }
            return;
        }

        if let Some(data) = content.strip_prefix(internal_prefixes::GROUP_MSG) {
            if let Ok(payload) = serde_json::from_str::<GroupMessageReceivedPayload>(data) {
                info!(group_id = %payload.group_id, message_id = %payload.message_id, "Group message received");
                // Route through MLS decryption whenever MLS is available —
                // not just when we already have state for the group. A relay
                // group message can outrun its Welcome (we are a member on
                // the relay before the join lands locally), and gating on
                // the members cache would emit its ciphertext raw instead of
                // buffering it for the post-join drain. The MLS path itself
                // falls back to a raw emit for legacy non-MLS content.
                if self.group_mesh.members.contains_key(&payload.group_id)
                    || self.is_mls_initialized()
                {
                    self.handle_relay_group_message_with_mls(
                        &payload.group_id,
                        &payload.sender,
                        &payload.content,
                        &payload.timestamp,
                        &payload.message_id,
                        payload.reply_to_msg,
                        payload.forward_info,
                    );
                } else {
                    // Legacy relay-only group — emit raw content
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        state.emit_event(Event::group_message_received(
                            payload.group_id,
                            payload.sender,
                            payload.content,
                            payload.timestamp,
                            payload.message_id,
                            payload.reply_to_msg,
                            None,
                            None,
                            None,
                        ));
                    }
                }
            } else {
                warn!("Failed to parse GroupMessageReceived payload");
            }
            return;
        }

        if let Some(data) = content.strip_prefix(internal_prefixes::GROUP_MEMBER_ADDED) {
            if let Ok(payload) = serde_json::from_str::<GroupMemberAddedPayload>(data) {
                // SECURITY: `__GROUP_MEMBER_ADDED__` is a relay reconciliation
                // frame — the mobile bindings inject it from a relay
                // notification that arrives over the Internet transport. It has
                // no in-SDK mesh producer (a real MLS add is surfaced from the
                // authenticated roster by `refresh_group_members`, not here).
                // The mutation below splices `payload.user_id` into
                // `group_mesh.members`, the group fan-out send cache that
                // `send_group_message_inner` reads verbatim, so an accepted
                // forgery makes us deliver every subsequent group MLS ciphertext
                // to an attacker-chosen id (a silent recipient — they cannot
                // decrypt, but it leaks membership/activity metadata) and forges
                // a roster event. Gate on Internet arrival exactly like
                // `__GROUP_CREATED__` above: a BLE/WiFi-mesh attacker can never
                // present `arrival_transport == Internet`, which drops the
                // forgery while preserving legitimate relay reconciliation.
                //
                // Residual (accepted): this does NOT authenticate a malicious
                // *Internet* peer who can address us through the store-and-
                // forward relay (which forwards peer content verbatim). We do
                // not additionally gate on the wire `sender` being an admin —
                // as the sibling `__GROUP_MEMBER_REMOVED__` path does — because
                // this frame has no signed sender to check: the mobile bindings
                // synthesize it from a relay notification with `sender =
                // added_by`, falling back to the literal `"relay"` when the
                // notification omits `added_by` (see InternetManager.{swift,kt}),
                // so an admin check would drop those legitimate reconciliations.
                // The residual is bounded: a spliced phantom cannot decrypt
                // (it is never in the MLS group), so it leaks only membership/
                // activity metadata, the `members.get_mut` guard below limits
                // the splice to groups we already track, and crypto membership
                // stays MLS-authoritative via `refresh_group_members`.
                if arrival_transport != Some(TransportType::Internet) {
                    warn!(
                        group_id = %payload.group_id,
                        user_id = %payload.user_id,
                        sender = %sender,
                        "SECURITY: dropping __GROUP_MEMBER_ADDED__ not delivered over the Internet relay path (mesh forgery)"
                    );
                    return;
                }
                info!(group_id = %payload.group_id, user_id = %payload.user_id, "Group member added");
                // Reconcile local member cache if we have MLS state for this group
                if let Some(members) = self.group_mesh.members.get_mut(&payload.group_id) {
                    if !members.contains(&payload.user_id) {
                        members.push(payload.user_id.clone());
                    }
                }
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::group_member_added(
                        payload.group_id,
                        payload.user_id,
                        payload.added_by,
                        payload.group_name,
                        // Not evaluated: the Internet-arrival gate above
                        // authenticates the *path*, not the committer — per
                        // the residual documented above, `added_by` is
                        // unauthenticated and may be the literal "relay".
                        // `Some(true)` would claim a check this frame cannot
                        // carry.
                        None,
                    ));
                }
            } else {
                warn!("Failed to parse GroupMemberAdded payload");
            }
            return;
        }

        if let Some(data) = content.strip_prefix(internal_prefixes::GROUP_MEMBER_REMOVED) {
            if let Ok(payload) = serde_json::from_str::<GroupMemberRemovedPayload>(data) {
                info!(group_id = %payload.group_id, user_id = %payload.user_id, "Group member removed");

                // If WE are the removed member, clean up local MLS group state
                // so we don't retain a stale group that can't encrypt/decrypt.
                let self_removed = payload.user_id == self.local_id;
                if self_removed {
                    // SECURITY (HIGH-2): authorize this destructive local
                    // teardown off the authenticated wire `sender`, never the
                    // attacker-controlled `payload.removed_by`. A legitimate
                    // removal notification is sent directly by the removing admin
                    // (`remove_member` → `send_internal_message(member_id, …)`),
                    // so its `sender` IS that admin. Requiring the sender to be
                    // an admin matches every sibling membership handler (role
                    // change, rename, commit) and forces a forger to impersonate
                    // an admin identity — which the control-frame signature +
                    // derivation gate now refuses for *every* admin, not just a
                    // pinned one: impersonating an address requires the private
                    // key it hashes from. The prior `removed_by` fallback
                    // authenticated nothing: `removed_by` is an unauthenticated
                    // payload field, so naming any real admin passed the check
                    // and let a non-member force-evict the victim (dropping
                    // local MLS group state).
                    //
                    // CONSEQUENCE (see `RELAY_ANSWER_PREFIXES`): the relay's own
                    // `__GROUP_MEMBER_REMOVED__` answer is injected *unattributed*
                    // by the bridges, so its `sender` is a placeholder that can
                    // never be an admin — this branch drops it, emitting nothing.
                    // Relay-native removal reconciliation is therefore inert; the
                    // functioning path is the removing admin's own signed direct
                    // notification. Restoring it means moving relay answers onto
                    // a dedicated FFI entry that is not sender-authenticated,
                    // which is the same follow-up the exemption list names.
                    match self.check_is_admin(&payload.group_id, sender) {
                        Ok(true) => {}
                        Ok(false) => {
                            error!(
                                sender = %sender,
                                group_id = %payload.group_id,
                                "SECURITY: Group removal notification from non-admin sender, ignoring"
                            );
                            return;
                        }
                        Err(e) => {
                            warn!(
                                sender = %sender,
                                group_id = %payload.group_id,
                                error = %e,
                                "Failed to verify admin status for removal notification"
                            );
                            return;
                        }
                    }
                    // A notice older than our membership is about a removal
                    // we have since been added back after: the re-add's
                    // Welcome joined us at a later epoch than the removal's.
                    // Tearing down on it would leave us out of a group every
                    // other member still lists us in. Judged on the epoch we
                    // joined at, never the current one: a removed member
                    // that kept committing on its own stale view is past the
                    // removal's epoch too, and must still hear it.
                    if let Some(removed_at) = payload.epoch {
                        if self
                            .group_joined_epoch(&payload.group_id)
                            .is_some_and(|joined| joined > removed_at)
                        {
                            info!(
                                group_id = %payload.group_id,
                                removed_at,
                                "Ignoring a removal notice older than our membership"
                            );
                            return;
                        }
                    }
                    info!(
                        group_id = %payload.group_id,
                        "We were removed from the group — cleaning up local state"
                    );
                    if let Some(mls) = self.mls_manager.clone() {
                        if let (Ok(mls_guard), Ok(gid)) = (
                            mls.read(),
                            offline_protocol_mls::GroupId::new(&payload.group_id),
                        ) {
                            if let Err(e) = mls_guard.leave_group(&gid) {
                                debug!(
                                    group_id = %payload.group_id,
                                    error = %e,
                                    "MLS leave_group cleanup after removal (may already be gone)"
                                );
                            }
                        }
                    }
                    self.group_mesh.members.remove(&payload.group_id);
                    self.group_mesh
                        .roster_invisible_generations
                        .remove(&payload.group_id);
                    self.group_mesh.ephemeral_rungs.remove(&payload.group_id);
                    // Judged off the authenticated `sender` like the
                    // teardown above, never the payload's `removed_by`.
                    self.personal_space_ended(&payload.group_id, sender);
                    let was_synced = self.group_mesh.relay_synced.remove(&payload.group_id);
                    // The outstanding-registration correlation goes too, as
                    // in every other membership-teardown path: a pending
                    // entry surviving our removal could otherwise be claimed
                    // by a stale or forged __GROUP_CREATED__ after a re-join
                    // repopulates the member cache.
                    let was_pending = self
                        .group_mesh
                        .relay_register_pending
                        .remove(&payload.group_id)
                        .is_some();
                    if was_synced || was_pending {
                        if let Ok(state) = lock_shared_state(&self.shared_state) {
                            state.emit_event(Event::group_relay_sync_changed(
                                payload.group_id.clone(),
                                false,
                                "removed",
                            ));
                        }
                    }
                } else {
                    // Another member was removed. This mutates the group
                    // fan-out send cache (`group_mesh.members`), which
                    // `send_group_message_inner` reads verbatim — dropping a
                    // real member here silently denies them our group messages
                    // until the next commit's `refresh_group_members`. So
                    // authorize it off the authenticated wire `sender`, never
                    // the payload-named `removed_by`, exactly like the
                    // self-removal branch above and every sibling membership
                    // handler. `removed_by` is unauthenticated payload content;
                    // naming a real admin in it is free. The SDK only sends
                    // `__GROUP_MEMBER_REMOVED__` directly to the removed member
                    // (see `remove_from_group`), so a frame naming a third
                    // party is an admin's relay reconciliation or a forgery —
                    // requiring the sender to be an admin drops the forgeries.
                    match self.check_is_admin(&payload.group_id, sender) {
                        Ok(true) => {
                            if let Some(members) =
                                self.group_mesh.members.get_mut(&payload.group_id)
                            {
                                members.retain(|m| m != &payload.user_id);
                            }
                        }
                        Ok(false) => {
                            error!(
                                sender = %sender,
                                group_id = %payload.group_id,
                                removed = %payload.user_id,
                                "SECURITY: Group member-removal from non-admin sender, ignoring"
                            );
                            return;
                        }
                        Err(e) => {
                            warn!(
                                sender = %sender,
                                group_id = %payload.group_id,
                                error = %e,
                                "Failed to verify admin status for member-removal notification"
                            );
                            return;
                        }
                    }
                }

                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::group_member_removed(
                        payload.group_id,
                        payload.user_id,
                        payload.removed_by,
                        // Reached only through the admin gate above. That
                        // gate judged the authenticated wire `sender`;
                        // `removed_by` is unauthenticated payload
                        // attribution and may name someone else — the field
                        // doc carries this caveat.
                        Some(true),
                    ));
                }
            } else {
                warn!("Failed to parse GroupMemberRemoved payload");
            }
            return;
        }

        if let Some(data) = content.strip_prefix(internal_prefixes::GROUP_INFO) {
            if let Ok(payload) = serde_json::from_str::<GroupInfoPayload>(data) {
                info!(group_id = %payload.group_id, "Group info received");
                let members: Vec<crate::events::GroupInfoMember> = payload
                    .members
                    .into_iter()
                    .map(|m| crate::events::GroupInfoMember {
                        user_id: m.user_id,
                        role: m.role,
                        joined_at: m.joined_at,
                    })
                    .collect();
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::group_info(
                        payload.group_id,
                        payload.name,
                        payload.created_by,
                        payload.created_at,
                        members,
                    ));
                }
            } else {
                warn!("Failed to parse GroupInfo payload");
            }
            return;
        }

        if let Some(data) = content.strip_prefix(internal_prefixes::USER_GROUPS) {
            if let Ok(payload) = serde_json::from_str::<UserGroupsPayload>(data) {
                info!(count = payload.groups.len(), "User groups received");
                let groups: Vec<crate::events::UserGroupSummary> = payload
                    .groups
                    .into_iter()
                    .map(|g| crate::events::UserGroupSummary {
                        group_id: g.group_id,
                        name: g.name,
                        created_at: g.created_at,
                    })
                    .collect();
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::user_groups(groups));
                }
            } else {
                warn!("Failed to parse UserGroups payload");
            }
            return;
        }

        if let Some(data) = content.strip_prefix(internal_prefixes::GROUP_ERROR) {
            if let Ok(payload) = serde_json::from_str::<GroupErrorPayload>(data) {
                // The relay's wording stops here: this log is device-local,
                // while the event below carries only the local classification.
                warn!(
                    reason = %bounded_wire_text(&payload.reason),
                    group_id = ?payload.group_id,
                    "Group error"
                );
                // A group-scoped relay error (registration denied, not a
                // member, ...) means relay-side fan-out cannot be trusted for
                // this group: drop the sync flag so sends fall back to the
                // always-correct per-member path. Deliberately NOT gated on
                // the Internet transport (unlike the GROUP_CREATED ack): a
                // mesh-spoofed revocation only downgrades performance, while
                // a real one missed on an unusual arrival path would keep
                // routing content into a relay that disowned the group.
                if let Some(group_id) = &payload.group_id {
                    let was_synced = self.group_mesh.relay_synced.remove(group_id);
                    // The denial also answers any outstanding registration:
                    // drop the pending correlation so a later forged
                    // `__GROUP_CREATED__` cannot claim it.
                    let was_pending = self
                        .group_mesh
                        .relay_register_pending
                        .remove(group_id)
                        .is_some();
                    // Only a revocation of state we actually tracked is a
                    // sync change — a GroupError about a group the relay was
                    // never asked to register is app-plane noise.
                    if was_synced || was_pending {
                        if let Ok(state) = lock_shared_state(&self.shared_state) {
                            state.emit_event(Event::group_relay_sync_changed(
                                group_id.clone(),
                                false,
                                "error",
                            ));
                        }
                    }
                }
                // Classified, never quoted: `reason` is unsigned wire input,
                // so an event carries a local code and the scoping group id
                // (a real field the scrubber hashes) instead of the text.
                let code = payload.classify_reason();
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    state.emit_event(Event::group_error(code.to_string(), payload.group_id));
                }
            } else {
                warn!("Failed to parse GroupError payload");
            }
        }
    }

    /// Routes a service frame that arrived sealed in the 1:1 session with
    /// `sender` into the service layer.
    ///
    /// `sender` is the MLS-authenticated one: the decrypt checked the
    /// credential that produced the ciphertext against the wire sender, so the
    /// provider's `service_request_received.sender` is proven by the session
    /// rather than by a signature. The frame is never re-fed through
    /// `process_internal_message_via`, whose gate would refuse an unsigned
    /// `__SVC_` frame. Routing is unconditional (parsing is never gated by a
    /// kill switch), so a peer's sealed request does not surface as chat text
    /// here when our switch is off. A group-sealed service frame is not routed
    /// here: the service protocol has no group form.
    ///
    /// A peer that sealed a service frame has proved it routes them, and no
    /// replay of an older key package can fake that, so the sender is
    /// recorded in the durable ratchet `svc_sealed_proved_peers`, which no key
    /// package can clear. That closes two windows: a provider answering a
    /// sealed request in plaintext because the requester's fresh key package
    /// has not landed yet, and a replayed older key package removing the peer
    /// from the advertised set. Recorded whatever our switch says (knowledge,
    /// not policy); the switch gates only whether we seal.
    ///
    /// One case still answers in plaintext: a both-create owner whose decrypt
    /// `can_confirm_from_source` refused to confirm on holds an unconfirmed
    /// session, so a reply sent from inside the handler (the automatic
    /// `not_found`) takes the documented "before the session confirms"
    /// fallback even though the proof was just recorded.
    fn handle_sealed_service_frame(&mut self, sender: &str, content: &str, message: &Message) {
        // The frame decrypted in a 1:1 session with `sender`, which is the
        // encryption-capability fact itself. Recorded first because the
        // ratchet below is a subset of that set and refuses anyone outside it.
        self.record_encryption_capable(sender);
        if is_subscription_frame(content) {
            // Proves entry 2, not entry 1: a subscription frame says nothing
            // about how this peer routes a sealed request.
            self.handle_subscription_frame(sender, content);
            return;
        }
        self.record_svc_sealed_proved(sender);
        self.handle_service_message(sender, content, message, true);
    }

    /// Handles service discovery and request/response messages.
    ///
    /// `sealed` says whether the frame arrived inside the 1:1 MLS session
    /// with `sender`, and is reported to the application as the `encrypted`
    /// field of the request and response events.
    pub(crate) fn handle_service_message(
        &mut self,
        sender: &str,
        content: &str,
        message: &Message,
        sealed: bool,
    ) {
        if !sealed && self.drop_plaintext_subscription_frame(sender, content) {
            return;
        }
        // Only a query is passed on, so only a query needs somebody to go to.
        let peers = if content.starts_with(SVC_DISCOVER_QUERY) {
            // The asker needs no copy, and must not take a place from
            // somebody who does.
            let originator = MeshServices::query_originator(content).unwrap_or_default();
            self.discovery_targets(&[sender, &originator], DISCOVERY_GOSSIP_MAX_FANOUT)
        } else {
            Vec::new()
        };
        match self.mesh_services.handle_incoming_message(
            content,
            sender,
            message.hop_count.value(),
            &self.local_id,
            &peers,
        ) {
            ServiceAction::NotHandled => {
                warn!(sender = %sender, "Received unknown service message prefix, consuming");
            }
            ServiceAction::Consumed {
                messages_to_send,
                events_to_emit,
            } => {
                // A query passed on is sent once, like the one it repeats.
                // Everything else goes through the chooser, so the automatic
                // `not_found` answer to a sealed request is sealed too.
                // Discovery answers pass through it unchanged: it seals
                // requests and responses only.
                for msg in messages_to_send {
                    if msg.content.starts_with(SVC_DISCOVER_QUERY) {
                        let _ =
                            self.send_discovery_query(&msg.recipient, msg.content, msg.priority);
                    } else {
                        let _ = self.send_service_frame(&msg.recipient, msg.content, msg.priority);
                    }
                }
                if let Ok(state) = lock_shared_state(&self.shared_state) {
                    for svc_event in events_to_emit {
                        let mut event = Event::from(svc_event);
                        if let Event::ServiceRequestReceived { encrypted, .. }
                        | Event::ServiceResponseReceived { encrypted, .. } = &mut event
                        {
                            *encrypted = sealed;
                        }
                        state.emit_event(event);
                    }
                }
            }
        }
    }
}
