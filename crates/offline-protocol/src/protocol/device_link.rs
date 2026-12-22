//! Device linking: one user's devices in one personal space (ADR 0042).
//!
//! Every install has its own identity and address, and nothing in the
//! protocol says that two of them belong to one person. A personal space is
//! the one place that does: an MLS group created for the purpose, which only
//! this user's devices join, and which `DataStore` can use as a space like
//! any other group.
//!
//! A device joins through a link code that a device already in the space
//! issues. The code names the issuer's address, when it stops working, and a
//! one-time secret. The joining device never sends the secret: it sends a
//! proof keyed by it and bound to both addresses, inside an ordinary
//! connection request that the control-plane signature gate has already
//! attributed to it. The issuer checks the proof against the codes it holds,
//! spends the code, and adds the device with the existing invite path. The
//! Welcome that results names the attempt it answers, and the joining device
//! joins only a Welcome it asked for.
//!
//! What is new here is bookkeeping, not machinery. Session establishment,
//! key packages, the Welcome, the commit fan-out, removal notices and the
//! signature gate are all the group path's own; see the spec chapter
//! `docs/spec/device-linking.md` for the wire fields and the rules.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::Utc;
use hmac::{Hmac, Mac};
use offline_protocol_core::time::{Duration, Instant};
use offline_protocol_core::{Address, MessagePriority};
use offline_protocol_mls::GroupRole;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::str::FromStr;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use super::storage_keys;
use super::{
    internal_prefixes, ConnectionRejectedPayload, ConnectionRequestPayload,
    GroupMemberRemovedPayload,
};
use crate::group_mesh::GroupInvite;
use crate::{Error, Event, OfflineProtocol, Result};

/// The tag every link code starts with. The `1` is the format version: a
/// code from a later format is refused by name rather than misread.
pub(crate) const LINK_CODE_TAG: &str = "oplink1";

/// Bytes of secret in a link code. 128 bits is past what an online guess
/// could ever reach, since every guess is one signed frame the issuer has to
/// receive, and it keeps the code short enough to type.
const LINK_SECRET_BYTES: usize = 16;

/// How long a code works when the caller names no lifetime.
pub(crate) const DEFAULT_LINK_CODE_TTL_SECS: u32 = 600;

/// The shortest lifetime a caller may ask for. Shorter than this and a code
/// shown as a QR code expires while it is being scanned.
pub(crate) const MIN_LINK_CODE_TTL_SECS: u32 = 30;

/// The longest lifetime a caller may ask for. A code is a bearer secret, so
/// the window in which a photographed code still admits someone is bounded.
pub(crate) const MAX_LINK_CODE_TTL_SECS: u32 = 3_600;

/// Codes one device may have outstanding at once.
const MAX_LIVE_LINK_CODES: usize = 8;

/// Codes one device remembers in total, spent and expired included.
const MAX_REMEMBERED_LINK_CODES: usize = 32;

/// How long a spent or expired code is remembered after it expires, so a
/// replay is refused as `already_used` or `expired` rather than as a wrong
/// secret. Forgetting it changes only the reason: nothing is admitted either
/// way.
const LINK_CODE_MEMORY_MS: u64 = 60 * 60 * 1_000;

/// The most devices a personal space holds.
pub(crate) const MAX_PERSONAL_SPACE_DEVICES: usize = 16;

/// How long the joining device waits for its Welcome past the code's own
/// expiry. The issuer admits a request that reached it before the code
/// expired, and the Welcome can take longer than that to come back over a
/// mesh.
const LINK_ATTEMPT_GRACE_MS: u64 = 60 * 60 * 1_000;

/// The key in a group's own MLS metadata that marks it as this device's
/// personal space. Written only by this device, never taken from a peer,
/// and kept in the MLS store, which a reinstall can keep while it loses the
/// protocol state the record lives in.
const PERSONAL_SPACE_MARKER: &str = "offline-protocol.personal-space";

/// How soon after a link request the same code consumed again sends
/// nothing: a QR scanner that fires twice hands one code over twice within
/// moments, and one request is enough for that.
const LINK_RESEND_INTERVAL: Duration = Duration::from_secs(2);

/// Link attempts one device may be waiting on at once.
const MAX_PENDING_LINK_ATTEMPTS: usize = 4;

/// Unlinked devices this device remembers, so it can tell them again.
const MAX_UNLINKED_NOTICES: usize = 32;

/// How often an unlinked device that is seen again is told again.
const UNLINK_NOTICE_INTERVAL: Duration = Duration::from_secs(600);

/// How many times an unlinked device is told again before this device stops.
/// Each notice rides the outbox with its own retry budget and goes out on a
/// separate sighting at least ten minutes after the last, so three give a
/// device that is around every chance to hear; past them the notices would
/// only repeat what it already acted on, every ten minutes, for good.
const MAX_RENOTICES: u8 = 3;

/// How long after a removal an unlinked device is still told again. Bounds
/// an entry for a device that is never seen again.
const RENOTICE_HORIZON_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// Codes whose refusal this device remembers, so it does not ask again.
const MAX_REFUSED_LINKS: usize = 8;

/// How often one peer's refused attempts are reported and answered. A peer
/// that sends link requests in a loop costs one event and one answer per
/// window, not one per frame.
const REFUSAL_REPORT_INTERVAL: Duration = Duration::from_secs(5);

/// Peers whose refusals are being rate-limited at once. Past this, a refusal
/// is still a refusal but is neither reported nor answered: that is the
/// state a flood of distinct senders reaches, and it must not grow a map.
const MAX_REFUSAL_WINDOWS: usize = 64;

/// The name the personal space's group is created with. Not how it is
/// recognised: that is the persisted record, never the name.
const PERSONAL_SPACE_GROUP_NAME: &str = "Personal space";

/// Domain for the link proof. Distinct from every signing domain, and the
/// proof is a MAC rather than a signature, so the two can never be confused.
const LINK_PROOF_DOMAIN: &[u8] = b"offline-protocol/device-link/proof/v1";

/// Domain for the link id, the name an attempt goes by on the wire.
const LINK_ID_DOMAIN: &[u8] = b"offline-protocol/device-link/id/v1";

/// Domain for the refusal tag, the name a refused request goes by.
const REFUSAL_TAG_DOMAIN: &[u8] = b"offline-protocol/device-link/refusal/v1";

/// Refusal reasons, as the `device_link_refused` event spells them.
pub(crate) mod refusal {
    /// No code this device holds matches the proof.
    pub(crate) const WRONG_SECRET: &str = "wrong_secret";
    /// The code matched and had expired when the request arrived.
    pub(crate) const EXPIRED: &str = "expired";
    /// The code matched and had already admitted a device.
    pub(crate) const ALREADY_USED: &str = "already_used";
    /// The personal space holds as many devices as it may.
    pub(crate) const SPACE_FULL: &str = "space_full";
    /// This device no longer holds a personal space to admit anyone to.
    pub(crate) const UNAVAILABLE: &str = "unavailable";
    /// The request was unsigned, malformed or carried no key package.
    pub(crate) const INVALID_REQUEST: &str = "invalid_request";
    /// The requester is already a member of the personal space.
    pub(crate) const ALREADY_LINKED: &str = "already_linked";
    /// The proof was good and adding the device failed.
    pub(crate) const INVITE_FAILED: &str = "invite_failed";
    /// The joining side's reason: the issuer refused, and does not say why.
    pub(crate) const REFUSED_BY_DEVICE: &str = "refused_by_device";
}

type HmacSha256 = Hmac<Sha256>;

/// The device-link part of a connection request: a proof of the code's
/// secret, bound to both addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeviceLinkRequest {
    /// HMAC-SHA256 under the code's secret, base64url without padding.
    pub(crate) proof: String,
    /// The joining device's group replication entries, which it attests for
    /// itself.
    ///
    /// The issuer has usually never heard from the joiner, so it knows
    /// nothing to attest in the add commit, and a device already in the
    /// space that has not met the joiner either then holds the space's
    /// replication closed on its account. Recorded only from a request whose
    /// proof matched, as an attestation a direct key package overrides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) data_versions: Vec<u8>,
}

/// A link attempt this device made and is waiting on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingLinkAttempt {
    /// The device that issued the code.
    pub(crate) issuer: String,
    /// The attempt's link id, which the issuer's Welcome names.
    pub(crate) link_id: String,
    /// The tag a refusal of this attempt carries: a digest of the proof this
    /// device sent. A refusal names the request it answers, so one that
    /// arrives late clears no other attempt.
    pub(crate) refusal_tag: String,
    /// Wall-clock ms after which a Welcome for it is no longer joined.
    pub(crate) until_ms: u64,
    /// The key package minted for this attempt alone. It is reserved, so no
    /// hand-out path or publication slot will ever reclaim it: every path
    /// that drops the attempt without joining deletes it, private init key
    /// and all, or it would sit on the device for its whole lifetime.
    pub(crate) package_id: String,
    /// The group a Welcome answering this attempt is being joined into,
    /// recorded durably before the join. MLS persists the join before this
    /// record can say the group is the personal space, so a process that
    /// dies in between finishes the adoption at start-up from this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) joining: Option<String>,
}

/// A device removed from the personal space, which this device tells again
/// when it sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UnlinkedDevice {
    /// The removed device.
    pub(crate) address: String,
    /// The space it was removed from.
    pub(crate) space_id: String,
    /// The space's MLS epoch once the removal was applied here, sent with
    /// the notice so a device linked back in since ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) epoch: Option<u64>,
    /// Wall-clock ms of the removal, which starts the renotice horizon.
    #[serde(default)]
    pub(crate) removed_at_ms: u64,
    /// How many times it has been told again.
    #[serde(default)]
    pub(crate) renotices: u8,
}

/// What survives a restart: the persisted record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PersonalSpaceRecord {
    /// The group holding this user's devices, when this device is in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) space_id: Option<String>,
    /// Link attempts waiting on a Welcome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) pending_links: Vec<PendingLinkAttempt>,
    /// Devices removed from the space that may not have heard.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) unlinked: Vec<UnlinkedDevice>,
    /// Devices this device admitted and that are still in the space, each
    /// with the time its admitting request was made. Persisted, so a
    /// restart neither forgets who may link again nor lets a request that
    /// is not newer replace a member.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) admitted: Vec<AdmittedDevice>,
    /// What this device calls itself in the personal space's device list.
    /// Kept across spaces: it describes the device, not the space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) device_name: Option<String>,
    /// The addresses the space's block list held when this device last
    /// reconciled with it, sorted. It is the common ancestor of a three-way
    /// merge: a local block missing from the list is one this device has
    /// not shared yet, unless the list held it before, in which case
    /// another device unblocked it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) synced_blocks: Vec<String>,
    /// Whether this device's copy of the space's block list holds the
    /// space's history: it created the space, was its only member, or has
    /// caught up with another member's copy. Until then it writes nothing
    /// to the list. A write made earlier is ordered before every change the
    /// space already made, so an older unblock would delete a block this
    /// device shares on joining.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) blocks_merged: bool,
}

/// A device this device admitted to its personal space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AdmittedDevice {
    pub(crate) address: String,
    /// The `timestamp_ms` of the request that admitted it, by the joiner's
    /// clock, which also stamps any later request it makes.
    pub(crate) requested_at_ms: i64,
}

/// A code this device issued. Memory only: a restart forgets every code,
/// which refuses them all, and that is the safe direction for a bearer
/// secret.
struct IssuedLinkCode {
    secret: Zeroizing<[u8; LINK_SECRET_BYTES]>,
    expires_at_ms: u64,
    /// The device whose proof spent the code. A proof is bound to the
    /// sender's address, so a later match from the same address is that
    /// device asking again, never somebody else.
    spent_by: Option<String>,
    /// Whether spending it admitted that device. A repeat from it is left
    /// unanswered only then, while its Welcome may be on the way; a repeat
    /// after a refusal is refused again, or the asker would wait on an
    /// answer that never comes.
    admitted: bool,
}

/// Engine state for device linking.
#[derive(Default)]
pub(crate) struct DeviceLinkState {
    /// The persisted half.
    pub(crate) record: PersonalSpaceRecord,
    /// Codes this device issued, live, spent and recently expired.
    codes: Vec<IssuedLinkCode>,
    /// When each peer's refusal was last reported, and the tag of the
    /// request last answered.
    refusals: HashMap<String, (Instant, String)>,
    /// When each unlinked device was last told again.
    notices: HashMap<String, Instant>,
    /// Link ids of codes an issuer refused. Every refusal is final for its
    /// code (it was spent, wrong, expired or forgotten by a restart), so
    /// this device does not ask with one again: the same proof would draw
    /// the same answer, or none if the issuer answered it moments ago.
    /// Memory only; a relaunch asks once more and is refused again.
    refused_links: Vec<String>,
    /// The stored record could not be read at start. Nothing is written
    /// over it, and no space is created in its place, until a later start
    /// reads it: a transient storage error must not cost the user their
    /// space.
    record_unreadable: bool,
    /// The timestamp of the last link request this device made, so each
    /// one it makes is stamped later than the one before, even within a
    /// millisecond.
    last_request_ms: i64,
    /// When this device last sent a link request, by the monotonic clock,
    /// so a code consumed twice in a moment sends one request.
    last_request_sent: Option<Instant>,
    /// Storage held no readable record at start: a first run, a reinstall
    /// that kept the MLS store, or a corrupt record. Only then is the
    /// record rebuilt from the marker on the group; an unreadable one is
    /// left alone.
    record_lost: bool,
}

/// A parsed link code.
pub(crate) struct LinkCode {
    /// The issuing device's address, already checked canonical.
    pub(crate) issuer: String,
    /// Unix seconds at which the code stops working.
    pub(crate) expires_at_secs: u64,
    secret: Zeroizing<[u8; LINK_SECRET_BYTES]>,
}

impl LinkCode {
    /// Reads a code as `oplink1.<address>.<expiry>.<secret>`.
    ///
    /// Strict in every part, because every part is checked against
    /// something later and a lenient read here would only move the failure
    /// to a less helpful place. Surrounding whitespace is the one thing
    /// forgiven, since a pasted code often carries some.
    pub(crate) fn parse(code: &str) -> Result<Self> {
        let invalid =
            |what: &str| Error::InvalidArgument(format!("not a device link code: {what}"));
        let mut parts = code.trim().split('.');
        let (Some(tag), Some(address), Some(expiry), Some(secret), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(invalid("expected four parts"));
        };
        if tag != LINK_CODE_TAG {
            return Err(invalid("unknown format"));
        }
        let parsed = Address::from_str(address).map_err(|_| invalid("bad address"))?;
        if parsed.to_string() != address {
            return Err(invalid("address is not canonical"));
        }
        if expiry.is_empty() || expiry.len() > 12 || !expiry.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid("bad expiry"));
        }
        let expires_at_secs = expiry.parse::<u64>().map_err(|_| invalid("bad expiry"))?;
        let bytes = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(secret)
                .map_err(|_| invalid("bad secret"))?,
        );
        if bytes.len() != LINK_SECRET_BYTES {
            return Err(invalid("bad secret"));
        }
        let mut secret = Zeroizing::new([0u8; LINK_SECRET_BYTES]);
        secret.copy_from_slice(&bytes);
        Ok(Self {
            issuer: address.to_string(),
            expires_at_secs,
            secret,
        })
    }

    fn encode(&self) -> String {
        format!(
            "{LINK_CODE_TAG}.{}.{}.{}",
            self.issuer,
            self.expires_at_secs,
            URL_SAFE_NO_PAD.encode(self.secret.as_slice())
        )
    }
}

/// The MAC a joining device sends in place of the secret.
///
/// Bound to both addresses, so a proof seen on the wire admits nobody but
/// the device that made it, and only at the device it was made for. The
/// frame carrying it is signed by the joining device's identity key, which
/// is what makes the joiner half of the binding mean something.
fn link_mac(secret: &[u8], issuer: &str, joiner: &str) -> Option<HmacSha256> {
    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(LINK_PROOF_DOMAIN);
    for part in [issuer, joiner] {
        mac.update(&(part.len() as u32).to_be_bytes());
        mac.update(part.as_bytes());
    }
    Some(mac)
}

fn link_proof(secret: &[u8], issuer: &str, joiner: &str) -> Option<Vec<u8>> {
    Some(
        link_mac(secret, issuer, joiner)?
            .finalize()
            .into_bytes()
            .to_vec(),
    )
}

/// Constant-time check of a proof against one secret.
fn proof_matches(secret: &[u8], issuer: &str, joiner: &str, proof: &[u8]) -> bool {
    link_mac(secret, issuer, joiner).is_some_and(|mac| mac.verify_slice(proof).is_ok())
}

/// The name a refusal gives the request it answers: a hash of the proof
/// that request carried. The issuer can compute it for any request, whether
/// or not the proof matched a code, and it tells the asker nothing it did
/// not send.
fn refusal_tag(proof: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(REFUSAL_TAG_DOMAIN);
    hasher.update(proof);
    hasher.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The name an attempt goes by on the wire: a hash of the secret, which
/// both ends can compute and which says nothing about the secret.
fn link_id(secret: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(LINK_ID_DOMAIN);
    hasher.update(secret);
    hasher.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn now_ms() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

impl OfflineProtocol {
    // ========================================================================
    // PUBLIC API
    // ========================================================================

    /// This device's personal space, when it is in one.
    ///
    /// The id is a group id and works as a `DataStore` space. `None` when
    /// this device has neither created one nor been linked into one, and
    /// when the record names a group MLS no longer holds.
    pub fn personal_space_id(&self) -> Option<String> {
        self.device_link
            .record
            .space_id
            .clone()
            // A group MLS could not be read is kept: only proven absence
            // ends the space.
            .filter(|space| self.holds_group(space).unwrap_or(true))
    }

    /// Creates this device's personal space, or returns the one it has.
    ///
    /// A device that will be linked into another device's space must not
    /// call this first: a device holding a personal space cannot consume a
    /// link code, because two spaces cannot be merged and one of them would
    /// lose its documents.
    ///
    /// Abandons every link attempt this device is waiting on. An issuer
    /// that never answers would otherwise hold this device out of a space
    /// of its own until the attempt's deadline, up to two hours, and this
    /// call is the application saying that this device holds its own space
    /// after all. A Welcome that answers an abandoned attempt is declined.
    pub fn create_personal_space(&mut self) -> Result<String> {
        self.require_device_link_identity()?;
        if let Some(space) = self.personal_space_id() {
            return Ok(space);
        }
        if self.device_link.record_unreadable {
            return Err(Error::InvalidState(
                "the personal space record could not be read; restart to try again".to_string(),
            ));
        }
        if self.drop_link_attempts(|_| true) {
            info!("Abandoned device link attempts for a personal space of this device's own");
            self.persist_personal_space();
        }
        let info = self.create_group(PERSONAL_SPACE_GROUP_NAME)?;
        let space = info.group_id.as_str().to_string();
        self.mark_personal_space_group(&space);
        self.set_personal_space(Some(space.clone()));
        // Durably, or not at all: the record is the only thing that makes
        // the group the personal space. A space used for this run and
        // forgotten at the next start would be replaced by a second one,
        // splitting the user's documents and devices across the two.
        if let Err(e) = self.try_persist_personal_space() {
            self.set_personal_space(None);
            // Nobody else is in it yet, so leaving deletes it outright.
            if let Err(left) = self.leave_group(&space) {
                warn!(error = %left, "Could not remove a personal space that was not recorded");
            }
            return Err(e);
        }
        info!(space = %space, "Created the personal space");
        #[cfg(feature = "data")]
        self.refresh_personal_space_docs();
        Ok(space)
    }

    /// Issues a one-time code another device consumes to join this device's
    /// personal space, creating the space first if there is none.
    ///
    /// `ttl_secs` defaults to 600 and must lie between 30 and 3600. The code
    /// admits at most one device, only until it expires, and only while
    /// this process runs: codes are never persisted.
    pub fn create_device_link_code(&mut self, ttl_secs: Option<u32>) -> Result<String> {
        let ttl = ttl_secs.unwrap_or(DEFAULT_LINK_CODE_TTL_SECS);
        if !(MIN_LINK_CODE_TTL_SECS..=MAX_LINK_CODE_TTL_SECS).contains(&ttl) {
            return Err(Error::InvalidArgument(format!(
                "ttl_secs must lie between {MIN_LINK_CODE_TTL_SECS} and {MAX_LINK_CODE_TTL_SECS}"
            )));
        }
        self.require_device_link_identity()?;
        let now = now_ms();
        // Creating the space here would abandon the attempt as a side effect
        // of asking for a code, which is more likely a slip than a choice:
        // `create_personal_space` is the deliberate way out.
        if self.has_pending_link_attempt(now) {
            return Err(Error::InvalidState(
                "this device is being linked into another device's personal space; \
                 call create_personal_space to abandon that"
                    .to_string(),
            ));
        }
        let space = self.create_personal_space()?;
        // Admission is an invite, which only an admin may make. Checked
        // here so a device that is not one is told now, rather than the
        // joiner spending the code on an `invite_failed`.
        let self_id = self.local_id.clone();
        if !self.check_is_admin(&space, &self_id)? {
            return Err(Error::PermissionDenied(
                "this device is not an admin of its personal space".to_string(),
            ));
        }
        let devices = self.group_roster(&space)?.len();
        if devices >= MAX_PERSONAL_SPACE_DEVICES {
            return Err(Error::InvalidState(format!(
                "the personal space already holds {devices} devices"
            )));
        }

        self.prune_link_codes(now);
        let live = self
            .device_link
            .codes
            .iter()
            .filter(|code| code.spent_by.is_none() && now < code.expires_at_ms)
            .count();
        if live >= MAX_LIVE_LINK_CODES {
            return Err(Error::InvalidState(format!(
                "{live} device link codes are already outstanding"
            )));
        }

        let mut secret = Zeroizing::new([0u8; LINK_SECRET_BYTES]);
        OsRng.fill_bytes(secret.as_mut_slice());
        let expires_at_secs = now / 1_000 + u64::from(ttl);
        let code = LinkCode {
            issuer: self.local_id.clone(),
            expires_at_secs,
            secret: secret.clone(),
        };
        if self.device_link.codes.len() >= MAX_REMEMBERED_LINK_CODES {
            // The oldest spent or expired code out, never a live one while a
            // dead one is left: a forgotten code is a refused code, and a
            // long-lived code issued first would otherwise be revoked by a
            // run of short ones. With at most 8 live of 32 remembered, a dead
            // one is always there.
            let oldest_dead = self
                .device_link
                .codes
                .iter()
                .position(|code| code.spent_by.is_some() || now >= code.expires_at_ms)
                .unwrap_or(0);
            self.device_link.codes.remove(oldest_dead);
        }
        self.device_link.codes.push(IssuedLinkCode {
            secret,
            expires_at_ms: expires_at_secs.saturating_mul(1_000),
            spent_by: None,
            admitted: false,
        });
        info!(ttl_secs = ttl, "Issued a device link code");
        Ok(code.encode())
    }

    /// Consumes a link code another device issued, asking it to admit this
    /// device to its personal space. Returns the issuer's address.
    ///
    /// The outcome is asynchronous: `device_linked` when the issuer's
    /// Welcome lands, `device_link_refused` when the issuer says no. A code
    /// that is malformed, expired by this device's clock, claiming to live
    /// longer than any code can, or this device's own is refused here and
    /// nothing is sent.
    pub fn link_device_with_code(&mut self, code: &str) -> Result<String> {
        let code = LinkCode::parse(code)?;
        self.require_device_link_identity()?;
        if code.issuer == self.local_id {
            return Err(Error::InvalidArgument(
                "this device link code was issued by this device".to_string(),
            ));
        }
        let now = now_ms();
        let expires_at_ms = code.expires_at_secs.saturating_mul(1_000);
        if now >= expires_at_ms {
            return Err(Error::InvalidState(
                "the device link code has expired".to_string(),
            ));
        }
        // No issuer makes a code that lives longer than the maximum, so one
        // that claims to is crafted, or from a clock far ahead of this one.
        // Taken at its word, it would hold an attempt open for as long as it
        // says: blocking this device's own codes, pinning a key package, and
        // letting whoever made it pull this device into their space whenever
        // they next come into range. The grace allows the same clock skew
        // the attempt deadline already allows.
        let latest = now
            .saturating_add(u64::from(MAX_LINK_CODE_TTL_SECS) * 1_000)
            .saturating_add(LINK_ATTEMPT_GRACE_MS);
        if expires_at_ms > latest {
            return Err(Error::InvalidArgument(
                "the device link code claims to live longer than any code can".to_string(),
            ));
        }
        if self.personal_space_id().is_some() {
            return Err(Error::InvalidState(
                "this device already has a personal space; unlink it before joining another"
                    .to_string(),
            ));
        }

        let link_id = link_id(code.secret.as_slice());
        if self.device_link.refused_links.contains(&link_id) {
            return Err(Error::InvalidState(
                "the issuing device refused this device link code; ask it for a new one"
                    .to_string(),
            ));
        }
        let proof = link_proof(code.secret.as_slice(), &code.issuer, &self.local_id)
            .ok_or_else(|| Error::Other("device link proof unavailable".to_string()))?;
        // The same code again: the user scanning once more because nothing
        // happened. The first request may never have arrived (it is held
        // only in the retry queue, which gives up), so it is sent again,
        // and a repeat is harmless whatever became of the first: an issuer
        // that admitted this device on it stays silent, one that refused it
        // refuses the repeat by the same tag, and one it never reached
        // judges it afresh. It carries the attempt's own key package, which
        // an admission already on its way is sealed to.
        if let Some(attempt) = self
            .device_link
            .record
            .pending_links
            .iter()
            .find(|attempt| {
                attempt.issuer == code.issuer
                    && attempt.link_id == link_id
                    && now < attempt.until_ms
            })
            .cloned()
        {
            self.resend_link_request(&attempt, &proof)?;
            return Ok(code.issuer);
        }
        let refusal_tag = refusal_tag(&proof);

        // A package minted for this request alone, and withheld from both
        // hand-out paths: one pushed to the issuer as well would be spent by
        // whichever Welcome came first, and the other would never open.
        let bundle = self.read_mls_guard()?.generate_publication_key_package()?;
        let package_id = bundle.package_id;
        let key_package = bundle.key_package_data;
        let content = self.link_request_content(&proof, key_package)?;

        // Recorded and persisted before the request leaves, so the Welcome it
        // earns is recognised even if this process dies in between. A newer
        // code from the same issuer replaces the older attempt.
        self.drop_link_attempts(|attempt| attempt.until_ms <= now || attempt.issuer == code.issuer);
        if self.device_link.record.pending_links.len() >= MAX_PENDING_LINK_ATTEMPTS {
            let oldest = self.device_link.record.pending_links.remove(0);
            self.discard_link_package(&oldest);
        }
        let attempt = PendingLinkAttempt {
            issuer: code.issuer.clone(),
            link_id,
            refusal_tag,
            until_ms: expires_at_ms.saturating_add(LINK_ATTEMPT_GRACE_MS),
            package_id,
            joining: None,
        };
        self.device_link.record.pending_links.push(attempt.clone());
        let sent = self.try_persist_personal_space().and_then(|()| {
            self.send_internal_message_alerting(&code.issuer, content, MessagePriority::High, true)
        });
        if let Err(e) = sent {
            self.drop_link_attempts(|pending| pending.link_id == attempt.link_id);
            self.persist_personal_space();
            return Err(e);
        }
        self.device_link.last_request_sent = Some(Instant::now());
        info!(issuer = %code.issuer, "Sent a device link request");
        Ok(code.issuer)
    }

    /// Sends the request for a pending attempt again, unless one left a
    /// moment ago, the join is under way, or its key package is spent
    /// (the Welcome was opened). The attempt itself is unchanged.
    fn resend_link_request(&mut self, attempt: &PendingLinkAttempt, proof: &[u8]) -> Result<()> {
        if attempt.joining.is_some() {
            debug!(issuer = %attempt.issuer, "Device link Welcome already being joined");
            return Ok(());
        }
        if self
            .device_link
            .last_request_sent
            .is_some_and(|sent| sent.elapsed() < LINK_RESEND_INTERVAL)
        {
            debug!(issuer = %attempt.issuer, "Device link request just sent");
            return Ok(());
        }
        let Some(bundle) = self
            .read_mls_guard()?
            .key_package_by_id(&attempt.package_id)?
        else {
            debug!(issuer = %attempt.issuer, "Device link key package already used");
            return Ok(());
        };
        let content = self.link_request_content(proof, bundle.key_package_data)?;
        self.send_internal_message_alerting(&attempt.issuer, content, MessagePriority::High, true)?;
        self.device_link.last_request_sent = Some(Instant::now());
        info!(issuer = %attempt.issuer, "Sent a device link request again");
        Ok(())
    }

    /// A `__CONN_REQ__` carrying `proof` and `key_package`.
    fn link_request_content(&mut self, proof: &[u8], key_package: Vec<u8>) -> Result<String> {
        // Strictly later than this device's previous link request: an issuer
        // that already admitted this device replaces its member only for a
        // later request, and two codes scanned in one millisecond must
        // still be told apart.
        let timestamp_ms = Utc::now()
            .timestamp_millis()
            .max(self.device_link.last_request_ms.saturating_add(1));
        self.device_link.last_request_ms = timestamp_ms;
        let payload = ConnectionRequestPayload {
            sender_name: String::new(),
            timestamp_ms,
            key_package: Some(key_package),
            initial_message: None,
            device_link: Some(DeviceLinkRequest {
                proof: URL_SAFE_NO_PAD.encode(proof),
                data_versions: self.self_attested_data_versions().unwrap_or_default(),
            }),
            metadata: None,
        };
        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        Ok(format!("{}{}", internal_prefixes::CONN_REQUEST, serialized))
    }

    /// Every device in the personal space, this one included, sorted. Empty
    /// when this device has no personal space.
    pub fn list_linked_devices(&mut self) -> Result<Vec<String>> {
        let Some(space) = self.personal_space_id() else {
            return Ok(Vec::new());
        };
        let mut devices = self.group_roster(&space)?;
        devices.sort();
        Ok(devices)
    }

    /// Removes a device from the personal space.
    ///
    /// Any linked device may remove any other: every member of a personal
    /// space is one of the user's own devices, and each is an admin of it.
    /// Naming this device leaves the space, after which it is no longer this
    /// device's personal space. Documents already copied to a removed device
    /// stay there; edits made after the removal do not reach it, because
    /// MLS moves the remaining devices to keys it never held.
    pub fn unlink_device(&mut self, device_address: &str) -> Result<()> {
        let space = self
            .personal_space_id()
            .ok_or_else(|| Error::InvalidState("this device has no personal space".to_string()))?;
        if device_address == self.local_id {
            // `leave_group` ends the record through `personal_space_ended`.
            return self.leave_group(&space);
        }
        if !self
            .group_roster(&space)?
            .iter()
            .any(|member| member == device_address)
        {
            return Err(Error::InvalidArgument(
                "not a device in this personal space".to_string(),
            ));
        }
        // `remove_from_group` reports through `note_personal_space_roster`.
        self.remove_from_group(&space, device_address)
    }

    // ========================================================================
    // ENGINE HOOKS
    // ========================================================================

    /// Whether `group_id` is this device's personal space.
    pub(crate) fn is_personal_space(&self, group_id: &str) -> bool {
        self.device_link.record.space_id.as_deref() == Some(group_id)
    }

    /// The issuing side: judge a link request and admit the device or
    /// refuse it.
    ///
    /// Every exit before the invite is a refusal that admits nobody. The
    /// code is spent as soon as the proof matches it, before anything that
    /// can fail: a code admits at most one verified request, so a request
    /// that matched and then failed does not leave the code open for a
    /// second one.
    pub(crate) fn handle_device_link_request(
        &mut self,
        sender: &str,
        request: &DeviceLinkRequest,
        key_package: Option<Vec<u8>>,
        requested_at_ms: i64,
        signed: bool,
    ) {
        // The proof binds the sender's address, which means something only
        // when the gate attributed the frame to that address.
        let Ok(proof) = URL_SAFE_NO_PAD.decode(&request.proof) else {
            // Nothing to name the request by, and a requester that sent no
            // decodable proof is waiting on nothing it could match.
            self.refuse_device_link(sender, refusal::INVALID_REQUEST, None);
            return;
        };
        let tag = refusal_tag(&proof);
        if !signed {
            self.refuse_device_link(sender, refusal::INVALID_REQUEST, Some(&tag));
            return;
        }
        let now = now_ms();
        self.prune_link_codes(now);
        let local = self.local_id.clone();
        let Some(index) = self
            .device_link
            .codes
            .iter()
            .position(|code| proof_matches(code.secret.as_slice(), &local, sender, &proof))
        else {
            self.refuse_device_link(sender, refusal::WRONG_SECRET, Some(&tag));
            return;
        };
        let code = &mut self.device_link.codes[index];
        if let Some(spender) = code.spent_by.as_deref() {
            if spender == sender && code.admitted {
                // The same device asking again after it was admitted: a
                // refusal would clear the attempt its Welcome is on the way
                // to.
                debug!("A repeated device link request from the admitted device");
                return;
            }
            self.refuse_device_link(sender, refusal::ALREADY_USED, Some(&tag));
            return;
        }
        if now >= code.expires_at_ms {
            self.refuse_device_link(sender, refusal::EXPIRED, Some(&tag));
            return;
        }
        code.spent_by = Some(sender.to_string());
        let link_id = link_id(code.secret.as_slice());

        let Some(space) = self.personal_space_id() else {
            self.refuse_device_link(sender, refusal::UNAVAILABLE, Some(&tag));
            return;
        };
        let roster = match self.group_roster(&space) {
            Ok(roster) => roster,
            Err(e) => {
                warn!(error = %e, "Personal space roster unreadable; refusing a device link");
                self.refuse_device_link(sender, refusal::UNAVAILABLE, Some(&tag));
                return;
            }
        };
        let relinking = roster.iter().any(|member| member == sender);
        if relinking
            && !self
                .device_link
                .record
                .admitted
                .iter()
                .any(|device| device.address == sender && device.requested_at_ms < requested_at_ms)
        {
            // Either another device admitted it, and only that one knows
            // whether its member works, or this one did on a request no
            // older than this: a late delivery, after which the device may
            // be in and working. Replacing the member would remove a device
            // that works and readmit it on a key package it has deleted.
            self.refuse_device_link(sender, refusal::ALREADY_LINKED, Some(&tag));
            return;
        }
        let devices = roster.len() - usize::from(relinking);
        if devices >= MAX_PERSONAL_SPACE_DEVICES {
            self.refuse_device_link(sender, refusal::SPACE_FULL, Some(&tag));
            return;
        }
        let Some(key_package) = key_package else {
            self.refuse_device_link(sender, refusal::INVALID_REQUEST, Some(&tag));
            return;
        };
        if relinking {
            // A device this device admitted, asking again on a later request,
            // is linking again: it holds no working member. A device that believes it is
            // linked refuses to send a request, so this one either never
            // opened its Welcome (lost on the way, or answering an attempt it
            // replaced, whose key package it deleted) or never kept it. The
            // member it left behind can decrypt nothing, yet it counts toward
            // the cap, is sent every commit, and would refuse every code as
            // `already_linked`. It goes first, and the device comes back in
            // on the key package it sent now.
            info!(device = %sender, "A linked device is linking again; replacing its member");
            if let Err(e) = self.remove_from_group(&space, sender) {
                warn!(error = %e, "Removing a device that is linking again failed");
                self.refuse_device_link(sender, refusal::INVITE_FAILED, Some(&tag));
                return;
            }
        }

        // Recorded before the invite, and durably. The invite adds the member
        // in MLS before it builds and sends the Welcome, and either of those
        // can still fail. A member this device added and did not record could
        // never be replaced: the device is refused, deletes the key package
        // the member was built on, and every later code from it would be
        // refused as `already_linked`. A crash between the add and a later
        // write would leave the same member. So a device whose admission
        // cannot be written is refused: nobody was added yet, and a newer
        // code admits it once the store can be written again.
        let before = self.device_link.record.admitted.clone();
        let admitted = &mut self.device_link.record.admitted;
        // Bounded by the space: a device no longer in it needs no entry.
        admitted.retain(|device| device.address != sender && roster.contains(&device.address));
        admitted.push(AdmittedDevice {
            address: sender.to_string(),
            requested_at_ms,
        });
        if let Err(e) = self.try_persist_personal_space() {
            warn!(error = %e, "Could not record a device's admission; refusing its link");
            self.device_link.record.admitted = before;
            self.refuse_device_link(sender, refusal::UNAVAILABLE, Some(&tag));
            return;
        }

        // What the joiner attests for itself, so the add commit can attest it
        // to the devices that have never met it. Recorded only now: a
        // request that matched no code, or was refused, teaches nothing.
        self.record_attested_data(sender, &request.data_versions);

        // Admin, so the new device can link and unlink devices in turn:
        // the space has no device more trusted than another.
        let invite = GroupInvite {
            key_package: Some(key_package),
            role: GroupRole::Admin,
            device_link: Some(link_id.clone()),
        };
        if let Err(e) = self.invite_to_group_with(&space, sender, invite) {
            warn!(error = %e, "Adding a device to the personal space failed");
            // The entry stays when MLS added the member before the failure,
            // so the device's next request on a newer code replaces it. It
            // stays too when the roster cannot be read: an entry for a device
            // that is not a member is never acted on, and one that joins
            // through another device loses it (`note_personal_space_roster`).
            // Read from MLS, not the member cache: the failure may be the
            // refresh that follows the add, which leaves the cache naming the
            // roster from before it.
            let added = self
                .refresh_group_members(&space)
                .map_or(true, |roster| roster.iter().any(|member| member == sender));
            if !added {
                self.device_link.record.admitted = before;
                self.persist_personal_space();
            }
            self.refuse_device_link(sender, refusal::INVITE_FAILED, Some(&tag));
            return;
        }
        if let Some(code) = self.device_link.codes.iter_mut().find(|code| {
            code.spent_by.as_deref() == Some(sender)
                && self::link_id(code.secret.as_slice()) == link_id
        }) {
            code.admitted = true;
        }
        self.device_link
            .record
            .unlinked
            .retain(|device| device.address != sender);
        self.persist_personal_space();
        info!(device = %sender, "Linked a device into the personal space");
        self.emit_event(Event::device_linked(space, sender.to_string(), local));
    }

    /// Reports a refusal and tells the requester, at most once per peer per
    /// window.
    fn refuse_device_link(&mut self, peer: &str, reason: &'static str, tag: Option<&str>) {
        debug!(reason, "Refused a device link request; nobody was admitted");
        let now = Instant::now();
        self.device_link
            .refusals
            .retain(|_, (at, _)| now.duration_since(*at) < REFUSAL_REPORT_INTERVAL);
        let answered = tag.unwrap_or_default().to_string();
        let full = self.device_link.refusals.len() >= MAX_REFUSAL_WINDOWS;
        match self.device_link.refusals.get_mut(peer) {
            // Reported already this window. A request the peer has not been
            // answered for is still answered once, or a second code tried
            // within the window would leave its attempt waiting on nothing
            // until its deadline; the peer pays a signed frame for each, so
            // the answers cost it as much as they cost this device.
            Some((_, last)) => {
                if tag.is_none() || *last == answered {
                    return;
                }
                *last = answered;
            }
            None if full => return,
            None => {
                // Logged at warn only here, once per window, as the event is:
                // a peer looping requests would otherwise flood the log.
                warn!(reason, "Refused a device link request; nobody was admitted");
                self.device_link
                    .refusals
                    .insert(peer.to_string(), (now, answered));
                self.emit_event(Event::device_link_refused(peer.to_string(), reason));
            }
        }
        // Answered only where `reject_connection_request` would answer.
        let Some(tag) = tag.filter(|_| !self.is_user_blocked(peer)) else {
            return;
        };
        let answer = ConnectionRejectedPayload {
            device_link: Some(tag.to_string()),
        };
        let content = match serde_json::to_string(&answer) {
            Ok(json) => format!("{}{}", internal_prefixes::CONN_REJECT, json),
            Err(e) => {
                debug!(error = %e, "Could not encode a device link refusal");
                return;
            }
        };
        if let Err(e) = self.send_internal_message(peer, content, MessagePriority::High) {
            debug!(error = %e, "Could not answer a refused device link request");
        }
    }

    /// The joining side: an issuer refused the link request whose proof
    /// `tag` names.
    ///
    /// Clears only the attempt that request belongs to, so a refusal that
    /// arrives late, after a newer attempt toward the same issuer was made,
    /// leaves the newer one waiting. A refusal naming no attempt this device
    /// still waits on is dropped: it answers a link request, never a contact
    /// request, so it is not reported as `connection_rejected` either.
    pub(crate) fn take_device_link_refusal(&mut self, sender: &str, tag: &str) {
        let refused: Vec<String> = self
            .device_link
            .record
            .pending_links
            .iter()
            .filter(|attempt| attempt.issuer == sender && attempt.refusal_tag == tag)
            .map(|attempt| attempt.link_id.clone())
            .collect();
        for link_id in refused {
            let remembered = &mut self.device_link.refused_links;
            if remembered.len() >= MAX_REFUSED_LINKS {
                remembered.remove(0);
            }
            remembered.push(link_id);
        }
        if !self
            .drop_link_attempts(|attempt| attempt.issuer == sender && attempt.refusal_tag == tag)
        {
            debug!(sender = %sender, "A device link refusal for no attempt this device waits on");
            return;
        }
        info!(sender = %sender, "Device link request refused");
        self.persist_personal_space();
        self.emit_event(Event::device_link_refused(
            sender.to_string(),
            refusal::REFUSED_BY_DEVICE,
        ));
    }

    /// Whether a Welcome naming `link_id` from `sender` answers an attempt
    /// this device is waiting on.
    ///
    /// A personal-space Welcome nobody asked for is never joined: joining
    /// it would make this device a member of a stranger's space, and
    /// recording it as this device's own would file the user's documents
    /// with that stranger.
    pub(crate) fn device_link_welcome_admissible(&self, sender: &str, link_id: &str) -> bool {
        if self.personal_space_id().is_some() {
            return false;
        }
        let now = now_ms();
        self.device_link.record.pending_links.iter().any(|attempt| {
            attempt.issuer == sender && attempt.link_id == link_id && now < attempt.until_ms
        })
    }

    /// The joining side: the Welcome landed and this device is in the space.
    pub(crate) fn adopt_linked_personal_space(&mut self, group_id: &str, issuer: &str) {
        // Every attempt ends here. The joined one's package was spent by
        // the join, and the others' will never be.
        self.drop_link_attempts(|_| true);
        self.mark_personal_space_group(group_id);
        self.set_personal_space(Some(group_id.to_string()));
        self.persist_personal_space();
        info!(space = %group_id, issuer = %issuer, "Joined a personal space");
        self.emit_event(Event::device_linked(
            group_id.to_string(),
            self.local_id.clone(),
            issuer.to_string(),
        ));
        // The space's documents have not reached this device yet. Its entry
        // in the device list is written now; its blocks wait until its copy
        // of the block list has caught up with the space's, so they are
        // ordered after every change the space already made.
        #[cfg(feature = "data")]
        self.refresh_personal_space_docs();
    }

    /// A membership change in a group this device stays in: when the group
    /// is the personal space, report it as devices and remember who left.
    pub(crate) fn note_personal_space_roster(
        &mut self,
        group_id: &str,
        added: &[String],
        removed: &[String],
        by: &str,
    ) {
        if !self.is_personal_space(group_id) {
            return;
        }
        let local = self.local_id.clone();
        // Read after the change was applied, so it is the removal's epoch.
        let epoch = if removed.is_empty() {
            None
        } else {
            self.group_epoch(group_id).ok()
        };
        let mut events = Vec::new();
        let record = &mut self.device_link.record;
        for device in added {
            record
                .unlinked
                .retain(|unlinked| &unlinked.address != device);
            events.push(Event::device_linked(
                group_id.to_string(),
                device.clone(),
                by.to_string(),
            ));
        }
        // A removed device that comes back in through another device was
        // admitted by that one, and only that one may replace its member.
        // The adds reported here are other devices' commits (this device's
        // own invites do not come through here), so an entry this device
        // still holds for an added device is stale: an admission whose
        // invite failed before MLS added anyone, or a crash before it did.
        record.admitted.retain(|admitted| {
            !removed.contains(&admitted.address) && !added.contains(&admitted.address)
        });
        for device in removed.iter().filter(|device| **device != local) {
            record
                .unlinked
                .retain(|unlinked| &unlinked.address != device);
            if record.unlinked.len() >= MAX_UNLINKED_NOTICES {
                record.unlinked.remove(0);
            }
            record.unlinked.push(UnlinkedDevice {
                address: device.clone(),
                space_id: group_id.to_string(),
                epoch,
                removed_at_ms: now_ms(),
                renotices: 0,
            });
            events.push(Event::device_unlinked(
                group_id.to_string(),
                device.clone(),
                by.to_string(),
            ));
        }
        if events.is_empty() {
            return;
        }
        self.persist_personal_space();
        #[cfg(feature = "data")]
        if by == local {
            for device in removed.iter().filter(|device| **device != local) {
                self.forget_listed_device(device);
            }
        }
        for event in events {
            self.emit_event(event);
        }
    }

    /// This device is no longer in `group_id`. When that was its personal
    /// space, the record goes, and the application hears it was unlinked.
    ///
    /// Idempotent: the record is cleared on the first call, so the removal
    /// commit and the removal notice for one removal report it once.
    pub(crate) fn personal_space_ended(&mut self, group_id: &str, by: &str) {
        if !self.is_personal_space(group_id) {
            return;
        }
        self.unmark_personal_space_group(group_id);
        self.set_personal_space(None);
        self.device_link.codes.clear();
        self.device_link.notices.clear();
        self.persist_personal_space();
        info!(space = %group_id, "This device is no longer in its personal space");
        self.emit_event(Event::device_unlinked(
            group_id.to_string(),
            self.local_id.clone(),
            by.to_string(),
        ));
    }

    /// A peer was seen again. If it was removed from the personal space and
    /// may not have heard, tell it again.
    ///
    /// The removal notice rides the outbox and its retry budget, so a
    /// device away for longer than that would otherwise keep a record of a
    /// space it is no longer in, and offer its documents to devices that can
    /// no longer read them.
    pub(crate) fn renotify_unlinked_device(&mut self, peer: &str) {
        let Some(space) = self.device_link.record.space_id.clone() else {
            return;
        };
        let Some(index) = self
            .device_link
            .record
            .unlinked
            .iter()
            .position(|device| device.address == peer && device.space_id == space)
        else {
            return;
        };
        let entry = &self.device_link.record.unlinked[index];
        if entry.renotices >= MAX_RENOTICES
            || now_ms() >= entry.removed_at_ms.saturating_add(RENOTICE_HORIZON_MS)
        {
            // Told enough, or long enough ago: the entry retires, and the
            // device is told nothing more.
            self.device_link.record.unlinked.remove(index);
            self.persist_personal_space();
            return;
        }
        let removed_at = entry.epoch;
        let now = Instant::now();
        self.device_link
            .notices
            .retain(|_, at| now.duration_since(*at) < UNLINK_NOTICE_INTERVAL);
        if self.device_link.notices.contains_key(peer) {
            return;
        }
        if self.device_link.notices.len() >= MAX_UNLINKED_NOTICES {
            return;
        }
        self.device_link.notices.insert(peer.to_string(), now);
        self.device_link.record.unlinked[index].renotices += 1;
        self.persist_personal_space();
        let payload = GroupMemberRemovedPayload {
            group_id: space,
            user_id: peer.to_string(),
            removed_by: self.local_id.clone(),
            // A device linked back in since this device last heard is at a
            // later epoch, and ignores a notice naming this one.
            epoch: removed_at,
        };
        let Ok(json) = serde_json::to_string(&payload) else {
            return;
        };
        let content = format!("{}{}", internal_prefixes::GROUP_MEMBER_REMOVED, json);
        if let Err(e) = self.send_internal_message(peer, content, MessagePriority::High) {
            debug!(error = %e, "Could not tell an unlinked device again");
        }
    }

    /// Start-up: drop a record whose group MLS no longer holds, and link
    /// attempts that can no longer be answered.
    pub(crate) fn reconcile_personal_space(&mut self) {
        let now = now_ms();
        let mut changed = false;
        if self.mls_manager.is_none() || self.device_link.record_unreadable {
            return;
        }
        if let Some(space) = self.device_link.record.space_id.clone() {
            match self.holds_group(&space) {
                // A space recorded before the group carried the marker, or
                // whose marker could not be written then.
                Ok(true) => {
                    if !self.is_marked_personal_space(&space) {
                        self.mark_personal_space_group(&space);
                    }
                }
                Ok(false) => {
                    warn!(space = %space, "The personal space's group is gone; dropping the record");
                    self.set_personal_space(None);
                    changed = true;
                }
                // Not proof of anything: dropping the record on a read
                // error would leave this device a working member of a
                // space it no longer calls its own, and the next code it
                // issued would create a second one.
                Err(e) => {
                    warn!(error = %e, "Personal space unreadable at start; keeping the record")
                }
            }
        }
        // A Welcome joined just before the process died, before the record
        // could say so.
        if self.device_link.record.space_id.is_none() {
            let joined = self
                .device_link
                .record
                .pending_links
                .iter()
                // Past its deadline or not: the deadline was judged when the
                // Welcome was admitted, and the join it allowed is in MLS.
                .find_map(|attempt| {
                    let group = attempt.joining.clone()?;
                    matches!(self.holds_group(&group), Ok(true))
                        .then(|| (group, attempt.issuer.clone()))
                });
            if let Some((group, issuer)) = joined {
                info!(space = %group, "Finishing a device link the last run joined");
                self.adopt_linked_personal_space(&group, &issuer);
                return;
            }
            if self.device_link.record_lost {
                changed |= self.recover_marked_personal_space();
            }
        }
        changed |= self.drop_link_attempts(|attempt| attempt.until_ms <= now);
        if changed {
            self.persist_personal_space();
        }
    }

    /// Start-up: offer the personal space's documents to every other device
    /// in it.
    ///
    /// Group spaces are not swept at start-up in general, because that
    /// costs an offer per member per group at every launch. A personal
    /// space has a handful of members, and without this a device that comes
    /// back after the outbox gave up on its frames stays stale until
    /// somebody edits.
    #[cfg(feature = "data")]
    pub(crate) fn kick_personal_space_data_sync(&mut self, cause: &str) {
        if !self.config.data.enabled {
            return;
        }
        let Some(space) = self.personal_space_id() else {
            return;
        };
        let Ok(roster) = self.group_roster(&space) else {
            return;
        };
        let local = self.local_id.clone();
        for member in roster.iter().filter(|member| **member != local) {
            self.kick_group_data_sync(&space, member, cause);
        }
    }

    /// A reinstall can keep the MLS store, and with it this device's
    /// membership of its space and its address, while losing the protocol
    /// state the record lives in. Without the record the device is a
    /// working member of a space it does not call its own: a code from
    /// another device is refused as `already_linked`, and creating a space
    /// splits the user's documents across two. The group's own marker
    /// names it again. Returns whether the record changed.
    fn recover_marked_personal_space(&mut self) -> bool {
        let groups = match self.read_mls_guard().and_then(|mls| Ok(mls.list_groups()?)) {
            Ok(groups) => groups,
            Err(e) => {
                warn!(error = %e, "Could not list groups to find the personal space");
                return false;
            }
        };
        let marked: Vec<String> = groups
            .iter()
            .map(|group| group.as_str().to_string())
            .filter(|group| self.is_marked_personal_space(group))
            .collect();
        match marked.as_slice() {
            [] => false,
            [space] => {
                info!(space = %space, "Recovered the personal space from its group");
                self.set_personal_space(Some(space.clone()));
                true
            }
            // Never made by this build, which leaves or forgets a space
            // before it holds another. Choosing one would be a guess.
            _ => {
                warn!(
                    spaces = marked.len(),
                    "Several groups are marked as the personal space; recovering none"
                );
                false
            }
        }
    }

    fn is_marked_personal_space(&self, group_id: &str) -> bool {
        let Ok(gid) = crate::mls::GroupId::new(group_id) else {
            return false;
        };
        self.read_mls_guard()
            .ok()
            .and_then(|mls| mls.get_group_metadata(&gid).ok().flatten())
            .is_some_and(|metadata| metadata.custom.contains_key(PERSONAL_SPACE_MARKER))
    }

    /// Removes the marker, from metadata that outlives the group: leaving
    /// deletes the MLS group but not its metadata, and a later Welcome under
    /// the same id (from anyone who knows it) would join a group already
    /// marked, which a reinstall would then recover as the personal space.
    pub(crate) fn unmark_personal_space_group(&self, group_id: &str) {
        if !self.is_marked_personal_space(group_id) {
            return;
        }
        let unmarked = crate::mls::GroupId::new(group_id)
            .map_err(Error::from)
            .and_then(|gid| {
                self.read_mls_guard()?
                    .remove_group_custom_metadata(&gid, PERSONAL_SPACE_MARKER)
                    .map_err(Error::from)
            });
        if let Err(e) = unmarked {
            warn!(error = %e, "Could not unmark a group that is not the personal space");
        }
    }

    /// Best effort: the record is what makes the group the personal space,
    /// and start-up writes a missing marker again.
    fn mark_personal_space_group(&self, group_id: &str) {
        let marked = crate::mls::GroupId::new(group_id)
            .map_err(Error::from)
            .and_then(|gid| {
                self.read_mls_guard()?
                    .set_group_custom_metadata(&gid, PERSONAL_SPACE_MARKER, "1")
                    .map_err(Error::from)
            });
        if let Err(e) = marked {
            warn!(error = %e, "Could not mark the personal space's group");
        }
    }

    /// Restores the record at initialization. Every failure lands on no
    /// personal space, which the application can see and repair.
    pub(crate) fn restore_personal_space(&mut self) {
        // From nothing: an initialization that failed after this ran is
        // retried in the same process, and must not inherit what it read.
        let record = &mut self.device_link;
        record.record = PersonalSpaceRecord::default();
        record.record_unreadable = false;
        record.record_lost = false;
        let Some(storage) = self.protocol_state_storage.clone() else {
            return;
        };
        let data = match self.read_state_record(
            storage.as_ref(),
            storage_keys::PERSONAL_SPACE,
            storage_keys::PERSONAL_SPACE_ID,
        ) {
            Ok(Some(data)) => data,
            Ok(None) => {
                self.device_link.record_lost = true;
                return;
            }
            Err(e) => {
                // Possibly transient. Starting from an empty record here
                // would overwrite the stored one at the first write.
                warn!(error = %e, "Failed to read the personal space record; leaving it untouched");
                self.device_link.record_unreadable = true;
                return;
            }
        };
        match serde_json::from_slice::<PersonalSpaceRecord>(&data) {
            Ok(record) => self.device_link.record = record,
            Err(e) => {
                warn!(error = %e, "Corrupted personal space record; starting without one");
                self.device_link.record_lost = true;
            }
        }
    }

    /// Removes the link attempts `drop` names, deleting the key package each
    /// was minted with. Returns whether any went; persisting is the
    /// caller's.
    fn drop_link_attempts(&mut self, drop: impl Fn(&PendingLinkAttempt) -> bool) -> bool {
        let (dropped, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.device_link.record.pending_links)
                .into_iter()
                .partition(|attempt| drop(attempt));
        self.device_link.record.pending_links = kept;
        for attempt in &dropped {
            self.discard_link_package(attempt);
        }
        !dropped.is_empty()
    }

    fn discard_link_package(&self, attempt: &PendingLinkAttempt) {
        let deleted = self.read_mls_guard().and_then(|mls| {
            mls.delete_key_package(&attempt.package_id)
                .map_err(Error::from)
        });
        if let Err(e) = deleted {
            warn!(error = %e, "Failed to delete a device link key package");
        }
    }

    pub(crate) fn persist_personal_space(&mut self) {
        if let Err(e) = self.try_persist_personal_space() {
            warn!(error = %e, "Failed to persist the personal space record");
        }
    }

    pub(crate) fn try_persist_personal_space(&mut self) -> Result<()> {
        if self.device_link.record_unreadable {
            return Err(Error::InvalidState(
                "the personal space record could not be read; restart to try again".to_string(),
            ));
        }
        let Some(storage) = self.protocol_state_storage.clone() else {
            return Ok(());
        };
        let result = if self.device_link.record == PersonalSpaceRecord::default() {
            storage.delete(
                storage_keys::PERSONAL_SPACE,
                storage_keys::PERSONAL_SPACE_ID,
            )
        } else {
            let bytes = serde_json::to_vec(&self.device_link.record)
                .map_err(|e| Error::Serialization(e.to_string()))?;
            self.write_state_record(
                storage.as_ref(),
                storage_keys::PERSONAL_SPACE,
                storage_keys::PERSONAL_SPACE_ID,
                &bytes,
            )
        };
        result.map_err(|e| Error::Other(format!("personal space record not stored: {e}")))
    }

    fn require_device_link_identity(&self) -> Result<()> {
        if self.mls_manager.is_none() || !self.identity_established {
            return Err(Error::MlsNotInitialized);
        }
        Ok(())
    }

    fn has_pending_link_attempt(&self, now: u64) -> bool {
        self.device_link
            .record
            .pending_links
            .iter()
            .any(|attempt| attempt.until_ms > now)
    }

    fn prune_link_codes(&mut self, now: u64) {
        self.device_link
            .codes
            .retain(|code| code.expires_at_ms.saturating_add(LINK_CODE_MEMORY_MS) > now);
    }

    /// Ends every refusal and renotice window, as five seconds and ten
    /// minutes would.
    #[cfg(test)]
    pub(crate) fn end_device_link_windows_for_testing(&mut self) {
        self.device_link.refusals.clear();
        self.device_link.notices.clear();
        self.device_link.last_request_sent = None;
    }

    /// Writes the record as it stands, for a test that shapes it by hand.
    #[cfg(test)]
    pub(crate) fn persist_personal_space_for_testing(&mut self) {
        self.try_persist_personal_space().expect("persist");
    }

    /// The proof a device at `joiner` would send for `code`.
    #[cfg(test)]
    pub(crate) fn device_link_proof_for_testing(code: &str, joiner: &str) -> String {
        let code = LinkCode::parse(code).expect("a link code");
        let proof = link_proof(code.secret.as_slice(), &code.issuer, joiner).expect("proof");
        URL_SAFE_NO_PAD.encode(proof)
    }

    /// Moves every code this device issued past its expiry, as the clock
    /// would, without a test having to wait the 30 s minimum out.
    #[cfg(test)]
    pub(crate) fn expire_device_link_codes_for_testing(&mut self) {
        let now = now_ms();
        for code in &mut self.device_link.codes {
            code.expires_at_ms = now.saturating_sub(1);
        }
    }

    /// Whether MLS holds `group_id`. An error is not an answer: a caller
    /// that would drop state on `false` must keep it on `Err`.
    fn holds_group(&self, group_id: &str) -> Result<bool> {
        let id = crate::mls::GroupId::new(group_id)?;
        Ok(self.read_mls_guard()?.has_group(&id)?)
    }

    /// Points the record at a space, or at none. Whatever the record kept
    /// about the previous space goes with it: an `admitted` entry carried
    /// into another space would let this device replace a member it did
    /// not admit there.
    fn set_personal_space(&mut self, space: Option<String>) {
        let record = &mut self.device_link.record;
        record.space_id = space;
        record.unlinked.clear();
        record.admitted.clear();
        // What the last space's block list held says nothing about the next,
        // and this device has not caught up with the next one's.
        record.synced_blocks.clear();
        record.blocks_merged = false;
    }

    /// A Welcome noted by [`Self::note_link_join`] was not joined after all:
    /// the attempt waits on as before.
    pub(crate) fn end_link_join(&mut self, issuer: &str, group_id: &str) {
        let mut changed = false;
        for attempt in &mut self.device_link.record.pending_links {
            if attempt.issuer == issuer && attempt.joining.as_deref() == Some(group_id) {
                attempt.joining = None;
                changed = true;
            }
        }
        if changed {
            self.persist_personal_space();
        }
    }

    /// Records, durably, that a Welcome answering the attempt `link_id` from
    /// `issuer` is about to be joined into `group_id`. Returns false when
    /// the record could not be written, and the Welcome is then not joined:
    /// a join the record cannot find after a crash leaves this device a
    /// member of a space it does not call its own.
    pub(crate) fn note_link_join(&mut self, issuer: &str, link_id: &str, group_id: &str) -> bool {
        let Some(attempt) = self
            .device_link
            .record
            .pending_links
            .iter_mut()
            .find(|attempt| attempt.issuer == issuer && attempt.link_id == link_id)
        else {
            return false;
        };
        attempt.joining = Some(group_id.to_string());
        match self.try_persist_personal_space() {
            Ok(()) => true,
            Err(e) => {
                warn!(error = %e, "Declining a personal-space Welcome the record cannot note");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER: &str = "off1qy4aspkf0u8qptc6rlpn9ra8vw5jd9ereq4cwpfs";

    fn code() -> LinkCode {
        LinkCode {
            issuer: ISSUER.to_string(),
            expires_at_secs: 1_900_000_000,
            secret: Zeroizing::new([7u8; LINK_SECRET_BYTES]),
        }
    }

    #[test]
    fn a_code_reads_back_what_was_written() {
        let encoded = code().encode();
        assert!(encoded.starts_with("oplink1.off1"));
        let parsed = LinkCode::parse(&format!("  {encoded}\n")).expect("parses");
        assert_eq!(parsed.issuer, ISSUER);
        assert_eq!(parsed.expires_at_secs, 1_900_000_000);
        assert_eq!(parsed.secret.as_slice(), &[7u8; LINK_SECRET_BYTES]);
    }

    #[test]
    fn a_malformed_code_is_refused_by_name() {
        let good = code().encode();
        let parts: Vec<&str> = good.split('.').collect();
        let cases = [
            String::new(),
            format!("oplink2.{}.{}.{}", parts[1], parts[2], parts[3]),
            format!("{}.{}.{}", parts[0], parts[1], parts[2]),
            format!("{good}.extra"),
            format!(
                "{}.{}.{}.{}",
                parts[0],
                parts[1].to_uppercase(),
                parts[2],
                parts[3]
            ),
            format!("{}.{}.-5.{}", parts[0], parts[1], parts[3]),
            format!("{}.{}.{}.{}", parts[0], parts[1], parts[2], &parts[3][..10]),
            format!("{}.{}.{}.{}!", parts[0], parts[1], parts[2], parts[3]),
        ];
        for case in cases {
            assert!(
                matches!(LinkCode::parse(&case), Err(Error::InvalidArgument(_))),
                "{case:?} must be refused"
            );
        }
    }

    #[test]
    fn a_proof_is_bound_to_the_secret_and_both_addresses() {
        let secret = [9u8; LINK_SECRET_BYTES];
        let joiner = "off1joiner";
        let proof = link_proof(&secret, ISSUER, joiner).unwrap();
        assert!(proof_matches(&secret, ISSUER, joiner, &proof));
        assert!(!proof_matches(
            &[8u8; LINK_SECRET_BYTES],
            ISSUER,
            joiner,
            &proof
        ));
        assert!(!proof_matches(&secret, ISSUER, "off1other", &proof));
        assert!(!proof_matches(&secret, "off1other", joiner, &proof));
        assert!(!proof_matches(&secret, ISSUER, joiner, &proof[..31]));
    }

    #[test]
    fn the_link_id_names_the_secret_without_revealing_it() {
        let secret = [3u8; LINK_SECRET_BYTES];
        let id = link_id(&secret);
        assert_eq!(id.len(), 32);
        assert_eq!(id, link_id(&secret));
        assert_ne!(id, link_id(&[4u8; LINK_SECRET_BYTES]));
        assert!(!id.contains(&URL_SAFE_NO_PAD.encode(secret)));
    }
}
