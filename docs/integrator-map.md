# Integrator map

One place to choose a platform, estimate setup time, and land on the right
guide. You do not need this file if you already know whether you are
integrating React Native, native mobile, desktop, or the browser.

> **Stuck?** Ask in the [developer Discord](https://discord.gg/9TQGrxaPJk), where the team and other integrators answer questions.

**Changing behaviour in the SDK or a binding?** Read [bridge contracts](bridges/README.md)
and the relevant ADR, not this page. **Bumping the SDK version?** Use the
[Upgrading guide version index](UPGRADING.md#start-here-version-and-surface-index)
before reading all of [UPGRADING.md](UPGRADING.md).

---

## Pick your path

| I am building… | Start here | Typical first-session time | Notes |
|----------------|------------|----------------------------|-------|
| React Native / Expo (dev client) | [QUICKSTART](../QUICKSTART.md) → [RN package README](../bindings/react-native/README.md) → [config presets](react-native-config-presets.md) | ~15–30 min to first `start()` | Expo Go is not supported (native module). |
| React Native (deep dive) | [react-native-integration.md](react-native-integration.md) | 1–2 h for transports + events | Package README is the API reference. |
| Native iOS (Swift) | [ios-native-distribution.md](ios-native-distribution.md) → [ios-integration.md](ios-integration.md) | ~2 h with release package (longer if building from source) | RN path is much faster; native adds storage + transport wiring via `OfflineProtocolSDK`. |
| Native Android (Kotlin) | [android-integration.md](android-integration.md) | 2 h–2 days | Same parity gap as iOS for MLS storage. |
| Flutter | [flutter-distribution.md](flutter-distribution.md) → [bindings/flutter/README.md](../bindings/flutter/README.md) | ~1 h with the pub.dev package, 1–4 h from source | `flutter pub add offline_protocol` once it is on pub.dev; until then a path dependency and a UniFFI build, as for React Native. |
| Python (desktop / gateway) | [python-distribution.md](python-distribution.md) → [bindings/python/README.md](../bindings/python/README.md) | ~30 min with wheels | `pip install offline-protocol-sdk`; set `state_root` explicitly. Alpine or an older glibc: the service image. Intel Mac: build from source. |
| Local API (multi-app on one host) | [local-api.md](local-api.md) | ~1 h | Service + policy file; clients over socket. |
| C / C++ / Go (via C) | [bindings/c/README.md](../bindings/c/README.md) | 1–2 h | Build or ship `liboffline_protocol_uniffi`; JSON config + callbacks. |
| C# / .NET 8 | [desktop-java-csharp-distribution.md](desktop-java-csharp-distribution.md) → [bindings/csharp/README.md](../bindings/csharp/README.md) | ~1 h with release natives | Release desktop archive + `OFFLINE_PROTOCOL_LIBRARY_DIR` (no NuGet yet). |
| Java (JVM 22+) | [desktop-java-csharp-distribution.md](desktop-java-csharp-distribution.md) → [bindings/java/README.md](../bindings/java/README.md) | ~1 h with Maven + release natives | `com.offlineprotocol:offline-protocol-java` + `--enable-native-access`. |
| Ruby | [bindings/ruby/README.md](../bindings/ruby/README.md) | ~1 h | Keep engine alive while callbacks exist. |
| Web (browser) | [bindings/web/README.md](../bindings/web/README.md) → [bridges/web.md](bridges/web.md) | ~1–2 h tab mesh (experimental) | `npm install @offline-protocol/web`; the engine runs in a dedicated worker, so a bundler needs the worker's URL. The [Web Vite starter](../bindings/web/starter/README.md) builds the binding from this repository instead; see its [go/no-go](../bindings/web/starter/README.md#go--no-go-pick-another-platform-when). |

---

## Five-minute smoke test (React Native)

The fastest path to prove the toolchain:

```bash
npm install @offline-protocol/mesh-sdk
cd ios && pod install   # iOS only
```

```typescript
import { OfflineProtocol, MessagePriority } from '@offline-protocol/mesh-sdk';

const protocol = new OfflineProtocol({ appLabel: 'my-app', profile: 'default' });

protocol.on('message_received', (e) => console.log(e.content));
await protocol.start();

const me = await protocol.localAddress(); // off1… when ready
```

Send to another device using its **`off1…` address**, not `profile` or a
username. See [identity (below)](#identity-profile-vs-off1-address).

Full walkthrough: [QUICKSTART.md](../QUICKSTART.md). Complete UI example:
[examples/react-native-app](../examples/react-native-app/README.md).

---

## React Native lifecycle ordering

Violating this order drops startup events or pulls the wrong documents with no
loud error unless you are in a development build (see `devLifecycleWarnings` on
`ProtocolConfig`).

```
new OfflineProtocol(config)
  → protocol.on(...)            // listeners before start
  → dataStore.setInterest(...)  // optional; before start for a tight filter
  → await protocol.start()      // MLS, interest, then engine
  → send / enableTransport / data edits
```

| Step | Mistake | Symptom |
|------|---------|---------|
| Listeners | `start()` before `on(...)` | Missed `neighbor_discovered` and other status events (inbound messages are held for the first listener) |
| Interest | Narrowing with `setInterest` only after `start()` | Whole space replicated on first exchange; narrowing does not delete it |
| Engine | `sendMessage` before `start()` | Send fails or never reaches mesh |
| MLS | `encryption.enabled: true` but MLS init failed at `start()` | Handshake never completes |

Details: [RN README Protocol Lifecycle](../bindings/react-native/README.md#protocol-lifecycle),
[data interest ordering](../bindings/react-native/js-ci-harness/data-interest-order.test.js)
(comment block at top).

**Hosts built on `ProtocolEngineHost`** (the Flutter plugin, or a native host
written against the shared bridge sources) get the same hints as development
warnings through the host's `onDiagnostic` callback, at level `warning`:
`sendMessage` or `enableTransport` before `start()`, `start()` or a send with
encryption on and MLS not initialized, a data call the engine refuses for want
of storage, and a `setInterest` after `start()` that narrows the interest. The
data hint reacts to the engine's `DataStorageUnavailable` refusal rather than
guessing from engine state, because data calls are gated on storage, not on
running.

They are on in a debug build only: on iOS the default follows `DEBUG` in the
application's build, which compiles these sources; on Android the host takes
`integratorLifecycleWarnings`, which the Flutter plugin sets from the
application's `FLAG_DEBUGGABLE` (a library's own `BuildConfig.DEBUG` is false in
every published build). React Native turns them off, because
`devLifecycleWarnings` on the JavaScript side already covers the same mistakes.

---

## Native mobile (iOS / Android): extra steps

React Native initializes MLS and storage inside `start()`. **Native** apps must:

1. Build `ProtocolConfig` (many fields; see [configuration.md](configuration.md)).
2. **`setEventCallback` before `start()`** (restored events drain on start).
3. Call **`initializeMls`** with two providers (Keychain/Keystore + app container);
   `OfflineProtocolReferenceStorage.initializeMls` opens the built-in pair.
4. Then **`start()`**.

Native Swift and Android libraries ship **`OfflineProtocolReferenceStorage`**:
it opens the Keychain / Keystore and app-container stores React Native opens,
reports a lost earlier identity, and wipes an account on sign-out. React Native's
`initializeMlsWithSecureStorage` calls it. Custom backends remain supported;
verify one with **`StorageConformance.run`**, which runs the protocol-state
conformance suite and returns a typed report. See
[C11](bridges/README.md#c11-a-storage-adapter-is-a-supported-extension-point-and-is-verified).

For **lab-only** cleartext smoke tests (never production), use
**`OfflineProtocolDevelopmentCleartextConfig.make`**, the native counterpart of
React Native's `developmentCleartext` preset. An `EncryptFailed` on a send with
MLS not initialized can be diagnosed with
**`OfflineProtocolEncryptFailedDiagnostics`**. See
[native-development-cleartext.md](native-development-cleartext.md).

Native guides: [ios-native-distribution.md](ios-native-distribution.md),
[ios-integration.md](ios-integration.md),
[android-integration.md](android-integration.md), and for Android the native
library names and Kotlin imports in [android-jni-and-imports.md](android-jni-and-imports.md).

**Distribution shortcuts**

| Surface | Preferred install |
|---------|---------------------|
| React Native | npm `@offline-protocol/mesh-sdk` |
| Native iOS | Swift package `OfflineProtocolSDK` ([ios-native-distribution.md](ios-native-distribution.md)), not a hand-built XCFramework |
| Native Android | Maven coordinates `com.offlineprotocol:offline-protocol-sdk` or jniLibs from RN build scripts |

---

## Identity: `profile` vs `off1…` address

| Name | What it is | Who sees it |
|------|------------|-------------|
| `appId` | Application id (stable across builds of one app) | Protocol + store namespaces |
| `profile` | Local account slot on this device (`default`, user id, etc.) | Not on the wire, unless username discovery publishes it |
| `localAddress()` / `off1…` | This device's mesh identity | Peers, `recipient`, groups |

**Rule:** `sendMessage`, invites, and `recipient` fields take a peer's
**address**, usually from `neighbor_discovered` or an invite
(`createInvite` / `parseInvite`, the primary path). A username never goes in
`recipient`. The opt-in `resolveUsername` lookup is not authoritative: it
returns every device claiming the name, the user picks one, and you store its
address.

**Canonical guide:** [identity-for-integrators.md](identity-for-integrators.md)
(mistakes, discovery, copy-paste patterns). Migration:
[UPGRADING §14](UPGRADING.md#14-your-identity-is-derived-not-chosen-v0210);
wire format: [spec/identity.md](spec/identity.md).

---

## Lifecycle order (all bindings)

Getting this wrong can **drop startup events** or make sends fail with
`EncryptFailed` (fail-closed encryption).

```mermaid
sequenceDiagram
  participant App
  participant SDK
  App->>SDK: construct OfflineProtocol / config
  App->>SDK: setEventCallback (native) or .on() (RN)
  App->>SDK: initializeMls + storage (native only)
  App->>SDK: start()
  App->>SDK: send / enable transports
  App->>SDK: stop() on teardown
```

| Step | React Native | Native Swift/Kotlin/Java |
|------|----------------|---------------------------|
| Listen for events | `protocol.on(...)` before `start()` | `setEventCallback` before `start()` |
| Encryption | Auto on `start()` (default) | `initializeMls(...)` before `start()` |
| Permissions (mobile) | Grant before `start()` when docs require it | Same |
| Teardown | `stop()` / `destroy()` | `stop()` |

Checklist at end of upgrade guide:
[UPGRADING §13](UPGRADING.md#13-upgrade-test-checklist).

---

## Permissions and transports (mobile)

**Canonical guide:** [mobile-permissions.md](mobile-permissions.md) (manifest,
Info.plist, runtime grant order, background modes, Android foreground service,
API 37 `ACCESS_LOCAL_NETWORK`). From 0.33.0, React Native apps may
call `requestMeshPermissions()` before `start()` (see that guide).

| Need | Where to read |
|------|----------------|
| Permissions + background | [mobile-permissions.md](mobile-permissions.md) |
| Transport toggles and DORS | [react-native-integration §4](react-native-integration.md#4-enabling-transports), [configuration.md](configuration.md) |
| Example app copy-paste blocks | [example app integration guide](../examples/react-native-app/INTEGRATION_GUIDE.md) (should match the canonical guide) |

**Testing:** BLE and Wi‑Fi Direct need **physical devices**; simulators are not
enough for mesh QA. Use the [integration testing matrix](integration-testing-matrix.md)
(golden paths: example app, `offline-protocol-verify`, web-devices).

**QA thinks the SDK is hung or pairing is wrong?** See
[troubleshooting.md](troubleshooting.md) (Wi‑Fi Direct often needs **1–2
minutes**; multiple SDK apps on one phone need distinct `appId`s).

---

## Configuration and tuning

| Question | Document |
|----------|----------|
| What does each `ProtocolConfig` field do? | [configuration.md](configuration.md) |
| DORS / transport switching | [dors-configuration.md](dors-configuration.md), [dors.md](dors.md) |
| MLS / groups | [mls-integration.md](mls-integration.md) |
| Events (tags and fields) | [api-reference.md](api-reference.md) |

Native bindings expose the full config record; React Native accepts a nested
object with sensible defaults for app development.

---

## React Native host compatibility

Before debugging "native module not linked" for hours:

1. Run **`npx --no-install mesh-sdk-doctor`** from the app root (after `npm install @offline-protocol/mesh-sdk`).
2. Read [react-native-host-doctor.md](react-native-host-doctor.md) (Expo Go,
   legacy `pod 'MeshSdk'`, stale linker flags, hand-copied Android libraries).
3. iOS upgrades: [UPGRADING §12.1](UPGRADING.md#121-react-native-ios-delete-your-manual-pod-meshsdk-line-v0200).

---

## Upgrading the SDK

Do not read [UPGRADING.md](UPGRADING.md) cover to cover on first install.

1. Open **[Start here: version and surface index](UPGRADING.md#start-here-version-and-surface-index)**.
2. Pick your **current version** and **platform column**.
3. Follow linked sections only, then run [§13 checklist](UPGRADING.md#13-upgrade-test-checklist).

Release notes: [CHANGELOG.md](../CHANGELOG.md) (current line is the target
version for the index).

---

## Examples and tools

| Resource | Use when |
|----------|----------|
| [Integration testing matrix](integration-testing-matrix.md) | QA: simulator vs hardware, release milestones |
| [React Native example app](../examples/react-native-app/README.md) | **Golden path:** two-device RN mesh smoke |
| [Demo app](../examples/demo-app/README.md) | Discovery, chat, groups, services in one RN app |
| [Storage adapters](../examples/storage-adapters/README.md) | Custom protocol-state storage (Swift/Kotlin/Python) |
| [`offline-protocol-verify`](local-api.md#checking-what-the-network-did-offline-protocol-verify) (Python) | **Golden path:** event-backed delivery proof on a service |
| [Web Vite starter](../bindings/web/starter/README.md) | Cloneable dev template (tab mesh, `npm run dev`) |
| [Mesh between tabs](../examples/web-two-tabs/README.md) | Same tab mesh without Vite (static `http.server`) |

---

## See also

| Resource | Role |
|----------|------|
| [Documentation index](README.md) | Full list of guides and spec |
| [Bridge contracts](bridges/README.md) | Boundary rules (silent failures if violated) |
| [Architecture](architecture.md) | Crate layout and design |
| [License decision tree](licensing-decision-tree.md) | AGPL vs commercial — start here for legal triage |
| [Licensing FAQ](licensing-faq.md) | App Store, §13, telemetry (after the tree) |
