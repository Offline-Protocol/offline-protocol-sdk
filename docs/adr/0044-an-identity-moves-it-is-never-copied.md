# 0044. An identity moves to a new device as a sealed blob, and is never copied

**Status:** Proposed

## Context

An identity is one Ed25519 key. Its hash is the device's `off1` address
([Identity](../spec/identity.md)), and the same key is the signature key of
every MLS leaf the device holds. The key lives in the secure store and
nothing could take it out: a person who replaced their phone became a new
address, and every contact had to connect to them again.

[ADR 0042](0042-a-personal-space-links-one-users-devices.md) already rejected
the obvious answer, one identity copied to every device, and that rejection
stands: MLS forbids two leaves with one signature key in a group, two devices
answering as one address fork every 1:1 session, and a lost device could not
be removed. Linking is how one person runs several devices.

A move is a different case. One device stops, another continues as the same
address. It already happens without the SDK's help: an iOS reinstall keeps
the Keychain, so the application comes back with its key and none of its MLS
state, and the 1:1 recovery path
([session lifecycle](../state-machines/session-lifecycle.md)) rebuilds each
session when a contact next writes. What was missing was a way to do the same
across two phones, and a way that does not put a private key in the
application's hands in the clear.

## Decision

1. **The identity leaves a device only as a sealed blob.**
   `export_identity(wrapping_key)` returns
   `"OPID" || version || nonce(24) || ciphertext`, XChaCha20-Poly1305 under a
   key derived from the caller's 32-byte wrapping key, with the header
   authenticated. The private key never crosses the API in the clear, and the
   application never has to handle it.

2. **The blob is the identity and nothing else.** No session, group, key
   package, message or document is in it. MLS state cannot be copied and stay
   correct: two holders of one ratchet state decrypt each other's messages
   out from under each other. The new device starts with the address and
   rebuilds everything else.

3. **An import only ever fills an empty store.** `import_identity` is called
   before MLS is initialised and is installed by that initialisation. A store
   that already holds another identity is refused, with nothing written, and
   the instance keeps refusing: it never replaces a key and never falls back
   to minting one. A store that already holds the same identity is left as it
   is, so an interrupted import can be repeated.

4. **One identity, one live device.** The exporting device must stop using
   the identity once the other has it. The SDK cannot enforce that from
   inside one device, so it is the application's obligation, and the
   supported sequence is: export, carry the blob, import and start on the new
   device, then `destroy()` and `wipeAllPersistedState()` on the old one.

5. **The wrapping key is key material, not a passphrase.** The SDK does not
   stretch it. An application that starts from something a person types
   derives the 32 bytes with a password KDF of its own choosing, and one that
   uses a platform backup or a device-to-device channel uses a random key.

## Consequences

- A person keeps their address across a phone change, and contacts do not
  reconnect. Each 1:1 session is rebuilt the first time either side writes:
  the new device holds no session, says so, and the contact answers with a
  fresh one. Messages a contact sent to the old session before that are not
  readable on the new device.
- **Groups do not heal.** The new device holds no group state, and a group
  still lists the old device's leaf under the same signature key, so it
  cannot simply be added again. Until a rejoin path exists, an admin removes
  the address and adds it back, which works because the removal takes the
  old leaf with it. A rejoin that needs no admin (a leaf replaced in one
  commit, or an external commit) is the next step and is not decided here.
- The personal space ([ADR 0042](0042-a-personal-space-links-one-users-devices.md))
  is a group, so it does not come across either, and the old device's member
  is still in it. The moved device is linked again in two steps: any other
  linked device removes the address with `unlink_device`, then issues a code.
  A code alone works only from the device that admitted the old one. Every
  other device refuses it as `already_linked`, because it cannot tell a
  member that moved away from one that works
  ([linking again](../spec/device-linking.md#linking-again)). The device that
  created the space was admitted by nobody, so for it the removal is always
  needed.
- If the old device keeps running, both answer as one address and each
  tears down the session the other builds. Nothing is disclosed that the key
  holder could not already read, but delivery to that address becomes
  unreliable until one of them stops. Detecting it (a device that sees its
  own address active elsewhere) is not built yet.
- The blob is as sensitive as the device: whoever holds it and its wrapping
  key is the user, permanently, since an address cannot be rotated
  ([threat model R38](../security/threat-model.md#r38-an-identity-export-is-the-identity)).

## What would undo this

- Putting MLS state in the blob. It reads as "a better restore" and produces
  two holders of one ratchet.
- Letting an import overwrite, or letting a failed import fall through to a
  fresh identity. The first strands every session and group under a key they
  were not made with; the second silently starts the device as someone else.
- Returning the raw key "for flexibility". Every application would then own
  a key-wrapping scheme, and one mistake in any of them is a stolen identity
  that cannot be revoked.
- Treating the wrapping key as a passphrase without saying so. Thirty-two
  bytes of `"hunter2"` padded with zeros opens to anyone who finds the blob.
