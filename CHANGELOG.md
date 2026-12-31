# Changelog

All notable changes to the Offline Protocol SDK are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). This changelog covers
everything after the **v0.7.1** release.

This file holds unreleased changes and the current release. Older releases are
archived by series under [docs/changelog/](docs/changelog/); see the
[archive index](docs/changelog/README.md).

Questions about a release, or about upgrading to one? Ask in the
[developer Discord](https://discord.gg/9TQGrxaPJk).

## [Unreleased]

### Changed

- **A service discovery query is sent once.** `discoverServices` used to send
  a stored, acknowledged message to every peer met in the last half hour, and
  resent each one to those who had left. An app that asked every 8 seconds
  held 53 and 73 of them on two phones, and a message between the two waited
  3 min 40 s behind them. A query now goes once to the neighbours in reach,
  which pass it on as before, and nothing is kept. An answer is still
  acknowledged and resent, for 60 seconds. Two things follow: a lost query is
  recovered by asking again, and one asked with nobody in reach is not sent
  later, so ask when a neighbour appears. Discovery frames an earlier release
  left in the outbox are dropped at the first launch.
  A query sent through a relay expires after those 60 seconds, a peer the relay
  refuses is not asked through it again for 10 minutes or until it is heard
  from, and an answer to a question not asked in the last 60 seconds is ignored.
  See [service discovery](docs/service-discovery.md#gossip-based-discovery).
- **The Python HTTP front announces a provider once.** `GET /browse/<service>`
  no longer sends a new `added` event when only `hops` changed.

### Fixed

- **`service_discovered.hop_count` counts the devices in between.** It was 0
  for a provider past a device that passed the query on, because each one
  sends the query as a frame of its own. The provider works the number out, so
  a provider on 0.36.0 or earlier still reports 0.
- **A service request to a provider past a relay starts a secure session**, as
  a message does. The first request still travels signed and readable, and the
  next is sealed. Before, neither side ever sent a key package, so every
  request and answer between them stayed readable to the devices that carried
  them.

### Documentation

- **React Native 0.89 needs NDK 28.2 on Android.** With NDK 27 the app builds
  and dies at launch, unable to load `libfbjni.so`. The SDK sets no NDK
  version; the [integration guide](docs/react-native-integration.md#12-installation)
  and [troubleshooting](docs/troubleshooting.md#the-android-app-dies-at-launch-libfbjniso)
  now say which one to set.

## [0.36.0] — 2026-12-24

> **One person's devices link to each other.** A device shows a one-time code,
> another takes it, and the two share documents, a device list with names and
> one block list. It needs no server.
>
> **Real-time links between two devices on one network**, for pointers, game
> input and other traffic that is worthless late. A link opens through the
> encrypted session and keeps nothing.
>
> **A message can expire or be taken back.** An application sets the time
> after which a message is not worth delivering, or cancels one that is still
> undelivered. A copy that has already left the device is not recalled, and
> the expiry travels in the clear and unsigned.
>
> **A person keeps their address on a new phone.** The identity key moves as a
> sealed blob, and the private key never crosses the API in the clear.
>
> **Breaking: a custom `MlsStorageProvider` stores raw bytes.** Swift, Kotlin
> and Java refuse to compile until two signatures change. Ruby, and Python that
> calls `initialize_mls` itself, fail when they run.
>
> Upgrading from 0.35.x: read
> [§36](docs/UPGRADING.md#36-mlsstorageprovider-passes-key-material-as-raw-bytes-v0360)
> and
> [§37](docs/UPGRADING.md#37-behaviour-that-changes-without-a-compile-error-v0360).

### Added

- **A device can hide from nearby scanners.** `setBleVisibility('hidden')`
  on React Native and Flutter, or `transports.ble.visibility: 'hidden'` in
  the configuration, stops Bluetooth advertising on iOS and Android. A
  device that has never linked to a hidden one cannot discover it or connect
  to it. The hidden device still scans and dials the devices it finds, so it
  reaches every visible peer and relays for the ones it is linked to;
  existing links stay up; two hidden devices never find each other. Every
  path that starts advertising passes one check, so a link change, an
  adapter recovery or a rebuilt Bluetooth manager does not put the device
  back on air, and the mode holds for the life of the process. It hides the
  radio and not the account: the peers a hidden device dials learn its
  address, and relayed frames still name their sender (threat model R40).
  Showing a device to a chosen list of peers only is not in this release.
- **A message can carry an expiry.** `SendMessageOptions.expires_at_ms`
  (`expiresAtMs` on `sendMessage` in React Native, Flutter and the browser)
  is the time after which a message is not worth delivering. Once it passes,
  the sending device never sends the message again: it leaves the outbox, the
  retry queue and the queue of messages waiting for a session, in memory and
  in storage,
  across a restart, and `message_failed` reports it with reason
  `"Message expired"`. The time travels on the frame as the reserved
  `__expires` metadata key, and a recipient on this release drops a frame
  that arrives late, or that expires while it waits to be decrypted, without
  showing or acknowledging it. The stamp is cleartext and unsigned, so
  relays can read when a message expires and can change it; a recipient on an older release
  shows the message whenever it arrives; and a copy a relay already holds
  is not recalled. 1:1 text sends only for now: group and media sends take
  no expiry. **Java:** the positional `new SendMessageOptions(…)` takes a
  trailing `Long expiresAtMs`; pass `null`.
- **An identity can move to a new device.** `export_identity(wrapping_key)`
  seals the identity key under 32 bytes the application supplies, and
  `import_identity(blob, wrapping_key)`, called before MLS is initialized,
  makes a fresh install start as that address (`exportIdentity` and
  `importIdentity` on React Native and Flutter). A person who replaces their
  phone keeps their address, and contacts do not connect again. The private
  key never crosses the API in the clear. The blob is the identity and
  nothing else: each 1:1 session is rebuilt when either side next writes,
  and a group is rejoined by an admin removing the address and adding it
  again. A personal space is rejoined the same way: unlink the address on
  another linked device, then link with a code. An import only fills an empty
  store and never replaces a key, and an iPhone that ran the application
  before is not empty until it is wiped, because iOS keeps the Keychain. One
  identity runs on one device, so erase the old one once the new one has
  started. The wrapping key is key material, not a passphrase
  ([ADR 0044](docs/adr/0044-an-identity-moves-it-is-never-copied.md),
  threat model R38). The local API refuses both calls.
- **An undelivered message can be taken back.**
  `cancel_outgoing_message(message_id)` (`cancelOutgoingMessage` on React
  Native, Flutter and the browser) removes a message from everything on this
  device that would send it again, in memory and in storage: the outbox, the retry
  queue, the pending-ACK tracker, the queue of messages waiting for a
  session, which holds plaintext, and each transport's own send queue. It
  returns whether the device was still
  holding it. Until now an undelivered message stayed queued for up to seven
  days with no way to withdraw it. A copy that has already left is not
  recalled: a relay's mailbox, a device carrying it across the mesh, or a
  delivery the recipient has not acknowledged yet. If such a copy arrives,
  `message_delivered` still reports it, for the last 256 messages cancelled
  since the engine was created. A connection request and a file transfer keep
  their own cancel calls, and this one refuses them.
- **A connection request can carry application hints.**
  `send_connection_request_with_metadata` takes a `metadata` string of at
  most 1024 bytes and the recipient's `connection_request_received` event
  hands it over untouched; on React Native it is `metadata` on
  `sendConnectionRequest`. For the small typed facts an application wants
  before it shows a request, such as "opened your invite link", which had
  been hidden inside the first message. It travels in plaintext like the
  first message, so relays can read it, and a recipient on an older build
  receives the request without it. `Event::ConnectionRequestReceived` gains
  the field, which is a source change for Rust code that builds or
  destructures the variant.
- **Erase everything the SDK holds, for every account**:
  `wipeAllPersistedState()` on React Native and Flutter, and
  `OfflineProtocolReferenceStorage.wipeAll` on the native packages. A store's
  name is a hash of the label and the profile, so `wipePersistedState` can
  only erase an account it is told about; this goes by what is on the device,
  and takes profiles the application no longer has a record of. It also
  clears the Bluetooth manager's `UserDefaults` records on iOS, and the
  notification wording and hosted fast-link group on Android, so an
  application no longer removes them by key names that are the SDK's to
  change. `initializeMls` on the native reference storage takes
  `adoptLegacyStore`, for an account that must not claim the identity an
  earlier release left in the pre-namespace store.
- **Real-time links between two devices on one network**, for pointers, game
  input and other traffic that is worthless late
  ([ADR 0040](docs/adr/0040-a-real-time-link-keeps-nothing.md)). A *latest*
  value may be dropped and a newer one replaces it, and a *reliable* message
  always arrives, in order. Nothing on a link is stored or waits for the
  message engine. A link opens through the peers' encrypted session and
  accepts only the certificate exchanged there. A link measures its network
  and follows it, so that values become fewer on a slow or lossy one and not
  late. ADR 0040 gives what it measured and the slowest network it is for.
  - **Every binding** has the `realtime_*` calls, for an application that owns
    the UDP socket. A library built without the `webrtc-direct` feature
    refuses them.
  - **Python** has `RealtimeChannel`, which owns the socket too. On one Mac,
    125 values a second arrived in 1.4 ms at the median and 4 ms at worst. No
    radio was involved.
  - **A new event**, `realtime_link_offered`, so a `switch` that must be
    exhaustive needs a case. Text beginning with `__REALTIME__` is now refused
    like the other reserved prefixes.

- **Linked devices know each other: names, one block list, and trust**
  ([ADR 0043](docs/adr/0043-a-personal-space-shares-what-the-engine-knows.md),
  [spec](docs/spec/device-linking.md#what-the-space-carries-for-the-engine)).
  On top of device linking below:
  - **A device list with names.** `set_device_name(name)` sets what this
    device calls itself (at most 64 UTF-8 bytes, kept across restarts, may be
    set before linking), and `linked_devices()` returns every device in the
    space with `address`, `name`, `last_active_ms` and `this_device`. A name
    holds no control or bidirectional formatting characters, and one another
    device wrote is held to the same rule before it is shown. A new
    event, `linked_devices_changed`, fires when another device's entry
    arrives, so a `switch` that must be exhaustive needs a case.
  - **One block list.** A block on one device reaches the user's other
    devices, and so does an unblock, including one made while they were
    apart. Blocks made before linking are shared both ways, and a joining
    device shares nothing until it has caught up with the space's list, so a
    block it brings is never lost to an older unblock there. A block on one
    of the user's own devices stays on the device that made it.
  - **Own devices are not strangers.** Linked devices exchange key packages
    even with `auto_key_exchange` off, so they can open the session a fast
    link or a real-time link needs. A fast link one of them starts is taken
    without `accept_unrequested`, and `realtime_link_offered` gains
    `linked_device`.
  - **Breaking for an application that already used the personal space:**
    document names starting with `_op.` are the engine's there, and writing,
    deleting or removing one returns `InvalidArgument`.
  - Who is linked is still read from MLS, never from these documents, so a
    linked device cannot make a stranger one of the user's devices. A stolen
    device that is still linked can now unblock people everywhere
    ([R37](docs/security/threat-model.md#r37-a-device-link-code-admits-whoever-presents-it-first));
    unlinking it ends that.
  - A device unlinked and linked again within 30 seconds now catches up with
    the space: the version offers on joining a group and on adding a member
    were suppressed by the per-peer offer window, so it saw nothing that
    changed while it was out until someone edited or it restarted.
  - Every binding has both calls: the UniFFI bindings, the C API, C#, the
    local API (in the `device_linking` group), React Native
    (`linkedDevices()`, `setDeviceName(name)`), the browser (the same two on
    `OfflineNode`) and Flutter through `MeshSdk`.

- **One user's devices can share documents: device linking**
  ([ADR 0042](docs/adr/0042-a-personal-space-links-one-users-devices.md),
  [spec](docs/spec/device-linking.md)). A device creates its *personal
  space*, an MLS group that holds only the user's own devices, with
  `create_personal_space()`, and shows a one-time code from
  `create_device_link_code(ttl_secs)` as a QR code or text. The new device
  passes it to `link_device_with_code(code)` and joins the space;
  `personal_space_id()` is then a `DataStore` space on both, and survives a
  restart. `list_linked_devices()` lists the devices, and
  `unlink_device(address)` removes one (naming the device itself leaves).
  Three events report it: `device_linked`, `device_unlinked` and
  `device_link_refused`, whose `reason` is a token and never a secret. A code
  expires (600 s by default, 30 to 3600 s), admits one device, and is revoked
  by a restart of the device that issued it; whoever presents it first is
  admitted
  ([R37](docs/security/threat-model.md#r37-a-device-link-code-admits-whoever-presents-it-first)),
  so issue one only when the user asks and never log it. Every linked device
  can link and unlink others. The personal space is the one group space
  swept for documents at start-up. Known limits: snapshots over 32 KiB and
  attachments over 1 MiB do not replicate in it (as in any group space),
  message history is not shared between devices, a device holding a personal
  space must leave it before joining another, the relay (when relay grouping
  is on) learns which addresses are one user's devices. Every binding
  exposes it: the UniFFI bindings (Swift, Kotlin, Python, Ruby, Java), the C
  API and C# as above; React Native as `createPersonalSpace()`,
  `personalSpaceId()`, `createDeviceLinkCode(ttlSecs?)`,
  `linkDeviceWithCode(code)`, `listLinkedDevices()` and
  `unlinkDevice(address)`, rejecting with `InvalidArgument`, `InvalidState`
  or `SendFailed` where the core gives one; the browser as the same six on
  `OfflineNode` (`createDeviceLinkCode({ ttlSecs })`), where a reload or a
  closed tab revokes the codes the page issued and a node in memory should
  not be linked
  ([web bridge W18](docs/bridges/web.md#w18-a-personal-space-is-the-engines-and-its-codes-end-with-the-worker));
  and Flutter through its method channel (`MeshSdk`). A device
  waiting on an issuer that never answers takes a space of its own with
  `create_personal_space()`, which abandons the attempt, and a device whose
  Welcome never arrived, or whose admission failed after the issuer added
  it, links again with a new code. The local API exposes the six methods,
  and an operator withholds all of them from an application id with the
  new `device_linking` method group. The connection
  request and the group Welcome each gain one optional field, and the
  removal notice gains the removal's epoch; an older build reads them as an
  ordinary request, an ordinary invite and an ordinary notice, and admits
  nobody.

### Changed

- **A removal older than this device's membership is ignored, in every
  group.** A removal notice or a Remove commit naming this device, at an
  epoch before the Welcome that last joined it, is about a membership it has
  since been added back after, and no longer tears the group down. A member
  that was removed and kept committing on its own view still hears its
  removal, because the gate is the epoch it joined at, not its current one.
  For the personal space, `invite_to_group` and `set_member_role` return
  `PermissionDenied`: a device joins it only with a link code, and every
  device in it stays an admin.

- **An encrypted message writes one MLS record on each device, not two.**
  Sealing or opening a message also rewrote the group's marker, a record
  that says the group exists and holds its epoch, which a message does not
  change. It is now written once per launch and when the epoch moves. The
  ratchet is still saved for every message before the frame is sent or the
  text is delivered. The wire format, the stored records and the API are
  unchanged.
- **An encrypted message reads two MLS records from storage, not thirteen.**
  The other eleven change only with a group's members or keys, so they are
  kept in memory while storage still agrees with them
  ([ADR 0041](docs/adr/0041-a-groups-records-are-kept-while-storage-agrees.md)).
  The ratchet is still read and saved for every message.
- **The built-in file stores save a record with one full disk flush on macOS,
  not two.** The first only had to put the bytes on the disk ahead of the
  rename, so it is now a barrier. The full flush after the rename still makes
  both durable before the write is acknowledged, and what is stored is the
  same. Other platforms are unchanged.
- **Breaking for an application with its own `MlsStorageProvider`: key
  material crosses as raw bytes.** `store` receives and `load` returns
  `ByteArray` in Kotlin, `Data` in Swift, `byte[]` in Java, `bytes` in Python
  and a binary `String` in Ruby, as `ProtocolStateStorageProvider` already
  does. Before, they were a list with an element for each byte. Swift, Kotlin
  and Java refuse to compile until the two signatures change. Python's
  `ProtocolManager` still takes a `load` that returns a list. Ruby, and Python
  code that calls `initialize_mls` itself, do not check, and a list fails
  inside the engine, so change `load` before you upgrade. The C callbacks, C#, React Native,
  Flutter and the built-in stores need no change, and what is stored is the
  same.

### Fixed

- **On Windows, a Python host's closing message could be lost.** A
  `RealtimeChannel` or WebRTC Direct listener that closed just as another
  datagram was going out, such as a heartbeat, dropped the one that tells the
  peer. The peer then learned the channel had ended only after 3 seconds of
  silence, so `on_ended`, where an application releases held keys, ran late.
  asyncio's default loop on Windows discards what is still queued when a UDP
  socket is closed; the socket now closes once it has been sent. Linux and
  macOS were not affected.
- **A wipe after `destroy()` could be followed by a write.** The engine wrote
  its last batched records when the native object was freed, which the
  runtime did whenever the last call in flight on another thread returned,
  up to a second after `destroy()` resolved. An application that erased its
  storage in that window found a 36-byte Lamport clock record written back
  into the account directory. `destroy()` on React Native and Flutter now
  flushes those records, stops telemetry and closes the engine's stores
  before it resolves, and a write after that is refused before it reaches
  storage. Every binding has the call that does it, `close_stores()`, for a
  host that owns its own teardown: after `stop()`, before the engine is
  released. `close_file_stores()` now flushes the clock, the Nostr watermark
  and the dedup set as well as document edits, which it used to leave to a
  drop that ran after the stores had closed.

## Archived releases

Releases before the current one are archived by minor series. Each file carries
its own release table.

| Series | Releases |
|--------|----------|
| [0.35.x](docs/changelog/0.35.md) | 0.35.1, 0.35.0 |
| [0.34.x](docs/changelog/0.34.md) | 0.34.0 |
| [0.33.x](docs/changelog/0.33.md) | 0.33.0 |
| [0.32.x](docs/changelog/0.32.md) | 0.32.0 |
| [0.31.x](docs/changelog/0.31.md) | 0.31.0 |
| [0.30.x](docs/changelog/0.30.md) | 0.30.0 |
| [0.29.x](docs/changelog/0.29.md) | 0.29.0 |
| [0.28.x](docs/changelog/0.28.md) | 0.28.0 |
| [0.27.x](docs/changelog/0.27.md) | 0.27.0 |
| [0.26.x](docs/changelog/0.26.md) | 0.26.0 |
| [0.25.x](docs/changelog/0.25.md) | 0.25.0 |
| [0.24.x](docs/changelog/0.24.md) | 0.24.1, 0.24.0 |
| [0.23.x](docs/changelog/0.23.md) | 0.23.0 |
| [0.22.x](docs/changelog/0.22.md) | 0.22.0 |
| [0.21.x](docs/changelog/0.21.md) | 0.21.0 |
| [0.20.x](docs/changelog/0.20.md) | 0.20.1, 0.20.0 |
| [0.19.x](docs/changelog/0.19.md) | 0.19.0 |
| [0.18.x](docs/changelog/0.18.md) | 0.18.3, 0.18.2, 0.18.1, 0.18.0 |
| [0.17.x](docs/changelog/0.17.md) | 0.17.0 |
| [0.16.x](docs/changelog/0.16.md) | 0.16.6, 0.16.5, 0.16.4, 0.16.3, 0.16.2, 0.16.1, 0.16.0 |
| [0.15.x](docs/changelog/0.15.md) | 0.15.0 |
| [0.14.x](docs/changelog/0.14.md) | 0.14.0 |
| [0.13.x](docs/changelog/0.13.md) | 0.13.1, 0.13.0 |
| [0.12.x](docs/changelog/0.12.md) | 0.12.0 |
| [0.11.x](docs/changelog/0.11.md) | 0.11.1, 0.11.0 |
| [0.10.x](docs/changelog/0.10.md) | 0.10.0 |
| [0.9.x](docs/changelog/0.9.md) | 0.9.4, 0.9.3, 0.9.2, 0.9.1, 0.9.0 |
| [0.8.x](docs/changelog/0.8.md) | 0.8.0 |
