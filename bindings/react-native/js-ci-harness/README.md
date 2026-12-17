# JS CI harness

Behavioral tests for the SDK's **TypeScript layer** (`../src`), run against the
real compiled class with a stubbed native module. No React Native runtime, no
device, no test framework.

## Why this exists

The RN package has no other JS test setup, and the TypeScript layer is the one
part of this bridge that nothing else covers:

- `tsc` (the `React Native Typecheck` CI job) proves it compiles, not that it
  behaves.
- The Rust text-guards in `crates/offline-protocol-uniffi/src/lib.rs`
  (`react_native_*`) pin that a mechanism's pieces are still *present* and that
  event tags agree across the TypeScript, Kotlin and Swift definitions. They
  read source as text — by construction they cannot tell you the pieces still
  add up to correct behavior.
- The Android (`../android-ci-harness`) and iOS (`../ios/Package.swift`)
  harnesses cover the native halves only.

That gap is not academic. Every failure mode in the one-shot event hold —
an event held but never replayed, replayed twice, replayed stale, replayed
before the `on(...)` that registered it returns — compiles, typechecks, and
ships silently.

## Run it

```bash
cd bindings/react-native
npm ci          # first time only
npm run test:js
```

`test:js` runs every file below in turn; each is also runnable directly, e.g.
`node js-ci-harness/one-shot-hold.test.js`. The same `npm run test:js` runs in
the `React Native Typecheck` job in `.github/workflows/ci.yml`.

Each file compiles `../src` into a scratch directory of its own rather than
using the package's `lib/` — that directory is gitignored and routinely stale,
and a harness that silently tests last month's build is worse than none.

## What is stubbed

`require('react-native')` is intercepted (via `Module._load`) and answered with:

- `NativeModules.OfflineProtocolModule` — a Proxy returning `Promise.resolve()`
  for every method, overridable per test.
- `NativeEventEmitter` — a stub that records subscriptions, can emit events on
  demand, and **flushes "sticky" events from inside `addListener`**. That last
  detail is the point: it reproduces Android's redelivery timing, which fires
  from the native `addListener` that the SDK's own constructor calls — the one
  moment where the app provably has no listener registered yet.

## Writing tests here

Two traps, both of which produce a test that passes while proving nothing:

- **Never assert inside an event listener.** `emitEvent` wraps every listener
  call in try/catch, so a failing assertion in a handler is swallowed and
  logged. Record what the handler saw and assert after it returns.
- **Always mutation-test a new case.** Patch out the mechanism it claims to
  cover, confirm it fails, restore. Do this with the source *staged*, so the
  restore (`git checkout -- <file>`) cannot take an uncommitted fix with it.

## Files

| File | Covers |
| --- | --- |
| `mesh-doctor.test.js` | `mesh-sdk-doctor` (`scripts/mesh-doctor-checks.js`, `scripts/mesh-doctor.js`; plain JavaScript, so nothing is compiled): every finding code fires on the setup it names, and working setups are not errors (an Expo app built natively without `expo-dev-client`, a commented-out `pod 'MeshSdk'`, an unrelated linker flag), because a doctor that exits 1 on a working app stops being run. Also the CLI's exit codes and `--root` parsing. See `docs/react-native-host-doctor.md`. |
| `host-compatibility.test.js` | The Expo Go line on the "not linked" error (`src/hostCompatibility.ts`): recognised from `executionEnvironment === 'storeClient'` and the deprecated `appOwnership === 'expo'`, and absent for a bare app (no `expo-constants`) or a development build. |
| `transport-diagnostics.test.js` | The development transport hints (`src/transportDiagnostics.ts`, `devTransportDiagnostics`): formation started and resumed share one hint, each formation progress report (1 to 3) is shown once and carries its elapsed time, the several-SDK-apps hint names the peer from Android's `address` or iOS's `peripheral` and is shown once per process, the links resolve outside the repository, and the flag (`false`, `true`, unset under and without `__DEV__`). Its other half is the Rust guard `transport_expectation_diagnostics_are_pinned_for_rn_hints`, which pins the messages and context keys at every native emit site. |
| `one-shot-hold.test.js` | The JS-layer one-shot event hold: hold, replay, and the `start()` / `enableTransport('internet')` / `destroy()` staleness transitions (`src/index.ts`, `ONE_SHOT_EVENT_TYPES`). See `docs/react-native-integration.md` §6.1. |
| `local-address.test.js` | The cache of this device's derived address (`src/index.ts`, `cachedLocalAddress`): populated eagerly by `start()` and by `identity_ready`, cleared by `destroy()` so it cannot outlive the identity it names, and the session attribution that depends on knowing which half of a pair is us. |
| `forward-priority.test.js` | The priority argument `forwardMessage` hands to native (`src/index.ts`): always a number and never `null`, because React Native refuses a null number argument before the Swift method runs and the promise then never settles (#417), and `MessagePriority.Low` is 0 so the default must be resolved with `??` rather than `||`. |
| `rich-send-app-id.test.js` | The per-send `appId` on `sendMessage` and `sendMedia` (`src/index.ts`): an appId-only call must take the rich native method, because only it carries `app_id`, and the plain path would send under the configured id without a word; a rich call without one sends `null`. |
| `relay-config.test.js` | The relay and DORS config payloads this layer hands to native: the whole `relay` section crossing at create time (not just `relayPriority`), the legacy `low`/`medium`/`high` spelling mapping to the engine vocabulary, and a runtime update naming only the fields it was given — which is what makes the native-side merge a partial update rather than a full overwrite. Its other half is the Rust guard `react_native_bridges_merge_dors_updates_from_the_live_config`. |
| `key-package-mapping.test.js` | The JS shape of a key package record (`src/index.ts`, `toMlsKeyPackage`): `createdAt`, `expiresAt` and `isSynced` read from the `createdAtMs`, `expiresAtMs` and `synced` both native bridges send. The wrappers read other names, so every caller got `undefined` for both, and neither the typecheck nor a text guard can see a key that is sent but never read. |
| `data-config.test.js` | The data-layer config section and the `DataStore` methods' payloads (`src/index.ts`): a field the app did not set must not appear, and each method marshals its arguments as native expects. Its other half is the Rust guard `every_bridge_reads_the_data_config_section`. |
| `security-config.test.js` | `controlFreshnessEnforced` reaching native from both spellings, the nested `security` section and the top-level field (`src/index.ts`), and no section invented when the app set neither. |
| `android-notification-config.test.js` | `androidNotification` reaching native as the app set it (`src/index.ts`), with unset and blank fields left out so the Android service keeps its own wording, and no section invented when the app set nothing. |
| `telemetry-config.test.js` | The telemetry payloads (`src/index.ts`): only the fields the app set, never a materialised default. Its other half is the Rust guard `every_bridge_reads_the_telemetry_config_section`. |
| `custody-config.test.js` | The custody config section and the two custody methods (`src/index.ts`): no `{ enabled: false }` sent for an app that never mentioned custody. Its other half is the Rust guard `every_bridge_reads_the_custody_config_section`. |
| `data-interest-order.test.js` | When an interest declared with `DataStore.setInterest` reaches native (`src/index.ts`, `pendingInterest`): held before `start()`, applied between MLS initialization and the native start so the engine's start-up exchange carries it (#472), straight through afterwards, a refusal rejecting `start()` without starting the engine, a layer that is off dropping it with a warning, and `destroy()` discarding it. Its other half is the Rust guard `react_native_start_applies_held_interest_before_the_engine_starts`. |
| `wifi-direct-config.test.js` | `start()` bringing up the peer-stream slot from `transports.wifiDirect` (`src/index.ts`): an enabled section is enabled after the native start, with its config whole; an absent or disabled one starts nothing; a refused enable is logged and does not fail `start()`. Both native modules build the manager only inside `enableTransport`, so without this the documented `wifiDirect: { enabled: true }` left the transport off for the session. |
| `engine-bridge-smoke.test.js` | Shared engine-bridge poll paths through the SDK: `isMlsInitialized()` and `isInternetReady()` reach native as zero-arg calls and pass booleans through. Complements Rust delegation guards and generator `--check` with a behavioral smoke for MLS and Internet readiness queries. |
| `device-linking.test.js` | Device linking (ADR 0041) through the SDK: each method reaches the native method of the same name, `createDeviceLinkCode` nests `ttlSecs` in the options map the shared bridges read, and a lifetime no bridge could pass unchanged (a fraction, a negative) is refused before the bridge. |
