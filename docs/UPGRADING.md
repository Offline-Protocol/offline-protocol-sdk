# Upgrading

Everything an application team has to change to move off `v0.16.x` and onto the
current `v0.36.x` line.

> **New integrator?** You probably do not need this file yet. Use the
> [integrator map](integrator-map.md) to pick a platform and a quick start.
> Return here when you change the SDK version in an existing app.

---

## Start here: version and surface index

Use this table to **limit** what you read. The sections below are complete;
most upgrades only need a subset plus the version-tagged sections in the
introduction (v0.20.0, v0.21.0, …).

**Current SDK line documented here:** `v0.36.x` (see [CHANGELOG](../CHANGELOG.md)).

### By where you are today

| You are on… | Goal | Read (in order) | Skip unless noted |
|-------------|------|-----------------|-------------------|
| **No SDK yet** | Integrate fresh | [integrator-map.md](integrator-map.md), platform guide in that map | This file |
| **`v0.16.x` or earlier** | Reach `v0.36.x` | [§0](#0-before-you-ship-downgrade-is-not-a-rollback), [§1–§13](#1-initialize_mls-now-takes-two-storage-providers) (including §11.1–§11.3 and §12.1), then §14–§37 | Nothing |
| **`v0.17.x`–`v0.19.x`** | Reach `v0.36.x` | [§0](#0-before-you-ship-downgrade-is-not-a-rollback), then every section tagged above your version: [Logging out and switching accounts](#logging-out-and-switching-accounts) in §10 (`v0.18.2`), §1.10 and §1.11 (`v0.19.0`), §11.1 (`v0.20.1`), §11.2 (`v0.21.0`), §11.3 (`v0.22.0`), §12.1 (`v0.20.0`, React Native iOS), §14–§37 | The rest of §1–§13 (the `v0.17.0` storage split) |
| **`v0.20.x`–`v0.22.x`** | Reach `v0.36.x` | [§0](#0-before-you-ship-downgrade-is-not-a-rollback), then every section tagged above your version: §11.1 (`v0.20.1`), §11.2 (`v0.21.0`), §11.3 (`v0.22.0`), §14 (`v0.21.0`), §15–§37 | §1–§13 apart from those; §12.1 (`v0.20.0`) |
| **`v0.23.x`–`v0.26.x`** | Reach `v0.36.x` | [§0](#0-before-you-ship-downgrade-is-not-a-rollback), then every section tagged above your version: §17 (`v0.24.0`), §18 (`v0.24.1`), §19 (`v0.25.0`), §20 and §21 (`v0.26.0`), §22–§37 | §1–§16 |
| **`v0.27.x`–`v0.35.x`** | Reach `v0.36.x` | [§0](#0-before-you-ship-downgrade-is-not-a-rollback), then every section tagged above your version: §26 (`v0.28.0`), §27 (`v0.29.0`), §28 (`v0.30.0`), §29 (`v0.31.0`), §30 (`v0.32.0`), §31 (`v0.33.0`), [§32](#32-behaviour-that-changes-without-a-compile-error-v0340) (`v0.34.0`), [§33](#33-the-mesh-appid-is-now-applabel-v0350), [§34](#34-ephemeral-sends-in-the-native-bindings-v0350) [§35](#35-behaviour-that-changes-without-a-compile-error-v0350) (`v0.35.0`), [§36](#36-mlsstorageprovider-passes-key-material-as-raw-bytes-v0360) and [§37](#37-behaviour-that-changes-without-a-compile-error-v0360) (`v0.36.0`) | §1–§25 |
| **`v0.36.x`** | Patch bump within series | [CHANGELOG](../CHANGELOG.md) `[Unreleased]` and the matching subsection in §37 only if the release note points here | Rest of this file |

In a range row, skip any listed section tagged at or below your exact version:
on `v0.24.1`, for example, §17 and §18 are already behind you. The tags:

| Version | Sections |
|---------|----------|
| `v0.18.2` | [§10, Logging out and switching accounts](#logging-out-and-switching-accounts) (`wipePersistedState`, labelled inline) |
| `v0.19.0` | [§1.10](#110-the-inbound-plaintext-gate-no-longer-reads-session_states), [§1.11](#111-key-packages-are-checked-against-the-peers-identity) (tagged in the section's first line) |
| `v0.20.0` | [§12.1](#121-react-native-ios-delete-your-manual-pod-meshsdk-line-v0200) |
| `v0.20.1` | [§11.1](#111-messagedecryptionfailed-is-advisory-not-terminal-v0201) |
| `v0.21.0` | [§11.2](#112-secure_session_failed-no-longer-implies-the-session-is-gone-v0210), [§14](#14-your-identity-is-derived-not-chosen-v0210) |
| `v0.22.0` | [§11.3](#113-relay_promoted-and-relay_demoted-can-now-actually-fire-v0220) |
| `v0.23.0` | [§15](#15-the-learned-route-api-is-gone-v0230), [§16](#16-replicated-documents-are-available-11-and-in-groups-v0230) |
| `v0.24.0` | [§17](#17-two-refusals-that-are-new-and-one-rotation-you-now-owe-v0240) |
| `v0.24.1` | [§18](#18-settings-you-already-pass-start-applying-on-ios-v0241) |
| `v0.25.0` | [§19](#19-the-reticulum-transports-inert-configuration-is-gone-v0250) |
| `v0.26.0` | [§20](#20-the-sdk-uploads-its-own-telemetry-v0260), [§21](#21-delivery-state-survives-a-restart-and-two-defaults-grow-v0260) |
| `v0.27.0` | [§22](#22-documents-can-be-removed-from-every-replica-v0270), [§23](#23-a-space-can-replicate-in-part-v0270), [§24](#24-attachment-bytes-inside-a-group-v0270), [§25](#25-behaviour-that-changes-without-a-compile-error-v0270) |
| `v0.28.0` | [§26](#26-behaviour-that-changes-without-a-compile-error-v0280) |
| `v0.29.0` | [§27](#27-behaviour-that-changes-without-a-compile-error-v0290) |
| `v0.30.0` | [§28](#28-behaviour-that-changes-without-a-compile-error-v0300) |
| `v0.31.0` | [§29](#29-behaviour-that-changes-without-a-compile-error-v0310) |
| `v0.32.0` | [§30](#30-behaviour-that-changes-without-a-compile-error-v0320) |
| `v0.33.0` | [§31](#31-behaviour-that-changes-without-a-compile-error-v0330) |
| `v0.34.0` | [§32](#32-behaviour-that-changes-without-a-compile-error-v0340) |
| `v0.35.0` | [§33](#33-the-mesh-appid-is-now-applabel-v0350), [§34](#34-ephemeral-sends-in-the-native-bindings-v0350), [§35](#35-behaviour-that-changes-without-a-compile-error-v0350) |
| `v0.36.0` | [§36](#36-mlsstorageprovider-passes-key-material-as-raw-bytes-v0360), [§37](#37-behaviour-that-changes-without-a-compile-error-v0360) |

Every other part of sections 1–13 covers the `v0.17.0` storage split, apart
from paragraphs labelled inline with a later release, and §13 is the test
checklist.

### By platform (same target `v0.36.x`)

| Surface | Always check | Usually check on jump | Rare |
|---------|--------------|----------------------|------|
| **React Native** | [§8](#8-react-native-bridge-fallbacks-now-match-the-sdk-defaults), [§11](#11-events-you-must-now-handle), [§12](#12-build-and-packaging), [§12.1](#121-react-native-ios-delete-your-manual-pod-meshsdk-line-v0200) (iOS), [§13](#13-upgrade-test-checklist) | §14 identity, §16 data layer, §20 telemetry, §25–§37 behaviour | §1–§7 if never on pre-0.17 |
| **Native Swift / Kotlin** | [§1](#1-initialize_mls-now-takes-two-storage-providers), [§2](#2-protocol-state-values-are-bytes-not-an-element-wise-sequence) (custom storage), [§14](#14-your-identity-is-derived-not-chosen-v0210), [§12](#12-build-and-packaging) ([§12.3](#123-native-ios-bump-the-swift-package-not-a-hand-built-xcframework) for Swift package apps) | §11 events, version-tagged iOS/Android behaviour in §18, §25–§37 | RN-only §8–§9; hand-built XCFramework §12.2 |
| **Python** | [python-distribution.md](python-distribution.md) (wheel tag vs glibc), [§1](#1-initialize_mls-now-takes-two-storage-providers) (`state_root`), [§14](#14-your-identity-is-derived-not-chosen-v0210) | §16 data layer, §25–§37 behaviour | RN-only §8–§9; mobile-only §12.1 |
| **Rust app on crates** | [This release at a glance](#this-release-at-a-glance) Rust column, §15 API removals, §19 Reticulum crate | §25–§37 exhaustive `Event` / config field matches | Binding-only packaging |
| **C / C# / Java** | [desktop-java-csharp-distribution.md](desktop-java-csharp-distribution.md) (release natives), [§12](#12-build-and-packaging), [§14](#14-your-identity-is-derived-not-chosen-v0210) | Same as native for storage if you implement providers | RN sections |
| **Web** | [bridges/web.md](bridges/web.md), §25–§37 behaviour that touches workers/events | §14 identity model | Mobile-only §12.1 |

### One-page checklist after code changes

[§13 Upgrade test checklist](#13-upgrade-test-checklist) (all platforms).

---

The breaking changes all landed in the **storage-split release**, `v0.17.0` —
`initialize_mls` changes shape, three config updaters become fallible, and
several previously-accepted inputs are now rejected at the boundary. Sections
1–12 below cover that release and are the ones that can stop your build.

Since `v0.17.0` fourteen releases can break a build. `v0.20.0` enables iOS
autolinking, so a manual `pod 'MeshSdk'` line left in your `Podfile` now fails
`pod install` — React Native on iOS only; it is a one-line deletion, and
[§12.1](#121-react-native-ios-delete-your-manual-pod-meshsdk-line-v0200) has the
full list of Podfile leftovers to remove, and the same release is what makes iOS
**simulator** builds link correctly. `v0.21.0` is breaking on **every** surface:
`ProtocolConfig.userId` is replaced by `profile`, and the device's identity on
the wire becomes a self-certifying `off1…` address derived from an identity key
it mints for itself. [§14](#14-your-identity-is-derived-not-chosen-v0210) is the
migration guide — read it before bumping, because there is deliberately no
in-place migration of existing sessions. `v0.23.0` breaks every binding once
more, in the one place nothing was reading: the learned-route API is deleted,
eight methods and four types that wrote into a table the delivery path never
consulted, along with `ProtocolConfig.path`.
[§15](#15-the-learned-route-api-is-gone-v0230) lists them; delete the calls,
because there is nothing to replace them with. `v0.24.0` breaks nothing and
still needs reading before you deploy it: a key package claiming more than 90
days is now refused, a control frame is judged against the device's clock, and
rotating a session for post-compromise security became something your
application schedules rather than something that happens on its own.
[§17](#17-two-refusals-that-are-new-and-one-rotation-you-now-owe-v0240) covers
all three. `v0.25.0` is narrow: it breaks the
`offline-protocol-transport` **crate** only, where `ReticulumConfig` and
everything built around it is deleted and `ReticulumTransport::new` is the one
constructor left
([§19](#19-the-reticulum-transports-inert-configuration-is-gone-v0250)). No
binding surface goes with it, though a TypeScript application that exhaustively
`switch`es on `PresenceSource` or `SecurityWarningCode` gets a compile error
from that release, because both unions widen, by one member and two
respectively. `v0.26.0` is breaking on **every** binding again, in one area:
the telemetry sink API is gone, and the SDK uploads its own telemetry once
`enableTelemetry` is given a portal key.
[§20](#20-the-sdk-uploads-its-own-telemetry-v0260) is the migration table,
and it is short: the replacement is one call with two strings. `v0.27.0`
breaks two things, both narrow: the `offline-protocol-transport` crate drops
`WIFI_DIRECT_MAX_PAYLOAD_SIZE`, and Python's `BlePeripheral` drops its
`identity_json` argument
([§25](#25-behaviour-that-changes-without-a-compile-error-v0270)). `v0.28.0`
breaks two builds, both narrow: Python's `InternetManager` requires `app_id=`,
and an exhaustive TypeScript `switch` over `SecurityWarningCode` needs a case
for the new member. It also breaks one thing at run time: iOS's peer-stream
slot moves from MultipeerConnectivity to Network framework, so an iPhone on
`v0.28` does not see one on `v0.27` or earlier over that slot
([§26](#26-behaviour-that-changes-without-a-compile-error-v0280)). `v0.29.0`
breaks one build, narrowly: Rust code that names every field of
`Event::ServiceRequestReceived` or `Event::ServiceResponseReceived` needs the
new `encrypted` field or a `..`. Android's peer-stream slot joins the Wi-Fi
network it is on, and service bodies are sealed between peers
([§27](#27-behaviour-that-changes-without-a-compile-error-v0290)).
`v0.30.0` breaks builds through its toolchain, not its API: building the
native library from source needs Rust 1.91 and the iOS bridge needs Swift 5.10
(Xcode 15.3), because UniFFI moves to 0.32. The `offline-protocol-transport`
crate drops `BleTransport::record_send_success` and `record_send_failure`.
React Native recovers events it lost, a burst to one nearby peer is sent
sixteen at a time, and the telemetry dashboard's delivered count drops
([§28](#28-behaviour-that-changes-without-a-compile-error-v0300)).
`v0.31.0` breaks Rust code that names every case or every field: `Event`
gains `PeerRssi`, `SendMessageOptions` and `GroupSendOptions` gain
`ephemeral`, and `offline-protocol-sealed`'s `KeyPackagePayload` gains
`no_session`. An exhaustive TypeScript `switch` over the event union needs a
`peer_rssi` case. A device with Nostr on now asks its relays for a stranger's
key packages, and a Flutter app on Android runs a foreground service
([§29](#29-behaviour-that-changes-without-a-compile-error-v0310)).
`v0.32.0` breaks Rust code that names every case or every field: `Event`
gains `ServiceSubscribeReceived`, `ServiceSubscriptionChanged` and
`ServiceUpdateReceived`, and `ProtocolConfig` gains `service_subscriptions`.
An exhaustive TypeScript `switch` over the event union needs the three
`service_*` cases, and a hand-written `MeshServices` conformer needs the
twelve new subscription methods. A build that predates this release shows a
`__MEMBER__` frame as a security warning or as text
([§30](#30-behaviour-that-changes-without-a-compile-error-v0320)).
`v0.33.0` breaks no build. A resend crosses the mesh under a new generation, a
neighbor's acknowledgements get a relay allowance of their own, and a React
Native development build logs warnings for calls it used to pass silently
([§31](#31-behaviour-that-changes-without-a-compile-error-v0330)).
`v0.34.0` breaks Rust code that names every case or every field: `Event`
gains `FastLinkChanged`, and `offline-protocol-sealed`'s `KeyPackagePayload`
gains `link_versions`. An exhaustive TypeScript `switch` over the event union
needs a `fast_link_changed` case. A send that begins with `__FAST_LINK__` is
refused with `InvalidArgument`, and a React Native or Flutter app with Wi-Fi
Direct on now takes part in a fast link a peer asks for
([§32](#32-behaviour-that-changes-without-a-compile-error-v0340)).
`v0.35.0` renames the mesh `appId` to `appLabel`, and the generated Swift
initializer, Kotlin named arguments, Java accessor, C# property and Ruby
keyword take the new name; the value and the wire are unchanged
([§33](#33-the-mesh-appid-is-now-applabel-v0350)). Java's positional
`SendMessageOptions` constructor takes a trailing `ephemeral`
([§34](#34-ephemeral-sends-in-the-native-bindings-v0350)). An exhaustive
TypeScript `switch` over the event union needs a `webrtc_direct_closed` case,
and removing a member from a group now ends the messages queued for them with
a terminal `message_failed`
([§35](#35-behaviour-that-changes-without-a-compile-error-v0350)).
`v0.36.0` breaks an application that ships its own `MlsStorageProvider`: key
material crosses as raw bytes, which Swift, Kotlin and Java refuse to compile
and Ruby and some Python code meet only when they run
([§36](#36-mlsstorageprovider-passes-key-material-as-raw-bytes-v0360)). Java's
positional `SendMessageOptions` constructor takes a trailing `expiresAtMs`, an
exhaustive TypeScript `switch` over the event union needs five new cases, and
Rust code that names every case or every field needs the new events, the
connection request's `metadata` and `expires_at_ms`
([§37](#37-behaviour-that-changes-without-a-compile-error-v0360)).

Otherwise, where a later section documents an
addition or a behaviour change, it is labelled inline with the release that
introduced it (for example, `wipePersistedState` in
[§10](#10-storage-is-now-isolated-per-app_id-user_id) arrived in `v0.18.2`). If
you are already on `v0.17.0`, those labelled paragraphs are the only parts you
still need — coming from `v0.18.x` that means
[§1.10](#110-the-inbound-plaintext-gate-no-longer-reads-session_states) and
[§1.11](#111-key-packages-are-checked-against-the-peers-identity), two
receive-side behaviour changes in `v0.19.0` that compile fine and can still
surprise you at runtime.

`v0.20.0` adds one more of that kind, and it needs no section because it needs
no code change: React Native's exported `ProtocolState` enum now holds the
*strings* `getState()` has always resolved (`"Stopped"` / `"Running"` /
`"Paused"`) rather than `0` / `1` / `2`, so `state === ProtocolState.Running` —
which could never be true before — now works, and `state === 'Running'` stops
failing `tsc`. Nothing read back from `getState()` changes. The single hazard is
a `ProtocolState` your app *persisted itself* (AsyncStorage, redux-persist):
that value returns as a number and now matches nothing, so treat an
unrecognised persisted value as `Stopped`.

`v0.20.1` adds one more, and this one *does* need a change if your UI settles a
message on it: `messageDecryptionFailed` is now advisory and fires once per
failed **attempt** rather than once per message, because a receiver that cannot
decrypt or parse a frame now withholds the delivery ACK so the sender's resend
can deliver.
[§11.1](#111-messagedecryptionfailed-is-advisory-not-terminal-v0201) has the
full contract and the events to settle on instead.

`v0.21.0`'s changes are otherwise compile-breaking rather than quiet, but it
adds one more of these: `secure_session_failed` can now fire while the session
with that peer stays **live**
([§11.2](#112-secure_session_failed-no-longer-implies-the-session-is-gone-v0210)),
so an app that tears down session state on that event alone must stop.

`v0.22.0` adds two more. The first is the larger: the battery-aware relay policy
was complete but unreachable, because nothing ever wrote the charge that all of
it reads. `relay_promoted` and `relay_demoted` could not fire, and the
forwarding battery floor was decorative. The feed is now wired through, so the
policy starts deciding behaviour the moment your app calls `setBatteryState`
([§11.3](#113-relay_promoted-and-relay_demoted-can-now-actually-fire-v0220)),
and on React Native two `relay` config fields that were parsed by nothing begin
taking effect. The second needs no code change and is pure relief: React
Native's `updateDorsConfig` rebuilt the entire `DorsConfig` from literals on
every call, so a payload naming one field silently reset everything the caller
did not mention. Both bridges now merge onto the live config read back from the
engine, so if you were restating every field to survive that, you can stop.

`v0.23.0` adds two that compile fine, and the first is a whole layer.
Replicated documents arrive **on by default**
([§16](#16-replicated-documents-are-available-11-and-in-groups-v0230)): this
build advertises document sync to its peers even if your app never opens a
`DataStore`. Nothing is stored until you write a document and nothing is sent
until you share one, and `data.enabled: false` refuses the layer outright, but
one obligation follows a custom storage backend, which is that
`DataStore.wipeAll()` joins `wipePersistedState()` on your logout path. The
second is quieter: transport choice now asks where the recipient is, so a
device holding a live mesh link to the recipient sends over that link even when
an internet carrier is up and scoring would have put the relay first. What is
delivered does not change; which radio carries it does, and so does how fast it
settles when the recipient is standing next to you.

`v0.24.1` adds one more, and it is React Native on iOS only. Eight bridge
methods were unreachable there, so configuration your application already
passes was being discarded and the engine kept its own permissive defaults.
The `relay` block has been dropped since `v0.22.0`, which means **an iOS device
you configured *not* to relay has been carrying other people's traffic anyway,
and stops on this release**, and `wipePersistedState` since `v0.21.0`, which
means logging out could not erase the account it had just signed out of. Seven
more methods resolved but read their arguments as the wrong bits, so message
priority and presence status collapsed to their defaults on every iOS send.
[§18](#18-settings-you-already-pass-start-applying-on-ios-v0241) covers what
changes and what to check. Nothing changes shape, and Android was never
affected in any of it.

`v0.25.0` adds one, and it is the largest of this kind so far, though it
reaches only deployments that set `transports.reticulum` and
`reticulum_enabled: true`, since Reticulum is off by default. **A device on
Reticulum has never been able to receive anything.** Both mobile managers
attached to a daemon without completing the bind that
[contract v1](spec/gateway-contract.md#attach) requires, so the daemon never
registered the device as a recipient: nothing addressed to it arrived, while
the core settled every outbound frame as sent the instant the socket write
returned. Delivery over Reticulum starts working on this release, and sends
settle on the gateway's verdict instead of on the write, which means a send
that used to report success can now report failure. That is the correction,
not a regression. The other direction matters if you run your own daemon: one
speaking the pre-contract shape now yields a transport that connects and never
becomes available, because the attach times out after ten seconds.
[§19](#19-the-reticulum-transports-inert-configuration-is-gone-v0250) has both
halves, the frames a daemon owes, and the two new `SecurityWarningCode` values
that name a refused or mismatched attach.
`v0.26.0` adds four, and they reach every deployment: the pending-decryption
TTL default grows from 30 minutes to 24 hours and the dedup window from 1000
ids over an hour to 2000 over a day; that queue and the seen set are now
persisted across restarts; a direct message the relay could only push is
parked without a `MessageUndeliverable`; and the React Native bridges replay
inbound message events held while nothing could take them. None changes a
signature.
[§21](#21-delivery-state-survives-a-restart-and-two-defaults-grow-v0260) has
all four.
`v0.27.0` adds several, and the one most applications will notice is on iOS
and Android with encryption on: the relay's answers about groups now reach the
core, so group events that never fired start firing and a group registered
with the relay sends one frame rather than a copy per member.
`forceTransport("nostr")` and `forceTransport("reticulum")` now force that
carrier instead of Bluetooth LE, and a send every carrier refused as not
reachable fails as that refusal.
[§25](#25-behaviour-that-changes-without-a-compile-error-v0270) has the list.
`v0.28.0` changes defaults and transports more than signatures: the dedup
window grows to 5000 ids over seven days, `wifiDirect: { enabled: true }` now
starts that transport in `start()` (on iOS that is the first Local Network
prompt), the Android module declares the Wi-Fi Direct permissions and stops
asking for location on Android 13 and later, an Android app that already sets
`autoAccept: true` starts forming Wi-Fi Direct groups itself, and a key package
refused by this device's clock is reported as a security warning.
[§26](#26-behaviour-that-changes-without-a-compile-error-v0280) has the list.

Work through it in order. [§0](#0-before-you-ship-downgrade-is-not-a-rollback)
is a release-engineering decision, not a code change, and it is the one that
cannot be undone later.

---

## This release at a glance

| # | Change | Rust | Swift/Kotlin (UniFFI) | React Native | Python |
|---|--------|------|------------------------|--------------|--------|
| 0 | [Downgrade is not a rollback](#0-before-you-ship-downgrade-is-not-a-rollback) | ⚠️ | ⚠️ | ⚠️ | ⚠️ |
| 1 | [`initialize_mls` takes two providers](#1-initialize_mls-now-takes-two-storage-providers) | **breaking** | **breaking** | no code change | **breaking** |
| 2 | [Protocol-state values are `bytes`](#2-protocol-state-values-are-bytes-not-an-element-wise-sequence) | n/a | **breaking** (custom providers) | no code change | **breaking** (custom providers) |
| 3 | [Config updaters now throw](#3-the-three-reliability-config-updaters-are-now-fallible) | **breaking** | **breaking** (Swift needs `try`) | no code change | **breaking** |
| 4 | [Zero dedup values rejected](#4-zero-max_tracked_messages--retention_time_secs-is-now-refused) | **breaking** | **breaking** | check your config | **breaking** |
| 5 | [Recipient validation everywhere](#5-recipient-tokens-are-validated-at-every-outbound-boundary) | **breaking** | **breaking** | **breaking** | **breaking** |
| 6 | [256 KiB content cap](#6-send_message-rejects-content-over-256-kib) | **breaking** | **breaking** | **breaking** | **breaking** |
| 7 | [Pending-queue lifetime + caps](#7-the-pre-session-queue-has-a-lifetime-and-hard-caps) | new config | new config | new config | new config |
| 8 | [RN bridge fallbacks realigned](#8-react-native-bridge-fallbacks-now-match-the-sdk-defaults) | n/a | n/a | behaviour change | n/a |
| 9 | [Synthesized relay frames](#9-react-native-synthesized-relay-frames-must-be-unattributed) | n/a | n/a | only if you wrote native relay code | n/a |
| 10 | [Per-account storage namespaces](#10-storage-is-now-isolated-per-app_id-user_id) | your providers | your providers | behaviour change | behaviour change |
| 11 | [Events you must handle](#11-events-you-must-now-handle) | all | all | all | all |
| 12 | [Build & packaging](#12-build-and-packaging) | — | regenerate bindings | rebuild native | — |
| 12.1 | [iOS: delete your manual `pod 'MeshSdk'` line](#121-react-native-ios-delete-your-manual-pod-meshsdk-line-v0200) | n/a | n/a | **breaking** (`pod install` fails) | n/a |
| 13 | [Upgrade test checklist](#13-upgrade-test-checklist) | — | — | — | — |
| 14 | [Your identity is derived, not chosen](#14-your-identity-is-derived-not-chosen-v0210) | **breaking** | **breaking** | **breaking** | **breaking** |
| 15 | [The learned-route API is gone](#15-the-learned-route-api-is-gone-v0230) | **breaking** | **breaking** | **breaking** | **breaking** |
| 16 | [Replicated documents](#16-replicated-documents-are-available-11-and-in-groups-v0230) | new API, on by default | new API, on by default | new API, on by default | new API, on by default |

---

## 0. Before you ship: downgrade is not a rollback

The first launch on this release **moves** pre-split delivery state out of the
credential store into the app container and deletes the credential-store copy
once the move is durable. An older build reads the old location and finds none
of it.

A downgraded install therefore comes up with:

- an empty outbox (queued messages gone),
- an empty pending queue,
- an empty **block list** — *every previously blocked peer silently unblocked*.

Blocking is a safety control. Treat a downgrade as a decision to reset it, not
as an undo.

**What to do:**

1. Ship this as an explicitly breaking release in your own versioning.
2. Do not stage it behind a rollback plan that reverts the binary. Roll
   *forward* — keep a hotfix lane on top of this release instead.
3. If you run phased rollout, make sure your halt procedure is "stop promoting",
   not "roll back the previous version to devices that already updated".

---

## 1. `initialize_mls` now takes two storage providers

Secure key material and restartable protocol state are now two different
storage contracts with two different lifecycles.

| | `MlsStorageProvider` | `ProtocolStateStorageProvider` |
|---|---|---|
| Holds | MLS identity, sessions, groups, peer capability records, install secrets, the record-sealing key | Outbox, pending messages, session/Welcome lifecycles, peer snapshots, media descriptors, block list, Lamport clock |
| Backing store | Platform credential store (Keychain, Keystore-backed encrypted prefs, Secret Service) | **App container** — must be removed when the app is deleted |
| Value type | `sequence<u8>` (unchanged) | `bytes` (see [§2](#2-protocol-state-values-are-bytes-not-an-element-wise-sequence)) |

The one-provider API is gone, and so is the public `enable_message_persistence`
path — persistence is now wired by `initialize_mls` alone.

> **Why split at all?** Credential stores can outlive an app container. Before
> the split, uninstalling the app could leave message plaintext and cloud-media
> `encryption_key`/`iv` values in the Keychain with nothing that ever read or
> deleted them.

### 1.1 Rust

```rust
// Before
protocol.initialize_mls(storage)?;

// After
use offline_protocol::{MlsStorage, ProtocolStateStorage};

protocol.initialize_mls(
    secure_storage,          // Arc<dyn MlsStorage>
    protocol_state_storage,  // Arc<dyn ProtocolStateStorage>
)?;
```

New public exports from `offline_protocol`:

```rust
pub use protocol_state_storage::{
    ProtocolStateError, ProtocolStateResult, ProtocolStateStorage,
    MAX_PROTOCOL_STATE_RECORD_TRANSFER_BYTES,  // 8 MiB
};
```

`ProtocolStateStorage` deliberately does **not** reuse the MLS crate's error
type — it returns `ProtocolStateResult<T>` / `ProtocolStateError`. The UniFFI
callback surface is unchanged (`ProtocolStateStorageProvider` still throws
`MlsStorageError`; an adapter maps it), so this only affects Rust
implementations.

### 1.2 Native Swift / Kotlin (UniFFI)

```swift
// Before
try mesh.initializeMls(storage: keychainStorage)

// After
try mesh.initializeMls(
    secureStorage: keychainStorage,
    protocolStateStorage: appContainerStorage
)
```

```kotlin
// Before
protocol.initializeMls(encryptedStorage)

// After
protocol.initializeMls(encryptedStorage, appContainerStorage)
```

You must regenerate bindings — see [§12](#12-build-and-packaging).

### 1.3 React Native

**No application code change.** The bridge constructs both providers itself and
`initializeMlsWithSecureStorage()` keeps its signature (as does the automatic
initialization inside `start()`).

Locations the bridge uses:

| Platform | Secure store | Protocol state |
|---|---|---|
| iOS | Keychain, per-account service suffix | `Application Support/…/protocol-state-v1`, `isExcludedFromBackup = true` |
| Android | `EncryptedSharedPreferences`, per-account prefs file | `noBackupFilesDir/offline-protocol/protocol-state-v1` |

What *does* change for RN apps is covered in [§8](#8-react-native-bridge-fallbacks-now-match-the-sdk-defaults),
[§9](#9-react-native-synthesized-relay-frames-must-be-unattributed),
[§10](#10-storage-is-now-isolated-per-app_id-user_id), and
[§11](#11-events-you-must-now-handle).

### 1.4 Python

`ProtocolManager` now requires an explicit state root. Python has no portable
uninstall-scoped container — `Application Support`, `LOCALAPPDATA`, and XDG data
directories commonly survive package removal — so the SDK refuses to guess one.

```python
# Before
pm = ProtocolManager(config, event_handler=print)

# After — pass state_root=...
pm = ProtocolManager(
    config,
    event_handler=print,
    state_root="/app/install-owned-data/offline-protocol",
)

# ...or set OFFLINE_PROTOCOL_STATE_ROOT in the environment.
```

Neither present raises:

```
protocol state has no safe process-wide default; pass root=... or set
OFFLINE_PROTOCOL_STATE_ROOT to an application-owned directory that is removed
when the application is uninstalled
```

**Your installer must remove that directory on uninstall.** That is the whole
contract the split exists to enforce; the SDK cannot enforce it for you.

Passing a custom `state_storage=` bypasses `state_root` entirely, and the custom
provider then owns both account isolation and uninstall cleanup.

Directories are created `0700` and an existing store is tightened on open.

Also note: the `keyring` credential store now holds
`protocol_state_record_key`, the per-install key that seals delivery state. On a
host where `keyring` resolves to a null or plaintext backend, that key sits in a
readable file — you get separation of *lifecycle* but not of *confidentiality*.
Install a real secret service (gnome-keyring, kwallet) anywhere that matters.

### 1.5 The custom-provider contract

If you supply your own `ProtocolStateStorageProvider`, these are obligations,
not suggestions. Each one exists because something breaks on a device without
it.

**Store bytes verbatim.** Sensitive categories arrive already sealed. Do not
inspect, re-encode, compress, or truncate.

**Never use a store that can outlive the app container.** Not Keychain, not
`EncryptedSharedPreferences` backed by a surviving Keystore namespace.

**Writes must be atomic *and* durable before `store` returns.** The SDK treats a
successful `store` as persisted and immediately writes state that depends on it
— most sharply the record-sealing key, after which sealed records start landing
in the container. A rename that commits ahead of its data blocks, or an
`apply()` that only staged in memory, can crash into a container full of records
whose key was never written. The built-in providers use `AtomicFile` on Android,
`commit()` for encrypted prefs, and fsync of the file *and* its parent directory
on iOS (`F_FULLFSYNC`) and Python — **including on delete**, since an unflushed
unlink can resurrect an entry the SDK already settled.

**`load` must bound its read.** Stat the entry first; never materialize or hand
back more than **8 MiB** (`MAX_PROTOCOL_STATE_RECORD_TRANSFER_BYTES`). The SDK
refuses to write anything near that, so a larger entry is corrupt or tampered.
This cannot live in the SDK: by the time it can check a length, you have already
allocated the bytes. Keep `list_keys` bounded for the same reason.

**Report destruction as `Corrupted`, not as absence.** Three-state reads are
load-bearing:

| You return | SDK reads it as | Consequence |
|---|---|---|
| `Ok(None)` / `null` | nothing was ever here | nothing restored, nothing settled |
| `Corrupted` / `CorruptedData` | a record existed and is permanently gone | record dropped **and settled** — `message_failed` for an outbox entry, `pending_state_lost` for a pending queue |
| `LoadFailed` (or any other error) | this read failed, retry later | record left on disk, nothing settled |

Returning `null` for a record you destroyed is accepted, but it costs the
settlement: the app is told nothing and the message id it holds never resolves.
Reporting a *transient* failure as `Corrupted` is worse — the app is told a
message failed terminally and then the next launch delivers it.

`NotFound` from `load` **or** from `list_keys` is read as absence / empty
category, so a backend that can only spell emptiness that way is safe.
(UniFFI's `MlsStorageError.KeyNotFound` maps onto it.)

**Do not encode the key into a filename.** Key ids are peer and message ids, so
an encoding is case-unsafe (`AAG` and `AAa` are the same file on APFS's macOS
default and on Windows — one record silently overwrites the other) and unbounded
(a valid long id overruns the 255-byte `NAME_MAX`). Use a fixed-length lowercase
digest and put the exact key inside the record. The built-in providers share one
format across iOS, Android, and Python:

```
bytes 0..4   magic "OPS1"
bytes 4..6   key_type length, big-endian u16
bytes 6..8   key_id   length, big-endian u16
then         key_type UTF-8, key_id UTF-8, value bytes
```

**Serialize on a process-wide lock, not a per-instance one.** Two providers over
one root are not hypothetical — the RN bridge constructs a fresh one on every
`initializeMls` call. Per-instance locking lets one provider's stale-temporary
sweep unlink a temporary another's atomic write is about to rename into place.

**Sweep your own write temporaries.** A crash between "write temp" and "rename"
orphans a file that enumeration filters out, so nothing ever looks at it again
and it accumulates for the life of the install.

### 1.6 The custom-`MlsStorageProvider` upgrade trap

**If you ship your own `MlsStorageProvider`, upgrading installs will not inherit
their pre-split delivery state.**

The one-shot adoption sweep enumerates records through the
`MlsStorageProvider` it is handed. The built-in providers find pre-split records
because they read through to the pre-namespace store they replaced. A custom
provider has no such fallback, so the sweep finds nothing.

The state is not deleted — it is simply never picked up, and the install comes up
with an empty outbox, an empty pending queue, and an **empty block list**.

**Fix before shipping:** either have your provider read through to wherever your
previous version wrote, or migrate that data yourself before calling
`initialize_mls`. The key types to move are in the table below.

### 1.7 What lives where

Protocol-state key types (the closed set the sweep moves out of secure storage):

| Key type | Keyed by | Sealed? |
|---|---|---|
| `pending_message_entries` | message id | ✅ |
| `pending_messages` *(legacy, read-only)* | recipient | ✅ |
| `outbox` | message id | ✅ |
| `media_descriptors` | file id | ✅ |
| `session_states` | peer id | ❌ |
| `welcome_lifecycles` | peer id | ❌ |
| `peer_key_packages` | peer id | ❌ |
| `peer_capabilities` | peer id | ❌ |
| `blocked_users` | peer id | ❌ |
| `both_create_awaiting_decrypt` | peer id | ❌ |
| `lamport_clock` | `current` | ❌ |
| `protocol_state_adoption` | `v1` (sweep marker) | ❌ |

Stays in secure storage: all MLS/OpenMLS material,
`encryption_capable_peers`, `scrub_secret`, `nostr_signing_secret`, and `protocol_state_record_key`.

### 1.8 Confidentiality: what sealing does and does not cover

Sensitive record *values* are sealed with ChaCha20-Poly1305 under a per-install
key in secure storage (`protocol_state_record_key`), with each record's
associated data binding it to its `(key_type, key_id)` slot — so records cannot
be moved between peers or categories by anyone with container write access.

Sealing **fails closed**: with the key unavailable, those categories are not
persisted at all rather than written in the clear. Delivery still works from
memory; only crash recovery for them is lost. Records already on disk are left
alone, so a later launch that can read the key recovers them.

What sealing does **not** hide — and what you should now treat as exposed to
anyone who can read the app container of an unlocked device:

| In the clear | What it reveals |
|---|---|
| `blocked_users` | which peers you have blocked |
| `both_create_awaiting_decrypt` | which peers are mid-handshake |
| `session_states`, `welcome_lifecycles` | which peers you have sessions with, and their delivery state |
| `peer_key_packages`, `peer_capabilities` | which peers you have exchanged with |
| sealed categories' **keys** | which peers you have queued messages for, and their message ids |

And because unsealed categories carry no integrity protection, container *write*
access degrades safety and liveness controls, not just privacy: deleting a
`blocked_users` marker silently unblocks that peer; writing `Confirmed` into
`session_states` promotes a still-pending session. On stock iOS/Android the
container is app-private, so this matters on rooted/jailbroken devices. If your
threat model includes that, re-derive the block list from a source you trust —
sealing `blocked_users` is *not* the fix, because a block list that stops
persisting whenever the seal key is unavailable is a worse failure than a
readable one.

Note that **sealing protects against edits, not deletions**. The AEAD tag binds a
record to its slot, so a modified or relocated record will not open — but nothing
binds it to a version or to the set it belongs to, so removing a record, or
restoring an older copy of it, is undetectable. Two controls that used to depend
on a deletable record have been moved off it (see 1.10); if you build your own,
do not assume a sealed category can notice something going missing.

The full discussion lives in
[MLS Integration → Protocol-State Confidentiality](mls-integration.md#protocol-state-confidentiality).

### 1.9 `initialize_mls` failure modes moved in both directions

Handle a failed `initialize_mls` explicitly. It got **more** forgiving about
individual bad records and **less** forgiving about one specific thing.

| Situation | Before | Now |
|---|---|---|
| One record in `session_states` or `welcome_lifecycles` won't read or won't decode | **failed init**, on every launch, forever — and with `require_encryption` on by default that install could send nothing, with no in-app recovery | record dropped, restore continues; a session whose confirmation can't be read is re-bootstrapped as `Pending`, never `Confirmed` |
| A store reports a record `Corrupted` | left in place, re-read on every boot, never settled | dropped **and settled** |
| A transient persistence failure on the restore path (Welcome-lifecycle repair, missing-session bootstrap) | failed init | logged, continues; the repair holds in memory for the run |
| **A `blocked_users` listing failure** | swallowed — came up with an **empty block list** and told no one | **fails init and rolls back** |

That last row is the intentional new hard failure. A listing error is
indistinguishable from an empty store, so swallowing it means every blocked peer
silently unblocked from a transient error. Blocking is a safety control, so it
fails closed.

**What to do:** if `initialize_mls` (or RN's
`initializeMlsWithSecureStorage()` / the automatic init inside `start()`) fails,
do not proceed as if the SDK is usable and do not present the user as unblocked.
Surface it and retry — initialization is transactional, so a rolled-back attempt
leaves no partial state and a retry is safe.

### 1.10 The inbound plaintext gate no longer reads `session_states`

*New in `v0.19.0`.* Only affects `encryption.enabled = true` **with**
`requireEncryption: false` — the mixed-mode opt-out. Every other configuration is
unchanged.

The gate that rejects inbound cleartext used to ask whether a *confirmed* MLS
session existed with the claimed sender, which it answered from the
`session_states` protocol-state record. That record lives in the app container,
so deleting it made the peer look unconfirmed on the next launch and re-opened
the gate for them. It now asks whether the peer is **known to run MLS at all**,
sourced from the MLS session list and the durable encryption-capability records
— both in the credential store.

What changes in practice:

- Cleartext from a peer you hold an MLS session for, *or* who has signed a
  control message this install verified, is now
  rejected even when the session was never confirmed. No honest peer sends
  cleartext in that state (a sender with a pending session queues rather than
  downgrading), so this should only ever fire on an injection or a real
  downgrade.
- Capability is **not** forgotten when a session is torn down, because teardown
  can be triggered remotely by an injected frame. It is never forgotten at all
  (see §14): under derived addresses a peer that re-keys is a different address,
  so nothing learned about the old one stops being true.
- A peer that genuinely loses its MLS state — a failed `initialize_mls`, a
  reinstall — and then sends plaintext will have it rejected, with the usual
  once-per-peer `PLAINTEXT_RECEIVE_REJECTED` warning, and no delivery ACK, so
  they will retry. Under derived addresses that peer comes back as a *new
  address*, so it reaches you as a new contact rather than as a downgrade.
- Peers that have never shown any MLS signal are unaffected, so plaintext-only
  interop keeps working.
- Capability is learned from unauthenticated signals as well as authenticated
  ones: a well-formed `__MLS_WELCOME__` marks its sender even if the join fails,
  deliberately, so a peer whose handshake is breaking does not keep the gate
  open. The trade-off is that an injected frame naming a plaintext-only peer can
  mark that peer capable and suppress their cleartext for the rest of the run.
  It does not persist — a restart clears it, since restore seeds only from
  sessions and durable capability records. **If a legacy peer goes unreadable
  with `PLAINTEXT_RECEIVE_REJECTED` and you hold no session for them and have
  verified no signed control frame from them, that is the case you are looking
  at.** The set is
  also capped; past the cap new peers fall back to the old session-state check
  rather than displacing anyone already in it.

### 1.11 Key packages are checked against the peer's identity

*New in `v0.19.0`.* `peer_key_packages` is now a sealed category, and every use
of a key package is checked against the peer's identity.

> **Superseded by [§14](#14-your-identity-is-derived-not-chosen-v0210).**
> In `v0.19.0` the check compared the key package against a TOFU-*pinned*
> signature key. The pin store is gone; the check now re-derives the address
> from the key package's own signature key and compares it to the peer id the
> package arrived under. The observable behaviour below is unchanged — a key
> package that does not match its peer is still refused — but there is no pin
> to manage, reset, or lose, and the error code is `SENDER_ADDRESS_MISMATCH`
> rather than `TOFU_KEY_MISMATCH`.

- **Cached key packages written by earlier builds are unsealed and will be
  dropped on first launch after upgrade.** This is not an error and does not
  fail initialization; it costs one key-package re-exchange with those peers,
  which the SDK performs automatically on next contact.
- `mlsImportKeyPackage` now applies the same check, and returns an error if the
  package's leaf signature key does not correspond to that peer id. Apps
  driving the low-level MLS API against a *different* identity than the one the
  peer signed with will start seeing that error — which is the point, but it is
  a behaviour change for that entry point. The FFI signature is unchanged, so no
  bindings regeneration is needed.
- `inviteToGroup` now also verifies the invitee's key package identity, which
  that path previously did not check at all.

---

## 2. Protocol-state values are `bytes`, not an element-wise sequence

`ProtocolStateStorageProvider` uses `bytes`, so a custom provider receives and
returns:

| Language | Type |
|---|---|
| Kotlin | `ByteArray` |
| Swift | `Data` |
| Python | `bytes` |

`MlsStorageProvider` did not change in this release: it stayed `sequence<u8>`
(`List<UByte>` / `[UInt8]` / `list[int]`). It takes `bytes` as well since
`v0.36.0`, so when you move there, change both
([§36](#36-mlsstorageprovider-passes-key-material-as-raw-bytes-v0360)). Protocol-state records reach megabytes,
and `List<UByte>` boxes every element with no `valueOf` cache — on the order of
two million short-lived objects per call for a 2 MiB record, inbound *and*
outbound.

Python custom providers:

```python
class MyStateStorage(ProtocolStateStorageProvider):
    def store(self, key_type: str, key_id: str, data: bytes) -> None: ...
    def load(self, key_type: str, key_id: str) -> bytes | None: ...
    def delete(self, key_type: str, key_id: str) -> None: ...
    def list_keys(self, key_type: str) -> list[str]: ...
```

---

## 3. The three reliability config updaters are now fallible

`update_ack_config`, `update_retry_config`, and `update_dedup_config` all
return `Result` in Rust and are `[Throws=ProtocolError]` over UniFFI.

They now validate by building the candidate configuration and running the real
`ProtocolConfig::validate` on it, so a runtime update cannot install something
`OfflineProtocol::new` would have rejected. What they refuse:

- zero ACK timeout, zero max pending ACKs
- zero retry delays, non-finite or `< 1.0` backoff multiplier
- `outbox_max_lifetime_ms` or `pending_message_max_lifetime_ms` of `0`, or above `i64::MAX`
- zero `max_tracked_messages` or `retention_time_secs` (see [§4](#4-zero-max_tracked_messages--retention_time_secs-is-now-refused))

On rejection the **previous configuration is kept** — nothing is partially
applied.

```rust
// Rust
protocol.update_retry_config(retry_config)?;
```

```swift
// Swift — all three now need `try`
try mesh.updateAckConfig(config: ackConfig)
try mesh.updateRetryConfig(config: retryConfig)
try mesh.updateDedupConfig(config: dedupConfig)
```

Kotlin and Python surface the throw through their normal exception path; the
declaration change still requires regenerated bindings.

No `ProtocolError` variants were added — the append-only FFI error taxonomy is
unchanged. Rejections arrive as `InvalidConfiguration`.

**React Native:** no code change. The bridge already wraps all three in
try/catch. Two behaviours to know:

- A `reliability` block passed to the `OfflineProtocol` **constructor** is applied
  during `start()`, where a rejection is `console.warn`ed and swallowed — the SDK
  keeps its defaults. **A silently-defaulted reliability block looks like it
  worked.** Grep your logs for `Failed to apply … configuration`.
- A direct `protocol.updateDedupConfig(...)` call **rejects the promise**
  (`ERROR_CONFIG`). Handle it.

---

## 4. Zero `max_tracked_messages` / `retention_time_secs` is now refused

`ProtocolConfig::validate` now constrains the two dedup fields that are not
behind `use_bloom_filter` — which is what makes the change reachable from a
binding caller at all, since the UniFFI `DedupConfig` carries only those two.

Neither failed safe. At `max_tracked_messages == 0` the exact-match tracker
evicts on every insert, holding a single id, so duplicate suppression — a replay
defence — was effectively off for a configuration the SDK accepted in silence.
`retention_time_secs == 0` expires every entry immediately for the same result.

This rejects only the **degenerate** value. A floor of 1 is not a floor on how
well duplicates are suppressed (`1` behaves indistinguishably from `0`, and a
retention shorter than the link's retry backoff suppresses nothing either).
Sizing the window for your deployment stays your call.

**Two places this binds:**

1. **Runtime update** — `update_dedup_config` returns `InvalidConfiguration` and
   keeps the previous configuration. Both RN bridges read these straight from
   JSON, so an app passing `0` is affected.
2. **Construction (Rust only)** — `OfflineProtocol::new` now fails outright for a
   `ProtocolConfig` with either field at `0`. The FFI init surface carries no
   dedup fields, so no binding caller can hit this form.

**What to do:** grep your config for `maxTrackedMessages: 0` /
`retentionTimeSecs: 0` (and the snake_case forms) and pick real values. Defaults
are `5000` and `604800` from `0.28.0`, `2000` and `86400` in `v0.26.0` and
`v0.27.0`, and `1000` and `3600` before that (see
[§21](#21-delivery-state-survives-a-restart-and-two-defaults-grow-v0260)).

---

## 5. Recipient tokens are validated at every outbound boundary

Every user-targeted send API now validates the recipient as a `UserId` **before
any queue, outbox, clock, or transport side effect**. An app-owned placeholder
can no longer become indefinitely-retried durable protocol state.

`UserId` rejects: empty strings, `.` and `..`, ASCII control characters, `/`,
`\`, **`:`**, and anything over 256 bytes.

**That `:` is the behavioural break.** These APIs previously accepted any
non-empty string:

- `send_presence_update`
- `send_typing_indicator`
- `send_read_receipt`
- `send_service_request`
- `respond_to_service_request`

So namespaced identifier forms that used to work now fail with
`InvalidArgument`:

```
unresolved:token      ❌
did:key:z6Mk…         ❌
npub:abc…             ❌
```

**Apps carrying such tokens must resolve them before calling the SDK.** There is
no compatibility mode — the whole point is that an unresolvable address cannot
enter durable state.

Full list of validating entry points:

| API | Notes |
|---|---|
| `send_message`, `send_message_with`, `send_message_rich` | |
| `forward_message` | |
| `send_media`, `send_media_with` | |
| `send_connection_request`, `accept_connection_request`, `reject_connection_request`, `cancel_connection_request` | |
| `send_presence_update`, `send_typing_indicator`, `send_read_receipt` | previously unvalidated |
| `send_service_request`, `respond_to_service_request` | previously unvalidated |
| `invite_to_group` | admission is where the gate belongs |

**Deliberately exempt:** `remove_from_group` and group role/admin mutation. A
gate there would turn "a member with a stale-format id is on the roster" into
"that member can never be removed or demoted" — the wrong direction for a
moderation control.

Restore also applies this: a persisted pending queue whose recipient does not
validate is settled with the reason
`Recipient is not a valid user ID; queued message cannot be delivered`. Expect
some of these on the first launch after upgrading if you ever queued to a
placeholder.

---

## 6. `send_message` rejects content over 256 KiB

`send_message`, `send_message_with`, and `forward_message` now fail with
`InvalidArgument` for content over **256 KiB**:

```
Message content too large: N bytes (max 262144); use send_media for large payloads
```

The cap sits at the send boundary rather than at transmit time because a message
waiting on MLS session establishment is queued — in memory *and* on disk — long
before it reaches the transport's own 1 MiB check, so a transmit-time cap would
never run for exactly the messages that accumulate. It sits well under 1 MiB to
leave room for MLS ciphertext expansion, base64, and the JSON wire envelope, so
anything accepted can actually be delivered.

**Large payloads belong on `send_media` / `sendMedia`**, which chunks and is not
subject to this limit.

**Group sends are exempt from this cap** — a group send encrypts to group state
that already exists, so it has no durable pre-session queue behind it and the
boundary check does not run. That is unchanged behaviour. (It is exempt from the
*cap*, not from delivery tracking: as of the per-member fan-out default, each
recipient's copy of a group message carries its own outbox entry, ACK, and retry
ladder. See [Group sends](message-delivery.md#group-sends).)

**What to do:** if your app can produce large text bodies (pasted logs, embedded
data URIs, JSON blobs in message content), add a length check at your composer
and route over media instead. Surface the rejection — it arrives as a thrown
error / rejected promise, not as a `message_failed` event.

---

## 7. The pre-session queue has a lifetime and hard caps

### New configurable field

| Field | Default |
|---|---|
| `pending_message_max_lifetime_ms` / `pendingMessageMaxLifetimeMs` | `604800000` (7 days) |

Mirrored through UniFFI (`RetryConfig`) and React Native (`RetryConfig` in
`types.ts`). An entry that exceeds it is removed from memory and from
protocol-state storage and settled with
`message_failed` / reason `Pending session lifetime exceeded`.

The lifetime is **absolute** — measured from when the message *first* entered
the queue. A flush that finds the session still unavailable carries the original
timestamp forward, so reconciliation cannot keep a message alive past its
window. The flush path also refuses to dispatch an entry past its deadline, so
an expired message can never settle `MessageSent`.

### Fixed, non-configurable caps

| Bound | Value | At capacity |
|---|---|---|
| Messages per peer | 64 | oldest settled `message_failed`, then the new message is admitted |
| Messages globally | 4096 | globally oldest settled the same way |
| Bytes per peer | 2 MiB | oldest evicted until the new message fits |
| Bytes globally | 16 MiB | globally oldest evicted until it fits |
| Single protocol-state record | 4 MiB | refused on write, dropped on read |

All four evictions emit `message_failed` with reason
`Pending session queue capacity exceeded`. Restore applies both budgets too, so
a record written by an older build cannot re-inflate memory on boot.

Byte bounds exist because an entry count alone bounds neither memory nor durable
storage — message content is application-supplied, so four very large messages
sit there reporting 4/64 and looking fine.

### Behaviour worth knowing

- Expiry work is scheduled from the earliest queued deadline instead of scanning
  the queue every 100 ms `process()` tick.
- Expiry is bounded to 64 entries per tick; whatever a pass leaves behind is
  still past its deadline and drains on the next tick. So a large batch of
  expiries settles over several ticks rather than in one.
- **A pre-split install can hold far more than these caps admit** (the pre-split
  build had no pending-queue caps at all). Expect a burst of capacity
  `message_failed` events on the first launch after upgrading. Make sure your UI
  can render that without looking like a mass send failure.

---

## 8. React Native: bridge fallbacks now match the SDK defaults

Two independent fields where the RN layers substituted their own value for an
omitted config field, and that value had drifted from the Rust default. Neither
affects an app that passes the field explicitly.

### 8.1 ACK timeout fallback: 5 s → 10 s

Both RN bridges substituted `5000` when `updateAckConfig` was called without
`defaultTimeoutMs`, silently halving the timeout against the SDK default. The
fallback is now `10000`, matching `DEFAULT_ACK_TIMEOUT_MS`.

Apps that omit it: ACK waits — and therefore retry timing — return to the
documented default. If you were relying on the 5 s behaviour, set it explicitly.

### 8.2 Pending-decryption TTL fallback: 2 min → 30 min

`DEFAULT_PENDING_TTL_MS` moved to 30 minutes when delivery ACKs became deferred
(see [§7](#7-the-pre-session-queue-has-a-lifetime-and-hard-caps) for the
*outbound* queue — this is the **inbound** pending-*decryption* queue, a
different one). Rust and UniFFI were updated; all three RN layers kept the old
`120000`, and because the JS wrapper materializes the field before it crosses
the bridge, an RN app that omitted `pendingQueue.pendingTtlMs` got 2 minutes no
matter what the SDK default said.

All three now use `1800000`. Apps that omit the field hold an
arrived-before-the-session-was-ready message for 30 minutes instead of 2,
which is the window the deferred-ACK model needs — that queue is the primary
recovery path before the session confirms, and a message evicted from it is not
delivered and was never ACKed. Memory is unchanged: the count caps (64 per peer,
4096 global) and byte caps (4 MiB / 32 MiB) still bound it, so a longer TTL lets
entries linger *within* those caps rather than raising the ceiling.

If you were relying on the 2-minute behaviour, set `pendingTtlMs` explicitly.

*(v0.26.0: the default moved again, to 24 hours, `86400000`, on every binding
with a fallback, and the queue is now persisted across restarts. See
[§21](#21-delivery-state-survives-a-restart-and-two-defaults-grow-v0260).)*

Drift tests now pin all of these bridge literals to the Rust constants, so they
cannot separate again.

---

## 9. React Native: synthesized relay frames must be unattributed

Only relevant if you wrote native code that calls `internetMessageReceived`, or
you synthesize relay answers yourself. The bundled bridges are already fixed.

Relay *answers* — `__GROUP_CREATED__`, `__GROUP_ERROR__`, and the
`__GROUP_INFO__` / `__USER_GROUPS__` snapshots — are synthesized locally from a
relay notification. No peer transmits them. The bridges were passing the literal
string `"relay"` as the FFI `sender_id` and stamping the frame
`requires_ack: true`.

Both are claims about a peer that does not exist, and the core acted on both:
`"relay"` was inserted into `known_peers`, emitted as `NeighborDiscovered`,
enrolled in service-discovery fan-out, sent an unsolicited key-package DM under
default `auto_key_exchange` — and, far more often, every injected frame produced
a delivery ACK addressed back to `relay`. All undeliverable, each drawing a relay
`DeliveryError` that re-armed the presence watch, which is why
`Presence check for relay: false (last seen: None)` never aged out.

**The rule:** `senderId` on `internetMessageReceived` asserts the peer is
*reachable*. It drives outbox flush, Welcome re-arm, auto key exchange, and
`neighbor_discovered`.

| Frame | `senderId` | `requires_ack` |
|---|---|---|
| Locally synthesized (no peer sent it) | `""` | `false` |
| Names a real relay-reported actor (a group message's `sender`, `added_by`, `removed_by`) | that id | unchanged |

Unattributed ingestion is a supported, tested mode of the reachability seam.
Never pass a placeholder id.

---

## 10. Storage is now isolated per `(app_id, user_id)`

Both built-in stores derive an opaque namespace — `account-<sha256 hex>` over a
domain-separated `(app_id, user_id)` — and use it as a path component and
credential-store suffix. Multiple accounts on one install can no longer share
keys or delivery state.

**Changing either `appId` or `userId` selects a fresh storage namespace.** If
your app treats `userId` as mutable (renames, re-registration), understand that
this now means "start from a fresh identity and an empty outbox".

Namespaces are validated on all three platforms before becoming a path — a
custom namespace must match `account-[0-9a-f]{64}` exactly.

### The legacy-store claim (upgrades only)

The pre-namespace store was shared by every account on the install, so **at most
one account may inherit it.** The first to launch writes a claim, reads it back
to verify, and then adopts by read-through: a miss in the namespaced store falls
through to the legacy store and promotes what it finds. `delete` removes the
legacy copy too, so a deleted key cannot be resurrected; if that removal fails,
the key is tombstoned in the namespaced store instead and read-through treats it
as absent from then on, so the guarantee holds either way. The whole
probe → claim → read-back sequence holds a process-wide lock, so two accounts
starting at once cannot both adopt.

An account that does **not** win the claim gets neither identity nor delivery
state: a fresh MLS identity, an empty outbox, an empty pending queue, and an
empty block list. That is reported, never silent:

| Platform | How it surfaces |
|---|---|
| React Native | `diagnostic` event, level `error` — `Legacy secure store belongs to another account…` or `Could not record this account's claim…` |
| Python | `SecureStorage(...).legacy_adoption`, plus a logged warning |

**What to do:** log and alert on those diagnostics. They mean a user lost their
sessions, groups, peer capability records, queued messages, and block list. If your app
supports multiple accounts on one device, decide which one should inherit — the
SDK's answer is "whichever launches first", which may not be yours.

Python callers building `SecureStorage` directly: pass a namespace, or you land
on the new service name, find nothing, and mint a fresh identity. A no-namespace
construction now warns. `adopt_legacy_store=False` opts out quietly, since that
is a decision rather than an accident.

Both adoption mechanisms — the secure-store read-through and the protocol-state
sweep — are one-shot upgrade scaffolding. The sweep is resumable (a crash leaves
the remainder for the next launch), non-destructive (a key already present in
protocol-state storage wins), and marked complete only when it finished without
a storage error.

### Logging out and switching accounts

Namespacing keeps accounts apart; it does not erase one when a user signs out.
Destroying the protocol instance releases memory and nothing else — the outbox,
the pending queue, the block list, and the whole MLS identity stay on disk under
that account's namespace. Two consequences are worth planning for:

- On the next sign-in as the same user, the restored outbox is **re-driven**.
  Undelivered messages are retried on every launch and reconnect until they
  expire (`outbox_max_lifetime_ms`, seven days by default) or exhaust their
  retries.
- On iOS the Keychain **outlives the app container**, so an uninstall does not
  take the secure store with it. A reinstall followed by a sign-in as the same
  user adopts that material again — identity, sessions, and, through the
  pre-split store, delivery state.

React Native applications can erase all of it (**added in `v0.18.2`**; on
`v0.17.0` this API does not exist):

```ts
await protocol.destroy();
await protocol.wipePersistedState(appId, userId);
```

**Order matters, and the identity is passed explicitly.** The protocol persists
as it works — outbox entries on the send path, pending snapshots, sealed state
records — so a wipe underneath a live instance races those writes; the native
side rejects the call if the account named is the one the current instance is
running. The identity is an argument because `destroy()` clears the config the
namespace would otherwise be derived from. Pass the same `appId`/`userId` the
protocol was created with; any other pair names a different account and wipes
nothing.

What it erases, for that account only:

| Store | iOS | Android |
|---|---|---|
| Namespaced secure store | Keychain service `<bundle>.mls.v2.<namespace>` | `mls_secure_storage_v2_<namespace>` |
| Namespaced protocol state | `Application Support/<bundle>/protocol-state-v1/<namespace>/` | `noBackupFilesDir/offline-protocol/protocol-state-v1/<namespace>/` |
| Pre-namespace secure store | Keychain service `<bundle>.mls` | `mls_secure_storage` |

The pre-namespace store is only erased when this account owns the claim or the
store is unclaimed. Another account's claim makes it off-limits, and a claim
that cannot be *read* also stops the wipe — unreadable and foreign are
indistinguishable, and only one of those two mistakes is recoverable. A claim
that is present but not decodable counts as another account's, for the same
reason: bytes this SDK cannot interpret are still evidence that something
claimed the store. The androidx master key is never touched: it is shared with
every other account's store.

**When the application has to leave nothing behind** (a panic wipe, or an
erase for a user who ran profiles the application no longer has a record of),
name no account at all:

```ts
await protocol.destroy();
await protocol.wipeAllPersistedState();
```

A store's name is a hash of the label and the profile, so `wipePersistedState`
can only erase an account it is told about, and nothing can list an app's
profiles back out of the names. `wipeAllPersistedState()` goes by what is on
the device: every namespaced secure store, the pre-namespace store whoever
claimed it, the whole `protocol-state-v1` directory, and the small records the
transports keep (on iOS the `mesh.blemanager.*` keys in `UserDefaults`, on
Android the notification wording and the hosted fast-link group). It rejects
while any engine is running. It does not reach storage the application
supplied itself, CoreBluetooth's own restoration data, which the system keeps
and discards by its own rules, or the androidx master key, which protects
nothing of the SDK's once the stores are gone. Native applications call
`OfflineProtocolReferenceStorage.wipeAll`.

**`destroy()` is the point after which nothing is written.** Before this
release it was not: the engine writes its last batched records (the Lamport
clock, the dedup set, unflushed document edits) when the native object is
freed, and the runtime freed it whenever the last call in flight on another
thread returned, up to a second after `destroy()` resolved. A wipe in that
window was followed by a 36-byte clock record written back into the account
directory. `destroy()` now flushes those records, stops telemetry, and closes
the engine's stores before it resolves; a later write is refused before it
reaches storage. A native application gets the same guarantee from
`closeStores()`, called after `stop()` and before it releases the engine.

Three things to know before wiring it in:

- **It rotates the account's MLS *and* Nostr identities.** Peers holding a
  session will see a desync on next contact and re-establish from a fresh key
  package. Because the identity key is what the address derives from, wiping it
  gives this device a **new address**: peers reach the old one and find nobody,
  and must be given the new one out of band. Read it back with `localAddress()`
  after the next `initializeMls`.
- **It is irreversible and it is not a "clear my messages" button.** There is no
  partial mode; the outbox, block list, and every group membership go together.
- **Retry on failure.** The wipe is idempotent, attempts every store even if one
  fails, and reports the first error. Secure storage goes first, so an
  interrupted wipe leaves protocol-state records as ciphertext whose key is
  already gone rather than as readable state.

Applications that supply **their own** storage providers must erase their own
containers — the SDK only knows how to wipe the built-in ones.

There is no equivalent API in the Python bindings. The state directory could be
removed trivially, but the secure store cannot be enumerated: `keyring` has no
listing operation, the SDK's per-`key_type` index has no index *of* key types,
and the MLS key-type set is open (OpenMLS contributes its own labels). A partial
wipe that left signing-identity material behind would be worse than none, so
Python callers should scope `SecureStorage` to a namespace they can drop
wholesale at the backend instead.

---

## 11. Events you must now handle

No event *types* were added — `MessageFailed` and `ConvergenceDiag` already
existed — but they now fire in new situations, and one of them can name a
message you never saw fail before.

### Install your event callback before `start()`

**Restore settlements are parked until `start()`, not emitted from
`initialize_mls`.** Apps routinely call `initialize_mls` before installing a
callback, so anything emitted there would be lost. `resume()` drains them too
(a `pause()`d app that shortens `pendingMessageMaxLifetimeMs` settles messages
while parked).

The parked queue is capped at 8192 settlements, keeping the oldest and reporting
the suppressed count when it drains.

### `message_failed` reasons

| Reason | Meaning |
|---|---|
| `Pending session queue capacity exceeded` | evicted by any of the four pending caps |
| `Pending session lifetime exceeded` | `pending_message_max_lifetime_ms` elapsed |
| `Outbox capacity exceeded` / `Outbox lifetime exceeded` | pre-existing |
| `Recipient is not a valid user ID; queued message cannot be delivered` | restored queue failed the new recipient validation |
| `Outbox entry from a previous version was too large to migrate` | pre-split record over the 4 MiB record cap |
| an unrecoverable outbox record | its record key *is* the message id, so the loss is named |

### `convergence_diag` with stage `pending_state_lost`

Emitted when a whole pending *queue* is unrecoverable. The message ids live
inside the record that would not open, so the `peer_id` is the most that can be
reported. `detail` carries the reason.

### The contract to internalize

- **A dropped record is reported, not swallowed.** Anything the app was told was
  queued gets settled when it cannot be recovered.
- **But only a record that is actually gone is settled.** A record that merely
  could not be read *this session* — seal key unavailable, one refused read —
  stays on disk and produces no event, because settling it would be a terminal
  answer the next launch overturns by restoring the entry and delivering it.
- Therefore: **do not treat a quiet startup as proof everything restored.** Treat
  `message_failed` as proof that something did not.
- A retry of a failed `initialize_mls` can settle the same id twice. A duplicate
  terminal event is deliberate — it is a far smaller lie than silence. Make your
  handler idempotent.

### 11.1 `messageDecryptionFailed` is advisory, not terminal *(v0.20.1)*

No new event type — but this one changes meaning, and an app that settles a
message on it now settles too early.

A receiver that cannot decrypt or parse an inbound frame used to drop it and
send a delivery ACK anyway, so the sender marked the message delivered and
stopped retrying: silent loss behind an ACK claiming the opposite. It now
**withholds the ACK**, which is what lets the sender's resend deliver — and for
a DM that resend is re-sealed against the peer's current session, so it carries
a live ratchet generation rather than replaying bytes that already failed.

The consequence for your event handler:

| Event | Before | Now |
|---|---|---|
| `messageDecryptionFailed` | effectively terminal — one per lost message | **advisory**, once per failed *attempt*, bounded by the sender's ACK retry budget |
| `messageFailed` | terminal | terminal — **settle here** |
| `fileReceiveFailed` | terminal | terminal — **settle here for media** |

**What to change.** If your UI marks a message lost, removes it from a list, or
resolves a promise on `messageDecryptionFailed`, move that to `messageFailed`
(or `fileReceiveFailed` for media). Treat `messageDecryptionFailed` as "this
attempt did not decrypt" — useful for diagnostics, and expect repeats for the
same message. Make the handler idempotent, as with the settlements above.

Media has no sender-side re-seal (chunks are re-encoded rather than replayed),
so an undecryptable chunk recovers the way an interrupted transfer already
does: the withheld ACK drives the media outbox to surface `MediaResendRequired`
and the app re-supplies the bytes.

**What did not change is the re-key.** Only a proven epoch mismatch tears down
and rebuilds a session. These failures withhold the ACK but never re-key —
turning every malformed frame into a session teardown would be an unbounded
churn vector. And **failures *after* a successful decrypt stay terminal and
still ACK** (an empty or non-UTF-8 plaintext, a decrypted media body that does
not parse): the generation is spent, so no resend could ever deliver.

All of the above sits under the existing `encryption.cryptoRecoveryEnabled`
kill switch (default on); setting it `false` restores the previous
drop-and-ACK. One related change is deliberately **not** under that switch: a
media chunk failing its identity binding is now answered with silence, matching
what the text path has always done, because it governs what the receiver
reveals to whoever injected the frame rather than whether anything can be
recovered. A repeated injection of the identical frame therefore re-emits
`MEDIA_SENDER_GROUP_MISMATCH` on each attempt instead of being suppressed by
dedup after the first — the rate is the signal, as with `SESSION_REKEY_TRIGGERED`.

### 11.2 `secure_session_failed` no longer implies the session is gone *(v0.21.0)*

The event has always meant "an establishment *attempt* failed", but until now
every path that fired it also left no live session, so tearing down session
state on it happened to work. `v0.21.0` adds the first counter-example: a
session Welcome refused for carrying an unprovable identity
([§14](#14-your-identity-is-derived-not-chosen-v0210)'s leaf binding) is
refused **non-destructively** — the Welcome is declined, a
`GROUP_LEAF_IDENTITY_UNPROVEN` security warning fires alongside it, and the
session you already had with that peer keeps working.

**What to change.** If your app clears conversation encryption state, resets a
"secure" indicator, or re-triggers establishment on `secure_session_failed`
alone, stop — the peer may still be reachable over the surviving session.
Settle session liveness on `secure_session_established` and actual send
results; treat `secure_session_failed` as a diagnostic about one attempt.


### 11.3 `relay_promoted` and `relay_demoted` can now actually fire *(v0.22.0)*

The SDK has carried a complete battery-aware relay policy for several releases:
DORS scores energy, the relay role promotes and demotes, and message forwarding
refuses to spend the last few percent of somebody's battery carrying other
people's traffic. All of it read the charge out of a per-transport metrics map
that nothing ever wrote to. The policy was complete and unreachable, so on every
real device the relay role was never evaluated, `relay_promoted` and
`relay_demoted` could not fire, and forwarding always took its "unknown battery
means willing" branch. The floor that exists to stop a dying phone relaying was
decorative.

`v0.22.0` lands the feed on the `TransportManager` and merges it into the two
snapshot loops that build the metrics map, so everything downstream of it comes
alive at once. Three consequences, none of which changes a signature:

- **Nothing happens until your app supplies the feed.** Call
  `setBatteryState(level, isCharging)`. Prefer it over `setBatteryLevel(level)`:
  a plugged-in device is deliberately excused the soft floor, and reporting the
  level alone strips relay duty from exactly the devices that should keep it. An
  app that calls neither gets the same nothing it got before, now documented
  rather than accidental.
- **Once the feed arrives, forwarding can stop.** A device under the floor now
  declines to carry other people's frames, which it never did before. That is
  the floor working rather than a regression, and it is the whole point of
  reporting the level.
- **React Native only: `allowRelay` and `minBatteryForRelay` were ornamental and
  now take effect.** Both crossed the bridge and were then parsed by nothing,
  because only `relayPriority` was read. An app that set `allowRelay: false` and
  watched the device relay anyway will now see it stop.

**What to change.** Subscribe a platform battery observer (`BatteryManager` on
Android, `UIDevice` on iOS) and push into `setBatteryState`; this release ships
the API, not the subscription. Then re-read any `relay` config you set while it
was inert, because those values now decide behaviour instead of being recorded
and ignored.
---

## 12. Build and packaging

### 12.1 React Native iOS: delete your manual `pod 'MeshSdk'` line *(v0.20.0)*

**This is the one change in this document that can stop an iOS build outright,
and it is the only step required.** Open `ios/Podfile` and delete:

1. Any `pod 'MeshSdk', ...` line, with or without `:modular_headers => true`.
2. Any `post_install` hook that configured `MeshSdk` — in particular one setting
   `DEFINES_MODULE`, `SWIFT_INCLUDE_PATHS`, `LIBRARY_SEARCH_PATHS`, or
   `OTHER_LDFLAGS` for it. The podspec now sets what is needed; a hook naming
   `$(PODS_TARGET_SRCROOT)/Generated` points at a path that no longer exists.
3. Any flag naming `offline_protocol_uniffi_sim` or `offline_protocol_uniffi_device`.
   Those two archives are gone, and linking them fails with *library not found*.

Then `pod install`. Its output should list `MeshSdk` under "Auto-linking React
Native modules".

If a `pod 'MeshSdk', :path => '.../mesh-sdk/ios'` line survives the upgrade,
`pod install` fails immediately with a "no podspec found" error naming that
path — loud, not silent. Deleting the line is the fix.

**What changed and why.** Two packaging defects were fixed together:

- **iOS autolinking is enabled.** It was off because the podspec lived in the
  package's `ios/` directory, and React Native resolves a dependency's podspec by
  globbing `*.podspec` in the package root only, without recursing — so
  autolinking could never see it and every consumer had to declare the pod by
  hand. `MeshSdk.podspec` now sits at the package root.
- **The native binary is an XCFramework.** It previously shipped as two loose
  archives (`..._device.a`, `..._sim.a`) declared through `vendored_libraries`,
  which made CocoaPods emit an unconditional `-l` for *both* into the app's link
  line. Simulator builds then tried to link the device archive and failed on the
  architecture mismatch. The podspec's own sdk-conditional `OTHER_LDFLAGS` could
  not prevent this: they sat in `pod_target_xcconfig`, and the flags that matter
  are on the app target, which a podspec cannot reach. Slice selection is now
  CocoaPods' job, and it gets it right without help.

**Simulator builds work.** If you had concluded this SDK was device-only, that
was this bug. Both slices have always shipped in the npm package — the publish
gate refuses to publish without the simulator slice — but the linker flags made
the simulator one unusable. No workaround is needed now, and any workaround you
carried must be removed per the list above.

Nothing else changes: same package name, same import, no JS/TS API change, no
wire-format change, Android untouched.

### 12.2 Regenerate UniFFI bindings

**Regenerate UniFFI bindings.** The UDL changed: a new
`ProtocolStateStorageProvider` callback interface, the two-argument
`initialize_mls`, `[Throws=ProtocolError]` on the three config updaters, and
`pending_message_max_lifetime_ms` on `RetryConfig`.

```bash
./scripts/generate-bindings.sh   # after UDL changes — Swift, Kotlin, Python, Ruby, Java

cd bindings/react-native
npm run build:uniffi:all         # or :ios / :android
```

Requires the `uniffi` CLI at the version the workspace pinned at the time
(`0.30.0` for this release; see `crates/offline-protocol-uniffi/Cargo.toml`
for the current pin).

**React Native native rebuild required** — new source files are compiled in:

| Platform | New files |
|---|---|
| iOS (`MeshSdk.podspec`) | `ProtocolStateStorage.swift`, `StorageNamespace.swift`, `LegacyStoreAdoption.swift` |
| Android | `ProtocolStateStorage.kt`, `StorageNamespace.kt`, `LegacyStoreAdoption.kt` |

Run `pod install` for iOS. A JS-only update will not pick these up.

**Android test dependency:** `org.robolectric:robolectric:4.16` was added to
`testImplementation`. The `build.gradle` react-native detection also now checks
for `react-native/android/` rather than just the package directory, so newer RN
packages no longer resolve to an unversioned `react-android` dependency.

Events cross the FFI as JSON strings, so **event field changes need no bindings
regeneration** — only `bindings/react-native/src/types.ts`, which can drift.

### 12.3 Native iOS: bump the Swift package, not a hand-built XCFramework

**Applies to native Swift apps** that depend on `OfflineProtocolSDK` from
[`offline-protocol-swift`](https://github.com/Offline-Protocol/offline-protocol-swift)
(see [ios-native-distribution.md](ios-native-distribution.md)).

**What to do on an SDK upgrade**

1. Read [CHANGELOG](../CHANGELOG.md) and the version-tagged sections in this
   file for every release between yours and the target, before you bump. The
   package is 0.x, so a minor release can break the API, and `from:` accepts
   any later 0.x. Regenerating bindings (§12.2) applies only when you compile
   the bridge yourself, not when you consume a release package.
2. Bump the package version in Xcode (**File → Packages → Update to Latest Package
   Versions**) or raise the `from:` / exact version in `Package.swift` to match the
   SDK release you are adopting (`X.Y.Z` aligns with the main repository tag).
3. Clean-build the app. You do **not** need to rebuild `liboffline_protocol_uniffi.a`
   or stitch an XCFramework unless you maintain a fork built from source
   ([ios-integration.md](ios-integration.md#advanced-build-the-bridge-from-source)).

**If your app already has accounts, keep its storage**

Before 0.34.0 the package's Keychain store was internal, so an app on 0.28.0 to
0.33.0 initializes MLS with its own `MlsStorageProvider` and
`ProtocolStateStorageProvider`, or with `initializeMlsWithFileStores`. Keep
doing so after the upgrade. `OfflineProtocolReferenceStorage` opens stores
under the SDK's own per-account namespace, which hold nothing for an account
your app created: switching an existing account to it starts a fresh MLS
identity, with an empty outbox and an empty block list, and every session and
group from the old identity stops decrypting. `adoption.warning` does not
report this. It covers only the store the SDK itself wrote before storage was
split per account, and it is nil here. Use the reference storage for new
installs, or move existing accounts only with a migration you write and test.

**What the release train publishes**

Each `vX.Y.Z` GitHub release attaches the SwiftPM XCFramework archive and the
assembled package tree (`offline-protocol-X.Y.Z-swift-package.tar.gz`). The
distribution repository pulls those assets and tags `X.Y.Z`; SPM resolves that
tag to a fixed revision, so integrators upgrade by version, not by copying
Rust build artifacts.

**If you vendor a tarball instead of the distribution repo**

Verify both assets with `gh attestation verify <asset> --repo Offline-Protocol/offline-protocol-sdk`,
then check that the `checksum:` in the tarball's `Package.swift` equals
`swift package compute-checksum offline-protocol-X.Y.Z-swiftpm-xcframework.zip`
for the zip from the same release, and replace your vendored tree. Do not edit
generated sources by hand.

---

## 13. Upgrade test checklist

Run these against a build of your **previous** version, then upgrade in place.

**Migration correctness**

- [ ] An install with queued (undelivered) messages still has them after upgrade,
      and they deliver.
- [ ] An install with blocked peers still has them blocked after upgrade. *(This
      is the sharpest failure mode — verify it explicitly.)*
- [ ] MLS identity survives *within a release line*: existing sessions still
      decrypt and existing groups still work. **This does not hold across
      [§14](#14-your-identity-is-derived-not-chosen-v0210)** — the identity
      becomes the MLS credential there, so every session and group from a
      pre-§14 build is invalidated by design. Upgrading across §14, verify the
      opposite: that peers re-establish cleanly from fresh key packages rather
      than appearing stuck.
- [ ] Multi-account installs: exactly one account inherits; the others log the
      `error` diagnostic and start clean without crashing.
- [ ] Uninstall removes protocol state (Python: verify your installer removes
      `state_root`).
- [ ] Kill the app mid-first-launch, relaunch: the sweep resumes and converges.
- [ ] A failed `initialize_mls` is surfaced and retried, not treated as success
      ([§1.9](#19-initialize_mls-failure-modes-moved-in-both-directions)).

**New rejections**

- [ ] No code path sends to a `:`-containing recipient (`unresolved:`, `did:`,
      `npub:`) — including presence, typing, read receipts, and service
      requests.
- [ ] Oversized text sends are caught at your composer, not surfaced as an
      opaque error.
- [ ] No reliability config passes `0` for `maxTrackedMessages` or
      `retentionTimeSecs`.
- [ ] Swift: all three `update*Config` calls compile with `try` and handle the
      throw.

**Events**

- [ ] Event callback is installed **before** `start()`.
- [ ] `message_failed` handler is idempotent and can render a burst without
      looking like a mass failure.
- [ ] `convergence_diag` / `pending_state_lost` is at least logged.
- [ ] RN: `Failed to apply … configuration` warnings are surfaced, not buried.

**Custom providers only**

- [ ] `store` is durable before it returns (test with a forced power loss or an
      fsync-counting fake).
- [ ] `load` refuses over 8 MiB without allocating it.
- [ ] Destroyed records report `CorruptedData`; transient failures report
      `LoadFailed`.
- [ ] Entries are addressed by digest, not by an encoding of the key.
- [ ] A custom `MlsStorageProvider` reads through to your previous location, or
      you migrated the pre-split key types yourself
      ([§1.6](#16-the-custom-mlsstorageprovider-upgrade-trap)).

---

## 14. Your identity is derived, not chosen (v0.21.0)

**`ProtocolConfig.userId` is gone.** It is replaced by `profile`, and the two
are not the same thing wearing a new name.

`userId` used to be your identity on every surface at once: the app picked a
string and that string *was* the device — its `sender`, its `recipient`, its
`peer_id`, and the thing peers trusted. Nothing authenticated it, so
impersonating someone cost typing their name.

Now the device holds an Ed25519 identity key and its address is the hash of
that key, rendered `off1…`. Peers verify an address by re-deriving it from the
key its owner presents, so claiming one you do not hold a key for is not
possible rather than merely discouraged.

`profile` is what is left of the old field's *other* job: choosing which stored
identity this instance runs as. It never leaves the device.

```diff
  const protocol = new OfflineProtocol({
    appLabel: 'my-app',
-   userId: currentUserId,
+   profile: currentUserId,
  });
```

Keeping the same string in `profile` that you passed as `userId` keeps you in
the same storage namespace — the namespace is still
`SHA-256(domain ‖ 0x00 ‖ appId ‖ 0x00 ‖ <that string>)`, unchanged. An app with
one account per install can pass a constant like `'default'`.

### Read your address instead of assuming it

```ts
const address = await protocol.localAddress();   // "off1q..." or null
```

It is `null` until startup completes, because the key that defines it lives in
storage that is not open before then. The `identity_ready` event carries the
same value at the moment it becomes known:

```ts
protocol.on('identity_ready', ({ address }) => setMyAddress(address));
```

Equivalents: `local_address()` in Rust and Python, `localAddress()` over
UniFFI.

### What this breaks in your app

**Read this before you re-key anything.** The single most common way to get
this migration wrong is to conclude "our user id changed, so everything keyed
by it must change". That is half right, and the wrong half destroys data.

The migration splits in two, and only one side moves:

| | Keyed by | Changes? |
|---|---|---|
| **Your own** storage — your local DB filename, MMKV/UserDefaults namespace, cache directories, the SDK storage namespace | the string you pass as `profile` | **No.** Keep passing the same string you passed as `userId`. |
| **Peer** identity — `recipient`, conversation keys, contact rows, group rosters | the peer's `off1…` address | **Yes.** |

`profile` never goes on the wire and no peer ever sees it. Passing your old
`userId` through unchanged is not a migration shim — it is the intended use,
and it keeps every namespace you derived from that same string intact.

With that split in mind:

- **Sending.** `recipient` must be a peer's address. A username reaches nobody.
- **Comparing.** "Is this message mine?" compares against `localAddress()`, not
  against the profile.
- **Storing peer-keyed rows.** Conversation rows, contact records, and group
  membership keyed by a *peer's* username must be re-keyed by that peer's
  address. There is no mapping from the old peer ids to the new ones — those
  identities genuinely changed.
- **Storing self-keyed state.** Leave it alone. See the two traps below.
- **Displaying.** An `off1…` string is not a name. Keep your own display names
  (the `senderName` / `accepterName` fields already carry them) and treat the
  address the way you would a phone number: the thing you route on, not the
  thing you show.

### Two ways this fails silently

Both of these were hit by a real app during this migration. Neither throws,
neither logs, and both look like a successful launch.

**1. A per-user database or namespace opened under the new id.** Code shaped
like this is extremely common:

```ts
const db = open(`db-${userId}.sqlite`);       // or `user-${userId}` for MMKV
```

An `off1…` address passes the usual identifier validation (it is plain
lowercase alphanumerics), so this **opens a different, empty database**. No
error, no fallback — the entire message history simply stops existing, and a
fresh empty store looks exactly like a first launch.

*Fix:* feed these the value you pass as `profile`, not the address.

**2. A teardown/switch check that reads the id change as an account switch.**

```ts
const shouldWipe = nextUserId !== tornDownUserId;   // now true for everyone
```

If an id-changed comparison gates wiping SDK state, upgrading looks like every
user switched accounts, and the app wipes its own MLS sessions on first launch.

*Fix:* compare profiles, which do not change.

The general rule: **if a string was doing double duty as "who I am" and "which
storage is mine", the second job stays with `profile`.** Only the first job
moves to the address.

### Cold contact by username

Reaching someone by typing their username was only ever possible because
usernames were addresses. Two paths give it back, and they are not equivalent.

**Invite/QR is the primary path, and permanent.** `createInvite()` produces a
compact blob carrying `{address, pubkey, petname?, sig?}`, and `parseInvite()`
verifies it offline: `derive_address(pubkey) == address` is checked at scan,
before `create()`. Nothing about this is transitional — the out-of-band
confirmation a scanned code represents is what makes the directory below safe.

**A signed username directory is additive, and off by default.** Setting
`transports.nostr.usernameDiscoveryEnabled` publishes a record binding this
install's profile to its address and enables `resolveUsername()`. It is
deliberately opt-in: publishing binds a human-readable name to an address in a
public place, where the mapping *is* the payload.

The directory is **not authoritative** — anyone may claim any name — so a
resolution returns the whole set of claimants in one `username_resolved` event
and a human must choose. Do not auto-select, and store the address rather than
the name. See [docs/spec/username-discovery.md](spec/username-discovery.md).

**If you already run an account system, do not wait for that layer.** A serverless
discovery record is the right design for peers with no infrastructure, and the
wrong one for an app that already has authenticated accounts and unique
usernames — it is squattable by construction, where your own directory is
authoritative. Binding an address to an account needs no new SDK surface; the
four primitives already ship:

1. Client calls `getIdentityPublicKey()` and `localAddress()`.
2. Client signs a server-issued nonce with `signData(nonce)`.
3. Server checks the signature and that `deriveAddress(publicKey) === address`.
4. Server stores the address on the account row and serves it from its existing
   user lookup.

That gives reach-by-username with your own uniqueness guarantees, and it stays
the better answer now that the discovery layer has shipped: yours is
authoritative and unsquattable, and the serverless directory by design is
neither.

### There is no in-place migration, and that is deliberate

Changing the identity changes the MLS credential, which invalidates every
existing session regardless of anything else — and 1:1 session slots are named
after the two ids, which OpenMLS cannot rename. So this release starts a fresh
identity world: old sessions do not carry over, and peers on an older build
fail cleanly at credential verification rather than half-working.

Old containers are left untouched rather than deleted, so nothing is destroyed
on upgrade. Clean them up when you are confident, by passing the *old* user id
where `wipePersistedState` now expects a profile:

```ts
await protocol.wipePersistedState(appId, oldUserId);
```

### Relay-backed deployments

Relay accounts, JWTs, and group rosters move into address space with the
server-side change; a build that sends address-shaped ids to a relay that still
expects usernames will fail its identity check. Sequence the relay first.

### Trust-on-first-use is gone

Deriving the identity from the key makes the pin store redundant, so it is
deleted. There is no `resetTofuForPeer` and no `tofu_reset` event, and the
`TOFU_KEY_MISMATCH` / `TOFU_STORE_FULL` / `SIGNATURE_DOWNGRADE` warning codes no
longer exist.

**What replaces them.** A control message is accepted only if it carries an
Ed25519 signature *and* the key that produced it re-derives to the address in
`sender`. That check has no first-contact window — the pin store's weakest
point, where whoever claimed a name first became its owner — so impersonation
goes from winning a race to finding a 160-bit second preimage (~2^160). That is
the cost of aiming at an address that already exists. The birthday bound on the
same truncation is ~2^80, which produces two keys sharing one address rather
than a chosen peer's address — a deliberate trade against BLE frame budget,
documented on `Address::HASH_LEN`.

**Three behaviour changes to plan for:**

1. **Unsigned control frames are refused, always.** Previously they were
   accepted from any peer without a pin, and refused only from peers with one
   (or under `requireTransportIdentity`). Now every security-gated control
   prefix must be signed. In practice this means **`initializeMls` is
   mandatory** — an instance that never initializes has no identity key, so its
   control traffic is dropped by every peer. The relay server's own answers
   (`__GROUP_CREATED__`, `__GROUP_MEMBER_ADDED__`, `__GROUP_MEMBER_REMOVED__`,
   `__GROUP_INFO__`, `__USER_GROUPS__`, `__GROUP_ERROR__`) are exempt, because
   no peer signs them; that exemption is narrow — relay ingest only, and only
   for frames the relay did not attribute to a peer.
2. **`SENDER_ADDRESS_MISMATCH` replaces `TOFU_KEY_MISMATCH`, and means something
   stronger.** The old code was ambiguous: a peer who reinstalled looked exactly
   like an impersonator, which is why a reset action had to exist. The new one
   is not ambiguous. A peer who reinstalls gets a new key and therefore a **new
   address**, arriving as a new contact. If you see this code, the frame was
   signed by someone who is not who they say they are. Surface it as such; do
   not offer a "trust anyway" affordance.
3. **Relay-native member-removal reconciliation is now inert.** A
   `__GROUP_MEMBER_REMOVED__` frame is authorized off its *wire* `sender`, which
   must be a group admin. The relay's own answer is injected unattributed (that
   is what the exemption above requires), so its placeholder sender can never be
   an admin: the frame is dropped and **no `group_member_removed` event fires**.
   Before this release the bridges passed the relay-reported `removed_by` as the
   sender, so the reconciliation could take effect for an admin no pin had been
   established for yet.

   The path the SDK itself uses is unchanged and still works: the removing admin
   sends a signed `__GROUP_MEMBER_REMOVED__` directly to the removed member
   (`removeMember`). **If your app removes members by calling the relay
   directly**, the other members will no longer see the roster update — drive
   removals through the SDK instead, or wait for the follow-up that moves relay
   answers onto dedicated FFI entry points (the same work that closes the
   exemption's residual). `__GROUP_MEMBER_ADDED__` is unaffected: its handler
   reads the payload and runs no sender check.

`requireTransportIdentity` keeps its `false` default and no longer gates the
signature requirement. Its one remaining effect is to reject control frames that
arrive with no transport peer identity at all — which on a deployment running
Nostr or sender-less relay delivery rejects their entire control plane. Leave it
off unless you run neither.

---

## 15. The learned-route API is gone (v0.23.0)

Eight methods and four types were removed from every binding:

| Removed | Surface |
|---|---|
| `learnRoute`, `getBestRoute`, `getAllRoutes`, `hasRoute`, `removeNeighborRoutes`, `cleanupExpiredRoutes`, `getRoutingStats`, `updateRoutingConfig` | UniFFI, React Native (TS/Kotlin/Swift), Python |
| `RouteEntry`, `RoutingStats`, `GradientRoutingConfig`, `PathConfig` | dictionaries and their TypeScript interfaces |
| `ProtocolConfig.path` (`forwardToTopK`, `maxCongestionLevel`) | config, every language |

**Delete your calls; there is nothing to replace them with.** The table they
read and wrote was never consulted by the delivery path: forwarding chooses
among the neighbors a device can address at that moment, and always did. A
route recorded through `learnRoute` changed nothing, and `getBestRoute` answered
from a table no frame ever followed. Keeping the surface implied a routing layer
that did not exist.

If you passed a `path` section in your config, drop it. It was parsed and
carried to the engine, which never read it.

Applications that never called these methods (the expected case, since nothing
in the delivery path depended on them) need no changes beyond removing the
config section if present.

## 16. Replicated documents are available, 1:1 and in groups *(v0.23.0)*

A new `DataStore` object ships on every binding: offline-first documents any
member of a space can edit while disconnected, merging deterministically when
replicas meet again. Messaging is synced events; this is synced state. Two
peers with a secure session converge on the documents they share, and so does
every member of a group.

**Existing applications need no changes.** `data.enabled` defaults to `true`,
but nothing is persisted until a document is written, nothing is sent until a
document is shared, and no existing API changed shape. An application that
never opens a store pays nothing at rest and nothing on the wire; set
`data.enabled` to `false` if you would rather the layer refuse outright. Skip
the rest of this section if you are not using it.

### What replicates, and with whom

A space replicates with the scope its name refers to:

| Space name | Replicates with |
|---|---|
| A peer's address | That peer |
| A group id (`groupId` from `createGroup`) | Every member of that group |
| Anything else | Nobody; it stays on the device |

Nothing else needs configuring, and there is no sharing call: the space name
*is* the sharing decision.

A group space uses the group's own roster, so adding or removing a member
changes who replicates without any second membership list to maintain. A
change is encrypted once for the whole group rather than once per member.

**A group replicates only when every member is running a build that supports
it.** Group replication is negotiated separately from 1:1, because an install
shipping only the 1:1 layer would display a group replication frame to its
user as raw text. A single member on such a build stops the group's documents
replicating for everyone until they upgrade, and the SDK will keep probing
them. 1:1 spaces are unaffected. There is no event for this today; if a
group's documents are not converging, check that every member is on a current
build.

A document too large to catch up inside a single frame is reported rather than
sent.

Replicas that stay in contact converge. Two that are separated by a partition
outlasting a compaction may not, because compaction deletes the history a
change made on the other side depends on. Nothing is lost on either device and
nothing crashes; the documents simply stay apart, and the refusal is logged.

**Deleting a document does not delete it from the peer, and does not keep it
deleted here.** *(True of this release. A later release adds `removeDoc`,
which does remove a document everywhere; see the removals section at the top
of this file. `deleteDoc` itself still behaves exactly as described here.)*
There are no deletion tombstones in this release. `deleteDoc`
removes the records on this device, and the peer's next version offer names the
document again, so it is recreated and refilled from their copy. In a space
named after a peer, treat deletion as local cleanup that replication may undo,
not as a way to remove content: to retire content from both sides, empty the
document (deletions inside a document replicate like any other change); to stop
a space replicating at all, use a space name that is neither a peer address
nor a group id. The
same is true of `wipeAll()` on a running engine, for the same missing
tombstone: see the storage section below.

### Turning it on

```typescript
const protocol = new OfflineProtocol({
  appLabel: 'my-app',
  profile: 'default',
  data: { enabled: true },
});
await protocol.start();

const store = new DataStore();
await store.mapSet('space-1', 'profile', 'fields', 'name', {
  kind: 'text',
  value: 'Ada',
});
await store.flush('space-1', 'profile');
```

`enabled` defaults to `true`, so the block above is showing you the flag
rather than requiring it. It was `false` while the layer could store documents
but not replicate them, because advertising a capability with no sync behind it
invites peers to expect a sync that never comes; both halves ship together, so
the switch is on.

### Storage: nothing to configure, but one thing to know

Documents live wherever protocol state already does, so there is no setup.
If you point them somewhere else — `DataStore.withStorage(protocol, provider)`,
or `DataConfig::storage` in Rust — then **`wipePersistedState()` no longer
covers your documents.** It clears the account directory of the *default*
provider, which your backend is not inside. Call `DataStore.wipeAll()` on
logout as well, or documents outlive the account that created them. `wipeAll()`
throws if the backend refused any delete, and that error is the only signal
that records survived the wipe: treat it as a failed logout rather than
logging it, because nothing inside the application will show the difference.

**A wipe is only durable once replication has stopped.** It is the same
missing tombstone described above: nothing distinguishes a space this device
wiped from one it has never seen. (Still true in every later release: a wipe
records no removals, because a logout has to leave a custom backend empty.
`removeSpace()` is the call that clears the room.) Called while the engine is still running
with live sessions, every document comes back, from both directions. The
peer's next version offer names the documents and they are recreated and
refilled from the peer's copy, and an offer of our own naming nothing reads to
the peer as a replica that has never seen the space, which it answers with all
of it. There is no error and no event; the documents simply return. On the
logout path this does not bite, because the engine is being torn down anyway.
Anywhere else, stop it before wiping, and read `wipeAll()` as clearing this
device rather than as deleting content.

Verify any custom backend with `runStorageConformance(provider)`: an empty
`failures` array is the definition of supported. Reference adapters live in
[`examples/storage-adapters/`](../examples/storage-adapters/README.md).

Two things to know about the seam. Sealing covers record **values**, not
record **keys**: a backend sees `{space}/{doc}`, so treat space and document
names as metadata and do not put secrets in them. And switching backends
while documents are open migrates each open document into the new backend
before it returns, so if the migration cannot be written the switch fails and
nothing moves.

### Four new error codes

`DataDisabled`, `DataStorageUnavailable`, `DocTooLarge` and `DataCorrupted`
are appended to the error enum. Appended, so existing codes keep their
positions and no existing mapping changes — but a `switch` with an exhaustive
default may now reach it.

`DocTooLarge` is the one worth handling deliberately: a document is capped at
1 MiB compacted, with a `data_doc_size_warning` event at 768 KiB. When the cap
is passed the breaching change **is still durable** (refusing it would lose
work the user believed they had made), and deletions keep working while growth
is refused. So the recovery is: hear the warning, prune before the cap; and if
you hit it, delete content and the document resumes accepting edits.

### Two new events

`data_changed` and `data_doc_size_warning`. Both are ordinary events with no
one-shot semantics, so a listener that ignores unknown types needs no change.
`data_changed` fires **after** the change is durable, so a UI that re-renders
on it is rendering state that survives a restart.

### Rust consumers who only want messaging

The CRDT engine adds roughly 1.5 MB. Native crates.io consumers can drop it:

```toml
offline-protocol = { version = "0.24", default-features = false }
```

The mobile artifact carries it either way: two binding flavors would mean a
runtime FFI checksum mismatch rather than a build error, which is a worse
failure than the bytes.

---

## 17. Two refusals that are new, and one rotation you now owe *(v0.24.0)*

Nothing in `v0.24.0` breaks a build. No binding method changed shape, no type
was removed, and no configuration key you already set means something else.
What changed is what a peer will be refused for, and what your application is
now responsible for scheduling.

### Peers whose key packages claim more than 90 days are refused

RFC 9420 leaves the maximum total lifetime of a key package to the application,
and this SDK defined none, so a package claiming a century was admitted and
stayed usable for establishing new sessions until the century ran out. All
three routes by which a key package this install did not mint is admitted now
refuse a window wider than **90 days**: the 1:1 import, every read of the
contact cache, and a group invite.

**For a fleet running this SDK, nothing changes.** 90 days admits every key
package any released version has ever put on the wire, and a leaf node's 28
days clears it three times over. Closing the gap also fixed the other half:
this SDK was minting 84-day windows while documenting 30, because the builder
was never told a lifetime and OpenMLS applied its own default of three months
plus an hour. A package minted by `v0.24.0` says 30 days because it is 30 days.

**Interoperating with a non-OpenMLS stack is where this bites.** mls-rs
defaults to a one-year lifetime, so a peer built on it is refused at import
with an `InvalidKeyPackage` naming both widths. If you talk to such a peer,
configure its key package lifetime at or under 90 days.

The cap is 90 rather than the bound OpenMLS declares because three months plus
an hour is exactly what an unconfigured build emits: a cap set there would
admit every package this SDK has ever minted with no margin, and refuse any
peer whose skew allowance is a second wider.

### A recorded control frame stops verifying, and the clock is what judges it

The canonical signing payload bound the sender, the message id, the recipient
and the content, and nothing about time, so a frame recorded off the air
verified as well on its tenth delivery as on its first. `offline-ctrl-v2` puts
the frame's timestamp inside the signature, under its own domain. Nothing on
the wire grows, and peers negotiate the payload through `ctrl_versions` in the
key package, so **no application code changes and first contact still converges
in one round trip**.

Two operational consequences are worth knowing before you deploy.

**A new `STALE_CONTROL_FRAME` security warning reports the refusal.** When it
appears across many peers at once, suspect the device's own clock first. The
timestamp is judged against local time, so a device whose clock is wrong reads
every correct peer as stale. Surface it the way you surface other security
warnings; do not treat a single occurrence as an attack.

**`security.control_freshness_enforced` (`controlFreshnessEnforced` in the
bindings, default `true`) turns enforcement off without shipping a new binary.**
It exists for a fleet whose clocks are wrong, and it gives back exactly the
replay this closed, so treat it as a recovery lever rather than a setting to
deploy on.

One configuration interaction: raising `outbox_max_lifetime_ms` above about
7.5 days means this device's own late retransmissions of signed control frames
can be refused as stale by the peer they finally reach. Ordinary messages are
unaffected, and the 7-day default sits well inside the window.

### Rotating a session is now yours to schedule

Post-compromise security arrives when a commit rotates a member's leaf in the
ratchet tree, and this SDK originates one on a re-key. Nothing scheduled a
re-key: one fired on an epoch desync, which is a fault rather than a cadence.
A pair that never forked therefore never rotated, and the window a stolen key
stays useful for was bounded by nothing.

```swift
let rotated = try protocol.rekeySession(peerId: peer)
```

`rekeySession` / `rekey_session` exists on every binding and returns a boolean.
**`false` is not a failure**: it means the per-peer rate-limit window has not
lapsed, and a caller on a fixed schedule that briefly outruns the floor is
behaving correctly, so a later call succeeds. An error means the rotation did
not happen, and **a rotation that fails changes nothing** — the reset is
advertised before the local session is torn down, so the session is still
intact and still usable. Rotate while the peer is reachable and treat a failure
as "try again later".

The right cadence is yours, because what a rotation costs a mains-powered lock
and a phone on a metered link are different answers and nothing on the wire
distinguishes them. It matters most against a leaf node, which never commits at
all, so every rotation in such a pair is the phone's to originate. Queued
messages survive a rotation, sealed at flush time against whatever session is
current then.

### If you build firmware

`offline-protocol-leaf` is new, and a constrained device that speaks this
protocol is a peer rather than a class of peer: the same frames, the same
envelope, the same trust gates. Four obligations sit with the integrator and
none of them is revealed by a passing build. Start at
[docs/spec/leaf-provisioning.md](spec/leaf-provisioning.md), and read
[docs/spec/ble-framing.md](spec/ble-framing.md) for the link itself.

### Rust consumers

`EncryptedMessage::from_bytes`, `EncryptedMessage::from_base64` and
`GroupId::new` now return `SealedError` rather than `MlsError`, the envelope
codec having moved into the new `offline-protocol-sealed` crate. `From<SealedError>`
exists for both `MlsError` and the engine's `Error` and passes the inner
message through, so every rendered error string, every FFI error code and every
wire byte is what it was. Only code that matches on those functions' error type
directly needs a change.

---

## 18. Settings you already pass start applying on iOS *(v0.24.1)*

Nothing in `v0.24.1` changes shape. No method signature moved, no type was
added or removed, and the upgrade is a version bump. What changed is that a set
of React Native methods reached the iOS engine for the first time, so
configuration your application has been passing all along stops being
discarded. **Read this before you roll it to a fleet**, because a device can
start or stop doing something on this release that it has done, or not done,
since `v0.22.0`, and nothing in your code will have changed.

**React Native on iOS only.** Android was never affected: its dispatch is by
method name and position, and the Kotlin side of every method named here was
correct throughout. Applications consuming the Rust crates directly are not
affected either.

### An iOS device told not to relay has been relaying anyway

`updateRelayConfig` and `getRelayConfig` were never declared in the bridge, so
from `v0.22.0` onward every `relay` setting handed to `create()` was dropped on
iOS behind a `console.warn` and the engine kept `RelayConfig`'s own defaults:
`allowRelay: true`, `minBatteryForRelay: 30`, `relayPriority: 'auto'`. The
direction of the surprise is the opposite of the usual one, because the
defaults are permissive. **The settings that were ignored are the ones that
turn something off.**

- `allowRelay: false` never reached the engine, so the forwarding gate on an
  iOS device you meant to keep out of the path has been open since `v0.22.0`,
  carrying other people's traffic whenever the mesh handed it any. It closes on
  this release. If some of your mesh's delivery has been leaning on those
  devices, that capacity goes away with it, so this is a topology change and
  not only a settings fix.
- `allowRelay: true` is what the engine already had. Nothing changes.
- `minBatteryForRelay` above 30 was ignored and the device relayed down to
  30%; your stricter floor applies now. Below 30 it stopped earlier than you
  asked, and now goes as low as you set.
- `relayPriority` inside the config block was dropped, but `setRelayPriority()`
  is a separate bridge method that always resolved. A device configured through
  that call has been honouring it all along.

The battery feed the floor reads is live for the first time here too, and it
was not merely absent: `setBatteryLevel` received the bit pattern of an object
pointer, a large positive number that the surrounding `min(100, max(0, …))`
clamped to 100, so every call told the engine the device was fully charged.
`setBatteryState` was not in the bridge at all. Both carry the real charge now,
which means a device that stays on the relay path will drop off it when its
charge falls under the floor, where before the floor could never bite. If your
application never calls either method, wire one to the platform's charge
notifications before you rely on `minBatteryForRelay` at all.

### Logging out erases the account, including the ones before it

`wipePersistedState` kept a pre-rename `userId:` parameter label and has been
uncallable on iOS since `v0.21.0`. It did not fail loudly; React Native could
not find the selector at module load and the JavaScript method was simply
absent, so a logout path that called it rejected with a `TypeError` naming a
function that is not one, which an unawaited call swallows entirely.

The consequence is on disk right now on every affected device: each account
signed out of since `v0.21.0` left its MLS identity, sealed protocol state and
message store behind. The first successful `wipePersistedState` on this release
clears the account it is called for. It does **not** sweep the residue of
earlier accounts, which is keyed by `(app_id, user_id)` as
[§10](#10-storage-is-now-isolated-per-app_id-user_id) describes, so if you need
those gone, enumerate them. A custom data-layer backend still owes
`DataStore.wipeAll()` alongside it, unchanged from
[§16](#16-replicated-documents-are-available-11-and-in-groups-v0230).

### Priority and presence status stop collapsing to their defaults

`sendMessage`, `sendMessageRich` and `sendPresenceUpdate` resolved and ran, but
the priority and status arguments arrived as the bit pattern of an object
pointer rather than the number, which fell through to the `default:` arm every
time. Both defaults are the innocuous-looking value, which is why nobody caught
it: every message an iOS build has sent went out `medium`, and **every presence
update went out `online`, including the ones your application sent to say
`away` or `offline`.** Peers were told the user was present whenever presence
was updated at all.

Both are honoured now, and no call site changes. Priority is what decides who
survives pressure rather than who goes first: a full pending-ACK table evicts a
lower-priority message to admit a higher-priority one, and the retry queue pops
the higher priority first among entries due at the same moment. Until this
release every iOS message competed as `medium`, so nothing marked `critical`
was protected and nothing marked `low` was given up first. The `priority` field
on `ackEvicted` starts carrying real values too.

`forwardMessage` is the one place a caller sees a difference in the
TypeScript's own behaviour: an omitted `priority` used to cross as `null`,
which React Native refused before the Swift method ran, hanging the promise
forever on debug builds. It now resolves to `MessagePriority.Medium` in
TypeScript, matching what `sendMessage` has always done and what the core
already inferred from an absent value. Callers who passed a priority are
unaffected, and release builds never hit the hang.

### Take this promptly even if you use none of the above

Twelve conversions from a JavaScript number array into bytes used a narrowing
initializer that traps rather than one that rejects, so any element outside
`0...255` aborted the process rather than failing the call. These were live in
every release that shipped the method, and the transport ones are driven by
what arrives from a peer rather than by your own code: a malformed BLE
fragment, a Wi-Fi Direct or internet frame, an MLS ciphertext or Welcome, a key
package, or a file chunk. The remaining three aborted `create()` on an
`initialTtl` above 255, and `create()` or `updateDorsConfig` on a negative
DORS `historyWindowSize`.

All of them now reject or clamp, and the rejection surfaces as the promise
failure your call site already handles. This is the reason to schedule the
upgrade rather than fold it into your next feature release.

### After upgrading

- Read `getRelayConfig` back on an iOS device, which now returns what the
  engine holds rather than failing, and confirm it is the policy you meant.
- Exercise your logout path on iOS once and verify the account directory is
  gone.
- If your application publishes `away` or `offline` presence, check what peers
  now see, because until this release they only ever saw `online`.
- If you persist or assert on message priority, re-check the iOS path, since
  it now carries the value you set.

---

## 19. The Reticulum transport's inert configuration is gone *(v0.25.0)*

**Rust crates only, for the removals below.** No binding and no configuration
key changes: none of what follows was ever reachable through the FFI, and the
React Native `transports.reticulum` section (`daemonAddress`, `autoReconnect`,
`maxReconnectAttempts`) is untouched and still read by the native managers.

**One behaviour change, for anyone running a custom daemon.** The bundled
managers now attach with [contract v1](spec/gateway-contract.md#attach): they
expect `Identify` to be answered with `Challenge`, sign and send
`DeclareAddress`, and announce the carrier only on the `StatusUpdate(connected)`
that follows a bound session. A daemon that speaks the earlier shape, `Identify`
answered by nothing in particular and `StatusUpdate` treated as advisory, gets a
transport that connects and never becomes available: the attach times out after
ten seconds and the manager reconnects on its ladder. The frames a daemon has to
send, and the security warnings that explain a refused or mismatched attach, are
in [docs/reticulum.md](reticulum.md#the-attach-handshake).

| Removed | Surface |
|---|---|
| `ReticulumConfig` and its four fields | `offline-protocol-transport` |
| `ReticulumTransport::with_config`, `config()` | `offline-protocol-transport` |
| `ReticulumTransport::should_reconnect`, `increment_reconnect_attempts` | `offline-protocol-transport` |
| `ReticulumTransportBuilder` | `offline-protocol-transport` |
| `RETICULUM_CONNECTION_TIMEOUT_SECS`, `RETICULUM_MAX_PAYLOAD_SIZE` | `offline_protocol_transport::constants` |

**Replace any construction with `ReticulumTransport::new(device_id)`.** There
is nothing to carry across, because nothing was reading the values. Reconnection
belongs to the platform bridge, which holds its own backoff and its own timeout
and takes them from the app's transport config; `reconnect_delay` had no reader
in any crate; and `RETICULUM_MAX_PAYLOAD_SIZE` was a declared intent that no
code path enforced, so treating it as a limit was already wrong.

If you set these fields expecting them to do something, the behaviour you
wanted was never there, and the values you want live in your app's
`transports.reticulum` configuration instead.

---

## 20. The SDK uploads its own telemetry *(v0.26.0)*

**Every binding.** The sink surface, where the SDK handed each telemetry
record to application code as JSON and a separate package (`mesh-analytics`,
never published) classified and uploaded it, is deleted. The SDK now does the
whole thing itself: `enableTelemetry` with the key and app id the developer
portal issued, and nothing else. [docs/telemetry.md](telemetry.md) is the
data inventory and the controls; [docs/privacy.md](privacy.md) the store
disclosures.

| 0.25 | 0.26 |
|---|---|
| `installTelemetrySink(config, listener)`, `onTelemetry(listener)`, `pollTelemetry()`, `uninstallTelemetrySink()` | `enableTelemetry({ apiKey, appId, appVersion })`, `disableTelemetry()` |
| `MeshAnalytics.listener(config)` handed to `installTelemetrySink(MeshAnalytics.recommendedTelemetryConfig(), listener)` | `enableTelemetry({ apiKey: sameKey, appId: sameAppId, appVersion })` |
| `MeshAnalytics.flushNow()` | `flushTelemetry()` |
| `MeshAnalytics.stats()` (`buffered`, `sent`, `dropped`, `sessionId`, `lastError`) | `telemetryStats()` (`buffered`, `sentEvents`, `acceptedEvents`, `dropped`, `sessionId`, `lastError`, `lastFlushAtMs`), `null` until enabled |
| `MeshAnalytics.endSession()` | `endTelemetrySession()` |
| `enabled: () => boolean` in the analytics config | `setTelemetryEnabled(false)` |
| `deviceId: () => protocol.telemetryInstallId()` in the analytics config | `includeDeviceId: true` in `TelemetryConfig` (the same disclosure decision, see [privacy](privacy.md#if-you-set-includedeviceid)) |
| `endpoint` in the analytics config | Gone: the endpoint is fixed at build time |
| `AppState` subscription in the analytics package | Gone: the native module owns the lifecycle |
| `TelemetryConfig.enablePollQueue` | Gone |
| `TelemetryRecord`, `TelemetryListener`, `MetricsFrame`, `TransportStateTelemetryEvent`, `RoutingDecision`, `DeviceCapabilitySnapshot`, `TransportMetricsEntry`, `RetryQueueStatsFrame`, `DeduplicatorStatsFrame`, `RoutingScoreEntry`, `RoutingPhase`, `RoutingReasonCode`, `TransportStatus`, `RelayRole` (TypeScript) | Removed; `TelemetryStats` added, `TelemetryConfig` reshaped |
| Python `install_telemetry_sink(sink, config)`, `uninstall_telemetry_sink()`, `poll_telemetry_frame()` | `enable_telemetry(api_key, app_id, app_version=…)`, `disable_telemetry()`, `flush_telemetry()`, `telemetry_stats()`, `end_telemetry_session()`, `notify_app_state(state)`, `set_telemetry_enabled(bool)` |
| Rust `install_telemetry_sink(sink, config)` (public) | Crate-private; `enable_telemetry(config, TelemetryHost)` and the companion calls. `TelemetrySink` stays a public trait but can no longer be installed from outside the crate |
| Rust `MlsLifecycleEvent` | A `SessionEstablishing` variant added, naming the peer a handshake is starting with. It is what the session summary's handshake latency measures from, and it never reaches the wire. A downstream `match` on this enum with no wildcard arm stops compiling |
| Rust `Event::message_failed(id, String, retries)` and `Event::relay_demoted(String)` | `&'static str` in place of `String`. The pipe forwards these reasons to the ingest unscrubbed, so a `String` made `format!("{err}")` representable at a call site and one such interpolation would ship a peer address. Pass a literal, or a classified token; `WelcomeReasonCode::welcome_failure_reason()` is the static form of the phrase the SDK itself was interpolating |
| UDL `callback interface TelemetrySink` and the twelve dictionaries and enums that typed it | Removed; `TelemetryOs`, `AppState`, `TelemetryStats` and the reshaped `TelemetryConfig` added; `TelemetryConfigInvalid` appended to `ProtocolError` at position 24 |

**What an app that never installed a sink has to do:** nothing. The emit path
costs what it cost before.

**What an app that read the sink for its own dashboards has to do:** the
free event API is unchanged. `onEvent` (`on_event`) still delivers every
protocol event, `getTransportMetrics` and `getBleDiagnostics` still answer,
and both are per-event and unaggregated by design. They do not replace every
record the sink delivered. The MLS lifecycle records, the `MetricsFrame`
snapshots every few seconds, the per-transport state transitions, the
structured routing decisions and the device capability snapshots have no
replacement on the bridge, even where an event such as `transport_switched`
or `dors_transport_selected` covers part of the same ground; the demo's
Diagnostics screen shows what the free API can drive instead.

**What the pipe does differently from the analytics package**, each a named
test: the backoff caps at 15 min rather than 5; a 413 is dropped rather than
split; a 401 or 403 halts sending until the next `enableTelemetry` rather than
dropping the batch and continuing, except a 403 `telemetry_disabled`, which
drops the queue because the portal toggle is off; `Retry-After` is honoured; `Idempotency-Key`
and `User-Agent` headers are sent; requests time out at 15 s (10 s to
connect); flushes are deferred below 15% battery unless charging; and
`reason` goes up as the engine's raw token rather than a classification made
on the device. Everything else, from the session cut to the summary deltas,
matches the package byte for byte in the golden test.

**Durability.** On iOS and Android the batch queue becomes durable when
`initializeMls` runs, which attaches the protocol-state store; a pipe enabled
before that holds batches in memory until then. This is the same in-memory
degradation the analytics package had without async-storage.

**Store disclosures.** The pod now ships a privacy manifest. If your app
declared the analytics package's manifest entries, they are the same three
data types; if you set `includeDeviceId`, add the device-identifier
declaration on both stores, as before.

---

## 21. Delivery state survives a restart, and two defaults grow *(v0.26.0)*

**Every binding. Nothing changes signature; four things change at runtime.**

**Two defaults grow.** `pendingQueue.pendingTtlMs` defaults to 24 hours
(`86400000`) where it was 30 minutes (the Python config record requires the
field, as before, so it inherits nothing), and `reliability.dedup` to
`maxTrackedMessages: 2000`, `retentionTimeSecs: 86400` where it was `1000` and
`3600`. The React Native fallback for an omitted `maxTrackedMessages` is 2000
as well (it was 10000). An application that sets these explicitly keeps its
values; one that omits them gets the larger windows. Memory is unchanged: the
pending queue is still bounded by the per-peer and global count and byte caps,
and the seen set by its count, so a longer window lets entries linger within
those caps rather than raising them.

From `0.28.0` the dedup defaults grow again, to `maxTrackedMessages: 5000` and
`retentionTimeSecs: 604800` (7 days), and both React Native fallbacks follow.
Seven days is how long a sender may re-send one message id, and a re-send the
deduplicator has forgotten fails to decrypt and is never acknowledged, so the
sender keeps re-sending it. **If your config sets `retentionTimeSecs: 86400`**
(the `docs/mesh.md` example used to), delete it or raise it to at least
`604800`; otherwise you keep the one-day window and the repeated re-sends.

**Two things are persisted that were not.** The inbound pending-decryption
queue (`pending_decrypt_entries`) and the deduplicator's seen set
(`dedup_seen_ids`) are written to protocol-state storage, sealed like the
outbox, and restored on the next launch. A restart during a slow handshake no
longer loses the frames parked behind it, and the relay-socket copy of a
message the app already consumed from a push injection is recognised as a
duplicate after a restart instead of reaching a spent ratchet generation. A
persisted pending record older than seven days is dropped on restore and
reported as `PENDING_QUEUE_DROPPED` with reason `expired_persisted`. That
event now also fires for text messages, not only media chunks, whenever the
queue evicts a frame; it is advisory, the frame was never ACKed, and a sender
still retrying resends it. On a downgrade neither record is read: an older
build behaves as 0.25 did, losing parked frames and reprocessing a duplicate,
and the records stay in storage, untouched, until `wipePersistedState` clears
them.

**A direct message the relay could only push is parked.** When the recipient
has no live socket the relay hands the ciphertext to a device push and answers
`MessageSent { pushed: true }`, keeping no copy. The React Native bridges and
the Python relay client report that answer to the core as the `relay_pushed`
reason, and the core parks the message: the pending ACK is dropped, the outbox
entry is kept, the reachability probe is scheduled and the recipient is
presence-watched, as for an unreachable verdict, except that no
`MessageUndeliverable` is emitted for that frame, on the push or on any later
probe of it, because the push may have delivered it. From the application the
message stays parked in the outbox until the recipient is seen again and the
resend is ACKed, or the outbox lifetime ends as for any parked message; a UI
that showed "sending" on a pending ACK and "failed" on `MessageUndeliverable`
shows "sending" for longer. A host that wrote its own relay client against
the internet-transport FFI reports the pushed answer through
`internet_send_failed_with_reason` with reason `relay_pushed`; a client that
reports nothing leaves the message awaiting an ACK as before.

**Inbound message events are held while nothing can take them (React
Native).** `message_received`, `file_received` and
`message_decryption_failed` each report one message the core has already
ACKed and will never restate. Each bridge now holds up to 256 of them, keyed
by message id, while JavaScript has no listener or no live React instance,
and replays them on subscribe and on foreground; the TypeScript layer does the
same across the gap to the app's first `on()`. An application whose first
`on()` comes after a message arrived (a push injection before the first
subscribe, a backgrounded app) now receives that message on subscribe rather
than never. Held events are scoped to the session that produced them, so a
message held for a torn-down account never surfaces in the next one. Nothing
to change, unless the app assumed that subscribing late meant nothing had
happened.

---

## 22. Documents can be removed from every replica *(v0.27.0)*

Replicated documents can be removed from every replica of a space. No
existing call changes for a name that has never been removed, and an
application that never calls `removeDoc`, and whose peers never do, has
nothing to act on.

**A removed name refuses reads and writes.** Every call on it throws
`InvalidState` until `createDoc` brings the name back, on the device that
removed it and on every device that learned of the removal. Before this
release every name was created by its first write; a removed name is not, so
a screen that reads a document a peer removed sees an error rather than an
empty document. `data_doc_removed` is the cue to close it.

**`deleteDoc` is unchanged.** It drops this device's copy and records nothing
about the name, so a replica that still holds the document refills it at the
next exchange. If you were using it to reclaim space, it still does that. If
you were using it to remove content and finding it came back, that is what the
new call is for.

**`removeDoc(space, doc)` removes the document everywhere.** It records the
version the document stood at, deletes it here, and tells the space. A replica
whose copy that version covers deletes it too and reports
`data_doc_removed` with `by: "peer"`. `removeSpace(space)` does the same for
every document a space holds.

**An edit made while a removal was crossing wins, and brings the whole
document back.** Not the edit alone: it was made on the old contents, so its
history is those contents. Both replicas converge on the document, and your
application sees an ordinary `data_changed` on a document it removed. If your
product needs a removal that cannot be undone this way, model it as a field
your application writes rather than as a document that disappears.

**Re-using a removed name is not fenced off.** `createDoc` under a removed
name starts an empty document, but a replica that edited the old contents
while the removal was crossing still holds them, and the exchange merges them
into the new document on every replica; a replica on a build that does not
read removals merges the new contents into its old copy instead. Both are the
edit-wins rule applied to a re-used name. Give new content a fresh name.

**A removal never expires.** A device away for a year still learns about it
when it returns. The cost is a small record per removed name, which counts
against the existing 1024-document ceiling a peer can fill in one space.

**`wipeAll()` is still not a removal.** It clears this device and leaves no
removal records, because a logout has to leave a custom backend empty. On a
running engine the peers refill it, exactly as before. Use `removeSpace()` to
clear the room.

**A peer on an older build keeps its copy.** It does not understand the
removal, so it offers the document back on every exchange; this device refuses
each offer, and the document stays removed here. Nothing loops and nothing is
surfaced wrongly. It disappears there when they update and the next exchange
runs.

**One new event and two new methods.** `data_doc_removed` carries `space_id`,
`doc_id` and `by` (`local` or `peer`). The two methods are on `DataStore` in
every binding. No error code was added.

**`listSpaces()` includes a space whose documents were all removed.** The
space still has removals to report, and the start-up sweep offers only the
spaces this list names. `listDocs()` on it is empty.

**Rolling back to a build before this release.** Such a build does not read
the removal records, so a removal made here holds there only until a replica
offers the document back, and `wipeAll()` on that build leaves the records
behind: they are sealed, and they name documents. Wipe on this release, or
accept a few sealed names surviving a logout on the older one.

---

## 23. A space can replicate in part *(v0.27.0)*

A space still replicates whole unless you narrow it, so nothing changes for
an application that does nothing.

**`setInterest(space, patterns)` names what this device wants.** Each pattern
is a document name, optionally ending in `*` to match a prefix; `["*"]` is
everything and is the default, `[]` is nothing, and a space takes at most 32.

**Set it before `start()`.** It is not persisted, on purpose: it is your
policy for this launch, not a fact about the store. On React Native the
store only opens inside `start()`, and from 0.28.0 the SDK holds a call made
before it and applies it there, before the engine starts; on 0.27.0 the same
call rejected with `DataStore not initialized`, so an app that worked around
that by calling it after `start()` can move the call back. `wipeAll()` clears it
along with the documents it scoped, so re-declare it if you wipe while the
engine is running.

**It is a request toward the peer and a refusal here.** The peer answers
inside it, which is the bandwidth saving; this device refuses what falls
outside it however it arrives, which is what makes the narrowing hold against
a peer on an older build that ignores the request.

**Narrowing does not delete what is already held.** Those documents stop
being updated and stay where they are. Use `deleteDoc` to reclaim the space.
**Widening asks** the peers for what it adds, so no extra call is needed.

**Removals ignore interest.** A document you no longer want but still hold is
exactly the one whose removal you still need to hear about.

---

## 24. Attachment bytes inside a group *(v0.27.0)*

References always replicated to every member; now the bytes can follow.

**`fetchAttachmentFrom(space, peer, hash)` asks one member.** The reference
says what the bytes are and nothing about who has them, so the call takes the
member; the SDK does not try members in turn, because each miss costs the
full silence timeout. The answer arrives as the same `data_attachment_received`
event a 1:1 fetch produces.

**`fetchAttachment` still refuses a group space**, and its message now names
the call that works.

**A group attachment is capped at 1 MiB.** `provideAttachment` refuses a
larger blob at the call, while your app still has the file, and says to send
it over a 1:1 session. The 1:1 path is unchanged and still carries up to the
transfer layer's limit.

**`provideAttachment` and `declineAttachment` now accept a group space**, with
the member that asked as the peer.

**A member on an older build refuses the request and drops the chunks.**
Nothing is surfaced wrongly there; the fetch ends at the silence timeout with
`data_attachment_unavailable`. Where an inviter has attested the member's
capability, the fetch is refused at the call instead.

**`fetchAttachmentFrom` throws for a member this device knows nothing
about**, and for your own address. A member who cannot intercept replication
frames would be shown the question as chat text, so the call refuses rather
than send it; an inviter's attestation is what supplies that knowledge for
members you have never exchanged key packages with, which is the ordinary
case in a group.

**Falling back to another member works immediately.** Asking a second member
for the same blob is a new question, not a repeat: the one put to the first
member ends with `data_attachment_unavailable` and `reason: "evicted"`, and
the new one goes out at once. Do not wait out the timeout first.

**`data_attachment_unavailable` names the member, not the space.** In a
group these differ, and every road that ends a fetch now reports the member
the question was put to. If you keyed anything on that field being the space
in a group, it was the group id before this release by mistake.

## 25. Behaviour that changes without a compile error *(v0.27.0)*

Everything here compiles against `v0.26.x` unchanged except the two removals
at the end. Each paragraph says what to check.

**Relay group answers reach an iOS or Android device with encryption on.**
The React Native bridges rebuild the relay's group answers into messages for
the core, and they addressed them to the profile name. Once `initialize_mls`
has run, a device's id is its `off1…` address, and the core forwards a frame
addressed to anyone else rather than processing it, so every one of these was
lost. They now arrive. In practice:

- `group_relay_sync_changed` fires when the relay acknowledges a group, and a
  registered group sends one frame to the relay instead of one per member.
- A group message another member broadcast through the relay is delivered as
  `group_message_received`. Before this release it never arrived on a phone.
- `group_error` and the member added and removed events built on relay answers
  fire, and a relay group error revokes the registration.

If your application compensated for missing group events, for example by
polling group info or re-sending per member itself, remove that. A device with
encryption off was never affected and sees no change.

**`forceTransport` and `getTransportMetrics` name every carrier.** Both mobile
bridges mapped only three transport names and treated anything else as
Bluetooth LE, so `forceTransport("nostr")` and `forceTransport("reticulum")`
forced the radio, and a metrics read for either answered for it. They now act
on the carrier you named. A name the bridges do not know is rejected instead
of quietly meaning Bluetooth LE, with `ERROR_TRANSPORT` from `forceTransport`
and `ERROR_METRICS` from `getTransportMetrics`. The typed
`TransportType` union cannot produce one, so only an untyped string can hit
it.

**A send every carrier refused as not reachable fails as that refusal.** It
used to end as `SendFailed("All transports failed")`, with `message_deferred`
giving the reason `transport_send_failed`. It now ends as the not-reachable
error, and the deferral reason is `peer_not_reachable`. If you match on either
string, match on the new one too.

**The `wifi_direct` slot has a transport behind it.** With
`wifi_direct_enabled` set, the slot is registered and the five React Native
`wifiDirect*` operations are no longer deprecated; their contract is
[the stream framing chapter](spec/stream-framing.md). The bundled iOS and
Android managers exchange no identity preamble yet, so on a phone the slot
reports `connecting`, is never selected, and refuses every recipient. A phone
behaves as it did on `v0.26.x`. Only a host that runs the framing, today the
Python `PeerStreamManager`, carries traffic on it.

**`protocol.message.failed` telemetry rows are capped per reason.** Each
reason sends up to 500 rows at once and then one every ten seconds. The minute
rollup's `sends_failed_sum` still counts every failure, so read failure totals
from the rollup, not by counting rows.

**Python: `BlePeripheral` serves a verifiable identity.** It now serves its
`off1…` address and the identity assertion the core builds, and `start()`
refuses to advertise until MLS has minted an address, so start it after
`ProtocolManager.start()`, which runs `initialize_mls`. The `identity_json` argument is gone;
delete it from the constructor call. The Python Bluetooth LE central now
verifies a peer's assertion and announces the derived address, never the
Bluetooth address or a profile label, and drops a link that fails.

**Rust: `WIFI_DIRECT_MAX_PAYLOAD_SIZE` is gone** from
`offline-protocol-transport`. It stated a 64 KiB ceiling nothing enforced. The
ceiling is the 1 MiB message ceiling, and the framing constants are
`PEER_STREAM_MAX_FRAME_BYTES`, `PEER_STREAM_LENGTH_PREFIX_LEN` and
`PEER_STREAM_PREAMBLE_FLOOR`.

---

## 26. Behaviour that changes without a compile error *(v0.28.0)*

Everything here compiles against `v0.27.x` unchanged except the Python
`InternetManager` call and an exhaustive TypeScript `switch` over
`SecurityWarningCode`. Each paragraph says what to check.

**iOS: the peer-stream slot runs on Network framework.** The `wifiDirect`
transport on iOS opens TCP streams over the local network or AWDL instead of
using MultipeerConnectivity. An iPhone on this release does not find one on
`v0.27` or earlier over this slot, so upgrade a fleet together or expect the
two to meet over Bluetooth LE or the relay only. In `Info.plist`,
`NSBonjourServices` needs `_offlineprotocol._tcp` (the `_udp` entry can go)
and `NSLocalNetworkUsageDescription` is still required. A denied local-network
permission is now an `error` diagnostic rather than silence.

**`wifiDirect: { enabled: true }` starts the transport.** `start()` now enables
it, as it already did internet, Nostr and Reticulum. Before, the setting did
nothing unless the application also called `enableTransport('wifiDirect')`. On
iOS this makes the first `start()` show the Local Network prompt; on Android it
starts Wi-Fi Direct. Remove the setting if you did not mean to run the
transport, and drop any `enableTransport('wifiDirect')` you added as a
workaround (calling it again restarts the transport).

**Android: Wi-Fi Direct permissions come from the SDK.** The module now
declares `ACCESS_WIFI_STATE`, `CHANGE_WIFI_STATE`, `INTERNET` and
`NEARBY_WIFI_DEVICES` (with `neverForLocation`), and on Android 13 and later it
no longer requires a location grant for Wi-Fi Direct. Request
`NEARBY_WIFI_DEVICES` at runtime on 13+ and `ACCESS_FINE_LOCATION` on 12 and
lower. If your manifest declares `NEARBY_WIFI_DEVICES` without
`neverForLocation`, yours wins the merge and location stays required.

**Android can form the Wi-Fi Direct group itself.** With
`wifiDirect: { enabled: true, autoAccept: true }` on Android 10 and later,
devices of the same app find each other and join one group with no system
dialog. It is off by default; without it, a group is still formed in the
system's Wi-Fi Direct settings. An app that already sets `autoAccept: true`
(the integration guide's example did, while the option did nothing) starts
forming groups on upgrade: set it to `false` to keep the old behaviour. The
group's passphrase is derived from the app id and is not a secret; it keeps
apps apart, and the identity preamble and end-to-end encryption still protect
the traffic. `stop()` removes an app-named group this device owns.
`groupOwnerIntent` is not used and is deprecated.

**A key package refused by this device's clock raises a security warning.**
`security_warning` with `KEY_PACKAGE_OUTSIDE_VALIDITY_WINDOW`, once per peer,
when a peer's key package is not valid at this device's time, whether it was
refused on arrival or on the first send after a restart. Phones that have
never been online often have the wrong date, and past a 30-day gap no session
forms between them. A package whose window has already closed is discarded
like any expired package; one whose window has not started yet is kept.
Show the user a prompt to check the date and time. The TypeScript
`SecurityWarningCode` union gains the member.

**`neighbor_lost` means nothing nearby reaches the peer.** It fires once, when
the last Bluetooth LE or Wi-Fi Direct link to the peer ends. Before, one
Bluetooth departure could fire it twice, and a peer that left one carrier while
still linked over the other was reported lost. An app that removed a peer on
`neighbor_lost` now keeps a reachable one; one that counted the events now
sees one per departure. Bluetooth switched off, on this phone or by a stack
restart, ends every Bluetooth link at once, so it then fires for each peer
nothing else reaches; Android used to report none of them. On Android it fires
15 seconds after the last link closes, unless one comes back first, rather
than when the reconnect backoff gives up (a minute or more).

**React Native: a new `diagnostic` message.** `diagnostic` events with
`message: "native_event_gap"` report an event the native module sent that
never reached JavaScript. An app that treats every diagnostic as an error will
now see these; the event itself is not recovered.

**`transport_switched` to Wi-Fi Direct follows a peer, not the layer.** It
fires when the first Wi-Fi Direct link proves and, to `None`, when the last
one ends, rather than when the transport starts. To show what DORS routes
over, follow `dors_transport_selected` / `dors_transport_switched`.

**Dedup keeps 5000 ids for seven days.** `maxTrackedMessages` goes from 2000
to 5000 and `retentionTimeSecs` from 86400 to 604800. A config that sets the
old values keeps them, and with them the re-sends a shorter window lets
through.

**iOS: an overflowing outbound fragment queue is discarded whole.** Both
outbound queues now drop the whole per-peer queue when full, as Android does,
rather than their oldest fragments, which split messages. The acknowledgement
retry and data-sync anti-entropy re-send what is lost.

**Documents replicate only when flushed.** Unchanged behaviour, now stated: an
edit is stored and sent only when `flush()` or `flushAll()` runs. Flush on a
short throttle while the user edits, and once more when editing stops.

**Python: `InternetManager` requires `app_id`.** It is keyword-only with no
default. `ProtocolManager` already passes it; only code that builds an
`InternetManager` directly needs `app_id=`.

---

## 27. Behaviour that changes without a compile error *(v0.29.0)*

Everything compiles unchanged except one narrow case, the first paragraph
under the service bodies below. Each paragraph says what to check.

**Android: the peer-stream slot joins the Wi-Fi network.** With
`wifiDirect: { enabled: true }`, an Android phone now advertises its address
on the Wi-Fi network it is on and opens streams to iPhones, Python hosts and
other Android phones it finds there, as an iPhone already did. Every device on
that network can see the address, the same exposure as a Bluetooth LE
advertisement. There is no switch for the LAN alone: turn `wifiDirect` off if
you do not want either. The module adds `ACCESS_NETWORK_STATE` and
`CHANGE_WIFI_MULTICAST_STATE`, install-time permissions with no prompt; the
second lets Android 12 and lower hold the multicast lock mDNS needs there.
When you move your app to target Android 17 (API 37), it must declare `ACCESS_LOCAL_NETWORK` and request it before `start()`, or the LAN carrier stays off with a warning diagnostic. The SDK does not declare it, because a declaration revokes the grant apps targeting 36 and lower hold by default.

**Android: the transport starts without the Wi-Fi Direct grant.** Without
`NEARBY_WIFI_DEVICES` (or fine location on 12 and lower), `start()` used to
leave the slot off. It now runs on the Wi-Fi network only, and Wi-Fi Direct
stays off until `enableTransport('wifiDirect')` after the grant.

**Android: of two streams for one address, the lower-opened one is kept.**
Inside a Wi-Fi Direct group this changes one thing: a client whose address is
higher than its group owner's reconnects past a half-open stream after
keepalive ends it, about thirty seconds on Android 10 and later (up to two
hours on 7 to 9, which keep the OS defaults), instead of at once. Bluetooth LE
and the relays carry traffic meanwhile.

**Android peers on an older release** neither advertise nor browse on the
LAN, so they meet a phone on this release only inside a Wi-Fi Direct group,
as before.

**Service bodies are sealed between peers on this release.** A request or
response to a peer that also runs this release, once your session with it is
confirmed, now crosses the mesh as an ordinary `__MLS_ENC__` message instead
of signed plaintext. Nothing changes toward an older peer, and the first
request to a provider you have never met still leaves as signed plaintext.
Turn it off with `encryption.encryptServiceMessages: false`
(`encrypt_service_messages` in Rust and Python), which stops your device from
advertising, recording and sealing; a peer's sealed frame is still routed to
your service handlers.

**A sealed service body is about a third larger on the wire.** With the
compact envelope, which every release that seals service bodies advertises
unless it is switched off, the frame is about 1.34 times the plaintext one: a
64 KiB body, the service layer's limit, becomes a frame of about 86 KiB.
Bodies above about 52 KB no longer cross Bluetooth LE at the 185-byte MTU
floor, where every body under the limit did, and bodies above about 47 KiB no
longer fit a Nostr relay's 64 KiB event limit. If a provider answers with
large bodies over those carriers, keep bodies under those sizes or switch the
sealing off. Toward a peer with the compact envelope switched off the frame is
about 3.6 times the plaintext one.

**`service_request_received.sender` is proven a second way.** For a sealed
request it is the sender MLS authenticated, rather than the sender a control
signature proved. The field and its value are unchanged.

**The two service events carry `encrypted`.** `service_request_received` and
`service_response_received` say whether the frame arrived sealed. Check it
if a body must never have crossed the mesh readable. This is the one build
break in this release: Rust code that destructures
`Event::ServiceRequestReceived` or `Event::ServiceResponseReceived` naming
every field, or builds one, needs `encrypted` or a `..`, and a TypeScript
object literal typed as either event needs `encrypted`. Code that reads the
events compiles unchanged, and the JSON only gains a field.

**A service send can now fail where it used to succeed.** When sealing fails
on a session that is already confirmed (an MLS or storage fault),
`send_service_request` and `respond_to_service_request` return the error, as
`send_message` does. The body used to leave as signed plaintext instead. A
failure while the session is still being set up keeps the old behaviour: the
body leaves signed, because that is the documented first-contact window.

**A peer that has sent you a sealed service frame stays sealed.** The proof is
durable, kept in the same record as the control-freshness ratchet, and no key
package clears it, including a replayed one that does not advertise support.
Blocking and then unblocking the peer does not clear it either.

**More reaches a peer across the mesh, and settles.** A session now forms
between two devices that have never been in range when a third is between
them: while a message waits for a peer no carrier reaches, the sender hands
its key package to its neighbours, and the Welcome comes back the same way
([mesh guide](mesh.md#starting-a-session-across-the-mesh)). A resend that no
carrier takes, or that a carrier takes for a recipient it cannot reach, is now
offered to the mesh as the first send was. And a direct message the mesh
carried now settles with `message_delivered` when its recipient answers, where
it used to stay in the outbox until `message_failed` seven days later. Check
any UI that treated a long-unsettled message to a distant peer as lost. A
device with `allowRelay` on now also carries these handshake frames, which it
cannot read; turning it off declines them too.

**A frame that can never decrypt is answered.** When a frame arrived over the
internet relay and its sender advertises `ack_versions`, the recipient now
answers a dead frame with an ACK whose `ack_status` is `undecryptable`, so the
relay stops redelivering it. The sender never reports it delivered: it
re-seals and resends once, then leaves the message to its retry ladder
([message delivery](message-delivery.md#events)).

**Frames the SDK sends on its own no longer push.** Engine-originated frames
(data-sync offers, key packages, typing frames) carry `no_alert` for the relay
to honour, so an offline peer is no longer woken with "new message" for them.
User messages, connection requests and accepts, group chat messages and group
invites still push.

---

## 28. Behaviour that changes without a compile error *(v0.30.0)*

The API compiles unchanged, except the two `BleTransport` methods the
`offline-protocol-transport` crate drops, which had no caller outside their
own test. The toolchain is what can stop a build; the first paragraph covers
it. Each paragraph says what to check.

**Toolchain floors.** UniFFI is now 0.32. Building `offline-protocol-uniffi`
(every binding's native library, and the C library from source) needs Rust
1.91; the library crates still build on 1.87. The generated Swift needs Swift
5.10, so Xcode 15.3 or newer. A checkout that regenerates bindings installs
`uniffi-bindgen` 0.32.2. A React Native app rebuilds its native code to pick
up the regenerated files. On iOS an error the bridge does not map to a code
now reaches JavaScript as the error's own case and message rather than a
generic Foundation description.

**Telemetry: the dashboard's delivered count drops.** Only messages sent
through the application's send path count as delivered or failed. Media
chunks and internal frames (key packages, Welcomes, sync frames) used to count
as delivered and never as sent, so the delivered count, success rate, hop
count and latency on the dashboard were inflated. Expect lower delivered
counts from 0.30.0 devices; `on_event` is unchanged.

**`MessageDelivered.latency_ms` runs from the first send.** A message that
was resent, or parked and later settled, now reports the whole wait since a
carrier first accepted it, not the last attempt. Latency figures an app
records will rise for messages that needed retries.

**React Native: a lost event is fetched back, so events can pause briefly.**
When the SDK sees a skipped event number it now asks the native module for
the missing events and delivers them in order before anything that arrived
after them. That pause is normally a fraction of a millisecond and is capped
at two seconds. A recovered loss is reported as a `diagnostic` at level
`info` with `message: "native_event_replayed"` and
`context: { from, to, recovered, missing }`. `native_event_gap` still
reports what could not be recovered, which is now only an event older than
the last 256 the module kept.

**React Native: `message_delivered` and `message_failed` can arrive late.**
Both are now held while JavaScript cannot take them, such as while the app is
backgrounded, and are delivered on the next subscription or foreground, as
`message_received` already was. Each still names the message it settles.
An app that compared a delivery's arrival time with its send time to measure
latency should read the event's `latency_ms` instead. Keep the handlers
idempotent on `message_id`.

**React Native, custom native modules:** a module that replaces the SDK's
own must add `replayEvents(fromSeq, toSeq)`, resolving the kept events as
`{ seq, eventJson }`, or the SDK falls back to reporting gaps without
recovering them.

**iOS and Android: the native library is built for size.** The libraries
are now built with the workspace's `mobile` profile, opt-level "s" with
link-time optimisation, where every earlier release used opt-level 3 with
none. They are smaller, and CPU-bound work in the SDK is slower: on the
benches, MLS sealing and opening take about 40% longer and most other paths
under a third longer, a fraction of a millisecond per message. Replicated
documents have no bench, so their cost is unmeasured. A panic in the
SDK still reaches the app as an exception, as it always did; the documents
that said the mobile library aborted on a panic were wrong. An app that
builds the library from source with its own command and copies it from
`target/<triple>/release/` should build with `--profile mobile` and copy from
`target/<triple>/mobile/`; the SDK's build scripts already do
([ADR 0029](adr/0029-mobile-libraries-are-sized-not-aborting.md)).

**A burst of direct messages to a nearby peer is sent sixteen at a time.**
Over Bluetooth LE or Wi-Fi Direct, at most 16 messages to one peer wait for
its acknowledgement at once. The 17th onward return their id as usual, emit
`message_deferred` with reason `peer_window` instead of `message_sent`, and
go out in order as acknowledgements return; `message_delivered` follows as
before. An app that shows a message as "sent" only on `message_sent` should
show a `peer_window` deferral as queued, not failed. Messages through the
relay are not affected. The burst used to be handed to the radio all at
once, which on a slow link ended in mass retries and "Outbox capacity
exceeded" failures.

**A full outbox refuses the new message rather than failing an old one.** When
500 messages are already queued, `send` for a recipient that holds the largest
share of them still returns an id, but that id gets `message_failed` with
reason "Outbox capacity exceeded" and a retry count of 0, usually before
`send` returns. Treat it as "queue full, try later" for that conversation.
Messages already queued are no longer failed to make room for it, and a
message awaiting its acknowledgement is never failed for capacity.

## 29. Behaviour that changes without a compile error *(v0.31.0)*

Nothing is removed from any binding. Four additions break Rust code that names
every case or every field; the first paragraph lists them. Each paragraph after
it says what to check.

**Four Rust additions that break an exhaustive match or a full struct
literal.** `Event` gains `PeerRssi { peer_id, transport, rssi }`, and `Event`
is not `#[non_exhaustive]`, so a `match` with no `_` arm needs a case.
`SendMessageOptions` and `GroupSendOptions` gain `ephemeral: bool`; a literal
that ends in `..Default::default()` is unaffected. `KeyPackagePayload` in
`offline-protocol-sealed` gains `no_session: bool` and has no `Default`, so a
literal that builds one needs `no_session: false`. Code that only decodes a key
package is unaffected. A hand-written conformer of the generated
`OfflineProtocol` interface (a test double in Swift, Kotlin or Java) needs the
three new methods: `ble_peer_rssi`, `set_peer_rssi_events` and
`ble_node_hash`.

**TypeScript: the event union widens.** `ProtocolEvent` gains
`PeerRssiEvent` (`type: 'peer_rssi'`). An exhaustive `switch` that ends in a
`never` check, or a `Record` keyed by every event type, fails `tsc` until it
has the case.

**Flutter: `MeshSdk` is exported.** `package:offline_protocol/offline_protocol.dart`
now exports `MeshSdk`. An app that declares its own `MeshSdk` and imports the
package without a prefix gets an ambiguous-import error; import it with a
prefix or rename the class.

**Nostr: a send to a stranger asks the relays.** With Nostr on, a send or
`establish_secure_session` to a peer the device holds no key package for now
asks the application's relays for the key packages that peer published, at
most once per peer every five minutes while a message waits. Before, the send
only queued and nothing looked the peer up, so two phones that shared only a
relay never formed a session. A peer on a live Bluetooth or Wi-Fi link, a
blocked peer, and every peer while `nostr_cold_contact_enabled` is false are
never looked up. The switch defaults to on, and Nostr itself defaults to off,
so only an application that turned Nostr on sends the new queries; set the
switch to false to keep the old behaviour.

**`message_decryption_failed` names the decrypt failure.** Its `reason` now
carries the MLS library's failure as a fixed name beside the kind, for example
`(InvalidCiphertext, aead)` where it read `(InvalidCiphertext)`. An app that
matches the reason string exactly should match on a prefix instead.

**Sessions heal themselves in two new ways.** Any decrypt failure on a 1:1
session now sends a probe, at most once per peer every 30 seconds. When the
probe shows the two sides hold different groups, the side with the greater
address gives up its group and the other resends its Welcome. The side that
gives up emits a `convergence_diag` with stage `session_split_detected`.
`crypto_recovery_enabled: false` does not turn
this off, because only an authenticated answer to the device's own challenge
starts it
([ADR 0033](adr/0033-a-session-is-confirmed-only-by-proof-of-the-same-group.md)).
Separately, a key package now says when its sender holds no session, and the
side that still holds one resends its Welcome or rebuilds. Both need the two
devices on 0.31.0: a 0.30.0 peer ignores the new fields and keeps the old
rules, so a pair split across versions stays split until both update.

**Groups: a frame that can never decrypt is acknowledged and dropped.** A group
frame from a member further behind the receiver's ratchet than the out-of-order
window used to be held without an acknowledgement, so the sender resent it for
the outbox lifetime and it held one of the sixteen slots in that peer's send
window. It is now acknowledged and dropped, so the sender reports it delivered
although the receiver never read it. A frame from a device outside the group
is still held unanswered.

**Telemetry: ephemeral sends are not counted.** Only sends that ask for an
acknowledgement count toward the dashboard's sent and delivered figures. An
application that does not use ephemeral sends sees no change.

**iOS: a central that cannot be dialled back is named, and a departed one is
reported lost.** The iPhone peripheral now serves the Hello characteristic, so
a central that writes its identity is bound to its address at once, and the
iPhone waits two seconds for a hello before it dials a new central back. A
peer whose last link was a central that left is now reported lost after 15
seconds, as on Android; before, nothing reported it.

**Bluetooth LE signal strength is off until the app listens.** `peer_rssi`
events flow only while React Native has a listener for that event type (an
`'all'` listener does not count), or while a native app calls
`set_peer_rssi_events(true)`. While they flow, each link's quality follows the
smoothed readings and the mesh relay ranks neighbours by it, so the order in
which neighbours carry relayed traffic can change. `advertiseNodeHash`, which
lets an iPhone name an Android peer, is Android only and off by default; read
[R29](security/threat-model.md#r29-the-bluetooth-le-scan-response-names-the-device-and-rssi-is-unauthenticated)
before turning it on.

**Flutter on Android: `start()` runs a foreground service.** The plugin now
runs the mesh foreground service React Native runs, so the device shows its
notification while the mesh runs, and the plugin's manifest merges
`FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_CONNECTED_DEVICE`,
`CHANGE_WIFI_STATE` and a `connectedDevice` service into the app's. An app
that targets Android 14 or later declares the foreground service type in the
Play Console. Reticulum and Nostr configs, which the plugin used to refuse,
now start those transports.

## 30. Behaviour that changes without a compile error *(v0.32.0)*

Nothing is removed from any binding. Three additions break Rust code that
names every case or every field, or implements a generated interface by hand;
the first paragraph lists them. Each paragraph after it says what to check.

**Three additions that break an exhaustive match, a full struct literal or a
hand-written conformer.** `Event` gains `ServiceSubscribeReceived`,
`ServiceSubscriptionChanged` and `ServiceUpdateReceived`, and `Event` is not
`#[non_exhaustive]`, so a `match` with no `_` arm needs the three cases.
`ProtocolConfig` gains `service_subscriptions: ServiceSubscriptionConfig`.
`ProtocolConfig` has no `Default`, so a literal that names every field needs
`service_subscriptions: ServiceSubscriptionConfig::default()`; code that starts
from `ProtocolConfig::new` is unaffected. A hand-written conformer of the
generated `MeshServices` interface (a test double in Swift, Kotlin or Java)
needs the twelve new subscription methods, from `subscribe_service` to
`service_subscribers`.

**TypeScript: the event union widens.** `ProtocolEvent` gains
`ServiceSubscribeReceivedEvent`, `ServiceSubscriptionChangedEvent` and
`ServiceUpdateReceivedEvent`. An exhaustive `switch` that ends in a `never`
check, or a `Record` keyed by every event type, fails `tsc` until it has the
three cases.

**Services: a registered service can now be asked for a subscription.**
Subscriptions are on by default, and every binding runs the default; in Rust,
`service_subscriptions.enabled = false` turns them off. Under the default
policy, `restricted`, a peer's request to subscribe to a service this device
registered raises `service_subscribe_received` and waits for the application
to call `accept_service_subscription` or `reject_service_subscription`. A
request nobody answers is rejected after `approval_timeout_ms`, 60 seconds by
default, so an application that ignores the new event serves nobody. The
device also advertises the capability in its signed key package. Every
subscription frame is sealed in the 1:1 MLS session or not sent
([ADR 0035](adr/0035-a-service-can-be-subscribed-to.md)).

**A send that begins with `__MEMBER__` is refused.** The prefix is reserved
for the application membership exchange, so `send_message` and every other
public send fail with `InvalidArgument` on content that starts with it, as
they already did for the other reserved prefixes. No node sends the frame yet
([control messages](spec/control-messages.md#reserved-prefix-registry)).

**Frames for a live mesh neighbour stay on its link.** Acknowledgements,
retries and session control frames for a peer with a live direct Bluetooth LE
or Wi-Fi link now leave on that link, as application messages already did.
Before, they went to transport selection, which could hand them to Nostr, the
internet relay or Reticulum, all of which accept a frame for any recipient.
A device with a relay configured therefore sends fewer frames through it.

**Android: a second SDK app on the phone takes another LAN port.** The first
app still listens for peer streams on port 8988. A second app that finds it
taken binds a free port, advertises that one, and never creates a Wi-Fi Direct
group, because a group's clients dial only 8988. It joins groups instead. A
network policy that allows only 8988 now blocks the second app's inbound
streams.

**Bluetooth LE keeps discovering with the app in the background or the screen
off.** A backgrounded iPhone now scans for the mesh service, so it discovers
new peers in the background and raises `neighbor_discovered` there. An
Android phone with its screen off scans with a mesh service filter and keeps
discovering. Android also drops and redials a client link that takes writes
and has never been answered, about 20 to 25 seconds after its first write, so
a peer whose app restarted is reached again without a restart on this side
([C14](bridges/README.md#c14-a-quiet-scan-in-a-pocket-is-not-a-stall)).

**React Native: four calls do what they say again.** Since 0.31.0 these were
silently broken, and they now work as documented. On Android,
`sendReadReceipt` sends instead of throwing. On iOS, `acceptConnectionRequest`
and `sendConnectionRequest` accept an omitted `keyPackage`, and
`createInvite(name, true)` signs the invite. On both platforms,
`checkInternetPresence(id, { force: true })` forces the check, so it now goes
to the network each time it is called that way. An application that worked
around any of these can drop the workaround.

**Smaller changes.** `mls_get_pending_welcome` returns nothing for a 1:1
session after `delete_session`. An event callback may call
`set_event_callback`, and a callback that throws no longer costs the polling
queue an event. On Android, the native module's `start()` rejects when no
protocol has been created, instead of starting the mesh foreground service
over no engine; the JavaScript wrapper never made that call.

## 31. Behaviour that changes without a compile error *(v0.33.0)*

Nothing is removed or changed in any binding, and nothing added breaks an
exhaustive match or a full struct literal. Each paragraph says what to check.

**A resend is carried again by devices that already carried the message.** A
resend that reaches a neighbor a full acknowledgement timeout or more after
the last generation did moves to the next generation, at most three, carried
in a new reserved metadata key, `__resend`
([wire format](spec/wire-format.md#reserved-metadata-keys)). A forwarder on
this release suppresses each generation separately, so a message or a receipt
lost past the first forwarder is recovered by retrying. A forwarder on an
earlier release still treats every resend as a copy and drops it, and an
earlier sender stamps nothing, so a chain recovers only as far as its
upgraded devices reach. Upgrade the devices that relay, not only the ones
that send.

**A relay admits more frames from one neighbor than `peerBurst` says.** A
link's acknowledgements, the frames carrying `ack_for`, have an allowance of
their own, half of `peerBurst` and `peerRatePerSec`, and spend the ordinary
one once theirs is gone. A neighbor can therefore be admitted at up to one
and a half times the configured burst and rate. If you sized those two
settings as a hard ceiling on what one neighbor may cost, lower them by a
third. The device's forwarding budget is unchanged and still caps what goes
on the air.

**A delivery is answered fewer times, and later resends are slower.** A
recipient no longer answers a copy a relay carried when it answered the same
message, under the same resend generation, in the last five seconds. A copy
from the sender itself, one over any other carrier, and a resend under a new
generation are still answered. A receipt no longer re-sends every message
still waiting for one: only a peer parked as unreachable is re-driven at
once, and anyone else's waiting messages go one acknowledgement timeout
later, spaced out. A resend whose earlier copy is still in a local carrier
queue waits one more rung. Nothing in the API changes; a test that counts
frames or asserts a resend within a fixed time of a receipt needs new
numbers.

**A device's own frame goes to one more neighbor than a forward.** A forward
still fans out to three links. A frame the device itself sends now goes to
four, which is every link a phone holds, and the fan-out gives the strongest
link on each carrier a slot before any carrier gets a second.

**A mesh-only device probes a silent peer less often.** A pending 1:1 session
that only the mesh could carry was probed every five seconds forever. It now
backs off from 15 seconds to 600, as a relay's unreachable verdict already
made it do, and discovering the peer probes it again at once. A device with
no relay configured that relied on the five-second probe to pick up a peer
that never advertises will wait longer.

**A Python service sees each phone on its Bluetooth peripheral once.** The
peripheral announced each subscribed central under its Bluetooth id as well
as under the address its hello proved. It now announces only the proven
address, so `neighbor_discovered` and the peer list no longer carry the
Bluetooth id for a central. Code that keyed on it keys on the address.

**Browser: a Bluetooth write that never settles closes its link.** The worker
now keeps at most four unwritten fragments per link with the page, and a
Bluetooth sink's `write` may return a promise that settles when the write
does. A sink that returns nothing behaves as before. A write still pending
after ten seconds closes its link; a custom sink whose promise can take
longer passes `writeTimeoutMs` to `BluetoothCarrier`
([web bridge](bridges/web.md)).

**React Native: a development build logs new console warnings.** With
`__DEV__` set, the SDK warns once per method and id when a peer id is not a
44-character `off1…` address, and once per mistake when calls come in the
wrong order: a send or `enableTransport` before `await start()`, a
`DataStore` call other than `setInterest` before the store opens, `start()`
with no listener, a send with encryption on and MLS not initialized, and a
`setInterest` after `start()` that narrows a space's interest. No call is
blocked, and a release build logs nothing. A test suite that fails on
`console.warn` sets `devPeerAddressWarnings: false` and
`devLifecycleWarnings: false` on `ProtocolConfig`, or fixes what they name
([identity for integrators](identity-for-integrators.md),
[integrator map](integrator-map.md#react-native-lifecycle-ordering)).

**Hosts built on `ProtocolEngineHost`: diagnostics gain warnings.** The
Flutter plugin in a debuggable Android build, and any iOS host compiled with
`DEBUG`, now receive the ordering hints through `onDiagnostic` at level
`warning`. A host that treats every `warning` diagnostic as a fault should
expect them. On Android the constructor gains `integratorLifecycleWarnings`,
off by default, before `onDiagnostic`; a caller that passes `onDiagnostic`
by position rather than as a trailing lambda or by name needs the new
argument.

## 32. Behaviour that changes without a compile error *(v0.34.0)*

Nothing is removed from any binding. Two additions break Rust code that names
every case or every field, and the engine's generated interface grows; the
first paragraph lists them. Each paragraph after it says what to check.

**Additions that break an exhaustive match, a full struct literal or a
hand-written conformer.** `Event` gains `FastLinkChanged`, and `Event` is not
`#[non_exhaustive]`, so a `match` with no `_` arm needs the case.
`offline-protocol-sealed`'s `KeyPackagePayload` gains `link_versions`, so a
struct literal that names every field needs it (`Vec::new()` advertises
nothing, which is what an earlier build sends). An exhaustive TypeScript
`switch` over the event union needs a `fast_link_changed` case. The engine
gains six methods (`request_fast_link`, `close_fast_link` and four
`wifi_direct_*fast_link*` driver calls), so a test fake that implements the
generated `OfflineProtocolProtocol` (Swift) or `OfflineProtocolInterface`
(Kotlin) by hand needs them.

**A send that begins with `__FAST_LINK__` is refused.** The prefix is
reserved for the fast link's frames
([control messages](spec/control-messages.md#reserved-prefix-registry)), so
every public send fails with `InvalidArgument` on content that starts with
it, as it already does for the other reserved prefixes.

**A React Native or Flutter app with Wi-Fi Direct on takes part in a peer's
fast link.** `wifiDirect.fastLink` defaults to `'any'`: when the Wi-Fi Direct
or peer-stream transport is running, an Android device hosts a Wi-Fi Direct
group when a session peer asks for one, and joins a group a peer offers
without being asked; an iPhone joins an offer it did not ask for, which shows
the system's "Wants to Join Wi-Fi Network" prompt and takes the phone off its
own Wi-Fi while the link lasts. An iPhone app without the Hotspot
Configuration entitlement cannot join, and every join ends `failed`. An app
that should link only when it asks sets `'requestedOnly'`, and one that
should never link sets `'off'`
([mobile permissions](mobile-permissions.md#fast-link)). An app with Wi-Fi
Direct off declares nothing and is never asked.

**A file transfer over a peer stream sends 64 KiB chunks, eight in flight.**
It sent 32 KiB chunks, four in flight. Every peer-stream carrier gets it (a
fast link, a Wi-Fi Direct group, a LAN, AWDL); Bluetooth, internet and Nostr
are unchanged. A receiver on an earlier release takes the larger chunks.

**React Native: a development build logs transport hints.** With
`devTransportDiagnostics` (on under `__DEV__`, off in a release build unless
set), a known native `diagnostic` event, such as a Wi-Fi Direct group still
forming after one, two and four minutes on Android, becomes a one-time
`console.warn` that links to [troubleshooting](troubleshooting.md). A test
suite that fails on `console.warn` sets `devTransportDiagnostics: false` on
`ProtocolConfig`.

**A custom protocol-state store sees one fewer write at shutdown.** Dropping
the engine wrote the Lamport clock even when `stop()` had just written the
same value. It now writes only a value the store does not already hold, so
an engine dropped after `stop()` makes no storage call. This is what stops a
Python program panicking at interpreter exit.

---

## 33. The mesh `appId` is now `appLabel` *(v0.35.0)*

The mesh value in `ProtocolConfig` was called `appId` (`app_id`), and it was
easy to mistake for the App ID (`app_…`) the developer portal issues. It is now
the **app label**: `appLabel` in TypeScript, Swift, Kotlin and Java,
`app_label` in Rust, Python, Ruby and the C API. `TelemetryConfig.appId` keeps
its name, because that one is the portal App ID.

**Only the name changed. Keep your value.** The label selects the storage
namespace with `profile`, is stamped on every frame and derives the Bluetooth
app tag. The wire field is still `app_id`, so old and new builds talk to each
other as long as they pass the same string. Changing the value of a shipped app
gives every device fresh storage and a new identity, and splits old builds from
new ones.

```diff
- new OfflineProtocol({ appId: 'app.muster', profile: 'default' })
+ new OfflineProtocol({ appLabel: 'app.muster', profile: 'default' })
```

**What keeps working, and what needs an edit:**

| Surface | Old code |
|---|---|
| React Native, browser, Flutter | `appId` still works, with a one-time warning in development builds. Setting both names to different values throws; `null` under either name counts as not set. React Native's `new OfflineProtocol(…)` now throws when neither name gives a label, where it used to fail later at `start()`: an app that builds the instance at module load from an environment value that can be empty should check the value first. |
| Python | `app_id=` still works on `ProtocolConfig`, `SendMessageOptions` and `MediaSendOptions`, with a `DeprecationWarning`. A local API server config file that still says `app_id` loads with a warning. |
| Rust | `ProtocolConfig::new` and `builder` keep their arguments. Reading the field is now `config.app_label` (`config.app_id()` is deprecated). The send options' `app_id` fields are deprecated beside `app_label`. |
| Swift | **Breaks:** the generated initializer is now `ProtocolConfig(appLabel:…)` (and `appLabel:` on the send options). Still compiles, deprecated: reading or setting `.appId` on `ProtocolConfig`, `SendMessageOptions` and `MediaSendOptions`, and the `appId:` overloads of `OfflineProtocolReferenceStorage` and `OfflineProtocolDevelopmentCleartextConfig`. |
| Kotlin | **Breaks:** the named argument `ProtocolConfig(appId = …)` (and on the send options, `OfflineProtocolReferenceStorage` and `OfflineProtocolDevelopmentCleartextConfig.make`) is now `appLabel = …`; positional calls are unaffected. Still compiles, deprecated: `.appId` on the three records, through `import uniffi.offline_protocol.*` or `import uniffi.offline_protocol.appId`. |
| Java | **Breaks:** the accessor `appId()` is now `appLabel()` on the three records. The field kept its position, so the positional constructor is unaffected. |
| C# | **Breaks:** `AppId =` becomes `AppLabel =`. |
| C | The config JSON key is `app_label`. A key `app_id` is still read as the label, on `ProtocolConfig` and both send options, so a config file written for 0.34 loads unchanged; both keys with different values is refused. |
| Ruby | **Breaks:** `app_id:` becomes `app_label:`. |
| Per-send override | The generated send options take `app_label` / `appLabel`. |
| Config JSON read by the native bridges | `appLabel`, `appId` and `app_id` are all read. Two of them with different values is now refused rather than `appLabel` silently winning. |

**Events** carry the label under `app_label`, with `app_id` beside it holding
the same value until the alias is removed. Read `app_label`.

**Telemetry is unchanged.** Pass the portal App ID to `enableTelemetry` as
before. The SDK never reads it from the label, so keep the two values apart:
see [the configuration guide](configuration.md#the-app-label-and-the-app-id).

**The label carries no authority.** It is public: anyone nearby can read it and
any app can use the same one. Nothing should decide whom to trust from it.

## 34. Ephemeral sends in the native bindings *(v0.35.0)*

`SendMessageOptions` gains `ephemeral` (default `false`), and groups gain
`send_group_message_with(group_id, content, GroupSendOptions)`
([ADR 0032](adr/0032-ephemeral-sends-go-once-over-a-live-link.md)). Nothing
changes for code that does not set it, except where a generated constructor
has no defaults:

| Surface | Old code |
|---|---|
| Java | **Breaks:** the positional `new SendMessageOptions(…)` takes a trailing `boolean ephemeral`; pass `false`. |
| Swift, Kotlin, Python, Ruby | Unaffected: the new field defaults to `false`. |
| C, C# | Unaffected: an omitted `ephemeral` key is `false`. |
| React Native | Unaffected through the SDK. The native module's `meshSendGroupMessage` takes a fifth argument (`ephemeral`), so code that calls `NativeModules.OfflineProtocolModule` directly must pass it. |

**When to use it.** For state the next send replaces: a location heartbeat, a
game position. Not for anything the receiver must not miss.

**What a failure means.** With no live direct link (to the recipient, or to
any group member) the send fails with `SendFailed` (React Native:
`SEND_FAILED`) and nothing was queued. Send it again without `ephemeral` if it
has to arrive.

**Group sends are sometimes reliable.** A member who keeps missing ephemeral
frames still has their view of this device's ratchet advanced by each one, so
once in a while (and on the first ephemeral send after a launch) the send goes
out reliable instead and returns one id per member. Treat the ids as
opaque either way.

## 35. Behaviour that changes without a compile error *(v0.35.0)*

The renames and the one constructor that break a build are in
[§33](#33-the-mesh-appid-is-now-applabel-v0350) and
[§34](#34-ephemeral-sends-in-the-native-bindings-v0350). The first paragraph
here lists the additions; each paragraph after it says what to check.

**Additions that break an exhaustive match or a hand-written conformer.** An
exhaustive TypeScript `switch` over the event union needs a
`webrtc_direct_closed` case. The engine gains nine methods
(`send_group_message_with` and eight `webrtc_direct_*` driver calls), so a
test fake that implements the generated `OfflineProtocolProtocol` (Swift) or
`OfflineProtocolInterface` (Kotlin) by hand needs them. A library built
without the `webrtc-direct` feature refuses `webrtc_direct_open`; the iOS,
Android, desktop and Python release builds turn it on.

**Removing a member from a group ends the messages queued for them.** Every
device that applies the removal reports each group message still waiting for
that member with a terminal `message_failed`, reason `"Recipient removed from
group"`, where those messages used to stay on the retry ladder until their
outbox lifetime ran out. An app that shows `message_failed` as an error should
expect a burst of them after `meshRemoveFromGroup`, and can match the reason
to stay quiet about it. The removal notice, direct messages to that person
and other groups' messages to them are kept.

**A resend nobody can carry waits longer, by the message's age.** A resend
that no carrier takes now waits at least half the rung its recipient's
silence implies, up to `maxDelayMs`, so a restart no longer starts every
restored message again at one second. The flush on `start()` and on a
reconnect still sends at once, a fresh message keeps the fast ladder, and the
count `message_retrying` reports is unchanged. A test that expects a restored
backlog to be resent every few seconds after a relaunch needs a new
expectation.

**Frames for the connected peer leave first on Bluetooth LE and Wi-Fi
Direct.** Frames addressed to the neighbour go ahead of frames it only
carries for someone else, with one carried frame after every 16 direct ones.
Nothing changes in the API or on the wire; a test that asserts send order
across both kinds does.

**A counter increment that is not a finite number is refused.** Every binding
gets `InvalidArgument` for a NaN or an infinity, and nothing is recorded. It
used to be accepted and replicated.

**A custom protocol-state store sees one more category.** A group broadcast
waiting for the relay's delivery report is persisted under
`relay_broadcast_pending`, sealed like the rest. An adapter that passes the
conformance suite needs no change; one that lists the categories it accepts
needs the new name.

**The iOS and Android libraries grow.** WebRTC Direct adds about 1.54 MB to
the iOS library and 2.47 MB to the Android one, whether or not the app opens
a listener.

## 36. `MlsStorageProvider` passes key material as raw bytes *(v0.36.0)*

**Only an application that ships its own `MlsStorageProvider` has anything to
change.** `store` receives, and `load` returns, raw bytes, as
`ProtocolStateStorageProvider` has done since
[§2](#2-protocol-state-values-are-bytes-not-an-element-wise-sequence). Before,
each record crossed as a list with one element for each byte.

| Surface | `store` receives, `load` returns | If you change nothing |
|---|---|---|
| Swift | `Data`, was `[UInt8]` | Does not compile |
| Kotlin | `ByteArray`, was `List<UByte>` | Does not compile |
| Java | `byte[]`, was `List<Byte>` | Does not compile |
| Python, through `ProtocolManager` | `bytes`, was `list[int]` | Works: a `load` that returns a list is still accepted |
| Python, calling `initialize_mls` itself | `bytes`, was `list[int]` | **Fails at runtime**, inside the engine |
| Ruby | a binary `String`, was an `Array` of integers | **Fails at runtime**, inside the engine |
| C, C#, React Native, Flutter, the browser, the built-in stores | unchanged | Works |

```diff
- override fun store(keyType: String, keyId: String, data: List<UByte>)
- override fun load(keyType: String, keyId: String): List<UByte>?
+ override fun store(keyType: String, keyId: String, data: ByteArray)
+ override fun load(keyType: String, keyId: String): ByteArray?
```

**The stored bytes are the same, so write the same thing.** The engine passes
the same record in a different container. If your provider converted the list
to bytes before saving, delete the conversion and nothing on the device
changes. If it saved the list itself (as a JSON array, for example), `load`
must keep reading that format for installs that already have it: a key it
cannot return is an identity the device has lost.

**Test it on an install that already has an identity**, not a fresh one.
Upgrade the app over the old build and check that the device's address did not
change.

## 37. Behaviour that changes without a compile error *(v0.36.0)*

The one interface change is in
[§36](#36-mlsstorageprovider-passes-key-material-as-raw-bytes-v0360). The
first two paragraphs here list the additions that can break a build; each
paragraph after them says what to check.

**Additions that break an exhaustive match or a hand-written conformer.** An
exhaustive TypeScript `switch` over the event union needs cases for
`realtime_link_offered`, `device_linked`, `device_unlinked`,
`device_link_refused` and `linked_devices_changed`. The engine gains 22
methods, so a test fake that implements the generated
`OfflineProtocolProtocol` (Swift) or `OfflineProtocolInterface` (Kotlin) by
hand needs them: nine `realtime_*` calls, eight for linked devices,
`export_identity` and `import_identity`, `cancel_outgoing_message`,
`send_connection_request_with_metadata` and `close_stores`.

**`SendMessageOptions` gains `expires_at_ms`.** Java's positional
`new SendMessageOptions(…)` takes a trailing `Long expiresAtMs`; pass `null`.
Swift, Kotlin, Python, Ruby, C and C# are unaffected, because the field
defaults to none. Rust code that builds the struct field by field needs it,
and Rust code that builds or destructures `Event::ConnectionRequestReceived`
needs its new `metadata` field.

**A message's expiry is visible to relays.** It travels on the frame in the
clear and unsigned, so whoever carries the message can read it and can change
it. Do not set one where the time itself is a secret. A recipient on an older
build ignores it and shows the message whenever it arrives.

**`destroy()` is now the last write.** On React Native and Flutter it flushes
what the engine had batched and closes its stores before it resolves, so an
application that waited some time before wiping can stop. A host that drives
the generated bindings gets the same guarantee from `close_stores()`, called
after `stop()` and before the engine is released
([§10](#logging-out-and-switching-accounts)).

**An old removal no longer ends a newer membership.** A device removed from a
group and added back ignores a removal notice, or a Remove commit, from before
it was added back. It used to leave the group again when one arrived late.

**A custom protocol-state store sees one more category.** The personal space's
record is persisted under `personal_space`. An adapter that passes the
conformance suite needs no change; one that lists the categories it accepts
needs the new name, or `create_personal_space()` fails and no device can be
linked.

**Text that begins with `__REALTIME__` is refused** with `InvalidArgument`,
like the other reserved prefixes.

---

## Appendix A: limits reference

| Limit | Value | Where enforced |
|---|---|---|
| Message content | 256 KiB | `send_message*`, `forward_message` → `InvalidArgument` |
| Rich extras (serialized) | 32 KiB | `send_message_with` boundary |
| Recipient / app id length | 256 bytes | `UserId` / `AppId` |
| Pending queue, per peer | 64 messages / 2 MiB | eviction + `message_failed` |
| Pending queue, global | 4096 messages / 16 MiB | eviction + `message_failed` |
| Pending lifetime | 7 days (configurable) | `pending_message_max_lifetime_ms` |
| Outbox lifetime | 7 days (configurable) | `outbox_max_lifetime_ms` |
| One replicated document | 1 MiB compacted | `DocTooLarge` at commit, warning event at 768 KiB |
| One value in a document | 1 MiB | `InvalidArgument` at the operation |
| One protocol-state record | 4 MiB | refused on write, dropped on read |
| Provider transfer ceiling | 8 MiB | `MAX_PROTOCOL_STATE_RECORD_TRANSFER_BYTES`, enforced *inside* each provider |
| Transport frame | 1 MiB | transport layer (unchanged) |

The 4 MiB / 8 MiB relationship is deliberate — the provider ceiling is a
superset of core's cap plus the seal envelope, and both halves are pinned by
tests (`bounded_load_ceiling_is_a_superset_of_the_record_cap` and
`built_in_providers_mirror_the_transfer_ceiling`, which reads the three provider
source files and asserts their literals).

## Appendix B: error mapping

| Situation | Rust | UniFFI / RN |
|---|---|---|
| Recipient not a valid `UserId` | `Error::InvalidArgument` | `ProtocolError.InvalidArgument` |
| Content over 256 KiB | `Error::InvalidArgument` | `ProtocolError.InvalidArgument` |
| Rejected reliability config | `Error::InvalidConfiguration` | `ProtocolError.InvalidConfiguration` |
| Provider destroyed a record | `ProtocolStateError::Corrupted` | `MlsStorageError.CorruptedData` |
| Provider read failed transiently | `ProtocolStateError::LoadFailed` | `MlsStorageError.LoadFailed` |
| Provider cannot express absence | `ProtocolStateError::NotFound` | `MlsStorageError.KeyNotFound` |
| Data layer off in config | `Error::DataDisabled` | `ProtocolError.DataDisabled` |
| `initialize_mls` has not run | `Error::DataStorageUnavailable` | `ProtocolError.DataStorageUnavailable` |
| Document past the 1 MiB cap | `Error::DocTooLarge` | `ProtocolError.DocTooLarge` |
| Document bytes will not decode | `Error::DataCorrupted` | `ProtocolError.DataCorrupted` |
| Bad space / document / collection name | `Error::InvalidArgument` | `ProtocolError.InvalidArgument` |
| Single value over the 1 MiB value limit | `Error::InvalidArgument` | `ProtocolError.InvalidArgument` |
| Telemetry config field refused (`api_key`, `app_id`, `app_version`, `max_batch_bytes`, `max_buffered_records`, `flush_interval_ms`) | `Error::TelemetryConfigInvalid` | `ProtocolError.TelemetryConfigInvalid` |

Four `ProtocolError` variants were **appended** in v0.23.0 for the data layer
(`DataDisabled`, `DataStorageUnavailable`, `DocTooLarge`, `DataCorrupted`), and
one in v0.26.0 for telemetry (`TelemetryConfigInvalid`, position 24). The
taxonomy is append-only, so every code that existed before keeps the
discriminant it shipped with and no existing mapping changes.

---

## See also

- [CHANGELOG](../CHANGELOG.md) — the full entry for this release, with the
  reasoning behind each fix
- [MLS Integration](mls-integration.md) — provider contracts, custom storage,
  protocol-state confidentiality
- [Message Delivery](message-delivery.md) — queue bounds, lifetimes, flush
  triggers
- [Configuration](configuration.md) — every parameter, including the fixed
  message-plane limits
- [API Reference](api-reference.md) — `send_message` boundary rules,
  `initialize_mls`
