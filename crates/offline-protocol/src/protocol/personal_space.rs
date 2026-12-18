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
    /// a control character; an error when the name cannot be stored here.
    pub fn set_device_name(&mut self, name: Option<String>) -> Result<()> {
        let name = name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        if let Some(name) = &name {
            if name.len() > MAX_DEVICE_NAME_BYTES {
                return Err(Error::InvalidArgument(format!(
                    "a device name is at most {MAX_DEVICE_NAME_BYTES} bytes"
                )));
            }
            if name.chars().any(char::is_control) {
                return Err(Error::InvalidArgument(
                    "a device name holds no control characters".to_string(),
                ));
            }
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
    /// reconcile the block list. Called at start, on creating a space and
    /// on joining one.
    #[cfg(feature = "data")]
    pub(crate) fn refresh_personal_space_docs(&mut self) {
        if self.personal_space_ready().is_none() {
            return;
        }
        self.publish_this_device();
        self.reconcile_synced_blocks();
    }

    /// A change from another device applied to `doc` in `space`.
    #[cfg(feature = "data")]
    pub(crate) fn personal_space_doc_applied(&mut self, space: &str, doc: &str) {
        if !self.is_personal_space(space) {
            return;
        }
        match doc {
            DEVICES_DOC => self.emit_event(Event::linked_devices_changed(space.to_string())),
            BLOCKS_DOC => self.reconcile_synced_blocks(),
            _ => {}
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

    /// The user blocked (`blocked`) or unblocked `user_id` on this device:
    /// share it with their other devices. A no-op when the block list
    /// already agrees, which is also what keeps a block that arrived from
    /// the list from being written back to it.
    #[cfg(feature = "data")]
    pub(crate) fn share_block_change(&mut self, user_id: &str, blocked: bool) {
        let Some(space) = self.personal_space_ready() else {
            return;
        };
        // A block on one of the user's own devices stays on this device.
        // Sharing it would have every device refuse the one that is theirs,
        // and the list is never what decides who is a linked device.
        if self.is_linked_device(user_id) {
            return;
        }
        let user = user_id.to_string();
        let listed = match self.read_engine_map_keys(&space, BLOCKS_DOC, BLOCKED) {
            Ok(keys) => keys.contains(&user),
            Err(e) => {
                warn!(error = %e, "Could not read the shared block list");
                return;
            }
        };
        if listed != blocked {
            let result = self
                .with_engine_doc(&space, BLOCKS_DOC, blocked, |doc| {
                    if blocked {
                        doc.map_set(BLOCKED, &user, DataValue::Bool { value: true })
                    } else {
                        doc.map_delete(BLOCKED, &user)
                    }
                })
                .and_then(|()| self.data_flush(&space, BLOCKS_DOC));
            if let Err(e) = result {
                warn!(error = %e, "Could not share a block change with the user's devices");
                return;
            }
        }
        let synced = &mut self.device_link.record.synced_blocks;
        match (blocked, synced.binary_search(&user)) {
            (true, Err(at)) => synced.insert(at, user),
            (false, Ok(at)) => {
                synced.remove(at);
            }
            _ => return,
        }
        self.persist_personal_space();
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
                    Some(DataValue::Text { value }) => Some(value),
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

    /// Brings this device's block list and the space's into agreement.
    ///
    /// A three-way merge against `synced_blocks`, what the list held when
    /// this device last looked:
    ///
    /// | In the list | Here | Held before | Means | Done |
    /// |---|---|---|---|---|
    /// | yes | no | any | another device blocked it | block here |
    /// | no | yes | yes | another device unblocked it | unblock here |
    /// | no | yes | no | a block not shared yet | add it to the list |
    ///
    /// A two-way merge cannot tell the last two rows apart: it either
    /// unblocks every block made here before the device was linked, or
    /// never lets an unblock made elsewhere take effect.
    #[cfg(feature = "data")]
    pub(crate) fn reconcile_synced_blocks(&mut self) {
        let Some(space) = self.personal_space_ready() else {
            return;
        };
        let listed = match self.read_engine_map_keys(&space, BLOCKS_DOC, BLOCKED) {
            Ok(keys) => keys,
            Err(e) => {
                warn!(error = %e, "Could not read the shared block list");
                return;
            }
        };
        let held_before: BTreeSet<String> = self
            .device_link
            .record
            .synced_blocks
            .iter()
            .cloned()
            .collect();
        let local: BTreeSet<String> = self.blocked_users.iter().cloned().collect();

        let mut to_block = Vec::new();
        for address in listed.difference(&local) {
            // Never one of the user's own devices, and never this one: the
            // list is not what decides who is a linked device.
            if *address == self.local_id || self.is_linked_device(address) {
                continue;
            }
            to_block.push(address.clone());
        }
        let mut to_unblock = Vec::new();
        let mut to_share = Vec::new();
        for address in local.difference(&listed) {
            if held_before.contains(address) {
                to_unblock.push(address.clone());
            } else if !self.is_linked_device(address) {
                to_share.push(address.clone());
            }
        }

        for address in &to_block {
            if let Err(e) = self.block_user(address) {
                warn!(error = %e, "Could not apply a block from the user's other devices");
            }
        }
        for address in &to_unblock {
            if let Err(e) = self.unblock_user(address) {
                warn!(error = %e, "Could not apply an unblock from the user's other devices");
            }
        }
        if !to_share.is_empty() {
            let result = self
                .with_engine_doc(&space, BLOCKS_DOC, true, |doc| {
                    for address in &to_share {
                        doc.map_set(BLOCKED, address, DataValue::Bool { value: true })?;
                    }
                    Ok(())
                })
                .and_then(|()| self.data_flush(&space, BLOCKS_DOC));
            if let Err(e) = result {
                // Left out of `synced_blocks`, so the next reconcile shares
                // them again rather than reading their absence as an unblock.
                warn!(error = %e, "Could not share this device's blocks");
                to_share.clear();
            }
        }

        let mut synced: Vec<String> = listed.into_iter().chain(to_share).collect();
        synced.sort();
        synced.dedup();
        if synced != self.device_link.record.synced_blocks {
            self.device_link.record.synced_blocks = synced;
            self.persist_personal_space();
        }
    }
}
