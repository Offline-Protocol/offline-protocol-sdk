//! Keeps the records a loaded group is made of, so that a message does not
//! read all of them back from the application's storage.
//!
//! Every message loads its group afresh. That is what makes a failed write
//! harmless, because the next message starts from what storage holds. It also
//! cost thirteen reads through the application's storage each time, and twelve
//! of those records change only with the group's membership or keys.
//!
//! So the twelve are kept here as the bytes storage returned, under two rules.
//!
//! - **The ratchet is never kept.** It is read from storage for every message.
//!   Sealing from a remembered ratchet that another writer had moved would use
//!   a message key twice.
//! - **What is kept lasts only while storage agrees.** The marker and the
//!   ratchet are read first. Any message or commit by another holder of the
//!   store (a second instance, an iOS app extension) moves the ratchet, and a
//!   commit writes the marker last of all. If either is not what this cache
//!   last saw, everything kept for the group is dropped.
//!
//! A write drops the old copy before it reaches storage and keeps the new one
//! only once storage has accepted it, so a failure leaves nothing to be wrong.

use crate::storage::{MlsStorage, StorageResult};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use zeroize::Zeroizing;

/// The record every sealed or opened message moves.
pub(crate) const RATCHET: &str = "message_secrets";

/// The records kept. All are keyed by group id alone.
const KEPT: [&str; 11] = [
    "tree",
    "queued_proposals",
    "group_context",
    "interim_transcript_hash",
    "confirmation_tag",
    "group_epoch_secrets",
    "own_leaf_index",
    "resumption_psk_store",
    "mls_join_config",
    "own_leaf_nodes",
    "openmls_group_state",
];

/// Most bytes kept across all groups. A large group's tree runs to megabytes,
/// so a count of groups would bound nothing.
const MAX_BYTES: usize = 4 * 1024 * 1024;

type Bytes = Zeroizing<Vec<u8>>;

#[derive(Default)]
struct Group {
    /// The marker last read, or empty before the first read.
    marker: Vec<u8>,
    /// The digest of the ratchet last read, or last written with success.
    ratchet: [u8; 32],
    /// The ratchet [`GroupCache::begin_load`] read, until that load takes it.
    in_hand: Option<Bytes>,
    /// `None` is a record storage does not have, which is worth knowing too.
    records: HashMap<&'static str, Option<Bytes>>,
    last_used: u64,
}

impl Group {
    fn size(&self) -> usize {
        let records = self.records.values().flatten();
        records.map(|bytes| bytes.len()).sum()
    }
}

#[derive(Default)]
struct Groups {
    by_key: HashMap<String, Group>,
    clock: u64,
}

impl Groups {
    /// Drops the groups used longest ago until the rest fit.
    fn trim(&mut self) {
        let mut total: usize = self.by_key.values().map(Group::size).sum();
        while total > MAX_BYTES {
            let oldest = self.by_key.iter().min_by_key(|(_, group)| group.last_used);
            let Some(key) = oldest.map(|(key, _)| key.clone()) else {
                return;
            };
            total -= self.by_key.remove(&key).map_or(0, |group| group.size());
        }
    }
}

/// See the module documentation. `key` is the storage key id of a group.
#[derive(Default)]
pub(crate) struct GroupCache {
    /// Held across the storage call, so that a slow read cannot put back a
    /// record that a write has since replaced.
    groups: Mutex<Groups>,
}

impl GroupCache {
    /// A panic in the application's storage cannot leave a wrong copy here,
    /// since a write drops the old one first, so the lock is usable after it.
    fn groups(&self) -> MutexGuard<'_, Groups> {
        self.groups.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Call before loading the group whose marker storage just returned.
    /// Reads the ratchet and drops what is kept if either has changed.
    pub(crate) fn begin_load(
        &self,
        storage: &dyn MlsStorage,
        key: &str,
        marker: &[u8],
    ) -> StorageResult<()> {
        let mut groups = self.groups();
        let Some(ratchet) = storage.load(RATCHET, key)?.map(Zeroizing::new) else {
            groups.by_key.remove(key);
            return Ok(());
        };
        let digest: [u8; 32] = Sha256::digest(&*ratchet).into();

        groups.clock += 1;
        let clock = groups.clock;
        let group = groups.by_key.entry(key.to_string()).or_default();
        if group.marker != marker || group.ratchet != digest {
            *group = Group {
                marker: marker.to_vec(),
                ratchet: digest,
                ..Group::default()
            };
        }
        group.in_hand = Some(ratchet);
        group.last_used = clock;
        Ok(())
    }

    /// Call once the load is over, so that a load which stopped early does not
    /// leave the ratchet in memory.
    pub(crate) fn end_load(&self, key: &str) {
        if let Some(group) = self.groups().by_key.get_mut(key) {
            group.in_hand = None;
        }
    }

    /// Whether anything is kept for a group.
    #[cfg(test)]
    pub(crate) fn keeps(&self, key: &str) -> bool {
        self.groups().by_key.contains_key(key)
    }

    /// Whether a ratchet is in memory for any group.
    #[cfg(test)]
    pub(crate) fn holds_a_ratchet(&self) -> bool {
        self.groups().by_key.values().any(|g| g.in_hand.is_some())
    }

    /// Drops everything kept for a group.
    pub(crate) fn forget(&self, key: &str) {
        self.groups().by_key.remove(key);
    }

    pub(crate) fn load(
        &self,
        storage: &dyn MlsStorage,
        label: &str,
        key: &str,
    ) -> StorageResult<Option<Bytes>> {
        let Some(label) = known(label) else {
            return Ok(storage.load(label, key)?.map(Zeroizing::new));
        };
        let mut groups = self.groups();
        let Some(group) = groups.by_key.get_mut(key) else {
            return Ok(storage.load(label, key)?.map(Zeroizing::new));
        };
        if label == RATCHET {
            return match group.in_hand.take() {
                Some(ratchet) => Ok(Some(ratchet)),
                None => Ok(storage.load(label, key)?.map(Zeroizing::new)),
            };
        }
        if let Some(record) = group.records.get(label) {
            return Ok(record.clone());
        }
        let record = storage.load(label, key)?.map(Zeroizing::new);
        group.records.insert(label, record.clone());
        groups.trim();
        Ok(record)
    }

    pub(crate) fn store(
        &self,
        storage: &dyn MlsStorage,
        label: &str,
        key: &str,
        data: Bytes,
    ) -> StorageResult<()> {
        self.write(label, key, Some(data), |data| {
            storage.store(label, key, data.unwrap_or_default())
        })
    }

    pub(crate) fn delete(
        &self,
        storage: &dyn MlsStorage,
        label: &str,
        key: &str,
    ) -> StorageResult<()> {
        self.write(label, key, None, |_| storage.delete(label, key))
    }

    fn write(
        &self,
        label: &str,
        key: &str,
        data: Option<Bytes>,
        write: impl FnOnce(Option<&[u8]>) -> StorageResult<()>,
    ) -> StorageResult<()> {
        let bytes = data.as_ref().map(|data| data.as_slice());
        let Some(label) = known(label) else {
            return write(bytes);
        };
        let mut groups = self.groups();
        let Some(group) = groups.by_key.get_mut(key) else {
            return write(bytes);
        };
        if label == RATCHET {
            group.in_hand = None;
            write(bytes)?;
            group.ratchet = Sha256::digest(bytes.unwrap_or_default()).into();
        } else {
            group.records.remove(label);
            write(bytes)?;
            group.records.insert(label, data);
            groups.trim();
        }
        Ok(())
    }
}

/// The label as this module holds it, or `None` for a record it leaves alone.
fn known(label: &str) -> Option<&'static str> {
    let mut labels = KEPT.into_iter().chain([RATCHET]);
    labels.find(|known| *known == label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{InMemoryStorage, StorageError};

    fn filled(cache: &GroupCache, storage: &InMemoryStorage, key: &str, size: usize) {
        storage.store(RATCHET, key, b"r").unwrap();
        storage.store("tree", key, &vec![1; size]).unwrap();
        cache.begin_load(storage, key, b"m").unwrap();
        cache.load(storage, "tree", key).unwrap();
    }

    /// A gateway serves hundreds of peers and a group's tree can be large, so
    /// what is kept has a ceiling, and the group in use is the last to go.
    #[test]
    fn what_is_kept_is_bounded_and_the_oldest_group_goes_first() {
        let (cache, storage) = (GroupCache::default(), InMemoryStorage::new());
        for key in ["a", "b", "c", "d"] {
            filled(&cache, &storage, key, MAX_BYTES / 4);
        }
        assert_eq!(cache.groups().by_key.len(), 4);
        cache.begin_load(&storage, "a", b"m").unwrap();
        filled(&cache, &storage, "e", 1);
        let mut kept: Vec<_> = cache.groups().by_key.keys().cloned().collect();
        kept.sort();
        assert_eq!(kept, ["a", "c", "d", "e"]);

        filled(&cache, &storage, "huge", MAX_BYTES + 1);
        let total: usize = cache.groups().by_key.values().map(Group::size).sum();
        assert!(total <= MAX_BYTES);
        let tree = cache.load(&storage, "tree", "huge").unwrap().unwrap();
        assert_eq!(tree.len(), MAX_BYTES + 1);
    }

    /// A store that reports a failure may have written all the same. Neither
    /// the old record nor the new one can be trusted, so storage is asked.
    #[test]
    fn a_failed_write_is_settled_by_reading_storage() {
        struct WritesThenFails(InMemoryStorage);
        impl MlsStorage for WritesThenFails {
            fn store(&self, kind: &str, id: &str, data: &[u8]) -> StorageResult<()> {
                self.0.store(kind, id, data)?;
                Err(StorageError::StoreFailed("late".to_string()))
            }
            fn load(&self, kind: &str, id: &str) -> StorageResult<Option<Vec<u8>>> {
                self.0.load(kind, id)
            }
            fn delete(&self, kind: &str, id: &str) -> StorageResult<()> {
                self.0.delete(kind, id)?;
                Err(StorageError::DeleteFailed("late".to_string()))
            }
            fn list_keys(&self, kind: &str) -> StorageResult<Vec<String>> {
                self.0.list_keys(kind)
            }
        }
        let cache = GroupCache::default();
        let storage = WritesThenFails(InMemoryStorage::new());
        filled(&cache, &storage.0, "a", 1);

        let new = Zeroizing::new(vec![2]);
        assert!(cache.store(&storage, "tree", "a", new).is_err());
        let tree = cache.load(&storage, "tree", "a").unwrap();
        assert_eq!(tree.as_deref(), Some(&vec![2]));

        assert!(cache.delete(&storage, "tree", "a").is_err());
        assert!(cache.load(&storage, "tree", "a").unwrap().is_none());
    }

    /// The ratchet holds the keys of messages to come. It is in memory for the
    /// length of one load and no longer.
    #[test]
    fn the_ratchet_is_handed_to_one_load_and_not_kept() {
        let (cache, storage) = (GroupCache::default(), InMemoryStorage::new());
        filled(&cache, &storage, "a", 1);
        assert!(cache.groups().by_key["a"].in_hand.is_some());
        cache.load(&storage, RATCHET, "a").unwrap();
        assert!(cache.groups().by_key["a"].in_hand.is_none());

        cache.begin_load(&storage, "a", b"m").unwrap();
        cache.end_load("a");
        assert!(cache.groups().by_key["a"].in_hand.is_none());
        assert!(!cache.groups().by_key["a"].records.contains_key(RATCHET));
    }
}
