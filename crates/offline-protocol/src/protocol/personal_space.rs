//! What the personal space does for the user beyond holding their documents
//! (ADR 0043).
//!
//! Device linking (ADR 0042) proves which addresses are one user's devices.
//! This module spends that proof three ways:
//!
//! - **A device list.** Each device writes what it calls itself, and when it
//!   was last active, into an engine document in the space, so an
//!   application can show "Sam's iPhone, active yesterday" rather than an
//!   `off1` address.
//! - **One block list.** A block made on one device reaches the others
//!   through a second engine document, and so does an unblock.
//! - **Own devices are not strangers.** They exchange key packages even when
//!   the application turned automatic exchange off, a fast link one of them
//!   starts is taken without `accept_unrequested`, and a real-time offer
//!   from one says so.
//!
//! The invariant behind all three: **membership of the personal space is
//! read from MLS, never from a document.** The documents describe devices
//! the roster already names; an entry for an address the roster lacks is
//! ignored, and nothing here ever trusts a peer because a document mentions
//! it. A document is something any linked device can write, and the roster
//! is something only an admitted device can be in.
//!
//! The engine's documents are named with the `_op.` prefix and are read-only
//! to the application (`refuse_engine_doc`): each carries state the engine
//! acts on, and an edit that bypassed it would be acted on by the user's
//! other devices without this one ever having done it.

#[cfg(feature = "data")]
use std::collections::BTreeSet;

#[cfg(feature = "data")]
use offline_protocol_data::DataValue;
#[cfg(feature = "data")]
use tracing::{debug, warn};

#[cfg(feature = "data")]
use crate::Event;
use crate::{Error, OfflineProtocol, Result};

/// The prefix of every document the engine keeps in the personal space.
#[cfg(feature = "data")]
pub(crate) const ENGINE_DOC_PREFIX: &str = "_op.";

/// The device list: two maps keyed by device address.
#[cfg(feature = "data")]
pub(crate) const DEVICES_DOC: &str = "_op.devices";

/// The block list: one map keyed by blocked address.
#[cfg(feature = "data")]
pub(crate) const BLOCKS_DOC: &str = "_op.blocks";

/// In [`DEVICES_DOC`], what each device calls itself.
#[cfg(feature = "data")]
const NAMES: &str = "names";

/// In [`DEVICES_DOC`], when each device last started with the space, in
/// wall-clock milliseconds.
#[cfg(feature = "data")]
const ACTIVE: &str = "active";

/// In [`BLOCKS_DOC`], one key per blocked address. Presence is the block:
/// an unblock deletes the key, so the map's last-writer-wins rule settles a
/// block and an unblock made on two devices while apart.
#[cfg(feature = "data")]
const BLOCKED: &str = "blocked";

/// In [`BLOCKS_DOC`], written once by the device that creates the list, so
/// the list exists for a joining device to catch up with even when nobody
/// has blocked anyone yet. A joiner writes nothing until it has.
#[cfg(feature = "data")]
const META: &str = "meta";

/// The longest device name, in UTF-8 bytes. Enough for "Sam's work
/// laptop (Linux)", short enough that a settings row never wraps twice.
pub const MAX_DEVICE_NAME_BYTES: usize = 64;

/// Whether `doc` names one of the engine's documents. Only meaningful in the
/// personal space; elsewhere the name is the application's like any other.
#[cfg(feature = "data")]
pub(crate) fn is_engine_doc(doc: &str) -> bool {
    doc.starts_with(ENGINE_DOC_PREFIX)
}

/// One device in the personal space, as `linked_devices` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedDevice {
    /// The device's address.
    pub address: String,
    /// What the device calls itself, when it has said.
    pub name: Option<String>,
    /// When the device last started with the space, in wall-clock
    /// milliseconds, as its own clock read it. `None` until its first entry
    /// reaches this device.
    pub last_active_ms: Option<i64>,
    /// Whether this is the device answering.
    pub this_device: bool,
}

#[cfg(feature = "data")]
fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Whether `c` reorders the text around it: a bidirectional mark,
/// embedding, override or isolate. A name holding one can display as a
/// different name.
fn is_bidi_formatting(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Why `name`, trimmed and not empty, cannot be a device name, if it cannot.
/// The same rule judges a name this device sets and one another device
/// wrote: the list is something any linked device can write.
fn device_name_fault(name: &str) -> Option<String> {
    if name.len() > MAX_DEVICE_NAME_BYTES {
        return Some(format!(
            "a device name is at most {MAX_DEVICE_NAME_BYTES} bytes"
        ));
    }
    if name
        .chars()
        .any(|c| c.is_control() || is_bidi_formatting(c))
    {
        return Some(
            "a device name holds no control or bidirectional formatting characters".to_string(),
        );
    }
    None
}

impl OfflineProtocol {
    // ========================================================================
    // PUBLIC API
    // ========================================================================

    /// Sets what this device calls itself in the personal space's device
    /// list, or clears it with `None`.
    ///
    /// Kept on this device across restarts and across spaces, and written to
    /// the space whenever this device is in one, so it may be called before
    /// the device is linked. Surrounding whitespace is trimmed and an empty
    /// name clears it.
    ///
    /// # Errors
    ///
    /// `InvalidArgument` for a name over [`MAX_DEVICE_NAME_BYTES`] or holding
    /// a control or bidirectional formatting character; an error when the
    /// name cannot be stored here.
    pub fn set_device_name(&mut self, name: Option<String>) -> Result<()> {
        let name = name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        if let Some(fault) = name.as_deref().and_then(device_name_fault) {
            return Err(Error::InvalidArgument(fault));
        }
        if self.device_link.record.device_name == name {
            return Ok(());
        }
        let previous = std::mem::replace(&mut self.device_link.record.device_name, name);
        // Stored before it is shared: a name the user's other devices show
        // and this one forgets at its next start would be put back there by
        // the next start's entry, which writes the forgotten one.
        if let Err(e) = self.try_persist_personal_space() {
            self.device_link.record.device_name = previous;
            return Err(e);
        }
        #[cfg(feature = "data")]
        self.publish_this_device();
        Ok(())
    }

    /// Every device in the personal space, this one included, sorted by
    /// address, with what each says about itself. Empty when this device has
    /// no personal space.
    ///
    /// Membership is MLS's roster. Names and activity come from the space's
    /// device list, so they are `None` while the data layer is off, and for a
    /// device whose entry has not reached this one yet.
    pub fn linked_devices(&mut self) -> Result<Vec<LinkedDevice>> {
        let Some(space) = self.personal_space_id() else {
            return Ok(Vec::new());
        };
        let mut roster = self.group_roster(&space)?;
        roster.sort();
        let local = self.local_id.clone();
        let mut devices = Vec::with_capacity(roster.len());
        for address in roster {
            let this_device = address == local;
            #[cfg(feature = "data")]
            let (listed_name, last_active_ms) = self.listed_device(&space, &address);
            #[cfg(not(feature = "data"))]
            let (listed_name, last_active_ms): (Option<String>, Option<i64>) = (None, None);
            // This device's own name is the one it holds, which is the one
            // it last wrote, even before that write has been flushed.
            let name = if this_device {
                self.device_link.record.device_name.clone()
            } else {
                listed_name
            };
            devices.push(LinkedDevice {
                address,
                name,
                last_active_ms,
                this_device,
            });
        }
        Ok(devices)
    }

    // ========================================================================
    // ENGINE HOOKS
    // ========================================================================

    /// Whether `peer` is another of this user's devices: a member of this
    /// device's personal space other than itself.
    ///
    /// Read from the roster, which only an admitted device can be on. The
    /// roster is cached after the first read, so this is cheap enough for
    /// discovery, which asks on every inbound body.
    pub(crate) fn is_linked_device(&mut self, peer: &str) -> bool {
        if peer == self.local_id {
            return false;
        }
        let Some(space) = self.device_link.record.space_id.clone() else {
            return false;
        };
        self.group_roster(&space)
            .map(|roster| roster.iter().any(|member| member == peer))
            .unwrap_or(false)
    }

    /// Whether this device exchanges key packages with `peer` on its own:
    /// encryption is on, and either the application left automatic exchange
    /// on or the peer is one of this user's own devices.
    ///
    /// An application turns automatic exchange off to decide who it talks
    /// to. It has already decided about its own devices, by linking them;
    /// without this, two linked devices of such an application share
    /// documents through the space and can never open a 1:1 session, so no
    /// fast link or real-time link can run between them.
    pub(crate) fn exchanges_keys_with(&mut self, peer: &str) -> bool {
        self.config.encryption.enabled
            && (self.config.encryption.auto_key_exchange || self.is_linked_device(peer))
    }

    /// The personal space is (again) this device's: write its entry and
    /// merge the block list, which waits when this device has not caught up
    /// with the space's copy yet. Called at start, on creating a space and
    /// on joining one.
    #[cfg(feature = "data")]
    pub(crate) fn refresh_personal_space_docs(&mut self) {
        if self.personal_space_ready().is_none() {
            return;
        }
        self.publish_this_device();
        self.reconcile_synced_blocks();
    }

    /// A change from another device applied to `doc` in `space`. This
    /// device's copy now holds what that device's did.
    #[cfg(feature = "data")]
    pub(crate) fn personal_space_doc_applied(&mut self, space: &str, doc: &str) {
        if !self.is_personal_space(space) {
            return;
        }
        match doc {
            DEVICES_DOC => {
                self.repair_own_entry(space);
                self.emit_event(Event::linked_devices_changed(space.to_string()));
            }
            BLOCKS_DOC => self.block_list_caught_up(true),
            _ => {}
        }
    }

    /// This device's copy of the block list now holds another member's:
    /// a change from it applied (`changed`), or a version offer named a
    /// copy this one already covers. From here its writes are ordered after
    /// the space's history, so it may merge.
    ///
    /// Only a copy that holds the list counts (see [`Self::holds_block_list`]):
    /// an empty copy covers another empty copy, so two devices that each hold
    /// only the placeholder a version offer created would otherwise tell each
    /// other they had caught up, and write ahead of the space's history.
    #[cfg(feature = "data")]
    pub(crate) fn block_list_caught_up(&mut self, changed: bool) {
        let Some(space) = self.personal_space_ready() else {
            return;
        };
        if !self.holds_block_list(&space) {
            debug!("This device's copy of the block list is not the space's list yet");
            return;
        }
        let first = !self.device_link.record.blocks_merged;
        if first {
            self.device_link.record.blocks_merged = true;
            self.persist_personal_space();
        }
        if first || changed {
            self.reconcile_synced_blocks();
        }
    }

    /// This device removed `device` from the personal space: drop its entry
    /// from the device list, so a later member is not shown a name for an
    /// address that is gone. Only the remover does it, so one removal costs
    /// one edit, not one per device.
    #[cfg(feature = "data")]
    pub(crate) fn forget_listed_device(&mut self, device: &str) {
        let Some(space) = self.personal_space_ready() else {
            return;
        };
        let device = device.to_string();
        let result = self
            .with_engine_doc(&space, DEVICES_DOC, false, |doc| {
                doc.map_delete(NAMES, &device)?;
                doc.map_delete(ACTIVE, &device)
            })
            .and_then(|()| self.data_flush(&space, DEVICES_DOC));
        if let Err(e) = result {
            warn!(error = %e, "Could not drop an unlinked device from the device list");
        }
    }

    /// The user blocked or unblocked someone on this device: share it with
    /// their other devices.
    ///
    /// The merge works it out: a block here that the list lacks and never
    /// held is shared, an unblock here of one the list still holds and held
    /// before is shared. Nothing is written until this device's copy of the
    /// list holds the space's history, and a share that fails is left for
    /// the next merge, since `synced_blocks` keeps saying what the list held.
    #[cfg(feature = "data")]
    pub(crate) fn share_block_change(&mut self) {
        self.reconcile_synced_blocks();
    }

    // ========================================================================
    // INTERNALS
    // ========================================================================

    /// The personal space, when this device has one and the data layer can
    /// read and write its documents.
    #[cfg(feature = "data")]
    fn personal_space_ready(&self) -> Option<String> {
        if !self.config.data.enabled || self.data_storage().is_none() {
            return None;
        }
        self.personal_space_id()
    }

    /// Writes this device's entry in the device list: its name, and now as
    /// its last activity.
    #[cfg(feature = "data")]
    fn publish_this_device(&mut self) {
        let Some(space) = self.personal_space_ready() else {
            return;
        };
        let local = self.local_id.clone();
        let name = self.device_link.record.device_name.clone();
        let now = now_ms();
        let result = self
            .with_engine_doc(&space, DEVICES_DOC, true, |doc| {
                match &name {
                    Some(name) => doc.map_set(
                        NAMES,
                        &local,
                        DataValue::Text {
                            value: name.clone(),
                        },
                    )?,
                    None => doc.map_delete(NAMES, &local)?,
                }
                doc.map_set(ACTIVE, &local, DataValue::Int { value: now })
            })
            .and_then(|()| self.data_flush(&space, DEVICES_DOC));
        if let Err(e) = result {
            warn!(error = %e, "Could not write this device's entry in the device list");
        }
    }

    /// Writes this device's entry again when a change from another device
    /// left it wrong: another device renamed it, or the device that once
    /// unlinked it removed the entry and that removal reached this copy.
    ///
    /// An entry written before this device caught up with the space is
    /// ordered before the space's older changes, so a removal made while it
    /// was unlinked wins over it. And a write of the value a copy already
    /// holds adds nothing, so the next start would not put it back either.
    /// Written again after the change applied, it is ordered after it.
    #[cfg(feature = "data")]
    fn repair_own_entry(&mut self, space: &str) {
        let local = self.local_id.clone();
        let (listed_name, last_active) = self.listed_device(space, &local);
        if listed_name != self.device_link.record.device_name || last_active.is_none() {
            debug!("Putting this device's entry in the device list back");
            self.publish_this_device();
        }
    }

    /// What the device list says about `address`, or nothing when it says
    /// nothing or cannot be read.
    #[cfg(feature = "data")]
    fn listed_device(&mut self, space: &str, address: &str) -> (Option<String>, Option<i64>) {
        if self.personal_space_ready().is_none() || !self.data_holds_doc(space, DEVICES_DOC) {
            return (None, None);
        }
        let entry = self.read_doc(space, DEVICES_DOC, |doc| {
            Ok((doc.map_get(NAMES, address)?, doc.map_get(ACTIVE, address)?))
        });
        match entry {
            Ok((name, active)) => (
                match name {
                    // Another device wrote it, so it is judged by the rule
                    // this device's own names are: a name over the bound or
                    // carrying characters that make it display as another
                    // is not shown.
                    Some(DataValue::Text { value }) => {
                        let trimmed = value.trim();
                        (!trimmed.is_empty() && device_name_fault(trimmed).is_none())
                            .then(|| trimmed.to_string())
                    }
                    _ => None,
                },
                match active {
                    Some(DataValue::Int { value }) => Some(value),
                    _ => None,
                },
            ),
            Err(e) => {
                debug!(error = %e, "Could not read the device list");
                (None, None)
            }
        }
    }

    /// The keys of `collection` in one of the engine's documents. A
    /// document this device does not hold yet has none.
    #[cfg(feature = "data")]
    fn read_engine_map_keys(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
    ) -> Result<BTreeSet<String>> {
        if !self.data_holds_doc(space, doc) {
            return Ok(BTreeSet::new());
        }
        self.read_doc(space, doc, |document| {
            Ok(document.map_keys(collection)?.into_iter().collect())
        })
    }

    /// Whether this device's copy of the block list is the space's list: it
    /// holds the [`META`] entry the list's creator wrote first.
    ///
    /// Holding the document is not enough. A version offer naming a document
    /// this device lacks creates it empty before its contents arrive, and an
    /// empty copy read as the list unblocks every address in
    /// `synced_blocks`. Every write to the list comes after the marker in its
    /// history, so a copy without it holds nothing of the space's.
    #[cfg(feature = "data")]
    pub(crate) fn holds_block_list(&mut self, space: &str) -> bool {
        if !self.data_holds_doc(space, BLOCKS_DOC) {
            return false;
        }
        self.read_doc(space, BLOCKS_DOC, |doc| doc.map_get(META, "version"))
            .map(|marker| marker.is_some())
            .unwrap_or(false)
    }

    /// Whether this device may merge with the space's block list now: its
    /// copy holds the space's history.
    ///
    /// The list's rule is last writer wins, ordered by the history each
    /// copy has seen. A write made before this device caught up is ordered
    /// before the space's older changes, so a block shared on joining would
    /// lose to an unblock another device made long ago, and the merge would
    /// then read the block's absence as an unblock. A copy that is missing,
    /// or empty because only an offer created it, says nothing at all: read
    /// as empty, it would unblock everything this device last saw the list
    /// hold.
    ///
    /// The only member is caught up by definition. When its copy is not the
    /// list, it makes it one (whatever it last saw belonged to a copy no
    /// other device can have changed since), so a joining device has a list
    /// to catch up with.
    #[cfg(feature = "data")]
    fn block_list_ready(&mut self, space: &str) -> bool {
        let listed = self.holds_block_list(space);
        if listed && self.device_link.record.blocks_merged {
            return true;
        }
        let local = self.local_id.clone();
        let only_member = self
            .group_roster(space)
            .map(|roster| roster.iter().all(|member| *member == local))
            .unwrap_or(false);
        if !only_member {
            debug!("Waiting to catch up with the space's block list before merging");
            return false;
        }
        if !listed {
            let created = self
                .with_engine_doc(space, BLOCKS_DOC, true, |doc| {
                    doc.map_set(META, "version", DataValue::Int { value: 1 })
                })
                .and_then(|()| self.data_flush(space, BLOCKS_DOC));
            if let Err(e) = created {
                warn!(error = %e, "Could not create the shared block list");
                return false;
            }
            // The copy holds nothing this device agreed on: every write to the
            // list follows the marker, so one without it holds no writes.
            self.device_link.record.synced_blocks.clear();
        }
        self.device_link.record.blocks_merged = true;
        self.persist_personal_space();
        true
    }

    /// Brings this device's block list and the space's into agreement.
    ///
    /// A three-way merge against `synced_blocks`, the last state both sides
    /// agreed on, for every address on which they disagree now:
    ///
    /// | In the list | Here | Agreed before | Means | Done |
    /// |---|---|---|---|---|
    /// | yes | no | no | another device blocked it | block here |
    /// | yes | no | yes | unblocked here, not shared yet | delete it from the list |
    /// | no | yes | yes | another device unblocked it | unblock here |
    /// | no | yes | no | blocked here, not shared yet | add it to the list |
    ///
    /// Without the agreed state the rows pair up and cannot be told apart:
    /// a merge either undoes every block made here before linking, or never
    /// lets an unblock made elsewhere take effect. Afterwards `synced_blocks`
    /// holds each address both sides now agree on; one they still disagree
    /// on, because a write or a block failed, keeps what it held, so the
    /// next merge tries the same row again.
    ///
    /// What another device decided is applied here without being shared
    /// back, and the record is written once, so a first merge with a long
    /// list costs one pass, not one per address.
    #[cfg(feature = "data")]
    pub(crate) fn reconcile_synced_blocks(&mut self) {
        let Some(space) = self.personal_space_ready() else {
            return;
        };
        if !self.block_list_ready(&space) {
            return;
        }
        let listed = match self.read_engine_map_keys(&space, BLOCKS_DOC, BLOCKED) {
            // A key that is not an address is something another device
            // wrote that no block could ever have produced: ignored, not
            // retried every merge.
            Ok(keys) => keys
                .into_iter()
                .filter(|key| offline_protocol_core::UserId::new(key).is_ok())
                .collect::<BTreeSet<String>>(),
            Err(e) => {
                warn!(error = %e, "Could not read the shared block list");
                return;
            }
        };
        let agreed: BTreeSet<String> = self
            .device_link
            .record
            .synced_blocks
            .iter()
            .cloned()
            .collect();
        let here: BTreeSet<String> = self.blocked_users.iter().cloned().collect();
        // Read once: the list is never what decides who is a linked device,
        // so neither this device nor one on the roster is blocked through it
        // or shared into it.
        let mut own: BTreeSet<String> = self
            .group_roster(&space)
            .unwrap_or_default()
            .into_iter()
            .collect();
        own.insert(self.local_id.clone());

        let mut block_here = Vec::new();
        let mut unblock_here = Vec::new();
        let mut share_block = Vec::new();
        let mut share_unblock = Vec::new();
        for address in listed.symmetric_difference(&here) {
            if own.contains(address) {
                continue;
            }
            match (listed.contains(address), agreed.contains(address)) {
                (true, false) => block_here.push(address.clone()),
                (true, true) => share_unblock.push(address.clone()),
                (false, true) => unblock_here.push(address.clone()),
                (false, false) => share_block.push(address.clone()),
            }
        }

        let mut refused = 0usize;
        for address in &block_here {
            if self.block_user_here(address).is_err() {
                refused += 1;
            }
        }
        for address in &unblock_here {
            if self.unblock_user_here(address).is_err() {
                refused += 1;
            }
        }
        if refused > 0 {
            // One line, not one per address: a list another device filled
            // past this device's limit would otherwise log thousands.
            warn!(
                refused,
                "Could not apply some blocks or unblocks from the user's other devices"
            );
        }

        let mut list_now = listed;
        if !share_block.is_empty() || !share_unblock.is_empty() {
            let result = self
                .with_engine_doc(&space, BLOCKS_DOC, !share_block.is_empty(), |doc| {
                    for address in &share_block {
                        doc.map_set(BLOCKED, address, DataValue::Bool { value: true })?;
                    }
                    for address in &share_unblock {
                        doc.map_delete(BLOCKED, address)?;
                    }
                    Ok(())
                })
                .and_then(|()| self.data_flush(&space, BLOCKS_DOC));
            match result {
                Ok(()) => {
                    list_now.extend(share_block);
                    for address in &share_unblock {
                        list_now.remove(address);
                    }
                }
                Err(e) => warn!(error = %e, "Could not share this device's block list changes"),
            }
        }

        let here_now: BTreeSet<String> = self.blocked_users.iter().cloned().collect();
        let synced: Vec<String> = list_now
            .union(&here_now)
            .chain(agreed.iter())
            .filter(|address| {
                let in_list = list_now.contains(*address);
                if in_list == here_now.contains(*address) {
                    in_list
                } else {
                    agreed.contains(*address)
                }
            })
            .cloned()
            .collect::<BTreeSet<String>>()
            .into_iter()
            .collect();
        if synced != self.device_link.record.synced_blocks {
            self.device_link.record.synced_blocks = synced;
            self.persist_personal_space();
        }
    }
}
