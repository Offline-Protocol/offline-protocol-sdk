//! Moving an identity to another device as a sealed blob.
//!
//! Invariant: the identity key crosses this module's boundary only sealed
//! under a key the caller holds. The export is an AEAD ciphertext, and the
//! import opens one into a store that has no identity. Nothing here returns
//! the private key in the clear, and nothing here replaces a key a store
//! already holds.
//!
//! What this does not do is make two devices one. The identity key is also
//! the MLS signature key, and MLS state (sessions, groups, key packages) is
//! not in the blob: the device that imports starts with the address and
//! nothing else, and the device that exported must stop using it
//! ([ADR 0044](../../../docs/adr/0044-an-identity-moves-it-is-never-copied.md)).

use crate::error::{Error, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use offline_protocol_mls::{MlsManager, MlsStorage};
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use std::sync::Arc;
use zeroize::Zeroizing;

/// First bytes of every export, so a blob is recognisable before any key is
/// tried against it.
const MAGIC: &[u8; 4] = b"OPID";
/// The only layout there is. A reader refuses any other value: a future
/// layout is not something this build can open safely by guessing.
const VERSION: u8 = 1;
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = MAGIC.len() + 1;
/// Ed25519: a 32-byte private seed and a 32-byte public key.
const KEY_HALF_LEN: usize = 32;
/// The length a wrapping key must have.
pub const IDENTITY_WRAPPING_KEY_LEN: usize = 32;
/// Separates this use of the caller's key from any other use of the same
/// bytes: the sealing key is derived, never the caller's key itself.
const KEY_LABEL: &[u8] = b"offline-protocol/identity-export/v1";

fn sealing_cipher(wrapping_key: &[u8]) -> Result<XChaCha20Poly1305> {
    if wrapping_key.len() != IDENTITY_WRAPPING_KEY_LEN {
        return Err(Error::InvalidArgument(format!(
            "wrapping key must be {IDENTITY_WRAPPING_KEY_LEN} bytes, got {}",
            wrapping_key.len()
        )));
    }
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(wrapping_key)
        .map_err(|_| Error::InvalidArgument("wrapping key rejected".to_string()))?;
    mac.update(KEY_LABEL);
    let derived = Zeroizing::new(mac.finalize().into_bytes());
    Ok(XChaCha20Poly1305::new(Key::from_slice(derived.as_slice())))
}

/// Seals the identity key held in `storage` under `wrapping_key`.
///
/// The blob is `"OPID" || version || nonce(24) || ciphertext`, where the
/// header is authenticated and the plaintext is the private and public
/// halves. `wrapping_key` is 32 bytes of key material, not a passphrase:
/// nothing here stretches it, so a guessable key is a guessable identity.
///
/// `InvalidState` when the store holds no identity: an export never mints.
pub fn export_identity(storage: &Arc<dyn MlsStorage>, wrapping_key: &[u8]) -> Result<Vec<u8>> {
    let cipher = sealing_cipher(wrapping_key)?;
    let Some((private, public)) = MlsManager::identity_key_material(storage)? else {
        return Err(Error::InvalidState(
            "this store holds no identity to export".to_string(),
        ));
    };
    if private.len() != KEY_HALF_LEN || public.len() != KEY_HALF_LEN {
        return Err(Error::InvalidState(
            "the stored identity key is not an Ed25519 key pair".to_string(),
        ));
    }
    let mut plaintext = Zeroizing::new(Vec::with_capacity(2 * KEY_HALF_LEN));
    plaintext.extend_from_slice(&private);
    plaintext.extend_from_slice(&public);

    let mut blob = Vec::with_capacity(HEADER_LEN + NONCE_LEN + 2 * KEY_HALF_LEN + 16);
    blob.extend_from_slice(MAGIC);
    blob.push(VERSION);
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_slice(),
                aad: &blob[..HEADER_LEN],
            },
        )
        .map_err(|_| Error::Other("sealing the identity export failed".to_string()))?;
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

/// An identity taken out of an export and not yet written anywhere: the two
/// key halves, held until a store is there to receive them.
pub struct OpenedIdentity {
    key_pair: Zeroizing<Vec<u8>>,
    address: String,
}

impl OpenedIdentity {
    /// The address the device will have once this identity is installed.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Writes the identity into `storage`, which must hold none, or already
    /// hold this one.
    ///
    /// Invariant: an install never replaces a key. `InvalidState`, with
    /// nothing written, when the store holds a different identity: a new key
    /// under existing sessions and groups is a device that can decrypt none
    /// of them. A store that already holds this same identity is left as it
    /// is, so an install interrupted after its write can be repeated.
    pub fn install(&self, storage: &Arc<dyn MlsStorage>) -> Result<()> {
        let (private, public) = self.key_pair.split_at(KEY_HALF_LEN);
        if MlsManager::install_identity(storage, private, public)?.is_some() {
            return Ok(());
        }
        match MlsManager::identity_key_material(storage)? {
            Some((_, existing)) if existing == public => Ok(()),
            _ => Err(Error::InvalidState(
                "this store already holds a different identity; an import never replaces one"
                    .to_string(),
            )),
        }
    }
}

impl std::fmt::Debug for OpenedIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedIdentity")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

/// Opens `blob` under `wrapping_key`, checks that it holds one working key
/// pair, and returns it without writing anything.
///
/// `InvalidArgument` for a blob that is not an export, is a layout this
/// build does not know, does not open under this key, or holds halves that
/// are not one key pair. A wrong key and a damaged blob are deliberately one
/// answer.
pub fn open_identity_export(blob: &[u8], wrapping_key: &[u8]) -> Result<OpenedIdentity> {
    let cipher = sealing_cipher(wrapping_key)?;
    if blob.len() < HEADER_LEN + NONCE_LEN || &blob[..MAGIC.len()] != MAGIC {
        return Err(Error::InvalidArgument("not an identity export".to_string()));
    }
    if blob[MAGIC.len()] != VERSION {
        return Err(Error::InvalidArgument(format!(
            "identity export version {} is not supported by this build",
            blob[MAGIC.len()]
        )));
    }
    let (header, rest) = blob.split_at(HEADER_LEN);
    let (nonce, ciphertext) = rest.split_at(NONCE_LEN);
    let key_pair = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: header,
                },
            )
            .map_err(|_| {
                Error::InvalidArgument(
                    "the identity export does not open under this key".to_string(),
                )
            })?,
    );
    if key_pair.len() != 2 * KEY_HALF_LEN {
        return Err(Error::InvalidArgument(
            "the identity export holds no key pair".to_string(),
        ));
    }
    let (private, public) = key_pair.split_at(KEY_HALF_LEN);
    let address = MlsManager::check_identity_key_pair(private, public)
        .map_err(|_| {
            Error::InvalidArgument("the identity export holds no working key pair".to_string())
        })?
        .to_string();
    Ok(OpenedIdentity { key_pair, address })
}

/// Opens `blob` under `wrapping_key` and installs the identity it holds into
/// `storage`, returning the address the device will have.
///
/// [`open_identity_export`] followed by [`OpenedIdentity::install`], with
/// the errors of both. It runs before MLS is initialised over that store,
/// which is the only moment a store has no identity.
pub fn import_identity(
    storage: &Arc<dyn MlsStorage>,
    blob: &[u8],
    wrapping_key: &[u8],
) -> Result<String> {
    let opened = open_identity_export(blob, wrapping_key)?;
    opened.install(storage)?;
    Ok(opened.address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mls::InMemoryStorage;

    const KEY: [u8; 32] = [7; 32];

    fn store() -> Arc<dyn MlsStorage> {
        Arc::new(InMemoryStorage::new())
    }

    fn store_with_identity() -> (Arc<dyn MlsStorage>, String) {
        let storage = store();
        let (_, address) = MlsManager::load_or_create_identity(&storage).unwrap();
        (storage, address.to_string())
    }

    /// The point of the feature: the new device has the old device's
    /// address, and can prove it, because it signs with the same key.
    #[test]
    fn an_imported_identity_is_the_same_address_and_signs_as_it() {
        let (old, address) = store_with_identity();
        let blob = export_identity(&old, &KEY).unwrap();

        let new = store();
        assert_eq!(import_identity(&new, &blob, &KEY).unwrap(), address);

        // Bootstrapping over the new store finds the imported key instead of
        // minting one, and the manager accepts it as that address's.
        let (keys, bootstrapped) = MlsManager::load_or_create_identity(&new).unwrap();
        assert_eq!(bootstrapped.to_string(), address);
        let manager = MlsManager::new(&address, new.clone()).unwrap();
        let signature = manager.sign_data(b"hello").unwrap();
        assert!(MlsManager::verify_signature(keys.public(), b"hello", &signature).unwrap());
    }

    /// An import never replaces a key: the store keeps its own identity and
    /// the call says why.
    #[test]
    fn an_import_into_a_store_with_an_identity_writes_nothing() {
        let (old, _) = store_with_identity();
        let blob = export_identity(&old, &KEY).unwrap();
        let (occupied, own_address) = store_with_identity();

        assert!(matches!(
            import_identity(&occupied, &blob, &KEY),
            Err(Error::InvalidState(_))
        ));
        let (_, still) = MlsManager::load_or_create_identity(&occupied).unwrap();
        assert_eq!(still.to_string(), own_address);
    }

    /// An install interrupted after its write can be repeated: the store
    /// already holding this same identity is success, not a refusal.
    #[test]
    fn importing_the_identity_a_store_already_holds_changes_nothing() {
        let (old, address) = store_with_identity();
        let blob = export_identity(&old, &KEY).unwrap();
        let new = store();
        import_identity(&new, &blob, &KEY).unwrap();
        assert_eq!(import_identity(&new, &blob, &KEY).unwrap(), address);
        assert_eq!(import_identity(&old, &blob, &KEY).unwrap(), address);
    }

    /// The private key is not in the blob in the clear, and two exports of
    /// one key differ, so a blob is not a fingerprint of the identity.
    #[test]
    fn the_export_is_sealed_and_never_repeats() {
        let (old, _) = store_with_identity();
        let (private, public) = MlsManager::identity_key_material(&old).unwrap().unwrap();
        let first = export_identity(&old, &KEY).unwrap();
        let second = export_identity(&old, &KEY).unwrap();

        assert_ne!(first, second);
        for blob in [&first, &second] {
            assert_eq!(&blob[..4], b"OPID");
            assert!(!blob.windows(32).any(|window| window == private.as_slice()));
            assert!(!blob.windows(32).any(|window| window == public.as_slice()));
        }
    }

    /// Every way a blob can be wrong is refused, and none of them leaves a
    /// key behind: a refused import must not turn into a fresh identity on
    /// the next launch by having half-written one.
    #[test]
    fn a_blob_that_is_wrong_is_refused_and_leaves_the_store_empty() {
        let (old, _) = store_with_identity();
        let blob = export_identity(&old, &KEY).unwrap();

        let mut flipped = blob.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let mut other_version = blob.clone();
        other_version[4] = 2;
        let mut other_magic = blob.clone();
        other_magic[0] = b'X';
        let wrong: Vec<(&str, Vec<u8>, Vec<u8>)> = vec![
            ("wrong key", blob.clone(), vec![8; 32]),
            ("tampered ciphertext", flipped, KEY.to_vec()),
            ("unknown version", other_version, KEY.to_vec()),
            ("not an export", other_magic, KEY.to_vec()),
            ("truncated", blob[..20].to_vec(), KEY.to_vec()),
            ("empty", Vec::new(), KEY.to_vec()),
            ("short key", blob.clone(), vec![7; 16]),
        ];
        for (name, blob, key) in wrong {
            let target = store();
            assert!(
                matches!(
                    import_identity(&target, &blob, &key),
                    Err(Error::InvalidArgument(_))
                ),
                "{name}"
            );
            assert!(
                MlsManager::identity_key_material(&target)
                    .unwrap()
                    .is_none(),
                "{name} left a key behind"
            );
        }
    }

    /// An export never mints: asking an empty store for its identity is an
    /// error, and the store is still empty afterwards.
    #[test]
    fn an_export_from_an_empty_store_mints_nothing() {
        let empty = store();
        assert!(matches!(
            export_identity(&empty, &KEY),
            Err(Error::InvalidState(_))
        ));
        assert!(MlsManager::identity_key_material(&empty).unwrap().is_none());
    }

    /// A pair whose halves do not belong together is refused before it is
    /// written: it would be an address the device cannot sign for.
    #[test]
    fn mismatched_key_halves_are_refused() {
        let (first, _) = store_with_identity();
        let (second, _) = store_with_identity();
        let (private, _) = MlsManager::identity_key_material(&first).unwrap().unwrap();
        let (_, other_public) = MlsManager::identity_key_material(&second).unwrap().unwrap();

        let target = store();
        assert!(MlsManager::install_identity(&target, &private, &other_public).is_err());
        assert!(MlsManager::identity_key_material(&target)
            .unwrap()
            .is_none());
    }
}
