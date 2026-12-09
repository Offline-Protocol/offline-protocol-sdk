# Transport Architecture

## Overview

The Offline Protocol SDK uses an extensible transport architecture that allows multiple communication channels (BLE, WiFi Direct, Internet, Reticulum, Nostr) to coexist and be managed independently. This document explains the architecture and how to add new transports.

## Architecture Layers

```
┌─────────────────────────────────────────────────────┐
│              React Native Application               │
│         (App.tsx, UI Components, Logic)            │
└────────────────────┬────────────────────────────────┘
                     │
                     │ JavaScript API
                     ↓
┌─────────────────────────────────────────────────────┐
│           React Native Bindings Layer              │
│                (index.ts, types.ts)                 │
└────────────────────┬────────────────────────────────┘
                     │
                     │ Native Bridge
                     ↓
┌─────────────────────────────────────────────────────┐
│            Native Module Layer                      │
│      (OfflineProtocolModule.swift/.kt)             │
│                                                     │
│  ┌─────────────────────────────────────┐          │
│  │    Transport Manager Interface      │          │
│  │   (TransportManager protocol/interface) │      │
│  └────────────┬────────────────────────┘          │
│               │                                     │
│    ┌──────────┴────────┬─────────────┐            │
│    │                   │              │            │
│ ┌──▼────────┐  ┌──────▼──────┐  ┌───▼──────┐    │
│ │BleManager │  │WifiDirect   │  │Internet  │    │
│ │           │  │Manager      │  │Manager   │    │
│ └───────────┘  └─────────────┘  └──────────┘    │
└────────────────────┬────────────────────────────────┘
                     │
                     │ UniFFI Bridge
                     ↓
┌─────────────────────────────────────────────────────┐
│                Rust Protocol Core                   │
│                                                     │
│  ┌──────────────┐  ┌──────────────┐  ┌─────────┐ │
│  │   Router     │  │ Reliability  │  │  DORS   │ │
│  │   (Path)     │  │(ACK/Retry)   │  │(Select) │ │
│  └──────────────┘  └──────────────┘  └─────────┘ │
│                                                     │
│  ┌───────────────────────────────────────────────┐│
│  │         Transport Abstraction Layer           ││
│  │  (BLE, WiFi, Internet, Reticulum, Nostr)      ││
│  └───────────────────────────────────────────────┘│
└─────────────────────────────────────────────────────┘
```

## TransportManager Pattern

### Design Principles

1. **Separation of Concerns**: Platform-specific BLE/network code stays in native modules, not in the app
2. **Extensibility**: Easy to add new transports (WiFi Direct, Internet, etc.)
3. **Uniform Interface**: All transports implement the same interface
4. **Independent Lifecycle**: Each transport manages its own start/stop/pause/resume
5. **Cross-Platform**: Same interface on iOS and Android

### Interface Definition

#### iOS (Swift)

```swift
public protocol TransportManager: AnyObject {
    var transportId: String { get }
    var transportName: String { get }
    var state: TransportState { get }
    var delegate: TransportManagerDelegate? { get set }
    
    func isAvailable() -> Bool
    func start() throws
    func stop()
    func pause()
    func resume()
}
```

#### Android (Kotlin)

```kotlin
interface TransportManager {
    val transportId: String
    val transportName: String
    val state: TransportState
    var listener: TransportManagerListener?
    
    fun isAvailable(): Boolean
    fun start()
    fun stop()
    fun pause()
    fun resume()
}
```

## Implemented Transports

### BLE (Bluetooth Low Energy)

**Status**: ✅ Fully Implemented

**Files**:
- iOS: `bindings/react-native/ios/BleManager.swift`
- Android: `bindings/react-native/android/.../ble/BleTransportFacade.kt`

**Features**:
- Automatic scanning for nearby devices
- Automatic advertising to be discoverable
- GATT server (peripheral role) for receiving data
- GATT client (central role) for sending data
- Fragment polling and transmission
- Peer discovery and loss detection
- Cross-platform compatible (iOS ↔ Android)

**UUIDs**:
- Service: `6E400001-B5A3-F393-E0A9-E50E24DCCA9E`
- Message Characteristic: `6E400002-B5A3-F393-E0A9-E50E24DCCA9E`
- Device ID Characteristic: `6E400003-B5A3-F393-E0A9-E50E24DCCA9E`
- Identity Characteristic: `6E400004-B5A3-F393-E0A9-E50E24DCCA9E`
- App Tag Characteristic: `6E400005-B5A3-F393-E0A9-E50E24DCCA9E` (read only
  when a peer runs several apps on this SDK, to pick this app's instance)
- Hello Characteristic: `6E400006-B5A3-F393-E0A9-E50E24DCCA9E` (written once
  by a central with its identity assertion, so the peer maps the central's
  address without dialling it back; optional: served by iOS, Android and the
  Python service, written by iOS, Android and the Python service as centrals)

These, the fragment header and the reassembly rules are specified normatively
in [Bluetooth LE framing](spec/ble-framing.md), which is the authority; this
page is an orientation to the implementation.

**Lifecycle**:
1. `start()` → Begin scanning and advertising
2. Discover peers → Connect and setup GATT
3. Poll for fragments → Send via BLE characteristics
4. Receive fragments → Pass to Rust core
5. `stop()` → Disconnect all peers, stop scanning/advertising

### Peer stream (the `wifi_direct` slot)

**Status**: Registered behind `wifi_direct_enabled`. The slot counts as an
available carrier only while a stream has proved a peer, and it queues a
message only toward an address a stream has proved. Every bundled manager
(Android, iOS and Python) exchanges the preamble, so a peer becomes reachable
on this slot once its stream proves the address, and never before.

**Use Case**: A byte stream the platform established to exactly one peer: a
Wi-Fi Direct group socket, a TCP connection over a LAN, over AWDL, or over
a routed mesh. Higher bandwidth than BLE, whole messages in one write.

**Files**:
- iOS: `bindings/react-native/ios/WifiDirectManager.swift`
- Android: `bindings/react-native/android/.../WifiDirectManager.kt`
- Rust: `crates/offline-protocol-transport/src/wifi_direct.rs` (queues, the
  proved links, metrics; the platform owns the sockets) and
  `stream_framing.rs` (the reference framing and preamble reader for a host
  that owns its own sockets)

**The contract**: [Peer-stream framing](spec/stream-framing.md) is the
authority. The first frame in each direction is the identity assertion the
BLE Identity characteristic serves (built with `identity_assertion`, checked
with `verify_identity_assertion`); every frame is `u32` big-endian length plus
body, capped at the 1 MiB message ceiling; a peer is announced to the core
(`wifi_direct_peer_connected`) only under the address its preamble proved.
The slot's name is historical: to the engine every such stream is the same
transport.

**Platform Notes**:
- Android: `WifiP2pManager` for the group, a plain socket for the stream,
  and `PeerStreamSockets` for everything the chapter asks of that socket.
  With `wifiDirect.autoAccept` on Android 10 and later, the manager forms the
  group itself: devices of one application find each other over Wi-Fi P2P
  service discovery (`_offlineprotocol._tcp`), the lowest address creates a
  group whose name and passphrase are derived from the application id, and the
  others join it, so neither phone shows a system dialog and a joiner needs
  nothing from the owner. Without it, a group formed from the system's Wi-Fi Direct settings
  (or by another app) is used. Either way the group is joined when
  `WIFI_P2P_CONNECTION_CHANGED_ACTION` reports it, or at start when it
  already exists (the broadcast is not sticky since Android 10), and a client
  reconnects to its group owner while the group lasts. On the Wi-Fi network
  the device is on, `LanPeerDiscovery` advertises and browses the same
  `_offlineprotocol._tcp` record as iOS and hosts through `NsdManager` and
  dials what it finds, so Android reaches both there. Of two streams for one
  address it keeps the one the lower address opened, as they do
  ([ADR 0028](adr/0028-android-peer-streams-join-the-lan.md)).
- iOS: Network framework TCP streams, on the LAN or over AWDL, with
  `PeerStreamReader` cutting frames and `PeerStreamSession` for the
  per-stream rules. It advertises and browses `_offlineprotocol._tcp` with
  `addr=`, the same record hosts use, so an app lists `_offlineprotocol._tcp`
  in `NSBonjourServices`. Of two streams for one address it keeps the one
  the lower address opened
  ([ADR 0027](adr/0027-ios-peer-streams-ride-network-framework.md)).
- Hosts: any TCP socket; DNS-SD `_offlineprotocol._tcp` with `addr=` is the
  LAN discovery hint the chapter specifies. The Python binding ships one:
  `PeerStreamManager` (`bindings/python/offline_protocol_sdk/peer_stream_manager.py`),
  a listener plus outbound connections to configured or discovered peers
  with the preamble exchange, so two hosts on one network reach each other
  with no radio and no relay
- Browsers: a page cannot open a TCP socket, so it dials over WebRTC Direct.
  A native app opens a listener (`openWebrtcDirect` in React Native,
  `webrtc_direct_open` over the FFI) and shows one code, a page on the same
  Wi-Fi network or on the phone's hotspot dials it, and the data channel
  carries the same preamble and the same frames, so the stream fills this
  slot like any other
  ([ADR 0039](adr/0039-a-browser-dials-a-native-device-from-a-code.md),
  [the dial code](spec/stream-framing.md#dialling-a-listener-from-a-browser))

### Internet (Relay Server)

**Status**: Implemented

**Use Case**: Communication when devices are far apart via a relay server

**Architecture**:
```
Device A ←→ WebSocket ←→ Relay Server ←→ WebSocket ←→ Device B
```

**Send confirmation loop**: The platform drains the SDK's outgoing queue via
`internetGetNextMessage()`, sends bytes over the WebSocket, and **must** report
the outcome via `internetConfirmSent(messageId)` or `internetSendFailed(messageId)`.
This feeds real delivery data into DORS so it can make accurate routing decisions.

### Reticulum Mesh Transport

**Status**: Implemented

**Use Case**: Long-range, resilient mesh networking via the Reticulum network stack. Supports LoRa, TCP, UDP, serial, I2P, and other mediums. Ideal for off-grid, disaster recovery, and infrastructure-sparse environments.

**Architecture**:
```
Device ←→ Platform Bridge ←→ Reticulum Stack ←→ LoRa/TCP/UDP/I2P ←→ Remote Device
```

**Platform bridge pattern**: The platform bridges to a Reticulum stack via embedded Python (most proven for mobile, used by Sideband), the emerging `reticulum-rs` Rust crate, HDLC shared instance IPC (desktop), or a gateway daemon speaking [the gateway contract](spec/gateway-contract.md). The Rust transport manages queues, metrics, and the confirmation loop, and opens no Reticulum link itself. A gateway daemon is a separate deployment rather than something this SDK ships; the bundled managers speak the contract to whatever answers at `daemonAddress`.

**Send confirmation loop**: Like Internet transport, the platform drains the outgoing queue via `reticulumGetNextMessage()`, sends through the Reticulum daemon, and **must** report the outcome via `reticulumConfirmSent(messageId)` or `reticulumSendFailedWithReason(messageId, reason)`, on the gateway's verdict rather than on the socket write, so a `recipient_unreachable` verdict can park the message. Pending confirmations time out after 120 seconds (longer than Internet's 15s due to high-latency LoRa paths).

**Key characteristics**:
- Disabled by default (`reticulumEnabled: false`) — requires external infrastructure
- Low bandwidth (~0.7 KB/s typical, ~2.7 KB/s peak on LoRa), so excluded from media transfer
- DORS gives it a low tie-break priority (3) — second only to Nostr (resilience fallback)
- Connection timeout: 60 seconds in the bundled managers (vs 10s for Internet)

See the [Reticulum Transport Guide](reticulum.md) for full setup and integration details.

### Nostr Relay

**Status**: Implemented

**Use Case**: Censorship-resistant, decentralized routing over public or private Nostr relays. Useful when local mesh and direct Internet endpoints are unreachable but WebSocket access to a relay is available.

**Architecture**:
```
Device A ←→ WebSocket ←→ Nostr Relay(s) ←→ WebSocket ←→ Device B
```

**Files**:
- iOS: `bindings/react-native/ios/NostrManager.swift` (URLSessionWebSocketTask)
- Android: `bindings/react-native/android/.../NostrManager.kt` (OkHttp)

**Send confirmation loop**: The platform drains pre-signed events from the SDK via `nostrGetNextMessage()`, publishes the `["EVENT", {...}]` JSON to N relays simultaneously, and reports the outcome via `nostrConfirmSent(messageId)` or `nostrSendFailed(messageId)` / `nostrSendFailedWithReason(messageId, reason)`. Confirmation is typically deferred to the relay's `["OK", event_id, true, ...]` response. The Rust side handles BIP-340 Schnorr signing (via `k256`) so platform code never touches secret keys.

**Key characteristics**:
- Disabled by default (`nostrEnabled: false`) — requires at least one relay URL
- Relay-bandwidth limited (~1 MB/s practical, treated as Internet-class power draw)
- DORS gives Nostr the lowest tie-break priority (4) — selected only when other transports are unavailable or censored
- Per-message signing-failure retry capped at 3 attempts

See the [Nostr Transport Guide](nostr.md) for full setup, relay configuration, and platform integration.

## Adding a New Transport

### Step 1: Create the Transport Class

#### iOS

Create `NewTransportManager.swift`:

```swift
import Foundation

class NewTransportManager: NSObject, TransportManager {
    let transportId = "new_transport"
    let transportName = "New Transport"
    var state: TransportState = .unavailable
    weak var delegate: TransportManagerDelegate?
    
    private let protocol: OfflineProtocol
    private let deviceId: String
    
    init(protocol: OfflineProtocol, deviceId: String) {
        self.protocol = `protocol`
        self.deviceId = deviceId
        super.init()
    }
    
    func isAvailable() -> Bool {
        // Check if transport is available on this device
        return true
    }
    
    func start() throws {
        // 1. Check availability
        guard isAvailable() else {
            throw TransportError.notAvailable("Transport not available")
        }
        
        // 2. Initialize transport
        updateState(.starting)
        
        // 3. Start discovery/connection
        startDiscovery()
        
        // 4. Start data transfer
        startDataTransfer()
        
        updateState(.running)
    }
    
    func stop() {
        // Clean up resources
        updateState(.stopped)
    }
    
    private func updateState(_ newState: TransportState) {
        state = newState
        delegate?.transportManager(self, didChangeState: newState)
    }
    
    // Implement discovery, data transfer, etc.
}
```

#### Android

Create `NewTransportManager.kt`:

```kotlin
class NewTransportManager(
    private val context: Context,
    private val protocol: OfflineProtocol,
    private val deviceId: String
) : TransportManager {
    
    override val transportId = "new_transport"
    override val transportName = "New Transport"
    override var state: TransportState = TransportState.UNAVAILABLE
    override var listener: TransportManagerListener? = null
    
    override fun isAvailable(): Boolean {
        // Check if transport is available on this device
        return true
    }
    
    override fun start() {
        // 1. Check availability
        if (!isAvailable()) {
            throw TransportException.NotAvailable("Transport not available")
        }
        
        // 2. Initialize transport
        updateState(TransportState.STARTING)
        
        // 3. Start discovery/connection
        startDiscovery()
        
        // 4. Start data transfer
        startDataTransfer()
        
        updateState(TransportState.RUNNING)
    }
    
    override fun stop() {
        // Clean up resources
        updateState(TransportState.STOPPED)
    }
    
    private fun updateState(newState: TransportState) {
        state = newState
        listener?.onTransportStateChanged(this, newState)
    }
    
    // Implement discovery, data transfer, etc.
}
```

### Step 2: Integrate with Native Module

#### iOS

> **A transport's device id must be this device's derived address, never
> `config.profile`.** The profile is a local storage-namespace selector chosen
> by the app; it is not an identity and no peer can verify it. A transport
> seeded with it announces — or, for a transport like Nostr, *publishes* — a
> label anyone can recompute from a guessable string, and the core will reject
> the resulting frames anyway because it stamps `localAddress()` on them.
>
> The address does not exist at `create()` time: it is derived during
> `initializeMlsWithSecureStorage`. A transport that must be built earlier
> should be rebuilt against the address afterwards — see
> `rebuild_transports_for_identity` in the UniFFI crate, which does exactly
> this for the four bundled transports.

Update `OfflineProtocolModule.swift`:

```swift
class OfflineProtocolModule: RCTEventEmitter {
    private var bleManager: BleManager?
    private var newTransportManager: NewTransportManager? // Add this
    
    @objc func create(_ configJson: String, ...) {
        // ... existing code ...
        
        // Initialize new transport if enabled
        if config.newTransportEnabled {
            newTransportManager = NewTransportManager(protocol: proto, deviceId: proto.localAddress() ?? "")
        }
    }
    
    @objc func start(...) {
        // ... existing code ...
        
        // Start new transport
        try? newTransportManager?.start()
    }
    
    @objc func stop(...) {
        // ... existing code ...
        
        // Stop new transport
        newTransportManager?.stop()
    }
}
```

#### Android

Update `OfflineProtocolModule.kt`:

```kotlin
class OfflineProtocolModule(reactContext: ReactApplicationContext) :
    ReactContextBaseJavaModule(reactContext) {
    
    private var bleManager: BleManager? = null
    private var newTransportManager: NewTransportManager? = null // Add this
    
    @ReactMethod
    fun create(configJson: String, promise: Promise) {
        // ... existing code ...
        
        // Initialize new transport if enabled
        if (config.newTransportEnabled) {
            newTransportManager = NewTransportManager(reactApplicationContext, proto, proto.localAddress() ?: "")
        }
    }
    
    @ReactMethod
    fun start(promise: Promise) {
        // ... existing code ...
        
        // Start new transport
        newTransportManager?.start()
    }
    
    @ReactMethod
    fun stop(promise: Promise) {
        // ... existing code ...
        
        // Stop new transport
        newTransportManager?.stop()
    }
}
```

### Step 3: Update Configuration

Add configuration options in `bindings/react-native/src/types.ts`:

```typescript
export interface ProtocolConfig {
  appLabel: string;
  profile: string;
  transports?: {
    ble?: {
      enabled: boolean;
    };
    newTransport?: {  // Add this
      enabled: boolean;
      // Add transport-specific config
    };
  };
}
```

### Step 4: Add Permissions

#### iOS

Update `Info.plist` with required permissions for the new transport.

#### Android

Update `AndroidManifest.xml` with required permissions.

## Data Flow

### Outgoing Messages

```
1. App calls sendMessage()
2. DORS selects the best transport (with fallback on failure)
3. Rust core creates message and stores in transport queue
4. Native transport managers drain (event-driven on `on_messages_available`, with optional polling fallback):
   - BLE: bleGetNextFragment()
   - Internet: internetGetNextMessage() → returns messageId + bytes
   - Reticulum: reticulumGetNextMessage() → returns messageId + bytes
   - Nostr: nostrGetNextMessage() → returns messageId + signed event JSON
5. Transport sends data over platform-specific channel
6. Platform reports outcome:
   - BLE: implicit (fragment send is synchronous)
   - Internet: internetConfirmSent(messageId) or internetSendFailed(messageId)
   - Reticulum: reticulumConfirmSent(messageId) or reticulumSendFailedWithReason(messageId, reason), on the gateway's verdict
   - Nostr: nostrConfirmSent(messageId) or nostrSendFailed(messageId) (driven by relay `["OK", ...]` responses)
7. Remote device receives data and passes to Rust core
8. Rust core delivers message and sends ACK
```

### Incoming Messages

```
1. Platform receives data on transport channel
2. Native manager extracts sender ID and fragment data
3. Manager calls protocol.bleFragmentReceived(senderId, data)
4. Rust core reassembles fragments
5. Rust core emits message_received event
6. Event flows to JavaScript app
7. App displays message
```

## Transport Selection (DORS)

The Rust core uses the **Dynamic Opportunistic Routing Selection (DORS)** algorithm to choose the best transport for each message based on:

- **Signal strength** (RSSI for BLE)
- **Bandwidth** (Reticulum < BLE < Nostr ≈ WiFi Direct < Internet)
- **Latency** (BLE ≈ WiFi Direct << Internet)
- **Reliability** (historical delivery rates)
- **Congestion** (queue depths)
- **Battery** (energy consumption)
- **User preferences** (prefer online vs offline-first)

Transports don't need to implement routing logic - they just report availability and handle sending/receiving fragments.

## Best Practices

### 1. Keep Transports Independent
Each transport should work independently without knowledge of other transports.

### 2. Leave Metrics to the Core
Per-transport delivery metrics (bytes, packets, error rate, latency) are
tracked by the Rust core and read from JS via `getTransportMetrics()`. A
native transport manager does not maintain its own counters — it just reports
availability and state, and the core measures what it carries. If a native
manager genuinely needs to expose internal state that the core cannot see, add
a narrow, purpose-named bridge method for it (as `isInternetReady()` and
`isInternetSuperseded()` do) rather than a generic metrics dictionary.

### 3. Handle Lifecycle Properly
- Clean up resources in `stop()`
- Support `pause()` for background mode
- Reconnect automatically in `resume()`

### 4. Error Handling
- Don't crash on errors - report via delegate/listener
- Retry transient errors
- Fall back gracefully when unavailable

### 5. Cross-Platform Consistency
- Use identical UUIDs/identifiers on both platforms
- Same data format and encoding
- Compatible MTU/fragment sizes

### 6. Permissions
- Check permissions before starting
- Request permissions at appropriate times
- Provide clear error messages

## Testing New Transports

### Unit Tests
Test transport manager independently:
```swift
func testTransportLifecycle() {
    let transport = NewTransportManager(...)
    XCTAssertTrue(transport.isAvailable())
    XCTAssertNoThrow(try transport.start())
    XCTAssertEqual(transport.state, .running)
    transport.stop()
    XCTAssertEqual(transport.state, .stopped)
}
```

### Integration Tests
Test with mock protocol:
- Verify fragments are polled
- Verify fragments are sent
- Verify received data is passed to protocol

### Cross-Platform Tests
- iOS ↔ Android communication
- Multiple devices simultaneously
- Failover between transports

## Reference Implementation

See `BleManager.swift` and `ble/BleTransportFacade.kt` for complete, production-ready examples of the TransportManager pattern.

## Summary

The TransportManager pattern provides:
- ✅ Clean separation of concerns
- ✅ Easy extensibility
- ✅ Platform-specific optimizations
- ✅ Consistent interface across transports
- ✅ Independent lifecycle management

This architecture makes it straightforward to add new transports without modifying existing code. Reticulum (4th) and Nostr (5th) were added following this exact pattern.

