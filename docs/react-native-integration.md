# Offline Protocol SDK Integration Guide (React Native)

This guide covers integrating the Offline Protocol SDK into React Native applications: installation, configuration, transports (BLE, Wi‑Fi Direct, Internet), Dynamic Offline Relay Switch (DORS), **MLS-encrypted group messaging via SDK group methods**, and a **complete API reference** for every function.

> **Stuck?** Ask in the [developer Discord](https://discord.gg/9TQGrxaPJk), where the team and other integrators answer questions.

---

## 1. Getting Started

### 1.1 Prerequisites

- **React Native** ≥ 0.71 or native Android/iOS projects.
- Xcode 15+ (iOS) / Android Studio Giraffe+ (Android).
- Rust toolchain (nightly not required), Node.js 18+, Yarn or npm.
- BLE support enabled in project entitlements and manifest.
- Optional: Wi‑Fi Direct needs `android.permission.NEARBY_WIFI_DEVICES` granted at runtime on Android 13+ (the SDK declares it), and `ACCESS_FINE_LOCATION` on Android 12 and lower.

### 1.2 Installation

```bash
yarn add @offline-protocol/mesh-sdk
# or
npm install @offline-protocol/mesh-sdk
```

- **iOS**: `cd ios && pod install`. Autolinking handles the native module — no
  manual `pod` entry is needed, and device and simulator builds both work (the
  native binary ships as an XCFramework, so CocoaPods picks the matching slice).
  Upgrading from below 0.20.0: delete any manual `pod 'MeshSdk', ...` line first.
- **Android**: Ensure `minSdkVersion ≥ 24` and Kotlin 1.8+. Set `ndkVersion` in
  `android/build.gradle` to the one your React Native release was built with
  (`ndkVersion` in `node_modules/react-native/gradle/libs.versions.toml`;
  `28.2.13676358` for 0.89). With an older one the app builds and then dies at
  launch: see [troubleshooting](troubleshooting.md#the-android-app-dies-at-launch-libfbjniso).
  The SDK itself needs no particular NDK.

See `bindings/react-native/README.md` for existing native projects.

---

## 2. Initialising the SDK

Create one `OfflineProtocol` instance at app start, configure transports, and register event listeners.

```ts
import { OfflineProtocol, MessagePriority } from '@offline-protocol/mesh-sdk';

const protocol = new OfflineProtocol({
  appLabel: 'com.example.app',
  profile: 'default',
  network: { initialTtl: 8 },
  transports: {
    ble: { enabled: true },
    wifiDirect: { enabled: Platform.OS === 'android' },
    internet: { enabled: true, serverAddress: 'wss://mesh.example.com/socket', authToken: 'string' },
  },
  dors: {
    preferOnline: false,
    switchHysteresis: 18,
    switchCooldownSecs: 30,
    bleToWifiRetryThreshold: 2,
    rssiSwitchThreshold: -85,
    congestionQueueThreshold: 40,
    stabilityWindowSecs: 10,
    poorSignalDurationSecs: 12,
    ttlEscalationThreshold: 3,
    congestionDurationSecs: 12,
    ttlEscalationHoldSecs: 25,
    historyWindowSize: 12,
    queueRecoveryRatio: 0.4,
  },
  relay: {
    allowRelay: true,
    minBatteryForRelay: 35,
    relayPriority: 'auto',
  },
});

protocol.on('message_received', evt => {
  console.log(`New message ${evt.message_id} from ${evt.sender}`);
});

await protocol.start();
```

Call `await protocol.stop()` (and optionally `await protocol.destroy()`) on teardown.

---

## 3. Offline vs Hybrid Modes

| Scenario                 | Recommended `dors.preferOnline` | Enabled Transports                    |
|-------------------------|----------------------------------|---------------------------------------|
| Fully offline mesh      | `false`                          | BLE + Wi‑Fi Direct                     |
| Hybrid (online-first)   | `true`                           | Internet (primary), BLE, Wi‑Fi Direct |
| Emergency response mesh | `false` + aggressive hysteresis | BLE + Wi‑Fi Direct                     |

**Offline**: set `internet: { enabled: false }`, bump `initialTtl` for sparse networks.

**Hybrid**: keep Internet enabled; DORS uses it first and falls back to BLE/Wi‑Fi Direct.

```ts
transports: {
  internet: { enabled: true, autoReconnect: true, serverAddress: 'wss://...' },
  ble: { enabled: true },
  wifiDirect: { enabled: true, autoAccept: true },
}
```

---

## 4. Enabling Transports

**Permissions and background setup:** [mobile-permissions.md](mobile-permissions.md)
is the single reference for Info.plist, Android manifest, runtime grant order,
and when to call `start()`. The sections below describe transport behaviour once
permissions are in place.

### 4.1 BLE

- **Permissions:** see [mobile-permissions.md](mobile-permissions.md). Short
  summary: Bluetooth runtime grants on Android; `NSBluetoothAlwaysUsageDescription`
  and background modes on iOS.
- BLE scanning/advertising and fragmentation are handled automatically; 512-fragment cap per message.

### 4.2 Wi‑Fi Direct (Android)

- Permissions: the SDK declares `ACCESS_WIFI_STATE`, `CHANGE_WIFI_STATE` and `NEARBY_WIFI_DEVICES` (with `neverForLocation`). Request `NEARBY_WIFI_DEVICES` at runtime on Android 13+, and `ACCESS_FINE_LOCATION` on Android 12 and lower, where peer discovery needs it.
- The SDK's manifest asserts `neverForLocation` on `NEARBY_WIFI_DEVICES`, and the build merges that flag into your app. An app that derives location from Wi-Fi replaces the declaration (`tools:node="replace"`) and then also needs `ACCESS_FINE_LOCATION` on Android 13+, which the SDK does not check for it.
- `wifiDirect: { enabled: true }` starts the transport in `start()`. Grant `NEARBY_WIFI_DEVICES` (or, on 12 and lower, fine location) **before** `start()`: without it the transport runs on the Wi-Fi network only and Wi-Fi Direct stays off for the session. If you ask for the grant later, call `enableTransport('wifiDirect')` once it is given.
- The same slot also advertises and browses `_offlineprotocol._tcp` on the Wi-Fi network the phone is on, so an Android phone reaches iPhones and Python hosts there with no group at all. It needs no runtime grant (the SDK declares `ACCESS_NETWORK_STATE` and `CHANGE_WIFI_MULTICAST_STATE`) until your app targets Android 17: an app targeting Android 17 (API 37) must declare `ACCESS_LOCAL_NETWORK` and request it before `start()`, or the LAN carrier stays off with a warning diagnostic. The SDK does not declare it, because a declaration revokes the grant apps targeting 36 and lower hold by default. It runs whenever `enabled` is true, and finds nothing on a network that blocks multicast or isolates clients (many guest and office networks).
- `autoAccept: true` lets the SDK form the Wi-Fi Direct group itself on Android 10 and later: devices of the same app find each other and join one group, with no system dialog. Expect one to two minutes: two phones took 18 to 225 seconds (median about a minute), and Bluetooth, when on, carries traffic meanwhile. Without it, pair the phones once in the system's Wi-Fi Direct settings. `groupOwnerIntent` is not used.
- **QA checklist:** [troubleshooting.md](troubleshooting.md) (symptom table, multi-app `appLabel` rules).
- Config: `wifiDirect: { enabled: true, autoAccept: true }`. `enableTransport('wifiDirect')` with no configuration keeps the `autoAccept` setting the transport already has.

### 4.3 Internet

- Set `serverAddress` (WebSocket URL). With `autoReconnect: true`, the SDK reconnects automatically.
- Use `preferOnline` to prefer Internet; DORS falls back when the socket is unavailable.

---

## 5. DORS Tuning

| Parameter                    | Purpose                                           | Default |
|-----------------------------|---------------------------------------------------|---------|
| `switchHysteresis`          | Min score delta to switch transports             | 15      |
| `switchCooldownSecs`        | Min time between switches                         | 20s     |
| `bleToWifiRetryThreshold`   | Retries before escalating to Wi‑Fi Direct        | 2       |
| `rssiSwitchThreshold`        | RSSI (dBm) for escalation                         | -85     |
| `congestionQueueThreshold`  | Queue depth for congestion                        | 50      |
| `historyWindowSize`         | Samples for smoothing (1–100)                     | 10      |
| `queueRecoveryRatio`        | Queue ratio indicating recovery (0–1)             | 0.5     |

See `docs/dors-configuration.md` and `docs/configuration.md` for full parameters.

---

## 6. Lifecycle & Store-and-Forward

- `protocol.pause()` / `protocol.resume()` for background transitions.
- Outbox, retry queue, and ACK tracking use exponential backoff; the native layer calls `process()` periodically.
- Use `getTransportMetrics('ble')`, `getRetryQueueSize()`, `getPendingAckCount()` to monitor health.

### 6.1 Teardowns your app did not initiate (Android)

On Android the mesh keep-alive notification carries a **Stop** action. When the user taps it, the SDK tears down the transports, the process scheduler, the keep-alive service and the protocol core, then emits `mesh_stopped_by_user`. An app that tracks "mesh active" itself **must** reconcile on this event, or it will keep reporting an active mesh against a protocol that is fully stopped. There is no iOS equivalent — the notification affordance is Android-only.

```ts
sdk.on('mesh_stopped_by_user', () => {
  setMeshActive(false); // a teardown you did not ask for; the SDK is already down
});
```

**Delivery, and what it does not promise.** `mesh_stopped_by_user` and `internet_session_superseded` are *one-shot*: nothing else ever restates them, so all three layers work to keep them from being lost. **Delivery is at-least-once, and the events are state, not edges.**

- **Android** holds a copy of an emit JS could not take and redelivers it on your next event subscription or app foreground.
- **iOS** re-derives `internet_session_superseded` from the live transport latch on every app foreground, for as long as the session stays superseded. (`mesh_stopped_by_user` has no iOS counterpart at all — the notification affordance is Android-only.)
- **The JS layer, on both platforms,** holds a one-shot event that arrived before you had a listener for it, and delivers it to the first `on(...)` that registers. This is a separate gap from the two above and only the SDK can see it: the SDK subscribes to the native emitter inside its own constructor, so between `new OfflineProtocol(...)` and your first `on(...)` there is a window where events arrive with nothing registered — and Android's redelivery lands in exactly that window, because it fires on that constructor-time subscribe. Replay is asynchronous (a microtask), so a handler never runs before the `on(...)` that registered it returns.

Four consequences worth designing against:

- **Handlers must be idempotent.** Every one of these mechanisms can deliver the same fact more than once — Android by redelivering a held copy, iOS by restating on each foreground until the transport is re-enabled, the JS layer by replaying to a late listener. Set a flag; do not push a screen or fire a notification per event.
- **They can arrive late.** Treat them as "this is true", not "this just happened" — reconcile against actual state rather than assuming the event is fresh.
- **Register listeners before `start()`.** The JS hold makes an `await` between construction and your first `on(...)` survivable, but only for these two tags and for the inbound message events in §6.4. Every other event in that window is dropped, correctly, because it is periodic or re-derivable. Registering synchronously right after construction keeps the window at zero and is still the right habit. (The SDK warns once per event type if events arrive while you have registered no listeners at all.)
- **They are not durable.** No mechanism survives a process kill, and neither the Android hold nor the JS hold survives a JS reload. Persisting would not help: if the process was killed, the event was never generated in the first place.

The JS hold is also cleared where continuing to hold would be *worse* than dropping — redelivering a stale one-shot is the same failure inverted, not a milder one. A held `mesh_stopped_by_user` replayed after you called `start()` would report a mesh that is coming up as down, with nothing to correct it, so `start()` discards anything no listener has claimed by then; `enableTransport('internet', ...)` discards a held `internet_session_superseded`, because that call is what clears the latch the event reports; and `destroy()` discards whatever is left, so an instance you destroy and start again cannot hand the previous session's event to the next session's first listener.

**So reconcile on foreground regardless.** This is the belt-and-braces every integrator should have on both platforms. It takes three reads, because the events report different things and no single call covers them:

```ts
import { ProtocolState } from '@offline-protocol/mesh-sdk';

// on app foreground (AppState 'active')
const state = await sdk.getState();
if (state !== ProtocolState.Running) {
  setMeshActive(false); // reconcile whatever local "mesh active" flag you keep
}

if (await sdk.isInternetSuperseded()) {
  // Another device took the relay slot. This will NEVER reconnect on its own.
  setRelayConnected(false);
  promptReconnectElsewhere();          // your "connected elsewhere" affordance
} else if (!(await sdk.isInternetReady())) {
  setRelayConnected(false);            // an ordinary drop; it reconnects itself
}
```

`getState()` reads the live protocol state, so it stays correct after a notification Stop, after a sticky service restart, and after any teardown the app did not drive — including one that took the whole process with it, where a fresh module reports `Stopped` because there is no protocol yet. It says nothing about the relay: after a supersede the protocol is still `Running`, because only the relay session was displaced.

`isInternetSuperseded()` is the relay half, and it is the read that resolves the ambiguity `isInternetReady()` structurally cannot: a `false` from an ordinary disconnect — which reconnects itself within seconds — and a `false` from a supersede — which will **not** reconnect on its own, ever — are identical there. Check the supersede first and fall back to readiness, as above. Recovery from a supersede is always a deliberate re-enable: `enableTransport('internet', ...)` clears the latch, which stops the iOS restatement and drops any copy Android is still holding, so a notice about the session you just replaced cannot arrive after you are reconnected.

Because `isInternetSuperseded()` reads the latch itself rather than a delivery, it is also the only thing that covers the windows no in-memory delivery reaches — a JS reload, a process restart, or an instance whose hold `start()` has since swept. **An app that reconciles against it on foreground needs nothing from the event but the prompt**, and that is the shape we recommend.

**Lost events are recovered.** Every event the native module hands to JavaScript carries a sequence number, and the module keeps the last 256 it handed over. If one goes missing between the native module and the SDK (React Native's bridgeless emit can fail without telling the native side), the SDK pauses dispatch, fetches the missing events from the module, and delivers them in their place before anything that arrived after them. It reports the recovery as a `diagnostic` event with `message: "native_event_replayed"` and `context: { from, to, recovered, missing }`. Only an event the module no longer holds is lost, and that is reported as a `diagnostic` with `message: "native_event_gap"` and `context: { expected, received, missing }`. If you collect diagnostics, a gap says a missing `message_received` or `message_delivered` was lost in React Native, and no gap says it was never produced.

### 6.2 Process death, and why the mesh does not resume itself (Android)

Android can kill your process while mesh is running — memory pressure is the usual reason, and a foreground service makes it less likely, not impossible. The keep-alive service is `START_STICKY`, so the system hands the service back afterwards, **but the SDK never re-creates the protocol from there.** By default, if nothing in the new process has brought a mesh back up by the time the re-delivered intent lands, the service stops itself, so no "Mesh Active" notification outlives the protocol it advertises. (An app that boots React Native from `Application.onCreate` can win that race and have a mesh running already — then the service keeps the notification it is holding for the mesh *your app* started.)

This is a decision, not a missing feature. A protocol re-created with no JavaScript context behind it is worse than one that is simply down: the receive path sends a delivery ACK *before* it emits `message_received`, that ACK makes the sender retire the message from its outbox, and with no JavaScript behind the protocol nothing would ever take the event. The inbound hold in §6.4 bridges a short gap in memory, up to 256 events; it is not a place for messages to wait out a dead process. The message is gone, and its sender was told it arrived. Staying down keeps the failure recoverable: the sender's outbox holds for up to seven days, retries, parks, and pushes, and delivers once this device is genuinely running again.

**You can opt in to having the mesh come back on its own** — see §6.3. It does not weaken any of the above: nothing native re-creates the protocol there either. It starts *JavaScript* first, so a receiver exists before a protocol does, and your own code decides what happens next.

**What your app should do.** Nothing on Android's behalf, but treat mesh state as something to reconcile at launch rather than assume:

```ts
// on app start, after your own "mesh should be on" preference says yes
const state = await sdk.getState();
if (state !== ProtocolState.Running) {
  await sdk.start();
}
```

**`start()` only restores the transports it can see.** It re-enables the ones declared in the constructor config the instance still holds — BLE, and `transports.internet` / `nostr` / `reticulum` / `wifiDirect` — and nothing else. Anything you enable out of band has to be re-issued by you: **Wi‑Fi Direct** when you turned it on with `enableTransport('wifiDirect')` rather than `transports.wifiDirect`, and **the relay** whenever the `serverAddress` or `authToken` reaches the SDK through `enableTransport('internet', ...)` rather than through `transports.internet`. `Running` is not a claim that any particular transport is attached — `getActiveTransports()` is the read that answers that.

Two more things to know if you restart the SDK yourself:

- **Never reuse a `destroy()`ed instance.** `destroy()` removes the event subscriptions, and only the constructor creates them — a destroyed instance that is `start()`ed again will run but deliver zero events. Construct a new `OfflineProtocol`.
- **Nothing is queued for you while the process is dead.** The one-shot event delivery described in §6.1 is in-memory on both platforms, and so is the inbound hold in §6.4. For a one-shot that is not a gap: if the process was killed, the event was never generated. For an inbound message it is one, which is why §6.4 says to persist messages in your handler. For the relay case there is a durable read regardless: `isInternetSuperseded()` reports the transport's own latch, so a restarted process that re-enables the relay and is displaced again learns it the same way.

### 6.3 Restoring the mesh automatically after a process kill (Android, opt-in)

Reconciling on foreground (§6.2) closes the window as soon as the user opens your app. For an always-on app that is not always soon enough — the device is off the mesh for the whole interval. If you want it back sooner, the SDK can wake JavaScript when the keep-alive service is restarted, and let *your code* bring the mesh up.

**This is opt-in, and the reason is the obligation in step 3 below.** Waking JavaScript is only safe for an app that durably stores what it receives, and only you know whether yours does.

**1. Declare the flag** in your app's `AndroidManifest.xml`, inside `<application>`:

```xml
<meta-data android:name="com.offlineprotocol.MESH_WAKE_ENABLED" android:value="true" />
<!-- Optional; default 60, clamped to 10–300. -->
<meta-data android:name="com.offlineprotocol.MESH_WAKE_TIMEOUT_SECONDS" android:value="60" />
```

**2. Register the task at module scope** in `index.js` — next to `AppRegistry.registerComponent`, not inside a component, which will not have mounted:

```js
import { AppRegistry } from 'react-native';
import { registerMeshWakeTask } from '@offline-protocol/mesh-sdk';
import App from './App';

AppRegistry.registerComponent('MyApp', () => App);

registerMeshWakeTask(async () => {
  if (getLiveProtocol()) return;             // already running — nothing to do
  const config = await loadSavedConfig();    // your storage, your credentials
  if (!config) return;                       // logged out — stay down
  const protocol = new OfflineProtocol(config);
  protocol.on('message_received', persistMessage);   // BEFORE start()
  await protocol.start();
  await protocol.enableTransport('internet', { serverAddress, authToken });
});
```

**3. Store what you receive, durably, before `start()`.** The core never persists inbound content, and the receive path ACKs a message before it emits it. A handler registered after `start()`, or one that only sets React state, loses the message *and* has already told its sender it arrived. This is the same trap §6.2 describes, and opting in is you taking responsibility for not walking into it.

Three more things the task has to get right:

- **Be idempotent.** The task is allowed to run while your app is in the foreground — the alternative is React Native crashing the process when the user opens the app mid-wake — so it can find a protocol already live. Return early instead of building a second one.
- **Re-issue what `start()` does not restore.** Wi‑Fi Direct when it is not in `transports.wifiDirect`, and the relay whenever its `serverAddress`/`authToken` arrive through `enableTransport('internet', ...)`. Same list as §6.2.
- **Resolve promptly.** The keep-alive holds the process; the task does not need to. Past its budget React Native terminates it.

**If the wake does not land, the keep-alive stops itself.** A task that was never registered, failed to boot, threw, or simply declined all end the same way: a watchdog brings the service down rather than leave a "Mesh Active" notification over a mesh that is not running. Declining is a legitimate outcome — return early and the device goes back to the §6.2 behaviour.

**What it does not cover.** The wake rides the service restart, so it reaches process kills the system chooses to recover from — memory pressure, the usual case. It does not fire after a force-stop from Settings, after the user swipes the app away on OEMs that treat that as a force-stop, or after a reboot; those need the user to open the app, exactly as before. It also requires a foreground promotion to have succeeded on restart, and stops rather than waking if one was refused.

**Version requirement:** React Native **0.76.5+** when the New Architecture is enabled. Headless tasks did not work under bridgeless before 0.76 and were patchy until 0.76.5. On RN 0.84 and 0.85 a core bug (fixed in 0.86) can leave the wake service running after the task finishes; the SDK's timeout bounds it, but 0.86+ is the cleaner target.

---

### 6.4 Per-message events are held until you listen (both platforms)

`message_received`, `file_received` and `message_decryption_failed` each report one message, and nothing restates them. By the time `message_received` or `file_received` is emitted, the core has already acknowledged the content, so its sender has retired it. `message_delivered` and `message_failed` are the sender's side of the same fact: by the time either is emitted, the core has stopped retrying the message and removed it from the outbox. Dropping one of these events because nothing was listening would lose a message, or leave one shown as in flight forever, so the SDK holds them instead. A held `message_delivered` can therefore arrive after the app comes back to the foreground; its `latency_ms` is still measured from the send.

- **Each native bridge** holds up to 256 of them while JavaScript cannot take them: no subscription yet, or no live React instance while the app is backgrounded. Entries are keyed by event type and message id, kept in arrival order, and redelivered on the next subscription or app foreground.
- **The JS layer** holds up to 256 that arrive before you have registered a listener for their type, and replays them in arrival order to the first matching `on(...)`, or to an `on('all', ...)` listener.
- **Held events belong to one session.** `destroy()` discards them on every layer, so a message held for an account you tore down never reaches the next one.

Unlike the one-shot events in §6.1 these are not collapsed: every event is its own message, so you receive each one rather than the latest.

Three limits to design around:

- **The cap is real.** Past 256 held events the oldest is dropped. For `message_received` and `file_received` that is a lost message whose sender was told it arrived. Register those listeners synchronously after construction, before `start()`, so the hold stays empty in normal operation.
- **Nothing here is durable.** A JS reload or a process kill loses whatever is held. Persist a message in your handler, keyed by `message_id`, before doing anything slower with it.
- **Keep handlers idempotent.** Dedupe on `message_id`. The holds are built for at-least-once delivery, not exactly-once.

## 7. Group Messaging (MLS-Encrypted Mesh Groups)

Group features (create groups, send messages, manage members) are provided directly by the SDK's **mesh group methods**. Membership and message encryption are MLS, end to end, and handled entirely by the SDK — **there is no group server that can read your messages**, and no separate service for your app to run. Each method runs against your `OfflineProtocol` instance and delivers over whatever transports DORS has selected.

The relay does play two roles over the Internet transport, neither of which can see plaintext. Groups are **registered** with it so invite links resolve (`group.relayEnabled`, on by default). And a group send over the internet takes one of two paths: against a relay that advertised the `group_delivery_v3` capability, **one O(1) broadcast answered by a settled per-recipient delivery report** — the SDK automatically re-sends a per-member copy to anyone the relay did not reach, and surfaces the result as the `group_message_delivery_report` event; against any other relay (or with `group.relayBroadcastEnabled: false`), **one ordinary message frame per member** — the same MLS ciphertext addressed individually — so every member's copy gets the full direct-message delivery ladder: outbox, ACK, retry, offline push, and park-on-unreachable with presence-driven flush. See [Group sends](message-delivery.md#group-sends) and [Group Configuration](configuration.md#group-configuration), including the JS shape of the `group` config section.

### 7.1 Prerequisites

- MLS must be initialised first (see §11.12), e.g. `await protocol.initializeMlsWithSecureStorage(...)`.
- The creator becomes the group admin; admins manage membership.

### 7.2 Creating and Using Groups

```ts
// Create a group — the creator is the admin. Returns MlsGroupInfo.
const group = await protocol.meshCreateGroup('My Group');

// Invite by peer off1… address (admin only). Sends MLS Welcome + Commit.
const inviteeAddress = 'off1qysluvwl5922yctzd0u9gpr06gn3k7ldfvgtwgvn';
await protocol.meshInviteToGroup(group.groupId, inviteeAddress);

// Send an encrypted message to all members.
// Signature: meshSendGroupMessage(groupId, content, priority?, replyToMsg?, options?)
await protocol.meshSendGroupMessage(group.groupId, 'Hello group!');

// List groups and fetch info.
const groupIds = await protocol.meshListGroups();
const info = await protocol.meshGetGroupInfo(group.groupId);
```

In the **example React Native app**, **ProtocolProvider** wraps these in context actions (`createGroup` → `meshCreateGroup`, `sendGroupMessage` → `meshSendGroupMessage`, `addGroupMember` → `meshInviteToGroup`, etc.). Screens use `useProtocol()` and call those context methods only. See `examples/react-native-app` and `ProtocolProvider.tsx` for the full pattern.

### 7.3 Group Methods Summary

| Method | Description |
|--------|-------------|
| `meshCreateGroup(name)` | Create group; creator is admin. Returns `MlsGroupInfo`. |
| `meshSendGroupMessage(groupId, content, priority?, replyToMsg?, options?)` | Send encrypted message to all members. `options.ephemeral` sends once over live direct links only (ADR 0032). |
| `meshInviteToGroup(groupId, inviteeUserId)` | Invite member (admin); sends Welcome + Commit. |
| `meshRemoveFromGroup(groupId, memberId)` | Remove member (admin). |
| `meshLeaveGroup(groupId)` | Current user leaves the group. |
| `meshListGroups()` | List all group IDs. |
| `meshGetGroupInfo(groupId)` | Get group metadata (members, epoch). |
| `meshRenameGroup(groupId, newName)` | Rename group (admin); broadcasts to members. |

Member roles (admin/member) are managed with `meshSetMemberRole` / `meshGetMemberRole` / `meshGetGroupRoles`. See §11.13–§11.14 for the complete reference.

### 7.4 Reply-to (Threaded Messages)

Store the message ID when the user taps "reply", then pass it as the `replyToMsg` argument:

```ts
await protocol.meshSendGroupMessage(groupId, content, null, replyToMessageId);
```

Render replies in the UI by resolving `replyToMsg` to the original message.

### 7.5 Live state from another device (service subscriptions)

A device can subscribe to another's live state and receive sealed updates as
they happen ([service discovery guide](service-discovery.md#subscriptions)):

The calls are on `MeshServices`, next to service requests; updates arrive as
events on the protocol.

```ts
import { MeshServices } from '@offline-protocol/mesh-sdk';

const services = new MeshServices();

// Provider
await services.setServiceSubscriptionPolicy('fleet.v1', { kind: 'accept_all' });
await services.publishServiceUpdate('fleet.v1', 'battery', '81', 'pct');

// Consumer
const subId = await services.subscribeService(providerAddress, 'fleet.v1', 'battery', 'latest');
protocol.on('service_update_received', (event) => {
  if (event.sub_id === subId) {
    render(event.key, event.body);
  }
});

// Every topic under rooms/, and only two keys of each; updates name their topic.
await services.subscribeService(providerAddress, 'home.v1', 'rooms/*', 'latest', '', ['temp', 'humidity']);
```

### 7.6 One user's devices (device linking)

A user's phone and tablet are two addresses. Linking puts them in one
*personal space*, a group only that user's devices join, and any document in
it reaches every linked device ([device linking](spec/device-linking.md),
[ADR 0042](adr/0042-a-personal-space-links-one-users-devices.md)). The device
the user already has shows a one-time code; the new device consumes it.

```ts
// On the device the user already has: show this as a QR code or text.
const code = await protocol.createDeviceLinkCode(); // 600 s; 30 to 3600

// On the new device, after scanning it. Listen first: the outcome can
// arrive before the call returns.
const me = await protocol.localAddress();
protocol.on('device_linked', async (event) => {
  // Fires on every linked device for every device that joins. Only the
  // event naming this device says this device just joined.
  if (event.device_address !== me) return;
  const spaceId = event.space_id; // also personalSpaceId() from now on
  await store.mapSet(spaceId, 'settings', 'fields', 'theme', { kind: 'text', value: 'dark' });
});
protocol.on('device_link_refused', (event) => showError(event.reason));
await protocol.linkDeviceWithCode(code);
```

Whoever presents a code first is admitted, so issue one only when the user
asks, show it only on the issuing device, and never log it. A code works once
and a restart of the issuing device revokes it. Documents are shared;
messages and conversations are not. A device that already has a personal
space must leave it (`unlinkDevice` with its own address) before it joins
another. Snapshots over 32 KiB and attachments over 1 MiB do not replicate in
it, as in any group space.

---

## 8. Surfacing Metrics

```ts
const metrics = await protocol.getTransportMetrics('ble');
// { packetsSent, packetsReceived, bytesSent, bytesReceived, errorRate, avgLatencyMs }
```

Subscribe to `transport_switched`, `relay_promoted`, `network_metrics` for DORS and relay status in the UI.

---

## 9. Testing Checklist

1. BLE/Wi‑Fi Direct permissions granted before start.
2. `cargo test -p offline-protocol-router` and `cargo test -p offline-protocol` for core logic.
3. Example app (`examples/react-native-app`) for device scenarios and Control Center.
4. For groups: MLS initialised, then `meshCreateGroup` / `meshSendGroupMessage` / reply-to work; invite, remove member, leave, rename (admin).

---

## 10. Production Tips

- Run `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings` and test suites before release.
- Use `docs/dors-configuration.md` and `docs/configuration.md` for tuning.
- Encrypt sensitive payloads at the application layer; the SDK carries bytes without inspecting them.
- Monitor battery when using Wi‑Fi Direct; DORS deprioritises high-power transports when battery is low.

---

## 11. Complete API Reference

All methods are on the `OfflineProtocol` class. Types and events are exported from `@offline-protocol/mesh-sdk`.

### 11.1 Constructor & Events

| Method | Signature | Description |
|--------|-----------|-------------|
| **constructor** | `new OfflineProtocol(config: ProtocolConfig)` | Creates an instance. Does not start the protocol. |
| **on** | `on(eventType: EventType \| 'all', listener: EventListener): this` | Registers an event listener. |
| **off** | `off(eventType, listener): this` | Removes an event listener. |
| **once** | `once(eventType, listener): this` | Registers a one-time listener. |
| **removeAllListeners** | `removeAllListeners(eventType?: EventType \| 'all'): this` | Removes listeners for a type or all. |

**Event types**: `message_sent`, `message_received`, `message_delivered`, `message_failed`, `transport_switched`, `relay_promoted`, `relay_demoted`, `neighbor_discovered`, `neighbor_lost`, `peer_rssi`, `network_metrics`, `file_progress`, `file_received`, `diagnostic`, `secure_session_established`, `secure_session_failed`, `connection_request_received`, `connection_request_undeliverable`, `connection_accepted`, `connection_rejected`, `connection_request_cancelled`, `group_created`, `group_message_received`, `group_member_added`, `group_member_removed`, `group_unauthorized_membership_change`, `group_message_sent`, `group_message_partial_failure`, `group_message_delivery_report`, `group_epoch_fork_detected`, `group_epoch_fork_resolved`, `group_role_changed`, `service_discovered`, `service_request_received`, `service_response_received`, `presence_updated`, `typing_indicator_received`, `read_receipt_received`, `message_relayed`, `message_deferred`, `data_changed`, `data_doc_size_warning`, `data_attachment_requested`, `data_attachment_received`, `data_attachment_unavailable`, `data_doc_unsyncable`.

**Raw JSON**: Native events arrive as opaque JSON (see [bridge contract C3](bridges/README.md#c3-events-cross-as-opaque-json)). Prefer `protocol.on(type, listener)`; when you must parse a string yourself, import `parseProtocolEvent` / `tryParseProtocolEvent` and `PROTOCOL_EVENT_TYPES` from `@offline-protocol/mesh-sdk`. Full contract: [TypeScript bridge T10](bridges/typescript.md#t10-parsing-opaque-event-json).

**Identity**: `neighbor_discovered.peer_id` is the peer's canonical address — the `off1…` value that peer derived from its own identity key, on every transport — and is what you pass as `recipient` to `sendMessage` / `sendConnectionRequest`. Your own is `localAddress()`; no app chooses its address, so a peer claiming one can be checked by re-deriving it from the key it presents. Full guide: [identity-for-integrators.md](identity-for-integrators.md).

---

### 11.2 Lifecycle

| Method | Signature | Description |
|--------|-----------|-------------|
| **start** | `start(): Promise<void>` | Creates native instance if needed, starts protocol, auto-initialises MLS if encryption enabled, auto-enables Internet if configured. |
| **stop** | `stop(): Promise<void>` | Stops the protocol and BLE operations. |
| **emitTestEvent** | `emitTestEvent(): Promise<void>` | Emits a test `network_metrics` event (debug). |
| **destroy** | `destroy(): Promise<void>` | Removes listeners, unsubscribes from native events, destroys native instance. |

---

### 11.3 Messaging

| Method | Signature | Description |
|--------|-----------|-------------|
| **sendMessage** | `sendMessage(params: SendMessageParams): Promise<string>` | Sends a message; returns message ID. `params`: `recipient`, `content`, `priority?`, `replyToMsg?`, plus rich params `contentType?`, `replyContext?`, `mediaMetadata?`, `forwardInfo?`, and `appLabel?` (a per-send app label, see below; `appId?` is its deprecated old name). |
| **receiveMessage** | `receiveMessage(): Promise<MessageReceivedEvent \| null>` | Polls for the next received message. |
| **exportIdentity** | `exportIdentity(wrappingKey: Uint8Array): Promise<Uint8Array>` | Seals this device's identity key under 32 bytes of key material (not a passphrase) so it can be moved to a new phone. The blob holds the identity only, no sessions or groups. Once the new device has started, `destroy()` and `wipeAllPersistedState()` here: one identity runs on one device. |
| **importIdentity** | `importIdentity(blob, wrappingKey): Promise<string>` | Stages an export so the next `initializeMlsWithSecureStorage()` installs it; resolves the address the device will have. Call between `initialize()` and `initializeMlsWithSecureStorage()`. Only into a device that holds no identity: over a different one, MLS initialization rejects and nothing is written. On iOS the Keychain outlives a deleted application, so call `wipeAllPersistedState()` first on a phone that ran it before. Sessions are rebuilt when either side next writes; groups are rejoined by remove and add, and the personal space by `unlinkDevice` on another linked device and then a new code. |
| **cancelOutgoingMessage** | `cancelOutgoingMessage(messageId): Promise<boolean>` | Withdraws a message this device has not finished delivering: out of the outbox, the retry queue, the queue waiting for a session and every transport's own queue, in memory and in storage. Resolves `true` if the device still held it. Does not recall a copy that already left (a relay mailbox, a mesh carrier, an unacknowledged delivery), which can still arrive and still reports `message_delivered` (for the last 256 messages cancelled since the engine was created). Rejects for a connection request or a file chunk, which have their own cancel. A per-member group send returned one id per member: cancel each. |
| **setBleVisibility** | `setBleVisibility(visibility: 'everyone' \| 'hidden'): Promise<void>` | Hides this device from nearby Bluetooth scanners, or shows it again. Hidden, it stops advertising at once, so a device that has never met it cannot find it or link to it; it still scans, still dials the devices it finds, and still relays for the peers it is linked to. Existing links stay up, and two hidden devices never find each other. It hides the radio, not the account: dialled peers learn the address, and frames relayed through the mesh still name their sender ([R40](security/threat-model.md#r40-a-hidden-device-stops-advertising-it-is-not-anonymous)). May be called before `start()`; holds for the life of the process. `transports.ble.visibility` sets the same mode at create, before the radio starts. |
| **sendConnectionRequest** | `sendConnectionRequest(params: SendConnectionRequestParams): Promise<string>` | Sends a connection request; returns the message ID that correlates all outcome events. `params`: `recipient` (the target's `off1…` address), `senderName`, `keyPackage?`, `initialMessage?`, `metadata?` (application hints, at most 1024 bytes, handed to the recipient untouched as `metadata` on `connection_request_received`; plaintext like `initialMessage`, and absent for a recipient on an older SDK). |
| **acceptConnectionRequest** | `acceptConnectionRequest(params): Promise<string>` | Accepts a received request. `params`: `recipient`, `accepterName`, `keyPackage?`. |
| **rejectConnectionRequest** | `rejectConnectionRequest(params): Promise<string>` | Rejects a received request. `params`: `recipient`. |
| **cancelConnectionRequest** | `cancelConnectionRequest(params): Promise<string>` | Cancels a request you sent. `params`: `recipient`. |

Rich params (`replyContext`, `mediaMetadata`, `forwardInfo`, a non-default `contentType`) only ever travel sealed inside the MLS ciphertext, toward recipients whose SDK advertised rich-payload support; toward anyone else they are silently dropped, never sent cleartext, while `replyToMsg` threading survives. When any rich param is present the call routes to the native `sendMessageRich` method.

`appLabel` also routes to `sendMessageRich`, because only the rich native method carries it, but it is not sealed. It replaces the configured `appLabel` as the stamp on that one message, travels in cleartext and unsigned, and reaches every recipient, who reads it as `app_label` on `message_received`. It is for one instance serving several applications behind one identity: route on it, never authorize on it. It never changes the storage namespace, the MLS session or the BLE app tag.

> **Over-the-air JS updates (CodePush-style):** `sendMessageRich` and `sendMediaRich` are native methods. A JS-only update that starts passing rich params against an older native binary fails those calls (method not found); plain `sendMessage`/`sendMedia` calls are unaffected. Gate rich params on your native binary version. `appId` fails differently: a native binary that has `sendMessageRich` but predates per-send `appId` accepts the call and ignores the key, so the message goes out under the configured id with no error. Gate `appId` on a native binary that includes it. Note the routing triggers below: for `sendMedia`, cloud/sticker `mediaMetadata` fields alone are enough to route to the native rich method.

Connection-request failure contract: recipient offline emits `connection_request_undeliverable` (`reason` starts with `recipient_unreachable`); retry exhaustion emits it with `reason: 'max_retries_exceeded'` alongside the generic `message_failed`. Both carry the message ID returned by `sendConnectionRequest`. Answers arrive as `connection_accepted` / `connection_rejected`, correlated by peer id (`accepted_by` / `rejected_by`), not message ID.

---

### 11.4 Transports & BLE

| Method | Signature | Description |
|--------|-----------|-------------|
| **getActiveTransports** | `getActiveTransports(): Promise<TransportType[]>` | Returns active transport types. |
| **enableTransport** | `enableTransport(type, config?): Promise<void>` | Enables a transport; optional config for Internet/Wi‑Fi Direct. |
| **disableTransport** | `disableTransport(type: TransportType): Promise<void>` | Disables a transport. |
| **isBluetoothEnabled** | `isBluetoothEnabled(): Promise<boolean>` | Whether Bluetooth is on. |
| **requestEnableBluetooth** | `requestEnableBluetooth(): Promise<boolean>` | Requests user to enable Bluetooth (Android shows dialog; iOS returns false). |
| **getBLePeerCount** | `getBLePeerCount(): Promise<number>` | Number of discovered BLE peers. |
| **getTransportMetrics** | `getTransportMetrics(transportType): Promise<{...} \| null>` | Metrics: packetsSent/Received, bytesSent/Received, errorRate, avgLatencyMs. |
| **forceTransport** | `forceTransport(transportType): Promise<void>` | Forces use of a transport (overrides DORS). |
| **releaseTransportLock** | `releaseTransportLock(): Promise<void>` | Releases transport lock so DORS decides again. |

---

### 11.5 State, Battery & Relay

| Method | Signature | Description |
|--------|-----------|-------------|
| **getState** | `getState(): Promise<ProtocolState>` | Current state: Stopped, Running, Paused. |
| **pause** | `pause(): Promise<void>` | Pauses the protocol. |
| **resume** | `resume(): Promise<void>` | Resumes from pause. |
| **setBatteryLevel** | `setBatteryLevel(level: number): Promise<void>` | Reports battery level (0–100). Prefer `setBatteryState`. |
| **setBatteryState** | `setBatteryState(level: number, isCharging: boolean): Promise<void>` | Reports battery level and charging state. |
| **getBatteryLevel** | `getBatteryLevel(): Promise<number \| null>` | Last reported battery level, or null if never reported. |
| **getIsCharging** | `getIsCharging(): Promise<boolean>` | Last reported charging state. |
| **setRelayPriority** | `setRelayPriority(priority: 'never' \| 'auto' \| 'always'): Promise<void>` | Sets relay priority. |
| **getRelayPriority** | `getRelayPriority(): Promise<'never' \| 'auto' \| 'always'>` | Current relay priority. |
| **updateRelayConfig** | `updateRelayConfig(config: RelayConfig): Promise<void>` | Updates relay config at runtime; omitted fields keep their values. |
| **getRelayConfig** | `getRelayConfig(): Promise<Required<RelayConfig>>` | Current relay configuration. |
| **isRelay** | `isRelay(): Promise<boolean>` | Whether this device is currently carrying traffic for other devices. Reports observed forwarding, not capability, so it stays `false` on a device whose peers can all reach each other — and on any device with a working internet relay, since the mesh is only offered frames nothing else can deliver. |

> **The battery feed is required for relay behaviour to work at all.** No
> transport can observe the host's battery, so until `setBatteryState` (or
> `setBatteryLevel`) is called, DORS energy scoring, the message-forwarding
> battery floor, and the capability bias that makes a healthier device carry
> more of the mesh's traffic all run in their unknown-level branch — the
> device stays willing to relay at any charge, and at full effort. Call it on
> start and on each platform battery notification.
>
> The relay events are not affected: `relay_promoted` / `relay_demoted` report
> traffic this device has actually carried, so they fire with or without a
> reading.
>
> Report charging state where the platform provides it: a charging device is
> deliberately excused the soft `minBatteryForRelay` floor, so reporting the
> level alone strips relay duty from plugged-in devices that should keep it.

---

### 11.6 Topology & Message Stats

| Method | Signature | Description |
|--------|-----------|-------------|
| **getTopology** | `getTopology(): Promise<NetworkTopology>` | Current network topology snapshot. |
| **getMessageStats** | `getMessageStats(): Promise<MessageDeliveryStats[]>` | Message delivery statistics. |
| **getDeliverySuccessRate** | `getDeliverySuccessRate(): Promise<number>` | Success rate (0–1). |
| **getMedianLatency** | `getMedianLatency(): Promise<number \| null>` | Median delivery latency (ms). |
| **getMedianHops** | `getMedianHops(): Promise<number \| null>` | Median hop count. |

---

### 11.7 DORS & Reliability

| Method | Signature | Description |
|--------|-----------|-------------|
| **updateDorsConfig** | `updateDorsConfig(config): Promise<void>` | Updates DORS parameters at runtime (values clamped). |
| **getDorsConfig** | `getDorsConfig(): Promise<{...}>` | Current DORS configuration. |
| **updateAckConfig** | `updateAckConfig(config: AckConfig): Promise<void>` | Updates ACK config. |
| **updateRetryConfig** | `updateRetryConfig(config: RetryConfig): Promise<void>` | Updates retry config. |
| **updateDedupConfig** | `updateDedupConfig(config: DedupConfig): Promise<void>` | Updates dedup config. |
| **getDedupStats** | `getDedupStats(): Promise<DedupStats>` | Deduplicator statistics. |
| **getPendingAckCount** | `getPendingAckCount(): Promise<number>` | Number of pending ACKs. |
| **getRetryQueueSize** | `getRetryQueueSize(): Promise<number>` | Retry queue size. |
| **shouldEscalateToWifi** | `shouldEscalateToWifi(): Promise<boolean>` | Whether DORS recommends escalating to Wi‑Fi Direct. |
| **getMeshRelayStats** | `getMeshRelayStats(): Promise<MeshRelayStats>` | What this device has carried for other people (cumulative). |
| **getMeshRelayTunables** | `getMeshRelayTunables(): Promise<MeshRelayTunables>` | Mesh forwarding tunables in force, read from the governor. Every field populated. |

---

---

### 11.9 File Transfer

| Method | Signature | Description |
|--------|-----------|-------------|
| **sendFile** | `sendFile(params: SendFileParams): Promise<string>` | Sends file bytes; returns file ID. `params`: `recipient`, `fileData` (base64), `fileName`. |
| **sendFileFromPath** | `sendFileFromPath(params: SendFileFromPathParams): Promise<string>` | Sends a file the SDK reads from disk, so no base64 crosses the bridge; returns file ID. `params`: `recipient`, `filePath` (absolute path or `file://` URI, not `content://`), `fileName`. Rejects with `InvalidArgument`, before reading, for a missing file, anything not a regular file, or a file over 100 MiB. |
| **sendMedia** | `sendMedia(params: SendMediaParams): Promise<string>` | Sends media bytes; returns file ID. `params`: `recipient`, `fileData` (base64), `fileName`, `contentType`, `mediaMetadata?`, plus sealed-only rich params `caption?`, `replyToMsg?`, `replyContext?`, `forwardInfo?`, `fileId?` (for answering `media_resend_required`), and the unsealed `appLabel?`. `appLabel` stamps every chunk of the transfer in place of the configured label and arrives as `app_label` on `file_received`, in cleartext and unsigned; it also routes to `sendMediaRich`. Rich params, including the cloud/sticker `mediaMetadata` fields (`mediaId`, `downloadUrl`, `encryptionKey`, …) even with no other rich param, route to the native `sendMediaRich` method (same over-the-air-update caveat as `sendMessageRich`) and travel sealed with chunk 0: dropped, never cleartext, toward non-rich recipients. A transfer the recipient asks to be resent reports its `appLabel` as `app_label` on `media_resend_required`, so the right application answers. |
| **getFileProgress** | `getFileProgress(fileId): Promise<FileProgress \| null>` | Progress for a file transfer. |
| **cancelFileTransfer** | `cancelFileTransfer(fileId): Promise<boolean>` | Cancels a transfer. |
| **processFileChunk** | `processFileChunk(fileId, chunkIndex, data: number[]): Promise<void>` | Processes a file chunk (custom handling). |
| **finalizeFile** | `finalizeFile(fileId): Promise<void>` | Finalises file after all chunks processed. |

---

### 11.10 Wi‑Fi Direct (Low-Level)

| Method | Signature | Description |
|--------|-----------|-------------|
| **wifiDirectStatusChanged** | `wifiDirectStatusChanged(isConnected: boolean): Promise<void>` | Notifies protocol of Wi‑Fi Direct connection state. |
| **wifiDirectMessageReceived** | `wifiDirectMessageReceived(senderId, data: number[]): Promise<void>` | Incoming Wi‑Fi Direct message. |
| **wifiDirectGetNextMessage** | `wifiDirectGetNextMessage(): Promise<{recipientId, data} \| null>` | Next outgoing Wi‑Fi Direct message. |
| **wifiDirectPeerConnected** | `wifiDirectPeerConnected(peerId): Promise<void>` | Peer connected. |
| **wifiDirectPeerDisconnected** | `wifiDirectPeerDisconnected(peerId): Promise<void>` | Peer disconnected. |

---

### 11.11 Internet Transport (Low-Level)

| Method | Signature | Description |
|--------|-----------|-------------|
| **internetStatusChanged** | `internetStatusChanged(isConnected: boolean): Promise<void>` | Notifies protocol of internet connection state. |
| **internetMessageReceived** | `internetMessageReceived(senderId, data: number[]): Promise<void>` | Incoming internet message. `senderId` asserts the peer is *reachable* (it drives outbox flush, Welcome re-arm, auto key exchange, and `neighbor_discovered`), so pass `""` for locally synthesized frames that no peer transmitted, and build those with `requires_ack: false`. A placeholder id here becomes a phantom peer the SDK repeatedly tries to message. |
| **internetGetNextMessage** | `internetGetNextMessage(): Promise<{messageId, recipientId, data} \| null>` | Next outgoing internet message. Use `messageId` to confirm or report failure. |
| **internetConfirmSent** | `internetConfirmSent(messageId: string): Promise<void>` | Confirms a message was sent over the wire. Call after WebSocket send succeeds. |
| **internetSendFailed** | `internetSendFailed(messageId: string): Promise<void>` | Reports a message failed to send. Call when WebSocket send fails. |
| **sendRawServerCommand** | `sendRawServerCommand(json: string): Promise<boolean>` | Sends a complete application-owned relay command verbatim. Responses arrive as `internet_server_message`. |

#### Lossless group snapshot extensions

Relay `GroupInfo` and `UserGroups` frames are dual-emitted:

- `group_info` and `user_groups` provide the stable SDK-owned projections for standard group state.
- `internet_server_message` carries the original relay frame in its `json` string, including application-owned fields such as `description`, `avatar_url`, `pending_join_requests`, profile/membership data, and unknown future extensions.

Parse the raw event and check the server frame's `type` before consuming extension fields. Do not apply standard group state from both streams, and do not rely on typed/raw arrival order. Raw snapshots can include invite tokens, profile data, and key packages, so avoid logging them indiscriminately.

---

### 11.11a Replicated Documents (`DataStore`)

Offline-first state any member of a space can edit while disconnected, merging
deterministically when replicas meet again. Requires
`initializeMlsWithSecureStorage()` to have run, because documents are sealed at
rest with the key it mints. `data.enabled` defaults to `true`, so there is no
flag to set; setting it to `false` makes every method below throw
`DataDisabled`.

`spaceId` is an MLS scope: a peer's address for a 1:1 space, or a group id for
a group. See the [Replicated Documents guide](data.md) for the model, how
concurrent edits resolve, and what this version deliberately does not do.

```typescript
import { DataStore } from '@offline-protocol/mesh-sdk';

const store = new DataStore();
await store.mapSet('space-1', 'profile', 'fields', 'name', {
  kind: 'text',
  value: 'Ada',
});
await store.flush('space-1', 'profile');
```

| Method | Signature | Description |
|--------|-----------|-------------|
| **createDoc** | `createDoc(spaceId, docId): Promise<void>` | Creates a document, or does nothing if it exists. |
| **deleteDoc** | `deleteDoc(spaceId, docId): Promise<void>` | Drops this device's copy. Records nothing about the name, so a replica that still holds the document refills it. |
| **removeDoc** | `removeDoc(spaceId, docId): Promise<void>` | Removes the document from every replica of the space. An edit made concurrently with the removal wins and brings the document back whole. |
| **removeSpace** | `removeSpace(spaceId): Promise<void>` | Removes every document the space holds, from every replica. |
| **setInterest** | `setInterest(spaceId, patterns): Promise<void>` | The documents this device wants from its peers: names or `name*` prefixes, at most 32. Call it before `start()` on every launch: the SDK holds it and applies it inside `start()`, before the engine starts, so the first exchange carries it. A refused pattern rejects `start()`. Not persisted, and discarded by `destroy()`. |
| **listDocs** | `listDocs(spaceId): Promise<string[]>` | Documents in a space. |
| **listSpaces** | `listSpaces(): Promise<string[]>` | Spaces this device holds documents or removal records for. |
| **mapSet** | `mapSet(spaceId, docId, collection, key, value: DataValue): Promise<void>` | Sets a key in a map collection. |
| **mapDelete** | `mapDelete(spaceId, docId, collection, key): Promise<void>` | Removes a key. |
| **mapGet** | `mapGet(spaceId, docId, collection, key): Promise<DataValue \| null>` | Reads a key. |
| **listPush** | `listPush(spaceId, docId, collection, value: DataValue): Promise<void>` | Appends to a list collection. |
| **listDelete** | `listDelete(spaceId, docId, collection, index, count): Promise<void>` | Deletes list entries. |
| **listLength** | `listLength(spaceId, docId, collection): Promise<number>` | List length. |
| **textInsert** | `textInsert(spaceId, docId, collection, position, text): Promise<void>` | Inserts text. `position` is a **character** offset. |
| **textDelete** | `textDelete(spaceId, docId, collection, position, count): Promise<void>` | Deletes characters. |
| **textValue** | `textValue(spaceId, docId, collection): Promise<string>` | Text contents. |
| **counterIncrement** | `counterIncrement(spaceId, docId, collection, amount): Promise<void>` | Adds to a counter; negative subtracts. |
| **counterValue** | `counterValue(spaceId, docId, collection): Promise<number>` | Counter value. |
| **docJson** | `docJson(spaceId, docId): Promise<unknown>` | Current state as plain JSON. |
| **exportRaw** | `exportRaw(spaceId, docId): Promise<string>` | Full history, base64. |
| **flush** | `flush(spaceId, docId): Promise<void>` | Persists pending edits. |
| **flushAll** | `flushAll(): Promise<void>` | Persists every open document. |
| **docSize** | `docSize(spaceId, docId): Promise<number>` | Compacted size in bytes. |
| **wipeAll** | `wipeAll(): Promise<void>` | Deletes every data-layer record. Needed on logout only when documents were pointed at an app-supplied backend, which `wipePersistedState` cannot reach. Only durable once replication has stopped: with the engine running and sessions live, the peer's next version offer recreates and refills every document. |
| **attachmentHash** | `attachmentHash(bytesBase64: string): Promise<string>` | The address of some bytes, in the spelling a reference uses. Compute it here rather than anywhere else: two spellings of one hash are two addresses. |
| **fetchAttachment** | `fetchAttachment(spaceId, hash): Promise<void>` | Asks a 1:1 peer for a blob. The answer arrives as an event, never inline. Rejects for a group space, which needs `fetchAttachmentFrom`, and for a peer that cannot carry blobs. |
| **fetchAttachmentFrom** | `fetchAttachmentFrom(spaceId, peerId, hash): Promise<void>` | Asks one member of a group for a blob. Capped at 1 MiB; anything larger needs a 1:1 session. |
| **provideAttachment** | `provideAttachment(spaceId, peerId, hash, bytesBase64): Promise<void>` | Answers a peer's request. Rejects if the bytes do not hash to `hash`. |
| **declineAttachment** | `declineAttachment(spaceId, peerId, hash): Promise<void>` | Tells a peer the bytes are gone. Rejects for a peer that cannot carry blobs. |

A `DataValue` is one of:

```typescript
type DataValue =
  | { kind: 'null' }
  | { kind: 'bool'; value: boolean }
  | { kind: 'int'; value: number }
  | { kind: 'float'; value: number }
  | { kind: 'text'; value: string }
  | { kind: 'bytes'; value: number[] }
  | { kind: 'attachment'; hash: string; size: number; name?: string; mime?: string };
```

Edits are neither stored nor replicated until `flush()` runs: flush on a short
throttle while the user edits (at most about twice a second) and once more
when editing stops. See [Durability](data.md#durability). The `data_changed`
event fires **after** the change is durable. A document is capped at 1 MiB compacted, with `data_doc_size_warning`
at 768 KiB; passing the cap raises `DocTooLarge`, and deletions keep working so
the document can be brought back under it.

**Attachments.** A document can name a blob it does not hold: write an
`attachment` value with `attachmentHash`, and the bytes travel the media path
rather than entering the document. Your app owns those bytes, so a peer's
request arrives as `data_attachment_requested` and only you can answer it.
Answer every one, with `provideAttachment` or `declineAttachment`: without a
refusal the asking side cannot tell a peer that lost the file from one on a
slow radio, and shows somebody a spinner forever. Fetched bytes arrive whole,
base64, in `data_attachment_received`, and a fetch that ends without them
arrives as `data_attachment_unavailable`. In a group the bytes travel as
frames under the group key, up to 1 MiB: ask a named member with
`fetchAttachmentFrom`, because a reference says nothing about who holds the
bytes. Worked code is in the
[API reference](api-reference.md#attachments).

### 11.12 MLS (End-to-End Encryption)

| Method | Signature | Description |
|--------|-----------|-------------|
| **initializeMlsWithSecureStorage** | `initializeMlsWithSecureStorage(): Promise<void>` | Initialises MLS key material in iOS Keychain / Android EncryptedSharedPreferences and message-plane state in the app container. Called automatically by `start()` when encryption enabled. |
| **wipeAllPersistedState** | `wipeAllPersistedState(): Promise<void>` | Erases everything the SDK has persisted in this application, for every account, including profiles the application no longer remembers: every secure store, all protocol state, and the transports' own small records (the `mesh.blemanager.*` defaults on iOS). For a panic wipe. Call **after** `destroy()` on every instance; rejects while an engine is running. Irreversible. See [UPGRADING §10](./UPGRADING.md#logging-out-and-switching-accounts). |
| **wipePersistedState** | `wipePersistedState(appLabel, profile): Promise<void>` | Erases all persisted state for one account — namespaced secure store, protocol-state directory, and the pre-namespace store when this account owns it or nobody does. Call on logout/username switch, **after** `destroy()`; rejects if the account named is the one currently running. Irreversible, and rotates the MLS and Nostr identities. See [UPGRADING §10](./UPGRADING.md#logging-out-and-switching-accounts). |
| **isMlsInitialized** | `isMlsInitialized(): Promise<boolean>` | Whether MLS is ready. |
| **mlsGenerateKeyPackage** | `mlsGenerateKeyPackage(): Promise<MlsKeyPackage>` | Generates a new key package. |
| **mlsGetOrCreateKeyPackage** | `mlsGetOrCreateKeyPackage(): Promise<MlsKeyPackage>` | Gets or creates key package. |
| **mlsGetPendingKeyPackages** | `mlsGetPendingKeyPackages(): Promise<MlsKeyPackage[]>` | Key packages this app may publish itself: never one the SDK pushed to a peer or holds in its own slots, never one already synced. |
| **mlsMarkKeyPackageSynced** | `mlsMarkKeyPackageSynced(packageId): Promise<void>` | Records that the app published a package. It stays on the device until it expires so a Welcome from the uploaded copy opens, and is never handed to a peer. |
| **mlsImportKeyPackage** | `mlsImportKeyPackage(userId, keyPackageData: number[]): Promise<void>` | Imports another user's key package. |
| **mlsHasSession** | `mlsHasSession(otherUserId): Promise<boolean>` | Whether an MLS session exists with that user. |
| **hasPendingKeyPackage** | `hasPendingKeyPackage(peerId): Promise<boolean>` | Whether a pending key package is available for the peer. |
| **establishSecureSession** | `establishSecureSession(peerId): Promise<MlsWelcome \| null>` | High-level: establishes session (uses pending key package if available); returns Welcome or null if session exists. |
| **mlsCreateSession** | `mlsCreateSession(otherUserId): Promise<MlsWelcome>` | Creates session (requires key package already imported). |
| **mlsJoinSession** | `mlsJoinSession(welcome: MlsWelcome): Promise<MlsSessionInfo>` | Joins session from Welcome message. |
| **mlsEncryptForUser** | `mlsEncryptForUser(otherUserId, plaintext: number[]): Promise<MlsEncryptedMessage>` | Encrypts for user (creates session if needed). |
| **mlsDecryptFromUser** | `mlsDecryptFromUser(encrypted): Promise<number[] \| null>` | Decrypts message from user. |
| **mlsDecrypt** | `mlsDecrypt(encrypted): Promise<number[] \| null>` | Decrypts any MLS message (1:1 or group). |
| **mlsListSessions** | `mlsListSessions(): Promise<string[]>` | User IDs with active sessions. |
| **mlsDeleteSession** | `mlsDeleteSession(otherUserId): Promise<void>` | Deletes session with user. |
| **mlsProcessWelcome** | `mlsProcessWelcome(welcome): Promise<MlsSessionInfo \| MlsGroupInfo>` | Processes Welcome (session or group). |

---

### 11.13 Mesh Group Messaging (MLS-Encrypted)

High-level group methods that handle MLS encryption and per-member fan-out automatically. `meshSendGroupMessage` resolves to **one message id per recipient** — each is a separately tracked frame with its own outbox entry, ACK, and retry ladder ([Group sends](message-delivery.md#group-sends)).

| Method | Signature | Description |
|--------|-----------|-------------|
| **meshCreateGroup** | `meshCreateGroup(groupName): Promise<MlsGroupInfo>` | Creates group; creator is admin. |
| **meshInviteToGroup** | `meshInviteToGroup(groupId, inviteeUserId): Promise<void>` | Invites user (admin only); sends Welcome + Commit. |
| **meshSendGroupMessage** | `meshSendGroupMessage(groupId, content, priority?, replyToMsg?, options?): Promise<string[]>` | Sends encrypted message to all members. With `{ ephemeral: true }` it goes once to members holding a live direct link and is never retried (ADR 0032). |
| **meshForwardMessageToGroup** | `meshForwardMessageToGroup(params): Promise<string[]>` | Forwards message to group with attribution. |
| **meshGroupRichReadiness** | `meshGroupRichReadiness(groupId): Promise<GroupRichReadiness>` | Advisory pre-check: `{ ready, unknownMembers }` — whether a rich group send right now would seal its extras, and which members hold the gate closed. When a send's extras do drop, the `group_rich_extras_dropped` event fires (with `unknown_members`) and the SDK probes those members' capability automatically. |
| **meshRemoveFromGroup** | `meshRemoveFromGroup(groupId, memberId): Promise<void>` | Removes member (admin only). |
| **meshLeaveGroup** | `meshLeaveGroup(groupId): Promise<void>` | Leaves group with notification. |
| **meshListGroups** | `meshListGroups(): Promise<string[]>` | Lists all group IDs (excluding 1:1 sessions). |
| **meshGetGroupInfo** | `meshGetGroupInfo(groupId): Promise<MlsGroupInfo \| null>` | Gets group info (members, epoch, etc.). |
| **meshRenameGroup** | `meshRenameGroup(groupId, newName): Promise<void>` | Renames group (admin only); broadcasts to all members. |

### 11.13a Device Linking

See §7.6. A method rejects with a typed protocol code where the core gives
one (`InvalidArgument` for a malformed code, `InvalidState` when the device
already has a space or the code has expired, `SendFailed` when a request or removal could not be queued), and
otherwise with `ERROR_DEVICE_LINK`, including before `create()`.

| Method | Signature | Description |
|--------|-----------|-------------|
| **createPersonalSpace** | `createPersonalSpace(): Promise<string>` | Creates this device's personal space, or resolves with the one it has. Abandons a link attempt this device is waiting on. |
| **personalSpaceId** | `personalSpaceId(): Promise<string \| null>` | The personal space id, usable as a `DataStore` space; null when there is none. |
| **createDeviceLinkCode** | `createDeviceLinkCode(ttlSecs?): Promise<string>` | Issues a one-time `oplink1.` code, creating the space first if needed. `ttlSecs` 30 to 3600, 600 when omitted. |
| **linkDeviceWithCode** | `linkDeviceWithCode(code): Promise<string>` | Asks the issuing device to admit this one; resolves with its address once the request is queued. The outcome is `device_linked` or `device_link_refused`. |
| **listLinkedDevices** | `listLinkedDevices(): Promise<string[]>` | Every device in the personal space, this one included, sorted. |
| **unlinkDevice** | `unlinkDevice(deviceAddress): Promise<void>` | Removes a device from the space; this device's own address leaves it. |
| **linkedDevices** | `linkedDevices(): Promise<LinkedDevice[]>` | Every device in the space with `address`, `name`, `lastActiveMs` and `thisDevice`; `name` and `lastActiveMs` are null until that device's entry arrives. |
| **setDeviceName** | `setDeviceName(name: string \| null): Promise<void>` | What this device calls itself in every linked device's list; null clears it. At most 64 UTF-8 bytes once trimmed. May be called before linking. |

Events: `device_linked` (`space_id`, `device_address`, `linked_by`),
`device_unlinked` (`space_id`, `device_address`, `unlinked_by`),
`device_link_refused` (`peer_id`, `reason`) and `linked_devices_changed`
(`space_id`), when another device's name or activity arrives.

A block made with `blockUser` reaches the user's other linked devices, and so
does an unblock
([ADR 0043](adr/0043-a-personal-space-shares-what-the-engine-knows.md)).
Document names starting with `_op.` are the engine's in the personal space
and refused to the application there.

---

### 11.14 Group Role Management

| Method | Signature | Description |
|--------|-----------|-------------|
| **meshSetMemberRole** | `meshSetMemberRole(groupId, userId, role): Promise<void>` | Sets role (`"admin"` or `"member"`); admin only. |
| **meshGetMemberRole** | `meshGetMemberRole(groupId, userId): Promise<string>` | Gets member's role. |
| **meshGetGroupRoles** | `meshGetGroupRoles(groupId): Promise<Record<string, string>>` | Gets all roles as `{ userId: role }`. |

**Security invariants:**
- The group creator is automatically `Admin`.
- Only admins can *call* invite, remove, change-role, or rename — these are checked before sending.
- Role changes and renames are additionally enforced on receive: a non-admin's frame is rejected by every peer.
- Membership changes (invite/remove) are **not** enforced on receive. MLS authenticates the committer as a group member, but a member running a modified client can add or remove anyone; the change applies and is reported via the `group_unauthorized_membership_change` event. See [Group authorization model](./mls-integration.md#group-authorization-model).
- The last admin cannot be demoted, removed, or leave (prevents orphaned groups).
- Deterministic election promotes the lexicographically smallest member if the last admin disconnects.

---

### 11.15 Security & Trust

| Method | Signature | Description |
|--------|-----------|-------------|
| **localAddress** | `localAddress(): Promise<string \| null>` | This device's `off1…` address — its `sender` on every frame and what peers pass as `recipient` to reach it. Derived from the identity key in this profile's storage, so the app does not choose it, and stable across restarts of the same `profile`. `null` until startup completes; the `identity_ready` event carries the same value the moment it is known. |
| **blockUser** | `blockUser(userId: string): Promise<void>` | Blocks a user (silently drops their messages). |
| **unblockUser** | `unblockUser(userId: string): Promise<void>` | Unblocks a user. |
| **getBlockedUsers** | `getBlockedUsers(): Promise<string[]>` | Returns all blocked user IDs. |
| **isUserBlocked** | `isUserBlocked(userId: string): Promise<boolean>` | Whether a user is blocked. |

---

### 11.16 Presence, Typing & Read Receipts

| Method | Signature | Description |
|--------|-----------|-------------|
| **sendPresenceUpdate** | `sendPresenceUpdate(recipient, status): Promise<void>` | Sends a presence update (`"online"`, `"away"`, `"offline"`). |
| **sendTypingIndicator** | `sendTypingIndicator(recipient, conversationId, isTyping): Promise<void>` | Sends a typing indicator. |
| **sendReadReceipt** | `sendReadReceipt(recipient, messageIds: string[]): Promise<void>` | Sends read receipts for one or more messages. |

---

### 11.17 Message Forwarding

| Method | Signature | Description |
|--------|-----------|-------------|
| **forwardMessage** | `forwardMessage(params: ForwardMessageParams): Promise<string>` | Forwards a message to a 1:1 recipient with attribution. |

For group forwarding, see `meshForwardMessageToGroup` in [§11.13](#1113-mesh-group-messaging-mls-encrypted).

---

### Need more?

- **Configuration**: `docs/configuration.md` for every tunable parameter.
- **DORS**: `docs/dors-configuration.md` for algorithm details.
- **Mesh**: `docs/mesh.md` for mesh networking and BLE.
- **Architecture**: `docs/architecture.md` for high-level design.
- **Example app**: `examples/react-native-app` and `ProtocolProvider.tsx` for a full setup with UI.
