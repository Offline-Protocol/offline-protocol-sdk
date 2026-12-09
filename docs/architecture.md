# Architecture Deep Dive

This document provides a deep dive into the Offline Protocol SDK architecture.

## Design Philosophy

1. **Safety First**: 95% safe Rust, unsafe isolated to FFI
2. **Write Once**: Core logic shared across all platforms
3. **Zero-Copy**: Minimize allocations and copying
4. **Modular**: Each crate has a single responsibility
5. **Testable**: ~3,800 tests covering all critical paths

## Crate Organization

### 1. offline-protocol-core

**Purpose**: Fundamental types, depending on no other SDK crate.

**Key Types**:
- `Message`, `MessageId`, `MessagePriority`
- `Address`, `AddressError` — the self-certifying `off1…` identity (bech32m
  over a 20-byte hash of the Ed25519 identity key). A peer's address is
  verified by re-deriving it from the key its owner presents, which is what
  makes identity unforgeable without a trust store.
- `UserId`, `AppId`, `TTL`, `HopCount`, `Timestamp` — note `UserId` is the
  transport-level wrapper that *carries* an address on the wire; it validates
  charset and length only, so it is not itself proof of identity.
- `Error` type with `thiserror`

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `serde`, `serde_json`, `uuid`, `bech32`, `postcard`, `thiserror`, all declared without `std` (see [ADR 0020](adr/0020-core-compiles-without-std.md))

### 2. offline-protocol-sealed

**Purpose**: The pieces both ends of a sealed conversation must agree on, in a
form a bare-metal leaf node can link. A phone and a leaf run different MLS
implementations and are not allowed to disagree about anything outside them.

**Key Components**:
- `EncryptedMessage`, `GroupId`, `MlsMessageType`, `WelcomeMessage` - the sealed envelope, with the compact binary codec and the JSON floor
- `derive_address` - the SDK's only derivation of an address from an identity key
- `canonical_payload` - the domain-separated, length-prefixed construction every signature in the protocol is taken over, plus the control-frame payload
- The sender-ratchet bounds and the leaf key-package policy constants

**Bare metal**: compiles with `--no-default-features`, like
`offline-protocol-core`. See [ADR 0022](adr/0022-one-sealed-layer-shared-with-the-leaf.md).

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `offline-protocol-core`, sha2

### 3. offline-protocol-transport

**Purpose**: Transport abstraction layer.

**Key Components**:
- `Transport` trait (send, receive, status, metrics)
- `TransportType` enum (BLE, WiFi Direct, Internet, Reticulum, Nostr)
- `TransportMetrics` for monitoring
- `MockTransport` for consumers that explicitly enable the `test-utils` feature
- Shared `common` module for cross-transport helper functions

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `offline-protocol-core`, `offline-protocol-sealed`

### 4. offline-protocol-router

**Purpose**: DORS engine and routing logic.

**Key Components**:
- `TransportSelector` - DORS algorithm with multi-factor scoring
- `RelayConfig` / `RelayRole` - Whether this device forwards for others; the
  standing is decided by the engine's forwarding governor from traffic actually
  carried, not predicted from thresholds

**Algorithms**:
- Transport scoring: Signal + Proximity + Bandwidth + Congestion + Energy + Reliability + Load
- Per-transport scoring profiles (BLE, WiFi Direct, Internet, Reticulum, Nostr)
- Hysteresis prevents flapping (15-point threshold)
- Cooldown timer (20 seconds)
- Stability window (8 seconds)

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `offline-protocol-core`, `offline-protocol-transport`

### 5. offline-protocol-reliability

**Purpose**: Reliable delivery guarantees.

**Key Components**:
- `AckManager` - Timeout tracking (default 10s)
- `RetryQueue` - Exponential backoff (1s → 2s → 4s …, capped at 5 min; 10 retries)
- `Deduplicator` - Message ID tracking (5,000 IDs, 7-day retention)

**Data Structures**:
- `BinaryHeap` for priority queue (retry queue)
- `HashMap` for O(1) lookups (ACK manager, deduplicator)
- Time-based expiration for memory bounds

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `offline-protocol-core`

### 6. offline-protocol-mls

**Purpose**: End-to-end encryption for one-to-one and group messaging using MLS (RFC 9420).

**Key Components**:
- `MlsManager` - Session, group, key-package, encryption, and decryption lifecycle
- `MlsStorage` - Storage-agnostic interface for platform **secure** storage (credential store)
- `GroupInfo` and `KeyPackageBundle` (the envelope types themselves live in `offline-protocol-sealed` and are re-exported here)

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `offline-protocol-core`, `offline-protocol-sealed`, OpenMLS

### 7. offline-protocol-leaf

**Purpose**: A constrained device (a door lock, a sensor, a mains-powered
relay) speaking the protocol as a real peer rather than a reduced one. It runs
RFC 9420 MLS through mls-rs as a **never-committing member**: the phone creates
the group, adds the device and issues every commit, while the device joins,
opens what arrives, answers and persists. See
[ADR 0021](adr/0021-a-leaf-node-speaks-mls.md).

**Key Components**:
- `LeafDevice` - a frame-level state machine: an inbound message in, the frames to send and what happened out
- `LeafStore` - one blob-storage seam a device implements over its secure key storage
- Key package minting with the backdated `not_before` and supplied timestamp a device needs in order to pair at all

**Four obligations it cannot discharge for the integrator**: a time source at
pairing, real hardware entropy behind `getrandom`, durable atomic storage, and
authorization, because a session proves who a peer is and never that the owner
meant them.
Persist-before-emit is enforced structurally rather than documented: every
operation that advances the ratchet writes before it returns a frame, because a
state rolled back by a power cut reuses an AEAD nonce.

**Bare metal**: CI builds and lints it for a Cortex-M33, for ESP32-C6 and
ESP32-H2, and for the two classes with no compare-and-swap (ESP32-C3 and
Cortex-M0), where the store handle comes from `portable-atomic-util`. See the
crate README for what that does and does not prove.

**Safety**: `#![deny(unsafe_code)]`

**Dependencies**: `offline-protocol-core`, `offline-protocol-sealed`, mls-rs.
Deliberately **not** the engine or the MLS crate: nothing above `sealed` builds
without `std`.

### 8. offline-protocol-services

**Purpose**: Standalone service discovery and request/response over the mesh.

**Key Components**:
- `MeshServices` - Service registry, discovery query generation/handling, request/response routing
- `ServiceEvent` - Events emitted by service operations (`ServiceDiscovered`, `ServiceRequestReceived`, `ServiceResponseReceived`)
- `ServiceAction` - Return type from message handling (either `NotHandled` or `Consumed` with messages to send and events to emit)

**Design**: All methods return **actions** (messages to send, events to emit) rather than performing I/O directly. Discovery uses gossip flooding with hop-limited forwarding and deduplication.

**Constants**:
- Discovery query dedup TTL: 60 seconds
- Default max hops: 10
- Max gossip fanout per hop: 5
- Max dedup entries: 10,000

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `offline-protocol-core`

### 9. offline-protocol-data

**Purpose**: Replicated documents — offline-first state that any member of a space can edit while disconnected, merging deterministically when replicas meet again. Messaging is synced events; this crate is synced state.

**Key Components**:
- `DataDoc` - A document of `map`, `list`, `text` and `counter` collections
- `DataValue` - The scalar value model (structured values go in as JSON strings and merge whole)
- `Delta` / `VersionToken` - Opaque encoded changes and opaque version markers
- `policy` - Size caps and the compaction trigger, as pure arithmetic over byte counts

**Design**: A CRDT engine is embedded and named nowhere in the public API. No engine type appears in a signature, in the FFI surface, or in any binding, so the engine can be replaced without a breaking release everywhere — see [ADR 0018](adr/0018-data-layer-engine-and-storage-seams.md). The crate persists, encrypts and sends nothing: it turns edits into opaque byte deltas and back. Storage, sealing and delivery belong to the main crate.

**Constants**:
- Per-document cap: 1 MiB compacted, warning at 768 KiB
- Compaction: delta log > max(4x compacted document, 64 KiB), or 1024 commits

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `loro` (pinned exactly; it publishes no MSRV metadata, so every bump re-runs the MSRV check and the mobile size measurement)

### 10. offline-protocol

**Purpose**: Main SDK API integrating all components.

**Key Components**:
- `ProtocolConfig` - Unified configuration
- `Event` - All event types
- `OfflineProtocol` - Main entry point
- `ProtocolStateStorage` - App-container storage for restartable delivery state (outbox, pending messages, session/Welcome lifecycles, peer snapshots, media descriptors, block list, Lamport clock)
- `FileTransferManager` - File chunking/reassembly

**Storage domains**: key material and restartable protocol state are two
different contracts with two different lifecycles. `MlsStorage` (in the MLS
crate) is credential-backed and may outlive an app container;
`ProtocolStateStorage` must live *in* the container and be removed on app
deletion. Sensitive protocol-state record values are sealed with a per-install
AEAD key held in secure storage before they reach the state provider. See
[MLS Integration](mls-integration.md#custom-storage-advanced).

**Thread Safety**:
- `Arc<Mutex<SharedState>>` for shared mutable state
- Event callbacks: `Arc<dyn Fn(Event) + Send + Sync>`

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: All other crates. `offline-protocol-data` is behind a default-on `data` feature, so a native consumer that only wants messaging can drop the CRDT engine with `default-features = false`.

### 11. offline-protocol-uniffi

**Purpose:** UniFFI bindings for cross-platform interoperability.

**Features:**
- Type-safe Swift and Kotlin bindings auto-generated from UDL
- Automatic memory management
- Native exception handling
- Complete API surface

**Key Interfaces:**
- `OfflineProtocol` - Main protocol instance (lifecycle, messaging, MLS, routing, transports)
- `MeshServices` - Standalone service discovery and request/response (takes `OfflineProtocol` reference)

**Safety**: Contains `unsafe` code limited to UniFFI scaffolding.
- This is the **ONLY** crate with unsafe code
- All unsafe blocks documented with SAFETY comments

**Dependencies**: `offline-protocol`

### 12. offline-protocol-telemetry-wire

**Purpose**: The batch envelope and typed event payloads the [telemetry pipe](telemetry.md) uploads, shared with the ingest that receives them. `batch.rs` and `event.rs` are copies of the ingest's own wire crate, so a non-additive edit belongs there first.

**Safety**: `#![deny(unsafe_code)]` - 100% safe Rust

**Dependencies**: `serde`, `serde_json`, `uuid`

### 13. offline-protocol-web

**Purpose**: The engine for the browser, compiled to WebAssembly and driven from a dedicated Web Worker by `bindings/web`. The engine owns every framing and identity rule and never calls back into the page; JavaScript only moves bytes. See [the web bridge](bridges/web.md).

**Dependencies**: `offline-protocol` without its default features (no telemetry thread, no file stores), wasm-bindgen

### 14. offline-protocol-webrtc-direct

**Purpose**: A WebRTC Direct listener: a native device that a page on the same network dials from a code the device shows, with no internet and no signalling server. It is sans-I/O: the platform owns the UDP socket and the clock, and the data channel carries an ordinary peer stream. The FFI crate links it behind its `webrtc-direct` feature, which the iOS, Android, desktop and Python release builds turn on. See [ADR 0039](adr/0039-a-browser-dials-a-native-device-from-a-code.md) and [stream framing](spec/stream-framing.md#dialling-a-listener-from-a-browser).

**Dependencies**: `offline-protocol-core`, `offline-protocol-transport`, `offline-protocol-mls`, str0m

## DORS Algorithm

See [DORS Deep Dive](dors.md) for the full scoring system and [DORS Configuration Guide](dors-configuration.md) for tuning parameters.

**Summary**: DORS evaluates each transport (BLE, WiFi Direct, Internet, Reticulum, Nostr) using seven weighted factors (signal, proximity, bandwidth, congestion, energy, reliability, capacity), applies hysteresis + cooldown + stability checks to prevent flapping, and supports automatic escalation from BLE to WiFi Direct when performance degrades. Reticulum and Nostr are scored as fallbacks with the lowest tie-break priorities (Reticulum for off-grid resilience, Nostr for censorship-resistant routing).

## Relay System

### Promotion Logic

The relay standing reports observed behaviour, not capability: `relay_promoted` fires because this device has actually been carrying frames for other devices, and `relay_demoted` when it stops. Whether it may carry anything at all is the relay policy (`allowRelay` must be true, the relay priority must not be `never`, and the battery floors apply); within that policy, battery level and charging state scale its forwarding effort rather than switching it on or off.

### Load Balancing

A forwarded frame goes to a bounded number of neighbors chosen by signal strength and capacity, never back to the device it came from, within per-neighbor and per-second budgets. See [Mesh Networking](mesh.md#what-a-device-does-with-a-frame-for-someone-else) for the full sequence. The top-K relay selection and its `maxCongestionLevel` filter were removed with the `path` config section in v0.23.0.

## Reliability Layer

### ACK Workflow

```
1. Message sent → Register pending ACK
2. Start timeout timer (default 10s)
3. If ACK received → Emit MessageDelivered event
4. If timeout → Add to retry queue
5. If max retries → Emit MessageFailed event
```

### Retry Backoff

```
Retry 0: Wait 1s
Retry 1: Wait 2s   (1s * 2.0)
Retry 2: Wait 4s   (2s * 2.0)
Retry 3: Wait 8s   (4s * 2.0)
Retry 4: Wait 16s  (8s * 2.0)
Retry 5: Wait 32s  (16s * 2.0)
Retry 6: Wait 64s  (32s * 2.0)
Retry 7: Wait 128s (64s * 2.0)
Retry 8: Wait 256s (128s * 2.0)
Retry 9: Wait 300s (maximum-delay clamp, 5 min)
```

See [Message Delivery](message-delivery.md#exponential-backoff) for the
clamping semantics and how to tune the ladder.

### Deduplication

**Method**: Exact-match ID tracking (a rotating Bloom-filter mode is opt-in)
**Capacity**: 5,000 message IDs
**Retention**: 7 days (the redelivery window), persisted across restarts
**Eviction**: Oldest first when at capacity, this device's own marks before ids it received

**Check**:
```
1. On send → Check if duplicate, mark as seen
2. On receive → Check if duplicate, skip if seen
```

## File Transfer

### Chunking

**Process**:
```
1. Calculate chunks: ceil(file_size / chunk_size)
2. For each chunk:
   - Extract data slice
   - Create FileChunk with metadata
   - Include checksum
3. Return Vec<FileChunk>
```

**Default**: 32KB chunks (configurable)

### Reassembly

**Process**:
```
1. Receive chunk → Store by chunk_index
2. Track progress (chunks_received / total_chunks)
3. When complete → Reassemble in order
4. Validate checksum
5. Return complete file
```

**Features**:
- Out-of-order assembly
- Duplicate handling (idempotent)
- Multiple concurrent transfers

## Memory Management

### Rust Core

**Ownership**:
- Messages are moved, not copied (efficient)
- References used wherever possible
- Arc for shared ownership (event callbacks)
- Mutex for shared mutable state

**Lifetimes**:
- Static lifetimes for event callbacks
- Borrowed references in functions (zero-copy)

### FFI Boundary (UniFFI)

The SDK uses [UniFFI](https://mozilla.github.io/uniffi-rs/) to generate type-safe Swift and Kotlin bindings from a UDL (UniFFI Definition Language) file. UniFFI handles memory management, string conversion, and error propagation automatically.

**Pattern**: Define the interface in UDL, UniFFI generates the scaffolding. The generated bindings handle ownership transfer, null safety, and exception bridging.

## Performance Optimizations

1. **Zero-Cost Abstractions**: Iterators, generics compile to same code as manual loops
2. **Inline Functions**: `#[inline]` on hot paths
3. **Link-Time Optimization**: Enabled in release profile
4. **Minimal Allocations**: Reuse buffers, use references
5. **BinaryHeap**: O(log n) priority queue operations
6. **HashMap**: O(1) lookups for ACK/dedup

## Testing Strategy

### Test Coverage (~3,800 tests)

Tests are distributed across all crates and cover:
- Core types and message construction
- Transport abstraction and metrics
- DORS scoring, hysteresis, escalation
- Reliability (ACK, retry, deduplication)
- MLS encryption lifecycle, crypto-desync recovery
- Storage split: restore walks, delete budgets, legacy adoption, record sealing
- Service discovery and request/response
- Protocol integration and event handling
- UniFFI bindings

Several are **drift guards** rather than behavioural tests — they read another
file and assert it still agrees with the Rust source (React Native event types
against the `Event` enum, the built-in storage providers' transfer ceilings
against the Rust constant, the RN bridges' config fallbacks against the
reliability defaults). Those are the tests that fail when documentation-adjacent
code goes stale.

Run all tests with `cargo test --workspace`.

## Security Considerations

### Memory Safety

**Guaranteed by Rust** (95% of code):
- No buffer overflows
- No null pointer dereferences
- No data races
- No use-after-free

**Manual Review Required** (5% of code):
- FFI boundary code
- All documented with SAFETY comments
- Defensive programming (null checks, panic catching)

### Input Validation

- All user inputs validated (IDs, TTL, config)
- All C strings checked for null and UTF-8 validity
- All buffer sizes validated
- All pointers validated before dereference

### Encryption

End-to-end encryption is provided via MLS (RFC 9420) with automatic key exchange and session management. See [MLS Integration Guide](mls-integration.md) for details.
