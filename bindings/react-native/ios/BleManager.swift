//
// BleManager.swift
// OfflineProtocol
//
// BLE transport implementation using CoreBluetooth
// Supports iOS ↔ Android cross-platform communication
//

import Foundation
import CoreBluetooth
import UIKit

private final class LogThrottler {
    private var timestamps: [String: Date] = [:]
    private let lock = NSLock()
    private let defaultInterval: TimeInterval
    
    init(defaultInterval: TimeInterval = 5.0) {
        self.defaultInterval = defaultInterval
    }
    
    func shouldLog(key: String, interval: TimeInterval? = nil, now: Date = Date()) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let threshold = interval ?? defaultInterval
        if let last = timestamps[key], now.timeIntervalSince(last) < threshold {
            return false
        }
        timestamps[key] = now
        return true
    }
}

/// BLE Manager implementing TransportManager for Bluetooth Low Energy communication
public class BleManager: NSObject, TransportManager {
    
    // MARK: - TransportManager Protocol
    
    public let transportId = "ble"
    public let transportName = "Bluetooth Low Energy"
    public private(set) var state: TransportState = .unavailable
    public weak var delegate: TransportManagerDelegate?
    
    // MARK: - BLE Constants (matching Rust core and Android)
    
    private let SERVICE_UUID = CBUUID(string: "6E400001-B5A3-F393-E0A9-E50E24DCCA9E")
    private let MESSAGE_CHAR_UUID = CBUUID(string: "6E400002-B5A3-F393-E0A9-E50E24DCCA9E")
    private let DEVICE_ID_CHAR_UUID = CBUUID(string: "6E400003-B5A3-F393-E0A9-E50E24DCCA9E")
    private let IDENTITY_CHAR_UUID = CBUUID(string: "6E400004-B5A3-F393-E0A9-E50E24DCCA9E")
    private let APP_TAG_CHAR_UUID = CBUUID(string: "6E400005-B5A3-F393-E0A9-E50E24DCCA9E")
    /// Optional: written once by this central so the peer can name the link (see BleHelloPolicy).
    private let HELLO_CHAR_UUID = CBUUID(string: "6E400006-B5A3-F393-E0A9-E50E24DCCA9E")

    // Fragment sizing is fully owned by the Rust transport now: it stores
    // a per-peer maximum usable payload seeded from
    // `CBPeripheral.maximumWriteValueLength(for: .withoutResponse)` via
    // `bleSetPeerMtu` on device-id resolution, and falls back to its
    // internal BLE_MAX_FRAGMENT_SIZE (185) for any peer whose MTU has not
    // been reported yet. Keeping the constant here would duplicate the
    // floor and go stale the first time Rust changes it.
    private let CONNECTION_TIMEOUT: TimeInterval = 10.0
    // Tears down a central link whose write buffer never drains again (see
    // BleWriteStallPolicy). Without it such a link is never reported down.
    private let writeStallPolicy = BleWriteStallPolicy()
    private let MAX_CONNECTIONS_PER_DEVICE = 4
    private let ADVERTISE_RESTART_MIN: TimeInterval = 0.2
    private let ADVERTISE_RESTART_MAX: TimeInterval = 1.2
    private let MIN_ADVERTISE_INTERVAL: TimeInterval = 1.5
    private let LOAD_SATURATION_COUNT = 20
    private let MESH_OBSERVATION_TTL: TimeInterval = 120.0
    
    // MARK: - Adaptive Scan Configuration
    
    /// Minimum RSSI to consider for connection (filter weak signals early)
    private let ADAPTIVE_MIN_RSSI: Int16 = -85
    /// Peer count threshold below which we process all advertisements
    private let ADAPTIVE_LOW_DENSITY_THRESHOLD = 10
    /// Peer count threshold above which we apply maximum throttling
    private let ADAPTIVE_HIGH_DENSITY_THRESHOLD = 50
    /// Maximum connection attempts per minute in dense networks
    private let ADAPTIVE_MAX_CONNECTIONS_PER_MINUTE = 6
    /// Minimum interval between connection attempts to the same peripheral
    private let ADAPTIVE_COOLDOWN_PER_PERIPHERAL: TimeInterval = 30.0
    /// Interval for updating visible peer count estimate
    private let ADAPTIVE_PEER_COUNT_WINDOW: TimeInterval = 5.0
    
    // MARK: - Properties
    
    // Thread-safe: OfflineProtocol uses Mutex/RwLock internally (see offline-protocol-uniffi)
    private let protocolInstance: OfflineProtocol
    private let deviceId: String
    /// This app's `BleAppTag`: served in our own `APP_TAG` characteristic, and
    /// matched against a remote phone's instances when it runs several SDK
    /// apps. Fixed for the instance's lifetime, like the address.
    private let appTag: Data
    private let meshController: MeshController
    
    // Central (scanner/client) components
    private var centralManager: CBCentralManager?
    private let connections = MeshConnectionRegistry()
    
    /// Public accessor for the Bluetooth state
    var bluetoothState: CBManagerState {
        return centralManager?.state ?? .unknown
    }
    private var discoveredPeripherals: [UUID: CBPeripheral] = [:]
    /// When each peripheral last passed the mesh filter in a scan. The
    /// connection monitor reads it to stop dialling a peripheral it never
    /// identified once it stops advertising (`PeerLinkResolution`). Main only.
    private var lastAdvertisedAt: [UUID: Date] = [:]
    /// The connect attempt each pending connect timeout belongs to. A timer
    /// cancels only the attempt that armed it: it captured only the
    /// peripheral before, so a timer from a dial that had already failed
    /// cancelled a healthy redial armed after it, and the cancel was then
    /// reported as the peer lost. Main only.
    private var connectTimeoutTokens: [UUID: UUID] = [:]
    private var peripheralRSSI: [UUID: Int16] = [:]
    
    // Peripheral (advertiser/server) components
    private var peripheralManager: CBPeripheralManager?
    private var messageCharacteristic: CBMutableCharacteristic?
    private var deviceIdCharacteristic: CBMutableCharacteristic?
    private var identityCharacteristic: CBMutableCharacteristic?
    private var appTagCharacteristic: CBMutableCharacteristic?
    /// Hello, served so a central this device cannot dial back names itself
    /// on the link it opened (`BlePeripheralHelloPolicy`).
    private var helloCharacteristic: CBMutableCharacteristic?

    /// Cached signed identity and local address for serving via GATT.
    ///
    /// Both are produced by UniFFI calls that take the core protocol mutex, so
    /// they are computed on `fragmentQueue` and cached here rather than being
    /// fetched inline from `setupGattServer` — which runs on the main queue,
    /// where that mutex wait is an App Hang (OFF-2123).
    ///
    /// Caching the address is safe for the same reason the identity refresh is:
    /// `initialize_mls` is idempotent and refuses to run once the protocol has
    /// started, so an instance's address is fixed for its lifetime. See the
    /// long-form rationale on `updateSignedIdentity`.
    private let identityLock = NSLock()
    private var cachedSignedIdentity: SignedIdentityData?
    private var cachedLocalAddress: String?
    /// Guards against piling up refreshes while one is already in flight.
    private var identityRefreshInFlight = false
    /// Set when a refresh is requested while one is in flight, so the request
    /// is coalesced into one more pass instead of being dropped — see
    /// `updateSignedIdentity`.
    private var identityRefreshRequested = false

    private func currentSignedIdentity() -> SignedIdentityData? {
        identityLock.lock()
        defer { identityLock.unlock() }
        return cachedSignedIdentity
    }

    private func currentLocalAddress() -> String? {
        identityLock.lock()
        defer { identityLock.unlock() }
        return cachedLocalAddress
    }


    /// Half-finished handshakes: what a peripheral advertised in `DEVICE_ID`,
    /// before its `IDENTITY` has been read and verified.
    ///
    /// The two reads are issued together in `didDiscoverCharacteristicsFor`
    /// and complete in either order, so neither handler can act alone — each
    /// records its half and calls `completePeerHandshake`, which fires exactly
    /// once, when both are in. Nothing is announced from either half.
    private var advertisedDeviceIds: [UUID: String] = [:]

    /// Addresses derived from a peripheral's *verified* `IDENTITY` key — the
    /// other half of the join above. Present only when the signature checked
    /// out, so its presence is the proof, not the blob's arrival.
    private var verifiedPeerAddresses: [UUID: String] = [:]

    /// Peripherals already announced via `blePeerDiscovered`, so a re-read of
    /// either characteristic on a live link cannot announce twice.
    private var announcedPeripherals: Set<UUID> = []
    /// Links that already wrote their hello this connection. Cleared with
    /// `announcedPeripherals`, so a reconnect says hello again.
    private var helloWritten: Set<UUID> = []

    // MARK: - Service instance selection
    //
    // Every SDK app registers the same service UUID, and a phone merges every
    // app's GATT service into one database, so a phone running two SDK apps
    // presents two instances of the service behind one link. Everything keyed
    // by `peripheral.identifier` in this file assumes one, so the handshake
    // reads of two instances used to land in one slot and the join paired
    // whichever arrived: a random refusal, or the wrong app's identity. A link
    // with several instances now picks one (`BleServiceInstanceSelection`)
    // before the handshake runs, and talks to that one only.
    //
    // A link with ONE instance never touches any of this: it has no probe and
    // no binding, and runs the handshake and the send path exactly as before.

    /// A multi-instance link's instances while the central waits for their
    /// characteristics and APP_TAG reads. Main queue only.
    private struct ServiceInstanceProbe {
        /// Tells a deadline that belongs to an earlier probe on the same
        /// peripheral to stand down.
        let generation = UUID()
        /// In the order the platform reported them, which is the order the
        /// selection's first-instance fallback means.
        let instances: [CBService]
        var characteristicsKnown: Set<ObjectIdentifier> = []
        var canHandshake: [ObjectIdentifier: Bool] = [:]
        var tags: [ObjectIdentifier: Data] = [:]
        var pendingTagReads: Set<ObjectIdentifier> = []
        /// The peer the redial was made to ask about, if it was
        /// (`askedAfter`), and what each instance says its id is.
        var knownPeer: String?
        var deviceIds: [ObjectIdentifier: String] = [:]
        var pendingDeviceIdReads: Set<ObjectIdentifier> = []

        var isComplete: Bool {
            characteristicsKnown.count == instances.count
                && pendingTagReads.isEmpty && pendingDeviceIdReads.isEmpty
        }
    }
    private var serviceInstanceProbes: [UUID: ServiceInstanceProbe] = [:]
    private var serviceInstanceDeadlines: [UUID: DispatchWorkItem] = [:]

    /// Links dropped or dialled to find out whether the peer they map to is
    /// still there (`PeerLinkResolution.KnownPeer`). An ordinary connection
    /// has no entry and chooses by app tag. Main only.
    private var askedAfter: [UUID: PeerLinkResolution.KnownPeer] = [:]

    /// `holdDial` when the peer's app is to be given time to come back first:
    /// as long as the first backoff, which is what redials it.
    private func askAfterKnownPeer(_ identifier: UUID, holdDial: Bool) {
        guard let peerId = connections.peripheralDeviceId(for: identifier)
            ?? connections.centralDeviceId(for: identifier) else { return }
        let now = Date()
        // Asked again, the first question's time still bounds the wait.
        let asked = askedAfter[identifier].flatMap { $0.peerId == peerId && $0.isWaitedFor(at: now) ? $0 : nil }
        askedAfter[identifier] = PeerLinkResolution.KnownPeer(
            peerId: peerId,
            dialFrom: holdDial ? now.addingTimeInterval(MIN_RECONNECT_INTERVAL) : now,
            waitUntil: asked?.waitUntil ?? now.addingTimeInterval(PeerLinkResolution.KnownPeer.wait)
        )
    }

    /// When a handshake or a hello last proved who is at an identifier. That,
    /// and not the end of the asking, is what answers a question: a redial that
    /// connects and then fails ends it with no answer. Main only.
    private var provedAt: [UUID: Date] = [:]

    private func markProved(_ identifier: UUID) {
        let now = Date()
        // Read only by a question asked before it, and none waits this long.
        provedAt = provedAt.filter { now.timeIntervalSince($0.value) < 4 * PeerLinkResolution.KnownPeer.wait }
        provedAt[identifier] = now
    }

    /// Pending loss reports, by peer, for a peer whose last link was a
    /// subscribed central that went (`scheduleCentralLostReport`). A central
    /// named by its hello has no peripheral-role link, so no disconnect
    /// callback of the central manager ever reports it lost. Main only.
    private var centralLostReports: [String: DispatchWorkItem] = [:]

    /// How long a multi-instance link waits for its instances' characteristics
    /// and tags before choosing with what it has. An instance still unknown
    /// then counts as unable to handshake, and a tag still unread as absent.
    private let SERVICE_INSTANCE_SELECTION_TIMEOUT: TimeInterval = 3.0

    /// Which instance a multi-instance link talks to. Absent for a link with
    /// one instance, unless it ran a second handshake, which binds it, or is
    /// being dropped. Written on the main queue by the delegate and read on
    /// `fragmentQueue` by the send path, hence the lock.
    ///
    /// A binding belongs to one connection: it is dropped on connect,
    /// disconnect, refusal and stop. If the bound instance disappears while the
    /// link is up (its app quit on the remote phone), the link is dropped and
    /// re-handshaken rather than rebound, so the identity announced for this
    /// link and the instance its frames go to can never be two different apps.
    private enum ServiceInstanceBinding {
        /// Selection in progress: the send path writes nothing, rather than
        /// guess an instance for a peer id remembered from an earlier link.
        case choosing
        case bound(CBService)
        /// The bound instance vanished and the link is being cancelled. Until
        /// the disconnect lands, nothing on it handshakes or writes.
        case dropping
    }
    private let serviceInstanceLock = NSLock()
    private var serviceInstanceBindings: [UUID: ServiceInstanceBinding] = [:]

    private func serviceInstanceBinding(for identifier: UUID) -> ServiceInstanceBinding? {
        serviceInstanceLock.lock()
        defer { serviceInstanceLock.unlock() }
        return serviceInstanceBindings[identifier]
    }

    private func setServiceInstanceBinding(_ binding: ServiceInstanceBinding?, for identifier: UUID) {
        serviceInstanceLock.lock()
        defer { serviceInstanceLock.unlock() }
        serviceInstanceBindings[identifier] = binding
    }

    // Fragment sending (event-driven, no polling)
    private let fragmentQueue = DispatchQueue(label: "com.offlineprotocol.ble.fragments")
    /// A drain that stopped at a peer's backpressure mark has a re-drain
    /// pending. Owned by `fragmentQueue`. See `drainAndSendFragments`.
    private var backpressureRedrainScheduled = false
    private let BACKPRESSURE_REDRAIN_DELAY: TimeInterval = 1.0
    
    // Pending fragments waiting for device ID.
    //
    // Thread-safety contract: MUTATIONS are owned by fragmentQueue and must
    // occur inside fragmentQueue.async — that serial queue is what preserves
    // the FIFO ordering #59 established. evictPeer() dispatches removals to
    // fragmentQueue to honour this contract, and the stores assert it in debug
    // builds via their `queueCheck`.
    //
    // READS are safe from any thread: both stores guard their state with an
    // NSLock held only across a dictionary operation, never across a UniFFI
    // call or a BLE write. This is the load-bearing half of the OFF-2123 fix —
    // main-queue readers (the connection monitor, the metrics refresher) used
    // to `fragmentQueue.sync` for these snapshots, which parked the main thread
    // behind whatever multi-second core-protocol lock wait that queue happened
    // to be inside.
    private lazy var inboundFragments = InboundFragmentBuffer(
        queueCheck: { [weak self] in self?.assertOnFragmentQueue() },
        maxPerPeer: MAX_PENDING_FRAGMENTS_PER_PEER,
        timeout: PENDING_FRAGMENT_TIMEOUT,
        onDropped: { [weak self] id, reason, count in
            self?.emitDiagnostic("warning", "Inbound BLE fragments dropped", context: [
                "central": id.uuidString,
                "reason": reason == .expired ? "expired" : "capped",
                "dropped": count
            ])
        }
    )
    // Idle window for incoming fragments waiting for the sender's device-id to
    // resolve (a GATT connect+read, throttled to ~5s and prone to retries). 5s was
    // too short: a first-contact multi-fragment MLS Welcome arriving in a burst
    // could be evicted before resolution completed and be lost before reassembly.
    // 15s exceeds the reverse-resolution worst case; the per-peer cap bounds memory.
    private let PENDING_FRAGMENT_TIMEOUT: TimeInterval = 15.0
    private let PENDING_OUTBOUND_FRAGMENT_TIMEOUT: TimeInterval = 30.0 // For outbound fragments that failed to send
    private let MAX_PENDING_FRAGMENTS_PER_PEER = 100
    // The outbound queues' cap. Not the inbound one above: that buffer only
    // holds fragments while a central's device id resolves, but an outbound
    // queue must hold a whole maximum-size message below its mark (see the
    // overflow note on OutboundFragmentQueue). At 100, one 16 KB message
    // overran it.
    private let MAX_PENDING_OUTBOUND_FRAGMENTS_PER_PEER = OutboundFragmentQueue.defaultMaxPerPeer
    // Outbound fragments that could not be sent immediately — same contract as
    // `inboundFragments` above.
    private lazy var outboundFragments = OutboundFragmentQueue(
        queueCheck: { [weak self] in self?.assertOnFragmentQueue() },
        maxPerPeer: MAX_PENDING_OUTBOUND_FRAGMENTS_PER_PEER,
        timeout: PENDING_OUTBOUND_FRAGMENT_TIMEOUT,
        onDropped: { [weak self] recipientId, reason, count in
            guard let self = self else { return }
            if reason == .expired {
                if self.logThrottler.shouldLog(key: "fragments_expired_\(recipientId)", interval: 10) {
                    print("[BleManager] ⚠️ Removed \(count) expired outbound fragments for \(recipientId)")
                    self.emitDiagnostic("warning", "Outbound fragments expired",
                                        context: ["recipientId": recipientId, "dropped": count])
                }
            } else {
                self.emitDiagnostic("warning", "Pending outbound fragment queue capped, discarding queue",
                                    context: ["recipientId": recipientId, "dropped": count,
                                              "max": self.MAX_PENDING_OUTBOUND_FRAGMENTS_PER_PEER])
            }
        }
    )
    /// Per-recipient NOTIFY outbound queue: the peripheral-role twin of
    /// `outboundFragments`, with the same cap, high-water mark and whole-queue
    /// overflow policy. It used to be a plain dictionary that the drain filled
    /// with no backpressure and trimmed oldest-first, which is the fragment-
    /// tearing loss `OutboundFragmentQueue` documents, on the topology (Android
    /// central, iOS peripheral) where every iOS egress takes this path.
    ///
    /// Not single-owner like `outboundFragments`: the drain enqueues on
    /// `fragmentQueue`, synchronously, so the `isBackedUp` it reads next counts
    /// the fragment it just added; `pumpNotifyOutbound` flushes on main, where
    /// `updateValue` must run. That split is safe because main is the only
    /// flusher and `flush` leaves a fragment in the queue until `send` has
    /// accepted it, so a concurrent `enqueue` appends behind it, the stream
    /// stays in order, and `isBackedUp` and the cap count every fragment still
    /// waiting. A flush that took the queue out to send it would hide those
    /// fragments from both: the drain would pull past the mark and the next
    /// `enqueue` would discard the lot. See `OutboundFragmentQueue`.
    private lazy var notifyFragments = OutboundFragmentQueue(
        maxPerPeer: MAX_PENDING_OUTBOUND_FRAGMENTS_PER_PEER,
        timeout: PENDING_OUTBOUND_FRAGMENT_TIMEOUT,
        onDropped: { [weak self] recipientId, reason, count in
            guard let self = self else { return }
            if reason == .expired {
                if self.logThrottler.shouldLog(key: "notify_fragments_expired_\(recipientId)", interval: 10) {
                    self.emitDiagnostic("warning", "NOTIFY outbound fragments expired",
                                        context: ["recipientId": recipientId, "dropped": count])
                }
            } else {
                self.emitDiagnostic("warning", "NOTIFY outbound queue capped, discarding queue",
                                    context: ["recipientId": recipientId, "dropped": count,
                                              "max": self.MAX_PENDING_OUTBOUND_FRAGMENTS_PER_PEER])
            }
        }
    )
    private struct MeshObservation {
        let advertisement: MeshAdvertisementData
        let rssi: Int?
        let timestamp: Date
    }
    private var lastSeenMeshAdvertisements: [UUID: MeshObservation] = [:]
    private var pendingAdvertiseRestart: DispatchWorkItem?
    private var lastAdvertiseRestartAt: Date?
    private var transportStartAt: Date?
    
    // State tracking
    private var isScanning = false
    private var isAdvertising = false
    private var centralReady = false
    private var peripheralReady = false
    private var isGattServiceReady = false
    private var pendingAdvertiseAfterServiceReady = false
    /// Whether the application has asked this device not to be discoverable
    /// (`setHidden`). Main queue only, like the advertising state above.
    ///
    /// Invariant: while this is set, nothing reaches
    /// `CBPeripheralManager.startAdvertising`. The check is the first thing
    /// `startAdvertising(reason:)` does, and every path that revives
    /// advertising ends there (power-on, the deferred start after the GATT
    /// service registers, a scheduled restart), so no caller has to know the
    /// mode exists.
    ///
    /// Hidden stops the advertisement and nothing else: the GATT service and
    /// the signed identity are still published. The hello this device writes
    /// on every link it opens is that identity, and a hidden device cannot be
    /// dialled back, so without it no peer could name the link and every
    /// message written to one would wait for a dial that never completes.
    private var advertisingHidden: Bool
    // Peripheral-role NOTIFY egress (the iOS mirror of Android's
    // PeripheralGattServer.notifyFragment path, PR #120/#121). Lets iOS reply to a
    // peer that connected to US as central — so we hold no `CBPeripheral` for it —
    // by pushing a notification over the link IT opened, instead of trying to
    // reverse-connect as central (which iOS backgrounding routinely blocks). Absent
    // this, iOS can only send over a link it opened, so iOS→Android stalls whenever
    // Android is central / iOS is peripheral.
    //
    // `subscribedCentralsById` is guarded by `notifyLock` so the fragment drain
    // (fragmentQueue) can test notify-reachability while CoreBluetooth's peripheral
    // delegates (main queue) mutate it. The `peripheralManager.updateValue` call
    // stays main-queue-only, because CBPeripheralManager must be driven from its
    // delegate queue (init'd with `queue: nil`, so main), and the drain enqueues into
    // `notifyFragments` and hands the send to the main-queue pump.
    private let notifyLock = NSLock()
    private var subscribedCentralsById: [UUID: CBCentral] = [:]
    /// When each subscribed central last subscribed or wrote to our server.
    /// Guarded by `notifyLock` with the map above. A subscription counts as a
    /// live link in `otherLiveLinks` only while this is recent
    /// (`PeerLinkResolution.subscriptionIsLive`).
    private var centralLastHeardAt: [UUID: Date] = [:]
    private var lastMeshAdvertisement: MeshAdvertisementData?

    // Logging & monitoring
    private let logThrottler = LogThrottler()
    private var discoveryLogTimestamps: [UUID: Date] = [:]
    private var scanStateMonitor: DispatchSourceTimer?
    private var lastDiscoveryDate: Date?
    private var scanStartDate: Date?
    
    // Adaptive scan state
    /// Timestamps of recent peripheral discoveries for density estimation
    private var recentDiscoveryTimestamps: [Date] = []
    /// Last connection attempt timestamps per peripheral for rate limiting
    private var peripheralConnectionAttempts: [UUID: Date] = [:]
    /// Global connection attempts in the last minute for rate limiting
    private var globalConnectionAttempts: [Date] = []
    /// Current estimated visible peer count
    private var estimatedVisiblePeerCount: Int = 0
    /// Last time each mesh candidate (a peripheral the discovery gate admitted) was seen
    private var recentMeshCandidates: [String: Date] = [:]
    /// Mesh peers in range, for the dense-mesh filters. `estimatedVisiblePeerCount`
    /// counts every discovery in range and stays the measure of how busy the
    /// air is for probing unknown peripherals; it is not a count of mesh peers.
    /// Floored by the mesh adverts decoded in the last `MESH_OBSERVATION_TTL`
    /// (two minutes), so a crowded mesh that went quiet for a moment still
    /// reads as crowded.
    private var estimatedMeshPeerCount: Int = 0
    /// Last time we updated the peer count estimate
    private var lastPeerCountUpdate: Date?
    private let SCAN_HEARTBEAT_INTERVAL: TimeInterval = 10.0
    private let SCAN_RESTART_INTERVAL: TimeInterval = 30.0
    /// Force a complete BLE stack refresh periodically even when things seem healthy
    private let FORCED_BLE_REFRESH_INTERVAL: TimeInterval = 120.0
    private var lastForcedBleRefresh: Date?
    /// The process's one pair of Bluetooth managers, made on the first start
    /// and never released (see `startUnsafe`). Main only.
    private static var sharedCentralManager: CBCentralManager?
    private static var sharedPeripheralManager: CBPeripheralManager?
    /// The instance whose start took the managers' delegates, by identity:
    /// an `ObjectIdentifier` still compares in `deinit`, where a weak
    /// reference to `self` (the managers' delegate) already reads nil.
    /// Main only.
    private static var managerOwner: ObjectIdentifier?
    private static weak var activeInstance: BleManager?
    private var connectionMonitor: DispatchSourceTimer?
    private var connectionAttemptTimestamps: [UUID: Date] = [:]
    private var connectionRetryCount: [UUID: Int] = [:]
    private let CONNECTION_MONITOR_INTERVAL: TimeInterval = 5.0
    private let MIN_RECONNECT_INTERVAL: TimeInterval = 5.0
    /// How long a central that subscribed has to write its hello before this
    /// peripheral dials it back to read its identity. Every shipped central
    /// writes the hello one round trip after its subscription is
    /// acknowledged, so the wait is spent only on a central with no hello.
    /// Without it the dial-back raced every hello: a futile ten-second dial
    /// to an Android phone's rotated address, and a dial to a browser that
    /// found no service and cancelled the connection the browser was using.
    private let HELLO_WAIT_BEFORE_DIAL_BACK: TimeInterval = 2.0
    /// How long a peer whose last link was a central subscribed to this
    /// peripheral stays a neighbour after that central goes. The central
    /// re-subscribes when it reconnects, so a short drop is not a loss.
    /// Android's `PEER_LOST_GRACE_MS` for the same case.
    private let CENTRAL_LOST_GRACE: TimeInterval = 15.0
    private let MAX_RECONNECT_INTERVAL: TimeInterval = 60.0
    private let MAX_CONNECTION_RETRIES = 5
    /// Whether the app is in the background, where iOS runs only a scan
    /// that names a service (`BleScanPolicy`). Main only; kept current by
    /// `appStateObservers` from `start` to `stop`.
    private var isInBackground = false
    private var appStateObservers: [NSObjectProtocol] = []
    private let MINIMUM_RSSI_TO_CONNECT: Int16 = -90
    /// Cooldown between provisional bootstrap attempts for unknown peripherals
    private let UNKNOWN_BOOTSTRAP_RATE_LIMIT: TimeInterval = 12.0
    /// Minimum RSSI for provisional bootstrap when advertisement keys are present
    private let UNKNOWN_BOOTSTRAP_MIN_RSSI: Int16 = -75
    /// Stricter RSSI threshold when expected advertisement keys are missing
    private let UNKNOWN_BOOTSTRAP_MIN_RSSI_WITH_MISSING_KEYS: Int16 = -68
    /// Max provisional unknown bootstrap attempts per minute
    private let MAX_UNKNOWN_BOOTSTRAP_ATTEMPTS_PER_MINUTE = 4
    /// Proactive scan refresh interval even when discoveries are occurring
    private let PROACTIVE_SCAN_REFRESH_INTERVAL: TimeInterval = 60.0
    private var lastProactiveScanRefresh: Date?
    /// Tracks recently seen advertisement hashes to avoid duplicate processing
    private var recentAdvertisementHashes: [UUID: (hash: Int, timestamp: Date)] = [:]
    /// When each peripheral last fed a reading to the core; main thread only.
    private var lastRssiFeedAt: [UUID: Date] = [:]
    /// Initial aggressive discovery phase duration - more frequent scanning initially
    private let AGGRESSIVE_DISCOVERY_PHASE: TimeInterval = 30.0
    /// Tracks when aggressive discovery phase started
    private var aggressiveDiscoveryStarted: Date?
    /// Negative cache: devices verified via GATT as non-mesh (identifier -> timestamp)
    private var verifiedNonMeshDevices: [UUID: Date] = [:]

    /// Centrals whose hello was verified, with the peer it proved. Their
    /// mapping belongs to a link that is up, so no other hello rebinds it; any
    /// other mapping without a live dial of ours behind it is left from a link
    /// that has ended (`PeerLinkResolution.resolveHello`). An entry ends when
    /// the central unsubscribes, or when its peer is reported lost: a peer
    /// whose app is killed never unsubscribes. Main only.
    private var helloBoundCentrals: [UUID: String] = [:]

    /// Centrals waiting to be dialled back for their identity
    /// (`readIdentityAgain`), so a repeated hello queues one dial. Main only.
    private var identityRereads: [UUID: IdentityQuestion] = [:]

    /// A refused hello asked who is at an identifier, at `askedAt`.
    private struct IdentityQuestion {
        static let attempts = 3
        static let lifetime: TimeInterval = 120

        let askedAt: Date
        var attemptsLeft = attempts
    }

    /// When each identifier was last asked for its identity again. Main only.
    private var identityReadAgainAt: [UUID: Date] = [:]

    /// Links of ours running the handshake a second time (`handshakeAgain`).
    /// Their peer stands as proved until it completes. Main only.
    private var rehandshaking: Set<UUID> = []

    /// The instance each of those was talking to when it began. Main only.
    private var rehandshakingFrom: [UUID: CBService] = [:]

    /// Which second handshake each of those is, for its deadline. Main only.
    private var rehandshakeRuns: [UUID: UUID] = [:]

    /// How long a second handshake may take, well past a slow one. A step
    /// CoreBluetooth never answers would otherwise leave the link asking.
    private let SECOND_HANDSHAKE_DEADLINE: TimeInterval = 20
    /// Rate limiter for provisional unknown bootstrap attempts
    private var unknownBootstrapAttempts: [UUID: Date] = [:]
    private let NON_MESH_CACHE_TTL: TimeInterval = 300.0 // 5 minutes

    /// Gates the CBCentralManager state-restoration reconnect fan-out on a
    /// persisted per-peripheral last-seen timestamp. Without this, the OS
    /// keeps servicing connect requests to peripheral UUIDs whose owners are
    /// long gone (e.g. every `node relay.js` restart produces a fresh
    /// peripheral UUID), and only an app reinstall clears the queue.
    ///
    /// Every `recordSeen` call site must classify what it observed. Only an
    /// advertisement received in the scan callback may move the age-out cutoff
    /// forward; link traffic and rehydrated connections refresh their own
    /// record and leave it alone. Getting that wrong is invisible without a
    /// system termination, so the call sites are pinned by a source guard in
    /// the uniffi crate. See PeripheralRestorationAgeOutPolicy.swift for the
    /// full contract.
    private let peripheralRestorationPolicy = PeripheralRestorationAgeOutPolicy(
        store: UserDefaultsPeripheralRestorationStore()
    )

    /// Peripherals iOS handed back through `willRestoreState`, held until the
    /// central reports `.poweredOn`.
    ///
    /// `willRestoreState` is delivered BEFORE `centralManagerDidUpdateState`,
    /// and CoreBluetooth discards a command issued while the central is not
    /// `.poweredOn`: it logs "API MISUSE" and no delegate callback ever
    /// arrives. Both halves of the restoration decision are commands —
    /// `connect`/`discoverServices` for the fresh peripherals,
    /// `cancelPeripheralConnection` for the stale ones — and the cancel is the
    /// only thing that clears the OS-side connect request, so issuing it there
    /// would leave the queue intact while the logs still read as if the
    /// age-out had run.
    ///
    /// Deciding at apply time rather than at capture time also keeps
    /// `peripheral.state` present-tense, which is the whole basis of the
    /// connected short-circuit in PeripheralRestorationAgeOutPolicy.
    private var pendingRestoredPeripherals: [UUID: CBPeripheral] = [:]

    // MARK: - Thread helpers
    @inline(__always)
    private func performOnMain<T>(_ work: () throws -> T) rethrows -> T {
        if Thread.isMainThread {
            return try work()
        }
        return try DispatchQueue.main.sync(execute: work)
    }

    /// Asserts the caller owns `fragmentQueue`, the mutation contract for the
    /// two fragment stores.
    ///
    /// DEBUG-only on purpose. `dispatchPrecondition` traps, and this fix exists
    /// to remove hangs — shipping a brand-new crash vector to production to
    /// police an internal invariant trades one incident class for a worse one.
    /// Android's mirror (`mainThreadCheck`) fails fast in release because a
    /// Kotlin `check()` throws where a trap does not.
    @inline(__always)
    private func assertOnFragmentQueue() {
        #if DEBUG
        dispatchPrecondition(condition: .onQueue(fragmentQueue))
        #endif
    }

    /// Runs `work` off the main thread, on the queue that owns this transport's
    /// protocol calls.
    ///
    /// EVERY call into `protocolInstance` must go through here or already be
    /// running on `fragmentQueue`. The one exception is `verifySignature`,
    /// which takes no lock in the core (it is a static Ed25519 check).
    ///
    /// The reason is the whole of OFF-2123: the UniFFI layer serialises the
    /// entire protocol behind one `Mutex<CoreProtocol>`, and the BLE inbound
    /// path holds it across MLS decrypt, secure-storage callbacks (Keychain,
    /// on whichever thread called in) and ACK sends. A CoreBluetooth delegate
    /// is a main-queue callback — `CBCentralManager`/`CBPeripheralManager` are
    /// both initialised with `queue: nil` — so any FFI call made directly from
    /// one parks the main thread on that mutex for as long as the holder needs.
    ///
    /// Reusing `fragmentQueue` rather than adding a second queue is deliberate:
    /// one serial queue gives these calls a total order, so a status change
    /// cannot overtake the fragment traffic it relates to.
    @inline(__always)
    private func onProtocolQueue(_ work: @escaping () -> Void) {
        fragmentQueue.async {
            #if DEBUG
            dispatchPrecondition(condition: .notOnQueue(.main))
            #endif
            work()
        }
    }

    // MARK: - Diagnostics
    private static let diagnosticDateFormatter: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter
    }()
    
    private func sanitizeDiagnosticValue(_ value: Any) -> Any {
        switch value {
        case let dict as [String: Any]:
            var sanitized: [String: Any] = [:]
            for (key, nested) in dict {
                sanitized[key] = sanitizeDiagnosticValue(nested)
            }
            return sanitized
        case let dict as [AnyHashable: Any]:
            var sanitized: [String: Any] = [:]
            for (key, nested) in dict {
                sanitized[String(describing: key)] = sanitizeDiagnosticValue(nested)
            }
            return sanitized
        case let dict as NSDictionary:
            var sanitized: [String: Any] = [:]
            dict.forEach { key, nested in
                sanitized[String(describing: key)] = sanitizeDiagnosticValue(nested)
            }
            return sanitized
        case let array as [Any]:
            return array.map { sanitizeDiagnosticValue($0) }
        case let array as NSArray:
            return array.map { sanitizeDiagnosticValue($0) }
        case let number as NSNumber:
            if CFNumberIsFloatType(number) {
                let doubleValue = number.doubleValue
                if !doubleValue.isFinite {
                    return String(describing: doubleValue)
                }
            }
            return number
        case let double as Double:
            return double.isFinite ? double : String(describing: double)
        case let float as Float:
            return float.isFinite ? float : String(describing: float)
        case let int as Int:
            return int
        case let int32 as Int32:
            return int32
        case let int64 as Int64:
            return int64
        case let uint as UInt:
            return uint
        case let string as String:
            return string
        case let bool as Bool:
            return bool
        case let uuid as UUID:
            return uuid.uuidString
        case let cbUuid as CBUUID:
            return cbUuid.uuidString
        case let date as Date:
            return BleManager.diagnosticDateFormatter.string(from: date)
        case let data as Data:
            return data.base64EncodedString()
        case let error as NSError:
            return [
                "domain": error.domain,
                "code": error.code,
                "userInfo": sanitizeDiagnosticValue(error.userInfo)
            ]
        case is NSNull:
            return NSNull()
        default:
            return String(describing: value)
        }
    }
    
    private func emitDiagnostic(_ level: String, _ message: String, context: [String: Any] = [:]) {
        let sanitizedContext = sanitizeDiagnosticValue(context) as? [String: Any] ?? [:]
        delegate?.transportManager(self, didEmitDiagnostic: level, message: message, context: sanitizedContext)
    }
    
    // MARK: - Initialization
    
    /// - Parameter hidden: whether this device starts out not discoverable
    ///   (`setHidden`). Taken here rather than by a call after construction,
    ///   which would hop to the main queue and could land behind a `start()`.
    public init(protocol protocolInstance: OfflineProtocol, deviceId: String, appId: String, hidden: Bool = false) {
        self.protocolInstance = protocolInstance
        self.advertisingHidden = hidden
        self.deviceId = deviceId
        self.appTag = BleAppTag.compute(appId: appId)
        self.meshController = MeshController(selfId: deviceId)
        super.init()
        meshController.markPeerActive(deviceId)
        refreshSelfMetrics()
    }
    
    deinit {
        stop()
    }
    
    // MARK: - TransportManager Implementation
    
    public func isAvailable() -> Bool {
        // BLE is available on all iOS devices (iPhone 4S+, iPad 3+)
        return true
    }
    
    public func start() throws {
        try performOnMain {
            try self.startUnsafe()
        }
    }
    
    private func startUnsafe() throws {
        guard state != .running else {
            throw TransportError.alreadyRunning
        }
        
        guard isAvailable() else {
            throw TransportError.notAvailable("BLE not available on this device")
        }
        
        // Check authorization status on iOS 13.1+
        if #available(iOS 13.1, *) {
            let centralAuth = CBCentralManager.authorization
            let peripheralAuth = CBPeripheralManager.authorization
            
            print("[BleManager] 🔐 Checking Bluetooth permissions:")
            print("[BleManager]   Central authorization: \(centralAuth.rawValue)")
            print("[BleManager]   Peripheral authorization: \(peripheralAuth.rawValue)")
            
            emitDiagnostic("info", "Checking Bluetooth permissions", context: [
                "centralAuth": centralAuth.rawValue,
                "peripheralAuth": peripheralAuth.rawValue
            ])
            
            // If already denied, inform the user immediately
            if centralAuth == .denied || peripheralAuth == .denied {
                let msg = "Bluetooth permission was denied. Please enable Bluetooth access in Settings > \(Bundle.main.displayName ?? "App") > Bluetooth"
                print("[BleManager] ❌ \(msg)")
                emitDiagnostic("error", msg, context: [
                    "centralAuth": centralAuth.rawValue,
                    "peripheralAuth": peripheralAuth.rawValue
                ])
            } else if centralAuth == .restricted || peripheralAuth == .restricted {
                let msg = "Bluetooth permission is restricted by device management or parental controls"
                print("[BleManager] ⚠️ \(msg)")
                emitDiagnostic("error", msg, context: [
                    "centralAuth": centralAuth.rawValue,
                    "peripheralAuth": peripheralAuth.rawValue
                ])
            } else if centralAuth == .notDetermined || peripheralAuth == .notDetermined {
                print("[BleManager] 🔔 Bluetooth permission will be requested")
                emitDiagnostic("info", "Bluetooth permission will be requested")
            } else {
                print("[BleManager] ✅ Bluetooth permissions already granted")
                emitDiagnostic("info", "Bluetooth permissions already granted")
            }
        }
        
        print("[BleManager] 🚀 Starting BLE transport for device: \(deviceId)")
        emitDiagnostic("info", "Starting BLE transport", context: ["deviceId": deviceId])
        updateState(.starting)
        transportStartAt = Date()
        
        // One pair of managers for the process, made on the first start and
        // reused by every later one, by this instance or the next. A manager
        // made under a restore identifier whose previous manager's session is
        // still alive reports `.unsupported` for good (BleScanPolicy), and
        // `bluetoothd` keeps a released manager's session for about 15
        // seconds. The bridges release their BleManager on stop and make a new
        // one on the next start, so a stop then start, an engine rebuilt, or a
        // second start while the first is still `.starting` made exactly that
        // pair. A reused manager delivers no state change, so its state is
        // replayed through the delegate, which starts the transport as it
        // would on power-on.
        //
        // One running BleManager per process, as the restore identifiers
        // allow no more, and enforced: a predecessor still running (a React
        // Native reload starts the new module before the old one is freed)
        // stops with its own teardown before this one takes the managers, so
        // its late stop cannot end this one's scan or advertising.
        if let previous = Self.activeInstance, previous !== self {
            previous.stopUnsafe()
        }
        Self.managerOwner = ObjectIdentifier(self)
        Self.activeInstance = self
        if let central = Self.sharedCentralManager, let peripheral = Self.sharedPeripheralManager {
            centralManager = central
            peripheralManager = peripheral
            central.delegate = self
            peripheral.delegate = self
            observeAppState()
            print("[BleManager] ♻️ Reusing the Bluetooth managers")
            emitDiagnostic("info", "Reusing the Bluetooth managers", context: [
                "centralState": central.state.rawValue,
                "peripheralState": peripheral.state.rawValue
            ])
            centralManagerDidUpdateState(central)
            peripheralManagerDidUpdateState(peripheral)
            return
        }

        // Initialize Central Manager (for scanning) with state restoration support.
        // The restore identifier allows iOS to relaunch the app and restore BLE
        // connections after the app has been terminated by the OS.
        print("[BleManager] 📱 Initializing Central Manager...")
        centralManager = CBCentralManager(
            delegate: self,
            queue: nil,
            options: [
                CBCentralManagerOptionShowPowerAlertKey: true,
                CBCentralManagerOptionRestoreIdentifierKey: "com.offlineprotocol.central"
            ]
        )
        
        // Initialize Peripheral Manager (for advertising) with state restoration.
        print("[BleManager] 📡 Initializing Peripheral Manager...")
        peripheralManager = CBPeripheralManager(
            delegate: self,
            queue: nil,
            options: [
                CBPeripheralManagerOptionShowPowerAlertKey: true,
                CBPeripheralManagerOptionRestoreIdentifierKey: "com.offlineprotocol.peripheral"
            ]
        )
        Self.sharedCentralManager = centralManager
        Self.sharedPeripheralManager = peripheralManager
        
        observeAppState()

        print("[BleManager] ⏳ Waiting for Bluetooth to power on and permissions to be granted...")
        emitDiagnostic("info", "Waiting for Bluetooth to power on and permissions")
        // Note: Actual start happens in delegate callbacks when ready
    }
    
    public func stop() {
        performOnMain {
            self.stopUnsafe()
        }
    }
    
    private func stopUnsafe() {
        // `.unavailable` too: the managers are still alive with Bluetooth off,
        // and returning early here would let the next power-on move a stopped
        // transport back to `.running` and report BLE available to the core.
        guard state == .running || state == .starting || state == .unavailable else {
            return
        }
        
        updateState(.stopping)

        // Only the owner commands the shared managers. One that is not lets
        // go of its references first, so the bookkeeping below touches
        // nothing of the owner's (see `managerOwner`).
        let owns = Self.managerOwner == ObjectIdentifier(self)
        if !owns {
            centralManager = nil
            peripheralManager = nil
        }
        
        // Stop scanning
        stopScanning(reason: "stop")
        
        // Stop advertising
        stopAdvertising()
        
        // The process keeps the managers (see `startUnsafe`), so this does
        // what releasing them used to. Every connect is cancelled, pending
        // ones and restored ones included, or one completes later into a
        // stopped transport, holds a slot on the peer, and can relaunch the
        // app under state restoration. The service is unpublished, or a peer
        // still linked keeps reading this device's identity and writing into
        // a transport that never answers.
        if owns {
            var dialled: [UUID: CBPeripheral] = [:]
            for peripheral in connections.allPeripherals() { dialled[peripheral.identifier] = peripheral }
            for (id, peripheral) in discoveredPeripherals { dialled[id] = peripheral }
            for (id, peripheral) in pendingRestoredPeripherals { dialled[id] = peripheral }
            for peripheral in dialled.values {
                centralManager?.cancelPeripheralConnection(peripheral)
            }
            peripheralManager?.removeAllServices()
        }
        clearLinkState()
        // Here, not in `clearLinkState()`: that also runs on every radio
        // loss, after which the transport carries on and its scan must still
        // follow the app's state.
        stopObservingAppState()
        pendingAdvertiseRestart?.cancel()
        pendingAdvertiseRestart = nil
        lastAdvertiseRestartAt = nil
        transportStartAt = nil
        lastProactiveScanRefresh = nil
        lastForcedBleRefresh = nil
        aggressiveDiscoveryStarted = nil

        // The process keeps the managers for the next start (see
        // `startUnsafe`); this instance lets go of them. Detached, so that a
        // Bluetooth power change cannot start a stopped transport (the
        // power-on handlers scan and advertise whatever the state).
        if owns {
            centralManager?.delegate = nil
            peripheralManager?.delegate = nil
            Self.managerOwner = nil
        }
        centralManager = nil
        peripheralManager = nil
        
        centralReady = false
        peripheralReady = false
        isGattServiceReady = false
        pendingAdvertiseAfterServiceReady = false
        
        updateState(.stopped)
        emitDiagnostic("info", "BLE transport stopped")
    }
    
    /// Bluetooth powered off or reset: report every identified peer lost, then
    /// drop the link state. No disconnect callback arrives for these links.
    /// `bleStatusChanged(false)` also ends the core's Bluetooth peers, and the
    /// core reports each peer lost once whichever of the two reaches it first,
    /// so the per-peer reports here are not doubled. Peers that do come back
    /// are announced again on the verified path. Not folded into `clearLinkState()`: `stop()`
    /// reaches that from `deinit`, where `notifyBlePeerLost`'s `[weak self]`
    /// capture is a hard abort. The second manager's callback finds the
    /// registry already empty, so each peer is reported once.
    private func dropLinksAfterRadioLoss() {
        for deviceId in Set(connections.allPeripheralDeviceIds()) {
            notifyBlePeerLost(deviceId: deviceId)
        }
        clearLinkState()
    }

    /// Drops every piece of per-link state: connections, fragments, GATT
    /// subscribers, bootstrap and service-instance bookkeeping. Used by
    /// `stop()` and when the radio powers off, because CoreBluetooth then
    /// invalidates every connection and published service without delivering
    /// disconnect callbacks; stale entries would keep routing sends into dead
    /// links after Bluetooth comes back.
    private func clearLinkState() {
        connections.reset()
        // The handshake state too. `didDisconnectPeripheral` normally clears
        // it per link; without that callback a peer returning under the same
        // identifier hits the `announcedPeripherals` guard, skips the identity
        // reads and is never announced again.
        advertisedDeviceIds.removeAll()
        verifiedPeerAddresses.removeAll()
        announcedPeripherals.removeAll()
        helloWritten.removeAll()
        helloBoundCentrals.removeAll()
        identityRereads.removeAll()
        identityReadAgainAt.removeAll()
        askedAfter.removeAll()
        provedAt.removeAll()
        rehandshaking.removeAll()
        rehandshakingFrom.removeAll()
        rehandshakeRuns.removeAll()
        // The mesh counts the same links; without this it stays full.
        meshController.registerAllDisconnected()
        discoveredPeripherals.removeAll()
        lastAdvertisedAt.removeAll()
        peripheralRSSI.removeAll()
        inboundFragments.clear()
        outboundFragments.clear()
        notifyFragments.clear()
        // Then chase the clear on the owning queue. The clears above are
        // immediate (nothing here waits on `fragmentQueue`), but a fragment
        // block dispatched just before this point still runs AFTER them and
        // would repopulate a store that nothing sweeps once we are stopped.
        // `fragmentQueue` is serial and FIFO, so this drops exactly the
        // in-flight backlog and nothing enqueued later.
        //
        // Binds the stores to locals instead of capturing `self`: `stop()` is
        // reachable from `deinit`, and a `[weak self]` capture list is
        // evaluated when the closure is CREATED — forming a weak reference to
        // a deallocating object is a hard abort (see BRIDGE_MAINTENANCE.md).
        let inbound = inboundFragments
        let outbound = outboundFragments
        let notify = notifyFragments
        fragmentQueue.async {
            inbound.clear()
            outbound.clear()
            notify.clear()
        }
        lastSeenMeshAdvertisements.removeAll()
        unknownBootstrapAttempts.removeAll()
        verifiedNonMeshDevices.removeAll()
        recentAdvertisementHashes.removeAll()
        recentMeshCandidates.removeAll()
        estimatedMeshPeerCount = 0
        notifyLock.lock()
        subscribedCentralsById.removeAll()
        centralLastHeardAt.removeAll()
        notifyLock.unlock()
        connectTimeoutTokens.removeAll()
        writeStallPolicy.reset()

        pendingRestoredPeripherals = [:]

        for deadline in serviceInstanceDeadlines.values { deadline.cancel() }
        serviceInstanceDeadlines.removeAll()
        for report in centralLostReports.values { report.cancel() }
        centralLostReports.removeAll()
        serviceInstanceProbes.removeAll()
        serviceInstanceLock.lock()
        serviceInstanceBindings.removeAll()
        serviceInstanceLock.unlock()
    }
    
    public func pause() {
        performOnMain {
            self.pauseUnsafe()
        }
    }
    
    private func pauseUnsafe() {
        // For iOS background mode — stop scanning but keep connections alive.
        // Fragment sending remains event-driven via the Rust callback and
        // CoreBluetooth delegate methods, which iOS delivers even in background.
        stopScanning(reason: "pause")
    }
    
    public func resume() {
        performOnMain {
            self.resumeUnsafe()
        }
    }
    
    private func resumeUnsafe() {
        // Resume from background — restart scanning.
        // Fragment sending is event-driven and does not need restart.
        if state == .running {
            startScanning(reason: "resume")
            // Drain any fragments that accumulated while backgrounded
            drainAndSendFragments()
        }
    }
    
    // MARK: - Private Methods
    
    private func updateState(_ newState: TransportState) {
        state = newState
        delegate?.transportManager(self, didChangeState: newState)
    }
    
    private func startScanning(reason: String = "manual") {
        guard let central = centralManager else {
            if logThrottler.shouldLog(key: "scan_missing_central") {
                print("[BleManager] Cannot start scanning – central manager not initialized")
            }
            return
        }
        
        guard central.state == .poweredOn else {
            if logThrottler.shouldLog(key: "scan_not_powered") {
                print("[BleManager] Skipping scan start – central state: \(central.state.rawValue)")
                emitDiagnostic("info", "Scan start skipped", context: ["state": central.state.rawValue, "reason": reason])
            }
            return
        }
        
        guard !isScanning else {
            if logThrottler.shouldLog(key: "scan_already_running") {
                print("[BleManager] Scan already running (reason: \(reason))")
            }
            return
        }

        // Filterless in the foreground, where the discovery callback filters
        // instead (an Android stack that puts the service in its scan response
        // only is still seen); the mesh service in the background, where a
        // filterless scan delivers nothing (BleScanPolicy). In the background
        // such a stack is missed: the SDK's own Android advertiser puts the
        // service in its primary packet.
        central.scanForPeripherals(
            withServices: BleScanPolicy.services(SERVICE_UUID, inBackground: isInBackground),
            options: [CBCentralManagerScanOptionAllowDuplicatesKey: true]
        )
        isScanning = true
        let now = Date()
        scanStartDate = now
        lastDiscoveryDate = scanStartDate
        lastProactiveScanRefresh = now
        // Start aggressive discovery phase for initial faster connection
        if aggressiveDiscoveryStarted == nil {
            aggressiveDiscoveryStarted = now
            print("[BleManager] Starting aggressive discovery phase (\(AGGRESSIVE_DISCOVERY_PHASE)s)")
            emitDiagnostic("info", "Starting aggressive discovery phase", context: [
                "duration": AGGRESSIVE_DISCOVERY_PHASE
            ])
        }
        startScanMonitor()
        if logThrottler.shouldLog(key: "scan_started") {
            let context: [String: Any] = [
                "reason": reason,
                "allowDuplicates": true
            ]
            print("[BleManager] Started scanning (reason: \(reason))")
            emitDiagnostic("info", "Started BLE scanning", context: context)
        }
        startConnectionMonitor()

        // Rehydrate previously connected peripherals to avoid waiting for advertisements
        let retainedPeripherals = central.retrieveConnectedPeripherals(withServices: [SERVICE_UUID])
        let retainedAt = Date()
        for peripheral in retainedPeripherals {
            discoveredPeripherals[peripheral.identifier] = peripheral
            // These are live links the system already holds, so they are a
            // sighting even though no `didConnect` will fire for them: the
            // attempt below short-circuits on an already-connected peripheral.
            // Without this the restoration map would never learn about a peer
            // we picked up this way. `.linkActivity` for the same reason as
            // `didConnect`: the system holding a link says nothing about
            // whether this app was scanning.
            peripheralRestorationPolicy.recordSeen(uuid: peripheral.identifier, at: retainedAt, source: .linkActivity)
            attemptConnection(to: peripheral, reason: "retrieve_connected")
        }
    }
    
    private func stopScanning(reason: String = "manual") {
        guard isScanning else { return }
        centralManager?.stopScan()
        isScanning = false
        stopScanMonitor()
        stopConnectionMonitor()
        scanStartDate = nil
        lastDiscoveryDate = nil
        connectionAttemptTimestamps.removeAll()
        connectionRetryCount.removeAll()
        if logThrottler.shouldLog(key: "scan_stopped") {
            print("[BleManager] Stopped scanning (reason: \(reason))")
        }
        emitDiagnostic("info", "Stopped BLE scanning", context: ["reason": reason])
    }
    
    private func startScanMonitor() {
        guard scanStateMonitor == nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.main)
        timer.schedule(deadline: .now() + SCAN_HEARTBEAT_INTERVAL, repeating: SCAN_HEARTBEAT_INTERVAL)
        timer.setEventHandler { [weak self] in
            guard let self = self else { return }
            guard self.isScanning else { return }
            // Every branch below restarts or refreshes a scan that iOS is
            // keeping quiet on purpose in the background (BleScanPolicy).
            guard BleScanPolicy.mayRestartQuietScan(inBackground: self.isInBackground) else { return }
            let now = Date()
            let lastActivity = self.lastDiscoveryDate ?? self.scanStartDate ?? now
            let idleDuration = now.timeIntervalSince(lastActivity)
            
            // Check for inactivity-based restart
            if idleDuration >= self.SCAN_RESTART_INTERVAL {
                if self.logThrottler.shouldLog(key: "scan_watchdog", interval: self.SCAN_RESTART_INTERVAL) {
                    print("[BleManager] Restarting scan after \(Int(idleDuration))s of inactivity")
                    self.emitDiagnostic("warning", "Restarting BLE scan due to inactivity", context: ["idle_seconds": Int(idleDuration)])
                }
                self.restartScanningDueToInactivity()
                return
            }
            
            // Proactive scan refresh even when discoveries are occurring
            // This ensures we don't miss devices due to BLE stack issues
            let lastRefresh = self.lastProactiveScanRefresh ?? self.scanStartDate ?? now
            if now.timeIntervalSince(lastRefresh) >= self.PROACTIVE_SCAN_REFRESH_INTERVAL {
                if self.logThrottler.shouldLog(key: "proactive_scan_refresh", interval: self.PROACTIVE_SCAN_REFRESH_INTERVAL) {
                    print("[BleManager] Proactively refreshing BLE scan")
                    self.emitDiagnostic("info", "Proactive scan refresh")
                }
                self.lastProactiveScanRefresh = now
                self.restartScanningDueToInactivity()
            }
            
            // Forced complete BLE refresh - more aggressive than proactive refresh
            // This helps recover from edge cases where the BLE stack becomes stuck
            let lastForced = self.lastForcedBleRefresh ?? self.transportStartAt ?? now
            if now.timeIntervalSince(lastForced) >= self.FORCED_BLE_REFRESH_INTERVAL {
                self.lastForcedBleRefresh = now
                if self.logThrottler.shouldLog(key: "forced_ble_refresh", interval: self.FORCED_BLE_REFRESH_INTERVAL) {
                    print("[BleManager] Performing forced BLE refresh for reliability")
                    self.emitDiagnostic("info", "Forced BLE refresh for reliability", context: [
                        "connectedPeers": self.connections.connectedPeripheralCount(),
                        "discoveredPeers": self.discoveredPeripherals.count
                    ])
                }
                // Stop and restart both scanning and advertising
                self.stopScanning(reason: "forced_refresh")
                self.refreshAdvertising(reason: "forced_refresh")
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
                    self?.startScanning(reason: "forced_refresh")
                }
            }
            
            // After aggressive phase ends, do a targeted scan with service UUID filter
            // This can help discover Android devices that might have been missed
            if let started = self.aggressiveDiscoveryStarted,
               now.timeIntervalSince(started) >= self.AGGRESSIVE_DISCOVERY_PHASE,
               now.timeIntervalSince(started) < self.AGGRESSIVE_DISCOVERY_PHASE + self.SCAN_HEARTBEAT_INTERVAL {
                print("[BleManager] Aggressive phase ended, performing targeted service scan")
                self.emitDiagnostic("info", "Aggressive phase ended, performing targeted service scan", context: [
                    "discoveredPeers": self.discoveredPeripherals.count,
                    "connectedPeers": self.connections.connectedPeripheralCount()
                ])
                // Brief targeted scan with service UUID
                self.performTargetedServiceScan()
            }
        }
        timer.resume()
        scanStateMonitor = timer
    }
    
    private func stopScanMonitor() {
        scanStateMonitor?.cancel()
        scanStateMonitor = nil
    }
    
    private func restartScanningDueToInactivity() {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            // Restart scan only if still marked as scanning
            guard self.isScanning else { return }
            self.centralManager?.stopScan()
            self.isScanning = false
            // A restart only. This used to escalate, after three, to
            // replacing the CBCentralManager, and a second manager under
            // the same restore identifier reports `.unsupported` for good
            // (BleScanPolicy). It also invalidated every CBPeripheral, so
            // each link this device had dialled went with it.
            self.startScanning(reason: "watchdog")
        }
    }
    
    /// Performs a brief targeted scan with service UUID filter.
    /// This helps discover Android devices that might not advertise our service UUID
    /// in the main advertisement packet but include it in scan response.
    private func performTargetedServiceScan() {
        guard let central = centralManager, central.state == .poweredOn else { return }
        guard isScanning else { return }
        
        // Brief stop and restart with service filter
        central.stopScan()
        
        // Scan with service UUID filter for 5 seconds
        central.scanForPeripherals(
            withServices: [SERVICE_UUID],
            options: [CBCentralManagerScanOptionAllowDuplicatesKey: true]
        )
        
        // After 5 seconds, go back to the scan the app state needs
        DispatchQueue.main.asyncAfter(deadline: .now() + 5.0) { [weak self] in
            guard let self = self, self.isScanning else { return }
            self.centralManager?.stopScan()
            self.centralManager?.scanForPeripherals(
                withServices: BleScanPolicy.services(self.SERVICE_UUID, inBackground: self.isInBackground),
                options: [CBCentralManagerScanOptionAllowDuplicatesKey: true]
            )
        }
    }
    
    /// Keeps `isInBackground` current and moves a running scan to the
    /// filter the new state needs (BleScanPolicy). Main only; from
    /// `startUnsafe`.
    private func observeAppState() {
        // A second `start()` while still `.starting` would otherwise leave
        // the first pair registered.
        stopObservingAppState()
        isInBackground = UIApplication.shared.applicationState == .background
        let center = NotificationCenter.default
        appStateObservers = [
            center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
                self?.appStateChanged(inBackground: true)
            },
            center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { [weak self] _ in
                self?.appStateChanged(inBackground: false)
            },
        ]
    }

    /// Main only; from `stopUnsafe` and `observeAppState`.
    private func stopObservingAppState() {
        for observer in appStateObservers { NotificationCenter.default.removeObserver(observer) }
        appStateObservers.removeAll()
    }

    /// A scan started under the other state keeps that state's filter, so
    /// it is started again. Restarting resets the watchdog's clock too, so a
    /// return to the foreground does not read the background's silence as a
    /// stall. Main only.
    private func appStateChanged(inBackground: Bool) {
        guard isInBackground != inBackground else { return }
        isInBackground = inBackground
        emitDiagnostic("info", "BLE scan follows app state", context: [
            "background": inBackground,
            "scanning": isScanning
        ])
        // The monitor skips every refresh in the background, so the forced
        // refresh's clock is stale on return and would fire on the next tick:
        // a second restart and an advertising gap on every foregrounding.
        if !inBackground { lastForcedBleRefresh = Date() }
        guard isScanning else { return }
        centralManager?.stopScan()
        isScanning = false
        startScanning(reason: inBackground ? "app_background" : "app_foreground")
    }

    private func markDiscoveryEvent() {
        lastDiscoveryDate = Date()
    }
    
    private func startConnectionMonitor() {
        guard connectionMonitor == nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.main)
        timer.schedule(deadline: .now() + CONNECTION_MONITOR_INTERVAL, repeating: CONNECTION_MONITOR_INTERVAL)
        timer.setEventHandler { [weak self] in
            guard let self = self else { return }
            let now = Date()
            for peripheral in self.discoveredPeripherals.values {
                guard self.connections.connectedPeripheral(for: peripheral.identifier) == nil else { continue }
                // Not every peripheral it ever saw: one never identified that
                // stopped advertising is an address a peer has left, and a
                // pending connect to it only crowds out the one to where the
                // peer went (`PeerLinkResolution`).
                let identified = self.connections.hasAnyDevice(for: peripheral.identifier)
                guard PeerLinkResolution.monitorShouldRedial(
                    identified: identified,
                    lastAdvertisedAt: self.lastAdvertisedAt[peripheral.identifier],
                    now: now
                ) else {
                    // Past the window it is never read again unless the
                    // peripheral advertises anew (which sets it afresh), so
                    // drop it: one entry per rotated address otherwise
                    // accumulated for the life of the process.
                    self.lastAdvertisedAt.removeValue(forKey: peripheral.identifier)
                    continue
                }
                self.attemptConnection(to: peripheral, reason: "monitor")
            }
            let pendingKeys: [UUID] = self.inboundFragments.pendingIds()
            for centralId in pendingKeys {
                if self.connections.centralDeviceId(for: centralId) == nil && self.connections.peripheralDeviceId(for: centralId) == nil {
                    // Ensure we periodically try to resolve device IDs for pending fragments
                    if let last = self.connectionAttemptTimestamps[centralId], now.timeIntervalSince(last) < self.MIN_RECONNECT_INTERVAL {
                        continue
                    }
                    self.connectionAttemptTimestamps[centralId] = now
                    self.ensureDeviceId(for: centralId)
                }
            }
        }
        timer.resume()
        connectionMonitor = timer
    }
    
    private func stopConnectionMonitor() {
        connectionMonitor?.cancel()
        connectionMonitor = nil
    }
    
    private func attemptConnection(to peripheral: CBPeripheral, reason: String, rssi: Int16? = nil, desiredRole: MeshController.MeshRole? = nil) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.performConnectionAttempt(to: peripheral, reason: reason, rssi: rssi, desiredRole: desiredRole)
        }
    }

    /// Core connection logic — must be called on the main thread.
    private func performConnectionAttempt(to peripheral: CBPeripheral, reason: String, rssi: Int16? = nil, desiredRole: MeshController.MeshRole? = nil) {
        // Atomic check-and-connect: all checks must pass before proceeding
        // This prevents race conditions when multiple discovery callbacks try to connect

        // 1. Already connected check
        if connections.connectedPeripheral(for: peripheral.identifier) != nil {
            return
        }

        // 1a. Dropped to give the peer's app time to come back. The redial
        // that asks after it comes when the time is over.
        if askedAfter[peripheral.identifier]?.isDialHeld(at: Date()) == true {
            return
        }

        // 1b. A known peer we already hold a link to on another identifier.
        // The Link Layer completes one connection between two devices, so
        // this dial would only time out, and while it is pending it holds
        // the identifier the send path may still fall back to.
        if let deviceId = connections.peripheralDeviceId(for: peripheral.identifier),
           !otherLiveLinks(of: deviceId, excluding: peripheral.identifier).isEmpty {
            return
        }

        // 2. Recent attempt cooldown check
        let now = Date()
        if let lastAttempt = connectionAttemptTimestamps[peripheral.identifier], now.timeIntervalSince(lastAttempt) < MIN_RECONNECT_INTERVAL {
            return
        }

        // 3. RSSI threshold check
        if let effectiveRSSI = rssi ?? peripheralRSSI[peripheral.identifier], effectiveRSSI < MINIMUM_RSSI_TO_CONNECT {
            if logThrottler.shouldLog(key: "rssi_skip_\(peripheral.identifier.uuidString)", interval: 10) {
                emitDiagnostic("debug", "Skipping BLE connect due to weak RSSI", context: [
                    "rssi": effectiveRSSI,
                    "threshold": MINIMUM_RSSI_TO_CONNECT,
                    "reason": reason
                ])
            }
            return
        }

        // 4. Connection capacity check (atomic with the connect call)
        // A peer already subscribed here is counted, and dialling it back adds
        // no device.
        if currentConnectionCount() >= MAX_CONNECTIONS_PER_DEVICE, !isSubscribedCentral(peripheral.identifier) {
            if logThrottler.shouldLog(key: "mesh_conn_cap_ios", interval: 10) {
                print("[BleManager] Connection cap reached, not connecting to \(peripheral.identifier)")
            }
            return
        }

        // 5. Double-check peripheral state before connecting
        guard peripheral.state != .connecting else {
            if logThrottler.shouldLog(key: "already_connecting_\(peripheral.identifier.uuidString)", interval: 5) {
                print("[BleManager] Already connecting to \(peripheral.identifier)")
            }
            return
        }

        // All checks passed - proceed with connection
        connectionAttemptTimestamps[peripheral.identifier] = now
        if let desiredRole = desiredRole {
            connections.setPendingRole(desiredRole, for: peripheral.identifier)
        } else if connections.pendingRole(for: peripheral.identifier) == nil {
            connections.setPendingRole(.member, for: peripheral.identifier)
        }
        peripheral.delegate = self

        if peripheral.state == .connected {
            connections.registerPeripheral(peripheral)
            // Adopting a live link is a new link to us, as `didConnect` is, so
            // it chooses its service instance afresh. Straight to the
            // characteristics only when there is exactly one instance to pick;
            // with several, service discovery is where one is chosen, and
            // skipping it would handshake with the first.
            clearServiceInstanceSelection(for: peripheral.identifier)
            let instances = peripheral.services?.filter { $0.uuid == SERVICE_UUID } ?? []
            if instances.count == 1 {
                peripheral.discoverCharacteristics([MESSAGE_CHAR_UUID, DEVICE_ID_CHAR_UUID, IDENTITY_CHAR_UUID, HELLO_CHAR_UUID], for: instances[0])
            } else {
                peripheral.discoverServices([SERVICE_UUID])
            }
            return
        }

        centralManager?.connect(peripheral, options: nil)
        // CoreBluetooth never times a connect out: a pending one waits until
        // the peripheral answers, and while it waits every later attempt is
        // refused as "already connecting". In the 2026-10-19 rerun that held
        // a dead link in place for 17 minutes, because the connect to the
        // peer's new advertising identity never completed. In the foreground
        // a connect that has not landed in CONNECTION_TIMEOUT is cancelled so
        // the next discovery can try again. In the background a pending
        // connect is how iOS reconnects a peer that comes back into range, so
        // it is left alone.
        let attempt = UUID()
        connectTimeoutTokens[peripheral.identifier] = attempt
        DispatchQueue.main.asyncAfter(deadline: .now() + CONNECTION_TIMEOUT) { [weak self] in
            guard let self = self,
                  self.connectTimeoutTokens[peripheral.identifier] == attempt,
                  peripheral.state == .connecting,
                  UIApplication.shared.applicationState == .active else { return }
            self.connectTimeoutTokens.removeValue(forKey: peripheral.identifier)
            print("[BleManager] Connect to \(peripheral.identifier) did not complete in \(Int(self.CONNECTION_TIMEOUT)) s; cancelling so it can be retried")
            self.emitDiagnostic("warning", "BLE connect timed out; cancelled", context: [
                "identifier": peripheral.identifier.uuidString,
                "timeoutSeconds": self.CONNECTION_TIMEOUT
            ])
            self.centralManager?.cancelPeripheralConnection(peripheral)
        }
        if logThrottler.shouldLog(key: "connect_attempt_\(peripheral.identifier.uuidString)", interval: 10) {
            print("[BleManager] Attempting connection to \(peripheral.identifier) (reason: \(reason))")
            var context: [String: Any] = [
                "identifier": peripheral.identifier.uuidString,
                "reason": reason
            ]
            if let rssi = rssi {
                context["rssi"] = rssi
            }
            emitDiagnostic("info", "Connecting to BLE peripheral", context: context)
        }
    }

    /// The peer just proved its id on `verified`. Any other identifier it
    /// mapped from and is not connected on is an address it rotated away
    /// from: forget it, so neither the send path nor the monitor dials it
    /// again, and cancel a connect still pending to it. Main only.
    private func retireSupersededPeripherals(of deviceId: String, verifiedOn verified: UUID) {
        for identifier in connections.retirePeripheralIdentifiers(supersededBy: verified, deviceId: deviceId) {
            let peripheral = discoveredPeripherals.removeValue(forKey: identifier)
            lastAdvertisedAt.removeValue(forKey: identifier)
            connectionAttemptTimestamps.removeValue(forKey: identifier)
            connectionRetryCount.removeValue(forKey: identifier)
            peripheralRSSI.removeValue(forKey: identifier)
            if let peripheral, peripheral.state == .connecting {
                centralManager?.cancelPeripheralConnection(peripheral)
            }
            print("[BleManager] Retired \(identifier) for \(deviceId): verified on \(verified)")
            emitDiagnostic("info", "Retired a superseded peripheral identifier", context: [
                "identifier": identifier.uuidString,
                "verifiedOn": verified.uuidString,
                "deviceId": deviceId
            ])
        }
    }

    /// The other identifiers `deviceId` holds a usable link on (see
    /// `PeerLinkResolution.otherLiveLinks`). Any thread.
    private func otherLiveLinks(of deviceId: String, excluding identifier: UUID) -> [UUID] {
        let now = Date()
        notifyLock.lock()
        let subscribed = Set(subscribedCentralsById.keys.filter {
            PeerLinkResolution.subscriptionIsLive(lastHeardAt: centralLastHeardAt[$0], now: now)
        })
        notifyLock.unlock()
        return connections.otherLiveLinks(
            of: deviceId,
            excluding: identifier,
            isSubscribed: { subscribed.contains($0) }
        )
    }

    private func isSubscribedCentral(_ identifier: UUID) -> Bool {
        notifyLock.lock()
        defer { notifyLock.unlock() }
        return subscribedCentralsById[identifier] != nil
    }

    /// A subscribed central subscribed or wrote: its link is up.
    private func noteCentralHeard(_ identifier: UUID) {
        notifyLock.lock()
        if subscribedCentralsById[identifier] != nil {
            centralLastHeardAt[identifier] = Date()
        }
        notifyLock.unlock()
    }

    /// Retires `identifier` when the peer it maps to is still linked on
    /// another one, instead of reporting the peer lost or redialling it.
    /// Returns whether it did. Main only.
    @discardableResult
    private func retireIfLinkedElsewhere(_ identifier: UUID, wasConnected: Bool) -> Bool {
        guard let deviceId = connections.peripheralDeviceId(for: identifier),
              let kept = otherLiveLinks(of: deviceId, excluding: identifier).first else {
            return false
        }
        connectionRetryCount.removeValue(forKey: identifier)
        askedAfter.removeValue(forKey: identifier)
        _ = connections.consumePendingRole(for: identifier)
        retireSupersededPeripherals(of: deviceId, verifiedOn: kept)
        // The ACL link to this identifier is gone, so a central-role mapping
        // for it keys nothing, unless it is itself a subscribed central.
        if !isSubscribedCentral(identifier) {
            connections.removeCentralDeviceId(for: identifier)
        }
        // The peer's egress MTU was whichever link verified last; it may
        // have been this one.
        reflectEgressMtu(forDeviceId: deviceId)
        refreshSelfMetrics()
        emitDiagnostic("info", "BLE link dropped; peer still linked on another identifier", context: [
            "identifier": identifier.uuidString,
            "kept": kept.uuidString,
            "deviceId": deviceId,
            "wasConnected": wasConnected
        ])
        return true
    }

    private func ensureDeviceId(for centralId: UUID) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            // Check again with latest state
            if self.connections.centralDeviceId(for: centralId) != nil || self.connections.peripheralDeviceId(for: centralId) != nil {
                return
            }
            guard let centralManager = self.centralManager else { return }
            
            //  Aggressively try to find and connect to the central to read device ID
            // This is essential for Android → iOS message delivery when iOS doesn't know Android's device ID yet
            var candidates = centralManager.retrievePeripherals(withIdentifiers: [centralId])
            if candidates.isEmpty {
                let connected = centralManager.retrieveConnectedPeripherals(withServices: [self.SERVICE_UUID])
                candidates = connected.filter { $0.identifier == centralId }
            }
            
            // If still not found, try to find it in discovered peripherals
            if candidates.isEmpty, let peripheral = self.discoveredPeripherals[centralId] {
                candidates = [peripheral]
            }
            
            guard let peripheral = candidates.first else {
                // If we can't find the peripheral, try scanning for it
                // This is imp for Android → iOS: iOS needs to connect to Android as Central to read device ID
                if self.logThrottler.shouldLog(key: "missing_peripheral_\(centralId.uuidString)", interval: 15) {
                    print("[BleManager] ⚠️ Unable to retrieve peripheral for central \(centralId) - will try scanning")
                    self.emitDiagnostic("warning", "Unable to retrieve peripheral for central - scanning", context: [
                        "central": centralId.uuidString,
                        "reason": "Need to read device ID from Android device"
                    ])
                }
                // Ensure scanning is active so we can discover the Android device
                if !self.isScanning {
                    self.startScanning(reason: "resolve_device_id")
                }
                return
            }
            
            self.discoveredPeripherals[peripheral.identifier] = peripheral
            // Aggressively attempt connection to read device ID
            // This is imp for processing Android → iOS messages
            self.attemptConnection(to: peripheral, reason: "ensure_device_id_android_write")
        }
    }
    
    /// Hide this device from nearby scanners, or show it again.
    ///
    /// Hidden, it does not advertise, so a device that has never met it
    /// cannot find it or connect to it. It still scans and still dials the
    /// devices it finds, so it reaches visible peers and relays for the ones
    /// it is linked to. Links that already exist stay up, and two hidden
    /// devices never find each other.
    public func setHidden(_ hidden: Bool) {
        let apply = { [weak self] in
            guard let self = self, self.advertisingHidden != hidden else { return }
            self.advertisingHidden = hidden
            if hidden {
                self.pendingAdvertiseRestart?.cancel()
                self.pendingAdvertiseRestart = nil
                self.pendingAdvertiseAfterServiceReady = false
                self.stopAdvertising()
                self.emitDiagnostic("info", "BLE advertising hidden by the application")
            } else {
                self.emitDiagnostic("info", "BLE advertising shown by the application")
            }
            // In both directions: hidden, this publishes the service and the
            // identity if the restart cancelled above was still waiting to.
            self.startAdvertising(reason: "visibility")
        }
        if Thread.isMainThread {
            apply()
        } else {
            DispatchQueue.main.async(execute: apply)
        }
    }

    private func startAdvertising(reason: String = "manual") {
        guard let peripheral = peripheralManager, peripheral.state == .poweredOn else {
            return
        }
        if advertisingHidden {
            // State restoration can hand back a peripheral manager that is
            // already advertising from the previous launch, which
            // `isAdvertising` knows nothing about. Ask the manager itself.
            if peripheral.isAdvertising {
                peripheral.stopAdvertising()
            }
            isAdvertising = false
            // Everything but the advertisement (see `advertisingHidden`). The
            // retry covers the one refusal, no identity yet, as below.
            if !setupGattServer() {
                scheduleAdvertisingRestart(reason: "awaiting_local_address")
            }
            return
        }
        if isAdvertising {
            if logThrottler.shouldLog(key: "advert_already_running", interval: 10) {
                print("[BleManager] Advertising already running (reason: \(reason))")
            }
            return
        }
        
        let servicePublishable = setupGattServer()

        // Wait for GATT service to be ready before advertising
        guard isGattServiceReady else {
            pendingAdvertiseAfterServiceReady = true
            if logThrottler.shouldLog(key: "advert_waiting_gatt", interval: 5) {
                print("[BleManager] Waiting for GATT service to be ready before advertising (reason: \(reason))")
                emitDiagnostic("info", "Waiting for GATT service registration", context: ["reason": reason])
            }
            // `pendingAdvertiseAfterServiceReady` is armed for the `didAdd`
            // callback, which only fires if a service was actually submitted.
            // When `setupGattServer` declined to publish — no local address
            // yet — nothing will ever call back, so schedule the retry that
            // re-enters this path. `scheduleAdvertisingRestart` carries the
            // interval floor and jitter, so an instance that never initializes
            // MLS re-checks at a bounded rate rather than spinning.
            if !servicePublishable {
                scheduleAdvertisingRestart(reason: "awaiting_local_address")
            }
            return
        }
        
        let meshData = meshController.advertisement()
        lastMeshAdvertisement = meshData
        var advertisementData: [String: Any] = [
            CBAdvertisementDataServiceUUIDsKey: [SERVICE_UUID]
        ]
        
        // Note: iOS has strict limitations on advertisement data:
        // - Service data (CBAdvertisementDataServiceDataKey) is not allowed when advertising as a peripheral
        // - Only service UUIDs are reliably advertised
        // - Mesh metadata must be exchanged after connection via GATT characteristics
        // Attempting to include service data causes a crash when CoreBluetooth internally
        // tries to serialize the CBUUID dictionary key
        
        // iOS limitation: We cannot advertise service data, only service UUIDs
        // The mesh advertisement data will need to be read via GATT characteristic after connection
        if logThrottler.shouldLog(key: "advert_no_service_data_ios", interval: 60) {
            print("[BleManager] iOS does not support service data in peripheral advertisements, advertising UUID only")
        }
        
        peripheral.startAdvertising(advertisementData)
        isAdvertising = true
        lastAdvertiseRestartAt = Date()
        emitDiagnostic("info", "Started BLE advertising", context: ["reason": reason])
    }
    
    private func stopAdvertising() {
        guard isAdvertising else { return }
        pendingAdvertiseRestart?.cancel()
        pendingAdvertiseRestart = nil
        peripheralManager?.stopAdvertising()
        isAdvertising = false
        print("[BleManager] Stopped advertising")
        emitDiagnostic("info", "Stopped BLE advertising")
    }

    private func refreshAdvertising(reason: String) {
        guard peripheralManager?.state == .poweredOn else { return }
        stopAdvertising()
        // Update the signed identity to match the new advertisement data
        updateSignedIdentity()
        scheduleAdvertisingRestart(reason: reason)
    }

    private func scheduleAdvertisingRestart(reason: String) {
        pendingAdvertiseRestart?.cancel()
        let now = Date()
        let elapsed = now.timeIntervalSince(lastAdvertiseRestartAt ?? .distantPast)
        let cooldown = max(0, MIN_ADVERTISE_INTERVAL - elapsed)
        let jitter = Double.random(in: ADVERTISE_RESTART_MIN...ADVERTISE_RESTART_MAX)
        let work = DispatchWorkItem { [weak self] in
            guard let self = self else { return }
            self.pendingAdvertiseRestart = nil
            self.startAdvertising(reason: reason)
        }
        pendingAdvertiseRestart = work
        DispatchQueue.main.asyncAfter(deadline: .now() + cooldown + jitter, execute: work)
    }
    
    /// Publishes the GATT service, and reports whether publication is possible
    /// at all.
    ///
    /// Returns `false` only for the one recoverable refusal — no local address
    /// yet — so the caller knows no `didAdd` callback is coming and must
    /// reschedule itself. `true` means the service is published, already
    /// published, or awaiting its `didAdd`. Callers must not infer this from
    /// whether a characteristic is nil: the characteristics outlive a
    /// `stop()`/`start()` cycle, so their nil-ness answers "was one ever
    /// built", not "did this call publish".
    ///
    /// Deliberately NOT `@discardableResult`: ignoring a `false` here is the
    /// bug this return value exists to prevent — advertising then waits on a
    /// `didAdd` that never comes.
    private func setupGattServer() -> Bool {
        guard let peripheral = peripheralManager else { return true }
        if messageCharacteristic != nil && deviceIdCharacteristic != nil && identityCharacteristic != nil && isGattServiceReady {
            return true
        }

        // What this device advertises as its identity is its derived address,
        // never the app-chosen `deviceId` (the profile). A profile is not an
        // identity: it is a local storage selector, commonly a shared constant
        // like "default", and nothing binds it to any key. Serving it here is
        // what let a peer claim any name it liked, and — since the core stamps
        // `localAddress()` as `Message.sender` — it also made every control
        // frame we sent fail the receiver's `validate_transport_sender`, which
        // compares that sender against the id the transport resolved for us.
        //
        // No address means no advertisement. Publishing the service without
        // one would announce a device that no peer can bind to a key, and the
        // cross-check on the central side would refuse it anyway; failing
        // closed here keeps the two ends agreeing about why. `startAdvertising`
        // reschedules, so this self-heals as soon as `initialize_mls` runs.
        // Read from the cache rather than calling into the core: this runs on
        // the main queue, and `localAddress()` takes the core protocol mutex.
        // A miss means the identity refresh has not completed yet, which is the
        // same "not ready" state the address guard already handles — kick the
        // refresh and let the existing reschedule re-enter.
        guard let advertisedAddress = currentLocalAddress(),
              !advertisedAddress.isEmpty else {
            updateSignedIdentity()
            if logThrottler.shouldLog(key: "gatt_no_local_address", interval: 10) {
                print("[BleManager] No local address yet; deferring GATT service registration")
                emitDiagnostic("info", "Deferring GATT registration until the local address exists", context: [
                    "reason": "mls_not_initialized"
                ])
            }
            return false
        }

        // The identity must exist BEFORE `peripheral.add(service)` — see the
        // caching contract below. Publishing without it permanently serves a
        // nil identity, so defer exactly as the address guard does rather than
        // blocking the main thread to compute one.
        guard let signedIdentity = currentSignedIdentity() else {
            updateSignedIdentity()
            if logThrottler.shouldLog(key: "gatt_no_signed_identity", interval: 10) {
                print("[BleManager] No signed identity yet; deferring GATT service registration")
                emitDiagnostic("info", "Deferring GATT registration until the signed identity exists", context: [
                    "reason": "identity_not_ready"
                ])
            }
            return false
        }

        // Reset flag - service registration is asynchronous
        isGattServiceReady = false

        // Create message characteristic (write without response + notify)
        messageCharacteristic = CBMutableCharacteristic(
            type: MESSAGE_CHAR_UUID,
            properties: [.writeWithoutResponse, .notify],
            value: nil,
            permissions: [.writeable]
        )

        // Create device ID characteristic (read)
        let deviceIdData = advertisedAddress.data(using: .utf8)
        deviceIdCharacteristic = CBMutableCharacteristic(
            type: DEVICE_ID_CHAR_UUID,
            properties: [.read],
            value: deviceIdData,
            permissions: [.readable]
        )
        
        // Create identity characteristic (read) - contains public key + signature
        //
        // CACHING CONTRACT — why `updateSignedIdentity()` must run before
        // `peripheral.add(service)` below, and why nothing may reorder them.
        // CoreBluetooth decides once, at `add(service:)`, whether a
        // characteristic is static or dynamic: a non-nil `value` at that moment
        // is cached and served by the framework, and a nil one makes the
        // characteristic dynamic, answered only through
        // `peripheralManager(_:didReceiveRead:)` — which this class does not
        // implement. Assigning `.value` afterwards does not convert one into
        // the other. So publishing with a nil identity means this device serves
        // no identity for the lifetime of the service, and `setupGattServer`'s
        // early return means it is never rebuilt.
        //
        // That used to degrade to "discoverable but unverified". It no longer
        // does: a central that cannot read this blob cannot bind our DEVICE_ID
        // to a key and will not surface us at all. The address guard above is
        // what makes it safe — it holds back publication until
        // `initialize_mls` has run, which is the same precondition
        // `updateSignedIdentity` needs, so the two can no longer disagree.
        identityCharacteristic = CBMutableCharacteristic(
            type: IDENTITY_CHAR_UUID,
            properties: [.read],
            value: nil,
            permissions: [.readable]
        )

        // Fills in identityCharacteristic.value — see the caching contract
        // above. Assigned straight from the cache the guard above proved
        // present, so publication is never racing an async refresh.
        identityCharacteristic?.value = signedIdentity.encode()

        // Names this app among the SDK apps on this phone, all of which
        // register the same service UUID into one shared GATT database. A
        // central reads it only when it finds several instances of the
        // service behind one link, so a peer running one SDK app never costs
        // it a read. Static like DEVICE_ID: `appId` is fixed for the lifetime
        // of this manager.
        appTagCharacteristic = CBMutableCharacteristic(
            type: APP_TAG_CHAR_UUID,
            properties: [.read],
            value: appTag,
            permissions: [.readable]
        )

        // Hello: a central writes its identity assertion here once, with
        // response, so this peripheral can name it without dialling it back.
        // Without it a central that cannot be dialled (a browser, which has no
        // GATT server; an Android phone whose advertising address rotated)
        // has every fragment it writes queued behind a dial-back that never
        // completes. Dynamic (nil value) and write-only: there is nothing to
        // read, and each write is handled in `didReceiveWrite`.
        helloCharacteristic = CBMutableCharacteristic(
            type: HELLO_CHAR_UUID,
            properties: [.write],
            value: nil,
            permissions: [.writeable]
        )

        // Create service
        let service = CBMutableService(type: SERVICE_UUID, primary: true)
        service.characteristics = [messageCharacteristic!, deviceIdCharacteristic!, identityCharacteristic!, appTagCharacteristic!, helloCharacteristic!]
        
        // Clear this app's published services first, so this add is the only
        // instance. CoreBluetooth documents the local GATT database as cleared
        // only below `.poweredOff`, so after a plain power-off a build may keep
        // the old service, and a relaunch restores it with every characteristic
        // reference here nil. Adding on top of either publishes the service
        // twice, and a central then sees two instances behind one link. Only
        // this app's services are removed: other SDK apps on the phone
        // publish their own.
        peripheral.removeAllServices()
        // Add service to peripheral manager (asynchronous - callback in peripheralManager(_:didAdd:error:))
        peripheral.add(service)
        print("[BleManager] GATT server setup initiated, waiting for service registration callback...")
        emitDiagnostic("info", "GATT server setup initiated")
        return true
    }
    
    /// Recomputes the cached local address and signed identity, then
    /// republishes the identity characteristic.
    ///
    /// Runs entirely off the main thread. It makes three UniFFI calls —
    /// `isMlsInitialized`, `getIdentityPublicKey`, `signData` — each of which
    /// takes the core protocol mutex, and it used to be called inline from
    /// `refreshAdvertising` and `setupGattServer`, both main-queue paths. That
    /// is the second-largest App Hang cluster in OFF-2123: the scan-monitor
    /// timer and the CoreBluetooth state delegates all reach it.
    ///
    /// Callers that need the values *now* (`setupGattServer`) read the cache
    /// and defer via their existing "not ready, reschedule" path instead of
    /// waiting here.
    ///
    /// A request arriving while a pass is already running is **coalesced**, not
    /// dropped. The body spans three FFI calls that can take seconds under the
    /// very contention this fix exists to remove, and a request landing inside
    /// that window carries newer advertisement data — dropping it would leave
    /// the cache signed over a stale revision until some unrelated trigger
    /// happened to fire. One extra pass settles any burst, because each pass
    /// consumes the flag exactly once.
    private func updateSignedIdentity() {
        identityLock.lock()
        if identityRefreshInFlight {
            identityRefreshRequested = true
            identityLock.unlock()
            return
        }
        identityRefreshInFlight = true
        identityLock.unlock()

        runIdentityRefresh()
    }

    /// One refresh pass, re-dispatching itself if a request arrived while it
    /// ran. The re-dispatch is `async` onto the serial queue, so this appends
    /// to the tail rather than recursing on the stack.
    private func runIdentityRefresh() {
        onProtocolQueue { [weak self] in
            guard let self = self else { return }
            self.computeSignedIdentity()

            self.identityLock.lock()
            let repeatPass = self.identityRefreshRequested
            self.identityRefreshRequested = false
            // Stay marked in-flight while a repeat is pending, so a caller
            // arriving now coalesces into that pass rather than starting a
            // second one alongside it.
            self.identityRefreshInFlight = repeatPass
            self.identityLock.unlock()

            if repeatPass {
                self.runIdentityRefresh()
            }
        }
    }

    /// The three-UniFFI-call body of `updateSignedIdentity`. Split out only so
    /// the refresh-in-flight bookkeeping stays readable; it must never be
    /// called directly from the main queue.
    private func computeSignedIdentity() {
        #if DEBUG
        dispatchPrecondition(condition: .notOnQueue(.main))
        #endif
        do {
            guard protocolInstance.isMlsInitialized() else {
                print("[BleManager] MLS not initialized, cannot create signed identity")
                return
            }

            // Get the public key
            let publicKey = try protocolInstance.getIdentityPublicKey()

            // Get current advertisement data. `MeshController` guards its own
            // state and performs no protocol calls, so this is safe off-main.
            let meshData = meshController.advertisement()
            let advertisementData = meshData.encode()

            // Sign the advertisement data
            let signature = try protocolInstance.signData(data: [UInt8](advertisementData))

            let address = protocolInstance.localAddress()

            // Create the signed identity
            let identity = SignedIdentityData(
                publicKey: Data(publicKey),
                signature: Data(signature),
                advertisementData: advertisementData
            )
            identityLock.lock()
            cachedSignedIdentity = identity
            if let address = address, !address.isEmpty {
                cachedLocalAddress = address
            }
            identityLock.unlock()

            // Update the GATT characteristic value.
            //
            // This only reaches remote readers when it runs BEFORE
            // `peripheral.add(service)` — see the caching contract in
            // `setupGattServer`. On the refresh calls that happen after
            // publication it updates `cachedSignedIdentity` (which the
            // peripheral-role read path serves) but not what centrals read
            // from the published service, which stays frozen at the value
            // captured at `add(service)`.
            //
            // That is safe because the address inside it cannot change: the
            // core's `initialize_mls` is idempotent and refuses to run once
            // the protocol has started, so an instance's address is fixed for
            // its lifetime, and a new identity means a new instance — which on
            // this bridge means `destroy()`, which stops and releases this
            // manager. What DOES go stale is the mesh advertisement the
            // signature covers; that is a clustering hint, not an identity.
            //
            // If a future change ever makes the address mutable in-process,
            // this is the line that will silently serve the old one, and the
            // service must be torn down and rebuilt instead.
            //
            // Assigned on main: `identityCharacteristic` is a CoreBluetooth
            // object belonging to a peripheral manager whose delegate queue is
            // the main queue, and this method now runs off it.
            let encoded = identity.encode()
            DispatchQueue.main.async { [weak self] in
                self?.identityCharacteristic?.value = encoded
                print("[BleManager] Updated signed identity for GATT serving")
            }
        } catch {
            print("[BleManager] Failed to create signed identity: \(error)")
            emitDiagnostic("warning", "Failed to create signed identity", context: ["error": error.localizedDescription])
        }
    }
    
    /// Called by the Rust transport callback when new outgoing fragments are available.
    /// This replaces the timer-based `startFragmentPolling` — iOS delivers this callback
    /// even in background because it originates from within the process (no RunLoop dependency).
    public func onFragmentsAvailable() {
        DispatchQueue.main.async { [weak self] in
            self?.drainAndSendFragments()
        }
    }
    
    /// Drains the Rust fragment queue and sends each fragment over BLE.
    /// Stops when the queue is empty or all target peers are flow-controlled.
    /// Called from `onFragmentsAvailable()` and from CoreBluetooth flow-control delegates.
    private func drainAndSendFragments() {
        guard state == .running else { return }
        
        fragmentQueue.async { [weak self] in
            guard let self = self else { return }
            var consecutiveSkips = 0
            let maxConsecutiveSkips = 5
            var reconnectAttempted = Set<UUID>()
            // A pending fragment the flush could not send keeps the re-drain
            // armed, as on Android: without this, a refusal with no wake-up
            // got one re-drain, and if Rust was empty by then nothing re-armed
            // and the fragments waited for the expiry that tears them.
            var hitBackpressure = self.flushPendingOutboundFragments()

            while true {
                // Stop before the pop, not after it. The pop is destructive and
                // shared by every peer, so a fragment pulled while some queue
                // is past its mark has nowhere to go but further past it, and
                // the post-enqueue checks below only see that once it has
                // happened. Both egress queues count: either one discarding
                // tears a message.
                //
                // Only a recipient with a link counts: one with none cannot
                // drain, so counting it stopped every other peer until its
                // fragments expired (`OutboundFragmentQueue.anyBackedUp`).
                let deliverable: (String) -> Bool = { recipient in
                    self.findPeripheral(for: recipient) != nil || self.notifyTarget(for: recipient) != nil
                }
                if self.outboundFragments.anyBackedUp(deliverable: deliverable)
                    || self.notifyFragments.anyBackedUp(deliverable: deliverable) {
                    hitBackpressure = true
                    break
                }
                guard let fragment = self.protocolInstance.bleGetNextFragment() else { break }
                let recipientId = fragment.recipientId
                let data = Data(fragment.data)

                let hasPeripheral = self.findPeripheral(for: recipientId) != nil
                if !hasPeripheral {
                    // No central link to this peer. If it subscribed to OUR GATT
                    // server (the Android-central / iOS-peripheral topology), reply
                    // over THAT link via NOTIFY instead of trying to reverse-connect
                    // as central — which iOS backgrounding routinely blocks, the exact
                    // fragile path Android abandoned in PR #120. Without this, iOS can
                    // only ever send over a link it opened, so iOS→Android stalls in
                    // this (common) topology.
                    if self.notifyTarget(for: recipientId) != nil {
                        self.enqueueNotifyOutbound(recipientId: recipientId, data: data)
                        consecutiveSkips = 0
                        // The same backpressure as the central path below:
                        // the transmit queue drains far slower than this loop
                        // pulls, and past the cap the queue is discarded.
                        if self.notifyFragments.isBackedUp(recipientId) {
                            hitBackpressure = true
                            break
                        }
                        continue
                    }
                    self.enqueuePendingOutboundFragment(recipientId: recipientId, data: data)
                    if let identifier = self.connections.peripheralIdentifier(for: recipientId),
                       reconnectAttempted.insert(identifier).inserted {
                        // Dispatch to main: discoveredPeripherals and connection logic must run on the main thread
                        DispatchQueue.main.async { [weak self] in
                            guard let self = self else { return }
                            if let peripheral = self.discoveredPeripherals[identifier] {
                                self.performConnectionAttempt(to: peripheral, reason: "fragment_drain_reconnect")
                            } else {
                                self.emitDiagnostic("debug", "Known peripheral not in discoveredPeripherals, skipping reconnect",
                                                   context: ["recipientId": recipientId, "identifier": identifier.uuidString])
                            }
                        }
                    }
                    consecutiveSkips += 1
                    if consecutiveSkips >= maxConsecutiveSkips {
                        break
                    }
                    continue
                }
                
                // Maintain FIFO ordering: if this recipient has pending fragments,
                // enqueue instead of sending directly.
                if self.outboundFragments.hasPending(recipientId) {
                    self.enqueuePendingOutboundFragment(recipientId: recipientId, data: data)
                    // Backpressure against CoreBluetooth's write buffer: once
                    // this peer's queue is backed up, stop pulling more
                    // fragments out of the Rust core (bleGetNextFragment is a
                    // destructive pop) into the bounded per-peer queue. The
                    // write buffer drains far slower than this loop can pull;
                    // without this stop the loop spins the whole backlog into
                    // the queue, overflows MAX_PENDING_OUTBOUND_FRAGMENTS_PER_PEER, and
                    // OutboundFragmentQueue.enqueue discards the in-flight
                    // message. Leaving the backlog in Rust keeps delivery
                    // lossless. Mirrors Android's drainAndSendFragments.
                    //
                    // This stops pulling for every peer, not just this one,
                    // because the pop is one FIFO across all of them. Usually
                    // the stalled head's own wake-up resumes it:
                    // peripheralIsReady(toSendWriteWithoutResponse:) for a
                    // full write buffer, the handshake-complete drain for a
                    // missing link. Not every refusal has one (a missing
                    // characteristic on a peripheral whose services are
                    // already discovered, a reconnect that never completes),
                    // and without one the other peers' fragments sit in Rust
                    // behind this one. The re-drain scheduled below is the
                    // floor under those; the refused direct send further down
                    // arms it too, so the floor is there before this queue
                    // reaches the mark.
                    //
                    // This check runs after the enqueue; the one at the top of
                    // the loop is what stops the next pop. Together they keep
                    // a stalled peer's queue at the mark plus at most one
                    // fragment, far below the cap, however many drains other
                    // peers trigger. The cost is that every peer waits while
                    // one is backed up, because the pop is one FIFO; the
                    // re-drain below is the floor that resumes it.
                    if self.outboundFragments.isBackedUp(recipientId) {
                        hitBackpressure = true
                        break
                    }
                    continue
                }

                consecutiveSkips = 0

                if self.sendFragmentData(recipientId: recipientId, data: data) {
                    self.emitDiagnostic("debug", "Fragment sent successfully", context: ["recipientId": recipientId])
                } else {
                    self.enqueuePendingOutboundFragment(recipientId: recipientId, data: data)
                    // A refused write whose wake-up never comes (a missing
                    // characteristic, a link that dropped) must not wait for
                    // the queue to reach the mark before the re-drain floor
                    // is armed. Android does the same.
                    hitBackpressure = true
                    break
                }
            }

            // One pending re-drain at most, however many drains hit the mark
            // before it fires. Cleared on fragmentQueue ahead of the drain it
            // triggers (serial, FIFO), so a drain that backs up again re-arms.
            // Deliberately a fixed interval with no ladder. A peer stalled with no
            // wake-up costs one drain a second until its fragments expire or
            // it disconnects; add Android's BackpressureRetryPolicy if that
            // shows up.
            if hitBackpressure && !self.backpressureRedrainScheduled {
                self.backpressureRedrainScheduled = true
                DispatchQueue.main.asyncAfter(deadline: .now() + self.BACKPRESSURE_REDRAIN_DELAY) { [weak self] in
                    guard let self = self else { return }
                    self.fragmentQueue.async { self.backpressureRedrainScheduled = false }
                    self.drainAndSendFragments()
                }
            }
        }
    }
    
    // pollAndSendFragments and sendFragment removed — replaced by
    // event-driven drainAndSendFragments() triggered via onFragmentsAvailable().

    private func flushPendingOutboundFragments() -> Bool {
        // `flush` takes a non-escaping closure, so this cannot outlive the call
        // and needs no weak capture.
        outboundFragments.flush { recipientId, data in
            self.sendFragmentData(recipientId: recipientId, data: data)
        }
    }

    private func enqueuePendingOutboundFragment(recipientId: String, data: Data) {
        outboundFragments.enqueue(recipientId, data)
    }

    private func currentConnectionCount() -> Int {
        // A device linked in both roles is one device.
        notifyLock.lock()
        let centrals = Array(subscribedCentralsById.keys)
        notifyLock.unlock()
        return connections.connectedPeripheralCount()
            + centrals.filter { connections.connectedPeripheral(for: $0) == nil }.count
    }

    // MARK: - Peripheral-role NOTIFY egress (iOS mirror of Android #120/#121)

    private func subscribedCentralCount() -> Int {
        notifyLock.lock()
        let count = subscribedCentralsById.count
        notifyLock.unlock()
        return count
    }

    /// Resolves a recipient device-id to a subscribed `CBCentral` we can notify, or
    /// nil if the peer is not notify-subscribed to our GATT server. Cross-references
    /// the retained centrals (under `notifyLock`) with the thread-safe connection
    /// registry, so it is safe to call from any queue (the drain runs on
    /// `fragmentQueue`; the pump runs on main). Mirrors Android's
    /// `subscribedNotifyAddressFor` device-scoped resolution.
    private func notifyTarget(for recipientId: String) -> CBCentral? {
        notifyLock.lock()
        let centrals = subscribedCentralsById
        notifyLock.unlock()
        for (identifier, central) in centrals {
            if connections.centralDeviceId(for: identifier) == recipientId
                || connections.peripheralDeviceId(for: identifier) == recipientId {
                return central
            }
        }
        return nil
    }

    /// Queues a fragment for the NOTIFY pump and wakes it. Called from the
    /// fragment drain, on `fragmentQueue`: the enqueue is synchronous so the
    /// drain's `isBackedUp` check counts it, and the `updateValue` runs on main,
    /// where CBPeripheralManager lives. FIFO is preserved because the drain pulls
    /// fragments from Rust in order and only main flushes.
    private func enqueueNotifyOutbound(recipientId: String, data: Data) {
        notifyFragments.enqueue(recipientId, data)
        DispatchQueue.main.async { [weak self] in
            self?.pumpNotifyOutbound()
        }
    }

    /// Drains queued NOTIFY fragments to their subscribed centrals via
    /// `updateValue`. On a `false` return the controller's transmit queue is full;
    /// we stop and resume from `peripheralManagerIsReadyToUpdateSubscribers` — the
    /// peripheral-side analog of the central `canSendWriteWithoutResponse`
    /// backpressure the write path already honours. Main-queue only.
    private func pumpNotifyOutbound() {
        guard let pm = peripheralManager, let characteristic = messageCharacteristic else { return }
        // No longer notify-reachable. Drop the queued fragments; the reliability
        // layer (MLS Welcome retransmit / RetryQueue) re-drives delivery over
        // whatever path is available next.
        for recipientId in notifyFragments.recipientIds() where notifyTarget(for: recipientId) == nil {
            notifyFragments.removeAll(recipientId)
        }
        // A `false` return means the shared transmit queue is full for the whole
        // peripheral, not just this central, so every later send is refused
        // without asking and waits for the ready callback.
        var transmitQueueFull = false
        // Resolved once per recipient per pump, not per fragment: each lookup
        // copies the subscriber table under a lock, and this runs on main.
        var centrals: [String: CBCentral?] = [:]
        // A queue at its mark is what stopped the drain pulling from Rust.
        // The ready callback below resumes it only after a refused
        // `updateValue`, so a pump that empties a backed-up queue without
        // one has to wake the drain itself, or the next pull waits for the
        // one-second re-drain.
        let stoppedTheDrain = notifyFragments.recipientIds().contains { notifyFragments.isBackedUp($0) }
        let hasUnsent = notifyFragments.flush { recipientId, data in
            guard !transmitQueueFull else { return false }
            if centrals[recipientId] == nil {
                centrals[recipientId] = .some(notifyTarget(for: recipientId))
            }
            guard let central = centrals[recipientId] ?? nil else { return false }
            if pm.updateValue(data, for: characteristic, onSubscribedCentrals: [central]) {
                meshController.markPeerActive(recipientId)
                meshController.markPeerActive(deviceId)
                return true
            }
            transmitQueueFull = true
            return false
        }
        if stoppedTheDrain && !hasUnsent {
            drainAndSendFragments()
        }
    }

    /// Reports the MIN usable payload over the links we can egress on (central WRITE
    /// and peripheral NOTIFY) to the Rust fragmenter, which sizes every fragment to
    /// one per-peer value regardless of carrier. Without the min, a fragment sized
    /// for the larger central-write link overflows the NOTIFY link and is truncated
    /// on air — the iOS analog of the bug PR #121 fixed on Android. Values are read
    /// live from CoreBluetooth (both are already ATT-header-adjusted). A sub-floor
    /// value is left for Rust's `set_peer_mtu` to reject and clamp to its 185-byte
    /// floor, so we do not duplicate that constant here. Main-queue only.
    private func reflectEgressMtu(forDeviceId deviceId: String) {
        var candidates: [Int] = []
        if let peripheral = findPeripheral(for: deviceId) {
            candidates.append(peripheral.maximumWriteValueLength(for: .withoutResponse))
        }
        if let central = notifyTarget(for: deviceId) {
            candidates.append(central.maximumUpdateValueLength)
        }
        guard let smallest = candidates.min(), smallest > 0 else { return }
        // The MTU is read from CoreBluetooth on the caller's (main) queue; only
        // the handoff to the core is deferred.
        onProtocolQueue { [weak self] in
            guard let self = self else { return }
            do {
                try self.protocolInstance.bleSetPeerMtu(peerId: deviceId, maxPayload: UInt32(smallest))
            } catch {
                self.emitDiagnostic("warning", "reflectEgressMtu bleSetPeerMtu failed",
                                    context: ["deviceId": deviceId, "error": error.localizedDescription])
            }
        }
    }

    /// Reports BLE availability to the core. Fire-and-forget, and deferred off
    /// the main thread: every caller is a CoreBluetooth state-change delegate.
    /// `fragmentQueue` is serial, so a false→true→false sequence keeps its order.
    private func notifyBleStatus(_ isAvailable: Bool) {
        onProtocolQueue { [weak self] in
            try? self?.protocolInstance.bleStatusChanged(isAvailable: isAvailable)
        }
    }

    /// Tears down the protocol-side state for a peer that has been lost —
    /// routing entries and the BLE peer-lost signal. Every
    /// disconnect/eviction/give-up path funnels through here so the two
    /// UniFFI calls stay in lockstep. Local bookkeeping (`connections`,
    /// `meshController`, `refreshSelfMetrics`, etc.) is intentionally
    /// left at the call site because not every path removes the same
    /// local state — only the protocol-side teardown is uniform.
    ///
    /// `blePeerLost` also drops the per-peer MTU entry inside the Rust
    /// transport, so no separate `bleClearPeerMtu` call is needed here.
    /// For mid-link renegotiation paths that need to drop the MTU
    /// without declaring the peer lost, call `bleClearPeerMtu` directly.
    private func notifyBlePeerLost(deviceId: String) {
        // The core no longer has the peer, so its next hello must announce it.
        // Kept, the entry made that hello look like one from a peer already
        // announced, and the peer stayed lost while its messages arrived
        // (two phones, 2026-12-28).
        helloBoundCentrals = helloBoundCentrals.filter { $0.value != deviceId }
        // Given up, so nobody is asked after it any more.
        askedAfter = askedAfter.filter { $0.value.peerId != deviceId }
        // Every caller is a main-queue disconnect/eviction path, and
        // `blePeerLost` takes the core protocol mutex.
        onProtocolQueue { [weak self] in
            guard let self = self else { return }
            do {
                try self.protocolInstance.blePeerLost(peerId: deviceId)
            } catch {
                self.emitDiagnostic("warning", "blePeerLost failed", context: [
                    "deviceId": deviceId,
                    "error": error.localizedDescription,
                ])
            }
        }
    }

    /// Refresh self metrics.
    ///
    /// The fragment counts used to require either a `fragmentQueue.sync` (from
    /// off-queue callers, which parked the main thread behind whatever the
    /// queue was doing) or hand-threaded parameters (from on-queue callers, to
    /// avoid deadlocking that serial queue). Both stores answer their own
    /// counts from any thread now, so the split is gone.
    private func refreshSelfMetrics() {
        let rssiValues = peripheralRSSI.values.map { Int($0) }
        let averageRssi = rssiValues.isEmpty ? nil : Int(Double(rssiValues.reduce(0, +)) / Double(rssiValues.count))
        let signalQuality = averageRssi.map { rssi -> Int in
            let clamped = max(-100, min(-20, rssi))
            let normalized = Double(clamped + 100) / 80.0
            let scaled = Int((normalized * 100.0).rounded())
            return min(100, max(0, scaled))
        }
        let pc = inboundFragments.totalCount()
        // Both egress queues: on the Android-central / iOS-peripheral topology
        // every outbound fragment waits in the NOTIFY one.
        let oc = outboundFragments.totalCount() + notifyFragments.totalCount()
        let totalPending = pc + oc
        let stability = max(0.0, 1.0 - min(1.0, Double(pc) / 10.0))
        let loadPercent = min(100, (totalPending * 100) / LOAD_SATURATION_COUNT)
        let uptimeSeconds = transportStartAt.map { max(0, Date().timeIntervalSince($0)) }
        let metrics = MeshController.PeerMetrics(
            rssi: averageRssi,
            batteryPercent: currentBatteryPercent(),
            signalQuality: signalQuality,
            stability: stability,
            uptimeSeconds: uptimeSeconds,
            loadPercent: loadPercent
        )
        meshController.updateSelfMetrics(metrics)
        meshController.markPeerActive(deviceId)
        maybeHandleRebalance(reason: "self_metrics")
    }

    private func currentBatteryPercent() -> Int? {
        UIDevice.current.isBatteryMonitoringEnabled = true
        let level = UIDevice.current.batteryLevel
        guard level >= 0 else { return nil }
        return Int((level * 100).rounded())
    }

    private func evictPeer(_ deviceId: String, reason: String) {
        // Every identifier the peer maps from, not one. A peer can hold two
        // (ADR 0030: a second link persists with a peer the bridge does not
        // control, such as a Mac rotating its address). Evicting one of them
        // and then reporting the peer lost dropped it in the core while the
        // other link stayed up, and nothing re-announced it until that link
        // cycled. Each pass unmaps the identifier it took, so this ends.
        var identifiers: [UUID] = []
        while identifiers.count < 16, let identifier = connections.peripheralIdentifier(for: deviceId) {
            identifiers.append(identifier)
            connections.removePeripheralDeviceId(for: identifier)
            connections.removeCentralDeviceId(for: identifier)
        }
        guard !identifiers.isEmpty else {
            if logThrottler.shouldLog(key: "mesh_evict_missing_\(deviceId)") {
                print("[BleManager] Cannot evict \(deviceId): missing identifier")
            }
            return
        }

        if logThrottler.shouldLog(key: "mesh_evict_\(deviceId)", interval: 5) {
            print("[BleManager] Evicting \(deviceId) to reclaim capacity (reason: \(reason), identifiers: \(identifiers.count))")
        }

        connections.removeConnectionRole(for: deviceId)
        outboundFragments.removeAll(deviceId)
        for identifier in identifiers {
            if let peripheral = connections.connectedPeripheral(for: identifier) {
                centralManager?.cancelPeripheralConnection(peripheral)
            }
            _ = connections.removePeripheral(identifier)
            peripheralRSSI.removeValue(forKey: identifier)
            // Removals are synchronous and thread-safe, so `refreshSelfMetrics()`
            // below still sees the post-removal counts, without the
            // `fragmentQueue.sync` that used to park the main thread here.
            inboundFragments.removeAll(identifier)
            connectionAttemptTimestamps.removeValue(forKey: identifier)
            connectTimeoutTokens.removeValue(forKey: identifier)
            connectionRetryCount.removeValue(forKey: identifier)
        }
        // A fragment block dispatched before this point runs after the removals
        // above and would resurrect the evicted peer's buffer. Chase it on the
        // owning queue: serial and FIFO, so this drops exactly the backlog that
        // was already in flight, while anything for a genuine later reconnect
        // is enqueued behind this block and survives. Locals, not `[weak self]`
        // — same deinit rule as `stopUnsafe`.
        let inbound = inboundFragments
        let outbound = outboundFragments
        let evicted = identifiers
        fragmentQueue.async {
            for identifier in evicted {
                inbound.removeAll(identifier)
            }
            outbound.removeAll(deviceId)
        }
        meshController.registerDisconnection(peerId: deviceId)
        refreshSelfMetrics()

        notifyBlePeerLost(deviceId: deviceId)
        DispatchQueue.main.async {
            self.refreshAdvertising(reason: "evict_\(reason)")
        }
        maybeHandleRebalance(reason: "evict")
    }
    
    private func sendFragmentData(recipientId: String, data: Data) -> Bool {
        guard let peripheral = findPeripheral(for: recipientId) else {
            //  Proactively try to connect if we don't have a connection
            // This helps resolve cases where fragments are queued but connection isn't established
            if logThrottler.shouldLog(key: "missing_peripheral_\(recipientId)", interval: 5.0) {
                print("[BleManager] ⚠️ No connected peripheral for recipient: \(recipientId) - attempting to find and connect")
                emitDiagnostic("warning", "No connected peripheral for BLE fragment - attempting connection", context: ["recipientId": recipientId])
            }
            
            // Try to find the peripheral and connect
            if let identifier = connections.peripheralIdentifier(for: recipientId) {
                // We know the UUID but don't have a connection - try to reconnect.
                //
                // Read `discoveredPeripherals` on main: it is a plain
                // Dictionary the CoreBluetooth delegates mutate there, and both
                // callers of this method run on `fragmentQueue`. The identical
                // reconnect in `drainAndSendFragments` already hops for exactly
                // this reason; this site was missed. Async is fine — the
                // reconnect is advisory and this path returns false either way.
                DispatchQueue.main.async { [weak self] in
                    guard let self = self,
                          let peripheral = self.discoveredPeripherals[identifier] else { return }
                    self.performConnectionAttempt(to: peripheral, reason: "fragment_send")
                }
            } else {
                // We don't even know the UUID - this is a more serious issue
                // The device ID might not be resolved yet
                print("[BleManager] ⚠️ Cannot find peripheral UUID for recipient: \(recipientId)")
            }
            return false
        }
        
        //  Validate connection state before attempting to send
        guard peripheral.state == .connected else {
            if logThrottler.shouldLog(key: "peripheral_not_connected_\(recipientId)", interval: 5.0) {
                print("[BleManager] ⚠️ Peripheral for \(recipientId) is not connected (state: \(peripheral.state.rawValue))")
                emitDiagnostic("warning", "Peripheral not connected", context: [
                    "recipientId": recipientId,
                    "state": peripheral.state.rawValue
                ])
            }
            // Try to reconnect
            attemptConnection(to: peripheral, reason: "fragment_send_reconnect")
            return false
        }
        
        guard let (service, characteristic) = findMessageCharacteristic(on: peripheral) else {
            if logThrottler.shouldLog(key: "missing_char_\(recipientId)", interval: 5.0) {
                print("[BleManager] ⚠️ Message characteristic not found for recipient: \(recipientId) - may need to discover services")
                emitDiagnostic("warning", "Message characteristic not found - discovering services", context: ["recipientId": recipientId])
            }
            // Try to discover services if not already discovered
            if peripheral.services == nil || peripheral.services?.isEmpty == true {
                peripheral.discoverServices([SERVICE_UUID])
            }
            // The floor under every other way to be here (a service with no
            // characteristics, an instance that is gone): none of them ends on
            // its own, and a link with nowhere to write is as dead as one
            // whose buffer never drains.
            noteRefusedWrite(on: peripheral, recipientId: recipientId, cause: "no message characteristic")
            return false
        }
        
        if #available(iOS 11.0, *) {
            if !peripheral.canSendWriteWithoutResponse {
                if logThrottler.shouldLog(key: "write_backpressure_\(recipientId)", interval: 2.0) {
                    print("[BleManager] Cannot send fragment yet, write buffer full for recipient: \(recipientId)")
                    emitDiagnostic("info", "BLE write buffer full, retrying", context: ["recipientId": recipientId])
                }
                noteRefusedWrite(on: peripheral, recipientId: recipientId, cause: "write buffer full")
                return false
            }
        }
        
        peripheral.writeValue(data, for: characteristic, type: .withoutResponse)
        writeStallPolicy.noteWritable(peripheral.identifier)
        meshController.markPeerActive(recipientId)
        meshController.markPeerActive(deviceId)
        return true
    }
    
    /// Counts a refused write toward the link's stall, and tears the link down
    /// to reconnect once it has refused everything for the whole threshold
    /// (`BleWriteStallPolicy`). Any thread.
    private func noteRefusedWrite(on peripheral: CBPeripheral, recipientId: String, cause: String) {
        guard writeStallPolicy.noteRefused(peripheral.identifier) else { return }
        print("[BleManager] ⚠️ No write taken for \(Int(BleWriteStallPolicy.defaultStallSeconds)) s on \(peripheral.identifier) (\(cause)); tearing the link down to reconnect")
        // Which links the peer had when the write side died, for the open
        // question of what stalls it (a second link between the same two
        // radios is the suspect).
        let others = otherLiveLinks(of: recipientId, excluding: peripheral.identifier)
        print("[BleManager] Stall on \(peripheral.identifier): peer's other live links \(others.map { $0.uuidString })")
        emitDiagnostic("warning", "BLE link refused every write; tearing it down", context: [
            "recipientId": recipientId,
            "identifier": peripheral.identifier.uuidString,
            "cause": cause,
            "stallSeconds": BleWriteStallPolicy.defaultStallSeconds,
            "otherLiveLinks": others.map { $0.uuidString }
        ])
        DispatchQueue.main.async { [weak self] in
            self?.centralManager?.cancelPeripheralConnection(peripheral)
        }
    }

    private func findPeripheral(for recipientId: String) -> CBPeripheral? {
        guard let identifier = connections.peripheralIdentifier(for: recipientId) else {
            return nil
        }
        return connections.connectedPeripheral(for: identifier)
    }
    
    private func findMessageCharacteristic(on peripheral: CBPeripheral) -> (CBService, CBCharacteristic)? {
        guard let service = handshakeService(on: peripheral),
              let characteristic = service.characteristics?.first(where: { $0.uuid == MESSAGE_CHAR_UUID }) else {
            return nil
        }
        return (service, characteristic)
    }

    /// The instance of the service this link talks to, re-resolved from
    /// `peripheral.services` on every call. The first (and only) one for a
    /// link with one instance, exactly as before selection existed; the bound
    /// one for a link with several; none while a link is still choosing, or
    /// once its bound instance has gone.
    private func handshakeService(on peripheral: CBPeripheral) -> CBService? {
        switch serviceInstanceBinding(for: peripheral.identifier) {
        case nil:
            return peripheral.services?.first(where: { $0.uuid == SERVICE_UUID })
        case .choosing?, .dropping?:
            return nil
        case .bound(let bound)?:
            return peripheral.services?.first(where: { $0 === bound })
        }
    }
    
    private func handleReceivedData(_ data: Data, senderId: String?, centralId: UUID? = nil) {
        fragmentQueue.async { [weak self] in
            guard let self = self else { return }
            
            // If sender ID is missing but we have a central ID, queue the fragment
            if senderId == nil, let centralId = centralId {
                if self.logThrottler.shouldLog(key: "queue_pending_fragment_\(centralId.uuidString)", interval: 10) {
                    print("[BleManager] Queueing fragment while waiting for device ID (central: \(centralId))")
                    self.emitDiagnostic("info", "Queued BLE fragment pending device ID", context: [
                        "central": centralId.uuidString,
                        "length": data.count
                    ])
                }
                // Queue fragment to process later when device ID is available.
                // Overflow policy (whole-buffer drop) lives in the store.
                self.inboundFragments.enqueue(centralId, data)

                // Clean up old pending fragments
                self.cleanupPendingFragments()
                
                // Try to read device ID if not already reading
                if self.connections.centralDeviceId(for: centralId) == nil && self.connections.peripheralDeviceId(for: centralId) == nil {
                    self.ensureDeviceId(for: centralId)
                }
                return
            }
            
            guard let senderId = senderId else {
                // Only log if we don't have a central ID to queue for
                if centralId == nil {
                    if self.logThrottler.shouldLog(key: "missing_sender_fallback", interval: 10) {
                        print("[BleManager] Missing sender ID for received fragment")
                        self.emitDiagnostic("warning", "Dropped BLE fragment without sender ID", context: ["length": data.count])
                    }
                }
                return
            }

            // If there are pending fragments for this sender, append to maintain ordering.
            // processPendingFragments() will handle them all in FIFO order.
            if let centralId = centralId,
               self.inboundFragments.enqueueIfPending(centralId, data) {
                return
            }

            let bytes = [UInt8](data)
            self.meshController.markPeerActive(senderId)
            self.meshController.markPeerActive(self.deviceId)

            do {
                print("[BleManager] 📥 RECEIVED FRAGMENT from \(senderId), size: \(data.count)")
                self.emitDiagnostic("info", "Fragment received from BLE", context: [
                    "senderId": senderId,
                    "fragmentSize": data.count
                ])
                
                try self.protocolInstance.bleFragmentReceived(senderId: senderId, fragment: bytes)
                print("[BleManager] ✅ Fragment processed successfully for sender: \(senderId)")
                
                //  Check for ALL completed messages (not just one)
                // The protocol may have queued multiple messages, so we need to drain the queue
                var messageCount = 0
                while let completedMessage = self.protocolInstance.receiveMessage() {
                    messageCount += 1
                    print("[BleManager] 🎉 COMPLETE MESSAGE #\(messageCount) ASSEMBLED FROM FRAGMENTS!")
                    print("[BleManager] 📬 Received message: \(completedMessage)")
                    self.emitDiagnostic("info", "Complete message assembled from fragments", context: [
                        "senderId": senderId,
                        "messageContent": completedMessage,
                        "messageNumber": messageCount
                    ])
                }
                
                if messageCount == 0 {
                    print("[BleManager] 📦 Fragment processed, waiting for more fragments to complete message")
                } else {
                    print("[BleManager] ✅ Processed \(messageCount) complete message(s) from fragments")
                }
            } catch {
                print("[BleManager] ❌ Error processing fragment from \(senderId): \(error)")
                self.emitDiagnostic("error", "Error processing received fragment", context: [
                    "senderId": senderId,
                    "fragmentSize": data.count,
                    "error": error.localizedDescription
                ])
            }
        }
    }
    
    private func processPendingFragments(for centralId: UUID, deviceId: String) {
        // A device-id just resolved for this link. If the peer is notify-reachable,
        // clamp the Rust fragmenter to the NOTIFY link's payload (min with any
        // central-write link) and flush any queued NOTIFY fragments. Runs on the
        // caller's (main) queue — every caller is a CoreBluetooth delegate — which is
        // required: `pumpNotifyOutbound` drives CBPeripheralManager. This is not
        // gated on inbound fragments existing, so it also covers a central that
        // subscribed before we knew its device-id.
        reflectEgressMtu(forDeviceId: deviceId)
        pumpNotifyOutbound()
        fragmentQueue.async { [weak self] in
            guard let self = self else { return }
            let fragments = self.inboundFragments.drain(centralId)
            if fragments.isEmpty {
                // No fragments for this central ID - this is normal
                return
            }

            print("[BleManager] 🔄 Processing \(fragments.count) pending fragments for device \(deviceId) (central: \(centralId))")
            self.emitDiagnostic("info", "Processing pending fragments", context: [
                "deviceId": deviceId,
                "centralId": centralId.uuidString,
                "fragmentCount": fragments.count
            ])
            
            let role = self.connections.consumePendingRole(for: centralId) ?? self.connections.connectionRole(for: deviceId) ?? .member
            self.meshController.registerConnection(peerId: deviceId, role: role)
            self.connections.setConnectionRole(role, for: deviceId)
            self.meshController.markPeerActive(deviceId)
            self.meshController.markPeerActive(self.deviceId)
            // `refreshSelfMetrics` reads `peripheralRSSI` — a plain Dictionary
            // that the CoreBluetooth delegates mutate on main — and samples
            // `UIDevice.batteryLevel`, which is UIKit. Both were being touched
            // from this queue: an unsynchronised cross-thread read and a UIKit
            // call off the main thread. Hop for both, along with the RSSI read
            // just below it. Fire-and-forget telemetry, so async costs nothing.
            DispatchQueue.main.async {
                self.refreshSelfMetrics()
                if let rssi = self.peripheralRSSI[centralId] {
                    self.meshController.updatePeerMetrics(peerId: deviceId, metrics: MeshController.PeerMetrics(rssi: Int(rssi)))
                }
                self.refreshAdvertising(reason: "membership_change")
            }
            
            //  Process all queued fragments and check for completed messages
            // This is essential for Android → iOS messages that were queued
            for data in fragments {
                let bytes = [UInt8](data)
                do {
                    print("[BleManager] 📥 Processing queued fragment from \(deviceId), size: \(data.count)")
                    try self.protocolInstance.bleFragmentReceived(senderId: deviceId, fragment: bytes)
                    self.meshController.markPeerActive(deviceId)
                    self.meshController.markPeerActive(self.deviceId)
                    
                    // Check for ALL completed messages (not just one)
                    // The protocol may have queued multiple messages
                    var messageCount = 0
                    while let completedMessage = self.protocolInstance.receiveMessage() {
                        messageCount += 1
                        print("[BleManager] 🎉 COMPLETE MESSAGE #\(messageCount) ASSEMBLED FROM QUEUED FRAGMENTS!")
                        print("[BleManager] 📬 Received message: \(completedMessage)")
                        self.emitDiagnostic("info", "Complete message assembled from queued fragments", context: [
                            "senderId": deviceId,
                            "messageContent": completedMessage,
                            "messageNumber": messageCount
                        ])
                    }
                    if messageCount > 0 {
                        print("[BleManager] ✅ Processed \(messageCount) complete message(s) from queued fragments")
                    }
                } catch {
                    print("[BleManager] ❌ Error processing pending fragment from \(deviceId): \(error)")
                    self.emitDiagnostic("error", "Error processing pending fragment", context: [
                        "deviceId": deviceId,
                        "error": error.localizedDescription
                    ])
                }
            }
            
            print("[BleManager] ✅ Finished processing \(fragments.count) pending fragments for device \(deviceId)")
        }
    }
    
    private func cleanupPendingFragments() {
        // Idle-window eviction at WHOLE-BUFFER granularity, keyed on each
        // buffer's newest fragment — the rationale now lives on
        // `InboundFragmentBuffer.evictExpired()`, along with a test that pins
        // it (a still-arriving multi-fragment message must survive).
        inboundFragments.evictExpired()
    }

    private func pruneMeshObservations(now: Date = Date()) {
        lastSeenMeshAdvertisements = lastSeenMeshAdvertisements.filter { now.timeIntervalSince($0.value.timestamp) <= MESH_OBSERVATION_TTL }
        unknownBootstrapAttempts = unknownBootstrapAttempts.filter { now.timeIntervalSince($0.value) <= 60.0 }
        
    }
    
    // MARK: - Adaptive Scan Methods
    
    /// Updates the estimated visible peer count based on recent discoveries.
    private func updateVisiblePeerCount(now: Date) {
        // Only update periodically to avoid overhead
        if let lastUpdate = lastPeerCountUpdate, now.timeIntervalSince(lastUpdate) < 1.0 {
            return
        }
        lastPeerCountUpdate = now
        
        // Clean up old timestamps
        let windowStart = now.addingTimeInterval(-ADAPTIVE_PEER_COUNT_WINDOW)
        recentDiscoveryTimestamps = recentDiscoveryTimestamps.filter { $0 > windowStart }
        
        // Estimate peer count from unique discoveries in window
        // Also consider cached observations as a lower bound
        let recentCount = recentDiscoveryTimestamps.count
        let cachedCount = lastSeenMeshAdvertisements.count
        estimatedVisiblePeerCount = max(recentCount, cachedCount)
    }
    
    /// Records a peripheral discovery for density estimation.
    private func recordDiscoveryForDensity(now: Date) {
        recentDiscoveryTimestamps.append(now)
        updateVisiblePeerCount(now: now)
    }
    
    /// Checks if we should skip this peripheral based on RSSI filtering.
    /// Returns true if the signal is too weak and we're in a dense environment.
    private func shouldFilterByRssi(_ rssi: Int16) -> Bool {
        // During aggressive discovery phase, don't apply density-based filtering
        if let started = aggressiveDiscoveryStarted,
           Date().timeIntervalSince(started) < AGGRESSIVE_DISCOVERY_PHASE {
            // Only filter out extremely weak signals during aggressive phase
            return rssi < MINIMUM_RSSI_TO_CONNECT
        }
        
        // In dense networks, apply stricter RSSI filtering
        let threshold: Int16
        if estimatedMeshPeerCount > ADAPTIVE_HIGH_DENSITY_THRESHOLD {
            // Very dense - only consider strong signals
            threshold = -70
        } else if estimatedMeshPeerCount > ADAPTIVE_LOW_DENSITY_THRESHOLD {
            // Moderately dense - standard threshold
            threshold = ADAPTIVE_MIN_RSSI
        } else {
            // Sparse network - accept all signals
            return false
        }
        return rssi < threshold
    }
    
    /// Checks if we should throttle connection attempts based on rate limits.
    /// Returns true if we should skip this connection attempt.
    private func shouldThrottleConnection(to peripheral: UUID, now: Date) -> Bool {
        // During aggressive discovery phase, use much shorter cooldowns
        let isAggressivePhase = aggressiveDiscoveryStarted.map { now.timeIntervalSince($0) < AGGRESSIVE_DISCOVERY_PHASE } ?? false
        
        // Prune old entries
        let oneMinuteAgo = now.addingTimeInterval(-60.0)
        globalConnectionAttempts = globalConnectionAttempts.filter { $0 > oneMinuteAgo }
        
        let effectiveCooldown: TimeInterval = isAggressivePhase ? 5.0 : ADAPTIVE_COOLDOWN_PER_PERIPHERAL
        peripheralConnectionAttempts = peripheralConnectionAttempts.filter { 
            now.timeIntervalSince($0.value) < effectiveCooldown 
        }
        
        // Check per-peripheral cooldown
        if let lastAttempt = peripheralConnectionAttempts[peripheral],
           now.timeIntervalSince(lastAttempt) < effectiveCooldown {
            return true
        }
        
        // During aggressive phase, allow more connection attempts
        if isAggressivePhase {
            // Allow up to 3x the normal rate during aggressive phase
            let maxAttempts = ADAPTIVE_MAX_CONNECTIONS_PER_MINUTE * 3
            if globalConnectionAttempts.count >= maxAttempts {
                return true
            }
            return false
        }
        
        // In dense networks, apply global rate limiting
        if estimatedMeshPeerCount > ADAPTIVE_LOW_DENSITY_THRESHOLD {
            let maxAttempts = ADAPTIVE_MAX_CONNECTIONS_PER_MINUTE
            if globalConnectionAttempts.count >= maxAttempts {
                if logThrottler.shouldLog(key: "adaptive_rate_limit", interval: 5) {
                    print("[BleManager] Adaptive: rate limiting connections (\(globalConnectionAttempts.count)/\(maxAttempts) in last minute)")
                }
                return true
            }
        }
        
        return false
    }
    
    /// Records a connection attempt for rate limiting.
    private func recordConnectionAttempt(to peripheral: UUID, now: Date) {
        peripheralConnectionAttempts[peripheral] = now
        globalConnectionAttempts.append(now)
    }
    
    /// Returns true if a dense mesh should pass over `peripheral` for now; see `BleDensityPolicy`.
    private func shouldProbabilisticallySkip(_ peripheral: UUID, now: Date) -> Bool {
        BleDensityPolicy.shouldSkip(
            id: peripheral.uuidString,
            meshPeerCount: estimatedMeshPeerCount,
            now: now,
            lowThreshold: ADAPTIVE_LOW_DENSITY_THRESHOLD,
            highThreshold: ADAPTIVE_HIGH_DENSITY_THRESHOLD
        )
    }
    
    // MARK: - Smart Filtering for iOS ↔ Android Interoperability
    
    /// Determines if a discovered peripheral should be processed.
    /// This implements smart filtering since we scan without a service UUID filter
    /// (required for iOS ↔ Android interoperability).
    ///
    /// Accepts:
    /// - Devices advertising our service UUID (iOS devices)
    /// - Devices with our service data
    /// - Previously discovered mesh devices
    /// - Previously verified peer/device mappings
    /// - Strictly rate-limited bootstrap attempts for unknown connectable peripherals
    private func shouldProcessDiscoveredPeripheral(
        peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi: Int16,
        isConnectable: Bool,
        now: Date
    ) -> Bool {
        // 0. Skip devices previously verified as non-mesh via GATT
        if let nonMeshTimestamp = verifiedNonMeshDevices[peripheral.identifier] {
            if now.timeIntervalSince(nonMeshTimestamp) < NON_MESH_CACHE_TTL {
                logDiscoveryRejection(
                    peripheral: peripheral,
                    reason: "non_mesh_cache",
                    now: now,
                    context: ["ageMs": Int(now.timeIntervalSince(nonMeshTimestamp) * 1000)]
                )
                return false
            }
            // Entry expired, remove it and allow re-evaluation
            verifiedNonMeshDevices.removeValue(forKey: peripheral.identifier)
        }
        
        // 1. Check if device is advertising our service UUID
        if let serviceUUIDs = advertisementData[CBAdvertisementDataServiceUUIDsKey] as? [CBUUID] {
            if serviceUUIDs.contains(SERVICE_UUID) {
                return true
            }
        }
        
        // 2. Check for our service data (may come from scan response)
        if let serviceData = advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data] {
            if serviceData[SERVICE_UUID] != nil {
                return true
            }
        }
        
        // 2b. Check overflow service UUIDs - Android devices sometimes advertise in overflow area
        //     when the main advertisement packet is full
        if let overflowUUIDs = advertisementData[CBAdvertisementDataOverflowServiceUUIDsKey] as? [CBUUID] {
            if overflowUUIDs.contains(SERVICE_UUID) {
                return true
            }
        }
        
        // 2c. Check solicited service UUIDs - some Android devices use this
        if let solicitedUUIDs = advertisementData[CBAdvertisementDataSolicitedServiceUUIDsKey] as? [CBUUID] {
            if solicitedUUIDs.contains(SERVICE_UUID) {
                return true
            }
        }
        
        // 3. Check if this is a previously discovered mesh device
        if lastSeenMeshAdvertisements[peripheral.identifier] != nil {
            return true
        }
        
        // 4. Check if we already have this peripheral in our discovered list
        //    (previously connected or successfully verified via GATT)
        if discoveredPeripherals[peripheral.identifier] != nil {
            return true
        }
        
        // 5. Check if we already have a device ID mapping for this peripheral
        if connections.peripheralDeviceId(for: peripheral.identifier) != nil ||
           connections.centralDeviceId(for: peripheral.identifier) != nil {
            return true
        }

        // Controlled bootstrap for unknown connectable peripherals.
        // Missing advertisement keys are treated as unknown (not invalid), while
        // strict rate/rssi limits prevent broad probing.
        if shouldAllowUnknownBootstrap(
            peripheral: peripheral,
            advertisementData: advertisementData,
            rssi: rssi,
            isConnectable: isConnectable,
            now: now
        ) {
            if logThrottler.shouldLog(key: "bootstrap_allow_\(peripheral.identifier.uuidString)", interval: 30) {
                print("[BleManager] Allowing provisional bootstrap for \(peripheral.identifier) RSSI=\(rssi)")
                emitDiagnostic("debug", "Allowing provisional bootstrap candidate", context: [
                    "identifier": peripheral.identifier.uuidString,
                    "rssi": rssi,
                    "connectable": isConnectable
                ])
            }
            return true
        }
        
        // Filter out all other devices (not our mesh network)
        logDiscoveryRejection(
            peripheral: peripheral,
            reason: "unknown_candidate_blocked",
            now: now,
            context: [
                "rssi": rssi,
                "connectable": isConnectable,
                "hasServiceUUIDs": advertisementData[CBAdvertisementDataServiceUUIDsKey] != nil,
                "hasServiceData": advertisementData[CBAdvertisementDataServiceDataKey] != nil
            ]
        )
        return false
    }

    private func shouldAllowUnknownBootstrap(
        peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi: Int16,
        isConnectable: Bool,
        now: Date
    ) -> Bool {
        let hasAnyServiceKey =
            advertisementData[CBAdvertisementDataServiceUUIDsKey] != nil ||
            advertisementData[CBAdvertisementDataServiceDataKey] != nil ||
            advertisementData[CBAdvertisementDataOverflowServiceUUIDsKey] != nil ||
            advertisementData[CBAdvertisementDataSolicitedServiceUUIDsKey] != nil

        let lastAttempt = unknownBootstrapAttempts[peripheral.identifier]
        let oneMinuteAgo = now.addingTimeInterval(-60.0)
        let recentBootstrapAttempts = unknownBootstrapAttempts.values.filter { $0 > oneMinuteAgo }.count
        let recentConnectionAttempts = globalConnectionAttempts.filter { $0 > oneMinuteAgo }.count
        let shouldAllow = BleDiscoveryBootstrapPolicy.shouldAllowCandidate(
            isConnectable: isConnectable,
            currentConnectionCount: currentConnectionCount(),
            maxConnectionsPerDevice: MAX_CONNECTIONS_PER_DEVICE,
            estimatedVisiblePeerCount: estimatedVisiblePeerCount,
            densePeerThreshold: ADAPTIVE_HIGH_DENSITY_THRESHOLD,
            rssi: rssi,
            hasAnyServiceKey: hasAnyServiceKey,
            minRssiWithServiceKeys: UNKNOWN_BOOTSTRAP_MIN_RSSI,
            minRssiWithoutServiceKeys: UNKNOWN_BOOTSTRAP_MIN_RSSI_WITH_MISSING_KEYS,
            lastAttemptAt: lastAttempt,
            now: now,
            perDeviceCooldown: UNKNOWN_BOOTSTRAP_RATE_LIMIT,
            recentBootstrapAttempts: recentBootstrapAttempts,
            maxBootstrapAttemptsPerMinute: MAX_UNKNOWN_BOOTSTRAP_ATTEMPTS_PER_MINUTE,
            recentConnectionAttempts: recentConnectionAttempts,
            maxConnectionAttemptsPerMinute: ADAPTIVE_MAX_CONNECTIONS_PER_MINUTE
        )
        guard shouldAllow else { return false }

        unknownBootstrapAttempts[peripheral.identifier] = now
        return true
    }

    private func logDiscoveryRejection(
        peripheral: CBPeripheral,
        reason: String,
        now: Date,
        context: [String: Any] = [:]
    ) {
        let key = "reject_\(reason)_\(peripheral.identifier.uuidString)"
        guard logThrottler.shouldLog(key: key, interval: 30, now: now) else { return }
        print("[BleManager] Skipping discovered peripheral \(peripheral.identifier) (\(reason))")
        emitDiagnostic("debug", "Skipping discovered BLE peripheral", context: context.merging([
            "identifier": peripheral.identifier.uuidString,
            "reason": reason
        ]) { current, _ in current })
    }

    private func identifierForNodeHash(_ nodeHash: UInt64) -> UUID? {
        for (identifier, observation) in lastSeenMeshAdvertisements where observation.advertisement.nodeIdHash == nodeHash {
            return identifier
        }
        return nil
    }
    
    /// Computes a hash of the advertisement data for duplicate detection.
    /// Uses peripheral ID, RSSI bucket, and key advertisement data.
    private func computeAdvertisementHash(peripheral: CBPeripheral, advertisementData: [String: Any], rssi: Int16) -> Int {
        var hasher = Hasher()
        hasher.combine(peripheral.identifier)
        // Use RSSI buckets of 5 dBm to avoid hash changes from minor signal fluctuations
        hasher.combine(rssi / 5)
        
        // Include service UUIDs if present
        if let serviceUUIDs = advertisementData[CBAdvertisementDataServiceUUIDsKey] as? [CBUUID] {
            for uuid in serviceUUIDs {
                hasher.combine(uuid.uuidString)
            }
        }
        
        // Include service data if present
        if let serviceData = advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data] {
            for (uuid, data) in serviceData {
                hasher.combine(uuid.uuidString)
                hasher.combine(data)
            }
        }
        
        return hasher.finalize()
    }

    private func maybeHandleRebalance(reason: String) {
        pruneMeshObservations()
        guard let directive = meshController.evaluateRebalance() else { return }

        if let evictPeerId = directive.decision.evictPeerId {
            self.evictPeer(evictPeerId, reason: "rebalance_\(reason)")
        }

        guard meshController.connectionBudgetAvailable() || directive.decision.evictPeerId != nil else { return }
        guard currentConnectionCount() < MAX_CONNECTIONS_PER_DEVICE else { return }

        guard let identifier = identifierForNodeHash(directive.candidate.nodeIdHash),
              let peripheral = discoveredPeripherals[identifier] else {
            return
        }

        let desiredRole: MeshController.MeshRole = directive.decision.intent == .interCluster ? .bridge : .member
        connections.setPendingRole(desiredRole, for: identifier)
        attemptConnection(to: peripheral, reason: "rebalance", desiredRole: desiredRole)
    }
    
    private func readDeviceId(from peripheral: CBPeripheral) {
        guard let service = handshakeService(on: peripheral),
              let characteristic = service.characteristics?.first(where: { $0.uuid == DEVICE_ID_CHAR_UUID }) else {
            return
        }
        
        peripheral.readValue(for: characteristic)
    }
}

// MARK: - CBCentralManagerDelegate

extension BleManager: CBCentralManagerDelegate {
    
    /// State restoration: called before `centralManagerDidUpdateState` when iOS
    /// relaunches the app after termination. iOS hands back every peripheral
    /// the app had a live or pending connect request on, including UUIDs
    /// whose owners are long gone — a common dev-loop symptom is that every
    /// `node relay.js` restart mints a fresh peripheral UUID, and blindly
    /// re-issuing `connect(...)` on the whole restored list keeps the OS
    /// burning battery chasing dead UUIDs (visible symptom: the phone will
    /// not discover a legitimate new peer until the app is reinstalled).
    ///
    /// Gate the reconnect on a persisted per-peripheral last-seen timestamp:
    /// restore the peripherals still worth reaching, and for the rest call
    /// `cancelPeripheralConnection` to clear iOS's queued connect request. A
    /// peripheral that comes back into range advertises again and takes the
    /// normal `didDiscover` → `connect` path.
    ///
    /// A peripheral handed back in `.connected` state is never aged out: the
    /// link is alive at this instant, and it is very likely the reason iOS
    /// relaunched us. Only pending connects are judged on the timestamp,
    /// because nothing refreshes one while the app is dead.
    ///
    /// Nor is that timestamp compared against the relaunch clock. The
    /// comparison is against the last advertisement this app received while it
    /// was scanning, which is the only observation that proves it was in a
    /// position to see anything at all. See
    /// PeripheralRestorationAgeOutPolicy.swift.
    public func centralManager(_ central: CBCentralManager, willRestoreState dict: [String: Any]) {
        print("[BleManager] Restoring central manager state")
        emitDiagnostic("info", "Central manager restoring state", context: [
            "keys": Array(dict.keys)
        ])

        guard let peripherals = dict[CBCentralManagerRestoredStatePeripheralsKey] as? [CBPeripheral] else {
            pendingRestoredPeripherals = [:]
            return
        }

        // `uniquingKeysWith:` rather than `uniqueKeysWithValues:`. This runs
        // during launch, usually a background relaunch, and the trapping
        // initializer would turn a duplicated identifier from the OS into an
        // abort before the app is up. There is no upside to trapping here.
        // A connected duplicate wins the tie: the partition treats `.connected`
        // as decisive, so discarding that instance in favour of a pending one
        // carrying the same identifier would throw away the evidence.
        let indexed = Dictionary(
            peripherals.map { ($0.identifier, $0) },
            uniquingKeysWith: { first, second in first.state == .connected ? first : second }
        )
        pendingRestoredPeripherals = indexed

        print("[BleManager] Holding \(pendingRestoredPeripherals.count) restored peripheral(s) until powered on")
        emitDiagnostic("info", "Held restored peripherals until central is powered on", context: [
            "totalCount": peripherals.count,
            "heldCount": pendingRestoredPeripherals.count
        ])
    }

    /// Applies the restoration decision captured by `willRestoreState`.
    ///
    /// Called from the `.poweredOn` branch of `centralManagerDidUpdateState`,
    /// which is the first moment CoreBluetooth will accept the commands this
    /// issues. See `pendingRestoredPeripherals` for why they cannot be issued
    /// where the list arrives.
    private func applyPendingRestoration(_ central: CBCentralManager) {
        let indexed = pendingRestoredPeripherals
        pendingRestoredPeripherals = [:]
        guard !indexed.isEmpty else { return }

        let partition = peripheralRestorationPolicy.partitionRestored(
            candidates: indexed.values.map {
                PeripheralRestorationCandidate(
                    uuid: $0.identifier,
                    isConnected: $0.state == .connected
                )
            },
            now: Date()
        )

        emitDiagnostic("info", "Partitioned restored peripherals", context: [
            "totalCount": indexed.count,
            "freshCount": partition.fresh.count,
            "staleCount": partition.stale.count,
            "recordedCount": peripheralRestorationPolicy.recordedPeripheralCount()
        ])

        for uuid in partition.fresh {
            guard let peripheral = indexed[uuid] else { continue }
            peripheral.delegate = self
            discoveredPeripherals[peripheral.identifier] = peripheral

            print("[BleManager] Restored peripheral (fresh): \(peripheral.identifier), state: \(peripheral.state.rawValue)")
            emitDiagnostic("info", "Restored peripheral from state restoration", context: [
                "identifier": peripheral.identifier.uuidString,
                "state": peripheral.state.rawValue
            ])

            if peripheral.state == .connected {
                // `connections` is the set of links that exist, not the set we
                // want: it feeds `currentConnectionCount()` against
                // MAX_CONNECTIONS_PER_DEVICE, and `performConnectionAttempt`
                // returns early for anything registered in it. Registering a
                // peripheral that is only `.connecting` would spend a
                // connection slot on a link that may never form and would
                // disable the retry path that is supposed to chase it, so the
                // pending branch below leaves registration to `didConnect`,
                // exactly like every other connect this class issues.
                connections.registerPeripheral(peripheral)
                peripheral.discoverServices([SERVICE_UUID])
            } else {
                central.connect(peripheral, options: nil)
            }
        }

        for uuid in partition.stale {
            guard let peripheral = indexed[uuid] else { continue }
            print("[BleManager] Dropping stale restored peripheral: \(peripheral.identifier), state: \(peripheral.state.rawValue)")
            emitDiagnostic("info", "Dropped stale restored peripheral", context: [
                "identifier": peripheral.identifier.uuidString,
                "state": peripheral.state.rawValue
            ])
            // Clears the OS-side connect request so bluetoothd stops chasing
            // this UUID. Safe on any state, including a peripheral that was
            // never actually connected — iOS just drops the queued request.
            central.cancelPeripheralConnection(peripheral)
        }
    }
    
    public func centralManagerDidUpdateState(_ central: CBCentralManager) {
        let stateString: String
        var authStatus = "unknown"
        
        if #available(iOS 13.1, *) {
            let authorization = CBCentralManager.authorization
            switch authorization {
            case .notDetermined:
                authStatus = "notDetermined"
            case .restricted:
                authStatus = "restricted"
            case .denied:
                authStatus = "denied"
            case .allowedAlways:
                authStatus = "allowedAlways"
            @unknown default:
                authStatus = "unknown"
            }
        }
        
        switch central.state {
        case .unknown:
            stateString = "unknown"
        case .resetting:
            stateString = "resetting"
        case .unsupported:
            stateString = "unsupported"
        case .unauthorized:
            stateString = "unauthorized"
        case .poweredOff:
            stateString = "poweredOff"
        case .poweredOn:
            stateString = "poweredOn"
        @unknown default:
            stateString = "unknown"
        }
        
        print("[BleManager] Central state: \(stateString), authorization: \(authStatus)")
        emitDiagnostic("info", "Central manager state changed", context: [
            "state": stateString,
            "stateRaw": central.state.rawValue,
            "authorization": authStatus
        ])
        
        switch central.state {
        case .poweredOn:
            // Check authorization status on iOS 13.1+
            if #available(iOS 13.1, *) {
                let authorization = CBCentralManager.authorization
                switch authorization {
                case .denied, .restricted:
                    print("[BleManager] ⚠️ Bluetooth permission denied or restricted")
                    emitDiagnostic("error", "Bluetooth permission denied", context: ["authorization": authStatus])
                    centralReady = false
                    // Nothing will ever apply these: without permission the
                    // central never reaches a state that accepts a command,
                    // and a later grant restarts the transport. Drop them
                    // rather than hold CBPeripheral references for the life of
                    // the process, matching `stop()`.
                    pendingRestoredPeripherals = [:]
                    updateState(.unavailable)
                    notifyBleStatus(false)
                    return
                    
                case .notDetermined:
                    print("[BleManager] 🔔 Bluetooth permission not determined yet, waiting for user response...")
                    emitDiagnostic("info", "Waiting for Bluetooth permission", context: ["authorization": authStatus])
                    // Permission prompt should be showing now
                    // Will get called again when user responds
                    return
                    
                case .allowedAlways:
                    print("[BleManager] ✅ Bluetooth permission granted")
                    emitDiagnostic("info", "Bluetooth permission granted", context: ["authorization": authStatus])
                    
                @unknown default:
                    print("[BleManager] ⚠️ Unknown authorization state")
                    emitDiagnostic("warning", "Unknown authorization state", context: ["authorization": authStatus])
                }
            }
            
            centralReady = true
            // Ahead of the scan, and only here: this is the first point the
            // central will accept the connects and cancels the restoration
            // decision is made of.
            //
            // Before `startScanning` so the decision is taken against the
            // state as it stood at relaunch, before this process's own
            // activity writes into the last-seen map. Nothing the scan does
            // today would change the outcome — its
            // `retrieveConnectedPeripherals` sweep records `.linkActivity`,
            // which refreshes records without moving the age-out cutoff, and
            // the peripherals it touches are connected ones the partition
            // short-circuits anyway. The ordering is the cheap guarantee that
            // a future sighting added to the scan path cannot quietly decide
            // a restoration that is already in flight.
            applyPendingRestoration(central)
            startScanning(reason: "central_powered_on")
            emitDiagnostic("info", "Central manager powered on and ready")
            
            // Drain any fragments that may have queued while BLE was unavailable
            drainAndSendFragments()
            
            // If both central and peripheral are ready, mark as running
            // `.unavailable` too: after Bluetooth is powered off and back on, the
            // core must hear bleStatusChanged(true) again or it never routes
            // outbound traffic to BLE (inbound still arrives via the delegates).
            if peripheralReady && (state == .starting || state == .unavailable) {
                updateState(.running)
                print("[BleManager] ✅ BLE Manager ready - dispatching bleStatusChanged(true)")
                // "dispatched", not "called": the FFI now runs on the protocol
                // queue, so this returns before the core has been told. Reading
                // these as a completion is how you mis-time a hang.
                notifyBleStatus(true)
                emitDiagnostic("info", "Dispatched protocol.bleStatusChanged(true)")
            }
            
        // `.resetting` too: any state below poweredOff invalidates every
        // CBPeripheral, and a reset can return straight to poweredOn.
        case .poweredOff, .resetting:
            print("[BleManager] ⚠️ Bluetooth is \(stateString)")
            centralReady = false
            stopScanning(reason: "central_powered_off")
            dropLinksAfterRadioLoss()
            updateState(.unavailable)
            notifyBleStatus(false)
            emitDiagnostic("warning", "Bluetooth is powered off or resetting", context: ["state": stateString])
            
        case .unauthorized:
            print("[BleManager] ⚠️ Bluetooth is unauthorized")
            centralReady = false
            stopScanning(reason: "central_unauthorized")
            updateState(.unavailable)
            notifyBleStatus(false)
            emitDiagnostic("error", "Bluetooth is unauthorized", context: ["state": stateString, "authorization": authStatus])
            
        case .unsupported:
            print("[BleManager] ⚠️ Bluetooth is not supported on this device")
            centralReady = false
            stopScanning(reason: "central_unsupported")
            updateState(.unavailable)
            notifyBleStatus(false)
            emitDiagnostic("error", "Bluetooth is not supported", context: ["state": stateString])
            
        case .unknown:
            print("[BleManager] ❓ Bluetooth state is unknown")
            emitDiagnostic("info", "Bluetooth state is unknown", context: ["state": stateString])
            
        @unknown default:
            print("[BleManager] ❓ Bluetooth state is unknown (default)")
            emitDiagnostic("warning", "Unknown Bluetooth state", context: ["state": stateString])
        }
    }
    
    public func centralManager(_ central: CBCentralManager, didDiscover peripheral: CBPeripheral, advertisementData: [String: Any], rssi RSSI: NSNumber) {
        let rssiValue = RSSI.int16Value
        markDiscoveryEvent()
        
        let now = Date()
        
        // Adaptive scanning: track discoveries for density estimation
        recordDiscoveryForDensity(now: now)
        
        // Live signal strength, above the duplicate check: that check skips a
        // repeat within the same 5 dB bucket for a second, which sheds work
        // but would also bias the readings toward bucket changes. The policy's
        // own throttle keeps this to about four calls a second per peripheral.
        // The core attributes the reading to a linked peer, by this link or by
        // the node hash an Android peer carries in its scan response (Android
        // re-advertises from a new address on every link change, so its
        // advertisements soon match no link of ours), and drops anything
        // else, so no mesh gate is needed in
        // front of it. Off the main thread, like every protocol call here.
        let linkedPeerId = connections.peripheralDeviceId(for: peripheral.identifier)
        let advertisedHash = (advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data])?[SERVICE_UUID]
        if PeerRssiFeedPolicy.admit(&lastRssiFeedAt, id: peripheral.identifier, now: now,
                                    linked: linkedPeerId != nil, hasServiceData: advertisedHash != nil) {
            let reading = rssiValue
            onProtocolQueue { [weak self] in
                self?.protocolInstance.blePeerRssi(
                    peerId: linkedPeerId,
                    nodeHash: advertisedHash.map { [UInt8]($0) },
                    rssi: reading
                )
            }
        }

        // Duplicate advertisement detection - avoid processing identical advertisements
        // This improves performance in dense networks where the same device may be seen many times
        let advertHash = computeAdvertisementHash(peripheral: peripheral, advertisementData: advertisementData, rssi: rssiValue)
        if let cached = recentAdvertisementHashes[peripheral.identifier] {
            // If we've seen this exact advertisement recently, skip processing
            if cached.hash == advertHash && now.timeIntervalSince(cached.timestamp) < 1.0 {
                return
            }
        }
        recentAdvertisementHashes[peripheral.identifier] = (hash: advertHash, timestamp: now)
        
        // Prune old advertisement cache entries periodically
        if recentAdvertisementHashes.count > 100 {
            let cutoff = now.addingTimeInterval(-30.0)
            recentAdvertisementHashes = recentAdvertisementHashes.filter { $0.value.timestamp > cutoff }
        }
        
        // Smart filtering for iOS ↔ Android interoperability
        // Since we scan without a service UUID filter (for Android compatibility),
        // we need to filter discovered peripherals here instead.
        let isConnectable: Bool
        if #available(iOS 13.0, *) {
            isConnectable = (advertisementData[CBAdvertisementDataIsConnectable] as? NSNumber)?.boolValue ?? true
        } else {
            isConnectable = true
        }

        let shouldProcess = shouldProcessDiscoveredPeripheral(
            peripheral: peripheral,
            advertisementData: advertisementData,
            rssi: rssiValue,
            isConnectable: isConnectable,
            now: now
        )
        
        if !shouldProcess {
            return
        }

        // Recorded here, above the two adaptive filters, deliberately.
        //
        // This is the observation the restoration age-out is built on: "this
        // app was scanning, and it saw this peripheral." Both filters below
        // are load shedding — they drop work, not observations — and
        // `shouldProbabilisticallySkip` passes over up to 80% of the visible
        // peers for a minute at a time in a scan that reads as dense.
        // Recording after them would therefore hide those peers while their
        // neighbours moved the age-out cutoff forward every second.
        // Those peers would read as "went quiet while we were watching" at the
        // next restoration and lose the pending connect that is the only way
        // iOS wakes this app when one of them reappears — although they had
        // been advertising the entire time.
        //
        // Still below the `shouldProcess` gate, though. That gate is what
        // makes this a mesh peripheral rather than any BLE device in radio
        // range, and it admits every peer already known to be one; only the
        // unknown-bootstrap path below it is rate limited. Recording above it
        // would spend the 200-entry cap on passing headphones.
        peripheralRestorationPolicy.recordSeen(uuid: peripheral.identifier, at: now, source: .advertisement)
        lastAdvertisedAt[peripheral.identifier] = now

        // Mesh density is counted here too, for the same reasons: after the
        // gate, so it counts mesh candidates and not every Bluetooth device in
        // range, and above the filters it drives.
        estimatedMeshPeerCount = max(
            BleDensityPolicy.recordAndCount(&recentMeshCandidates, id: peripheral.identifier.uuidString, now: now, window: ADAPTIVE_PEER_COUNT_WINDOW),
            lastSeenMeshAdvertisements.count
        )

        // Adaptive scanning: early RSSI filtering in dense networks
        if shouldFilterByRssi(rssiValue) {
            if logThrottler.shouldLog(key: "adaptive_rssi_filter", interval: 10) {
                print("[BleManager] Adaptive: filtering weak signal (\(rssiValue)dBm) in dense network (\(estimatedMeshPeerCount) peers)")
            }
            return
        }
        
        // Adaptive scanning: probabilistic filtering in very dense networks
        if shouldProbabilisticallySkip(peripheral.identifier, now: now) {
            return // Silently skip to reduce log spam in dense networks
        }
        
        discoveredPeripherals[peripheral.identifier] = peripheral
        peripheralRSSI[peripheral.identifier] = rssiValue

        if discoveryLogTimestamps[peripheral.identifier] == nil || (now.timeIntervalSince(discoveryLogTimestamps[peripheral.identifier]!) > 30) {
            discoveryLogTimestamps[peripheral.identifier] = now
            print("[BleManager] Discovered peripheral: \(peripheral.identifier) RSSI=\(rssiValue) (density: \(estimatedVisiblePeerCount))")
            emitDiagnostic("info", "Discovered BLE peripheral", context: [
                "identifier": peripheral.identifier.uuidString,
                "rssi": rssiValue,
                "connectable": isConnectable,
                "visiblePeers": estimatedVisiblePeerCount
            ])
        }

        let serviceData = (advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data])?[SERVICE_UUID]
        let meshMetadata = MeshAdvertisementData.decode(serviceData)
        if let metadata = meshMetadata {
            lastSeenMeshAdvertisements[peripheral.identifier] = MeshObservation(advertisement: metadata, rssi: Int(rssiValue), timestamp: now)
        }
        pruneMeshObservations(now: now)
        meshController.observeAdvertisement(meshMetadata, rssi: Int(rssiValue))

        // When there's no metadata (iOS/Android advertising without service data),
        // still try to connect - metadata will be exchanged via GATT after connection
        let decision: MeshController.MeshDecision
        if meshMetadata == nil {
            // No metadata in advertisement - allow basic connection to exchange info via GATT
            decision = MeshController.MeshDecision(
                intent: .intraCluster,
                reason: "no_metadata_in_advert",
                evictPeerId: nil
            )
        } else {
            decision = meshController.shouldInitiateOutbound(metadata: meshMetadata, rssi: Int(rssiValue))
        }
        
        guard decision.intent != .rejected else {
            if logThrottler.shouldLog(key: "mesh_skip_\(peripheral.identifier.uuidString)", interval: 15) {
                print("[BleManager] Skipping \(peripheral.identifier) due to \(decision.reason)")
            }
            return
        }
        
        // Adaptive scanning: rate limit connection attempts
        // Skip throttling for first-time discoveries with strong signals for faster connection
        let notSeenBefore = lastSeenMeshAdvertisements[peripheral.identifier] == nil
        let notConnected = connections.connectedPeripheral(for: peripheral.identifier) == nil
        let isFirstDiscovery = notSeenBefore && notConnected
        let hasStrongSignal = rssiValue >= -70
        
        if !isFirstDiscovery || !hasStrongSignal {
            if shouldThrottleConnection(to: peripheral.identifier, now: now) {
                if logThrottler.shouldLog(key: "adaptive_throttle_\(peripheral.identifier.uuidString)", interval: 30) {
                    print("[BleManager] Adaptive: throttling connection to \(peripheral.identifier)")
                }
                return
            }
        } else if isFirstDiscovery && hasStrongSignal {
            print("[BleManager] Fast-tracking first discovery with strong signal: \(peripheral.identifier) RSSI=\(rssiValue)")
            emitDiagnostic("info", "Fast-tracking first discovery", context: [
                "identifier": peripheral.identifier.uuidString,
                "rssi": rssiValue
            ])
        }

        let desiredRole: MeshController.MeshRole = (decision.intent == .interCluster) ? .bridge : .member

        if !meshController.connectionBudgetAvailable(), let evictPeerId = decision.evictPeerId {
            self.evictPeer(evictPeerId, reason: decision.reason)
        }

        guard meshController.connectionBudgetAvailable() else {
            if logThrottler.shouldLog(key: "mesh_budget_exhausted_ios", interval: 5) {
                print("[BleManager] Connection budget exhausted, skipping \(peripheral.identifier)")
            }
            return
        }
        
        // Record the connection attempt for rate limiting
        recordConnectionAttempt(to: peripheral.identifier, now: now)

        guard currentConnectionCount() < MAX_CONNECTIONS_PER_DEVICE else {
            if logThrottler.shouldLog(key: "mesh_conn_cap_ios", interval: 10) {
                print("[BleManager] Max connections reached, skipping \(peripheral.identifier)")
            }
            return
        }

        connections.setPendingRole(desiredRole, for: peripheral.identifier)
        attemptConnection(to: peripheral, reason: "discovery", rssi: rssiValue, desiredRole: desiredRole)
        maybeHandleRebalance(reason: "scan")
    }
    
    public func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        print("[BleManager] Connected to peripheral: \(peripheral.identifier)")
        emitDiagnostic("info", "Connected to BLE peripheral", context: ["identifier": peripheral.identifier.uuidString])

        connections.registerPeripheral(peripheral)
        // A new connection chooses its service instance afresh; the CBService
        // objects of an earlier one are not this link's.
        clearServiceInstanceSelection(for: peripheral.identifier)
        connectionAttemptTimestamps.removeValue(forKey: peripheral.identifier)
        connectTimeoutTokens.removeValue(forKey: peripheral.identifier)
        writeStallPolicy.forget(peripheral.identifier)
        connectionRetryCount.removeValue(forKey: peripheral.identifier) // Reset retry count on successful connection
        // `.linkActivity`, not `.advertisement`: a completed connect proves
        // this peer was reachable, not that the app was scanning, so it
        // refreshes this peripheral's record without moving the age-out cutoff
        // that every other peripheral is judged against.
        peripheralRestorationPolicy.recordSeen(uuid: peripheral.identifier, at: Date(), source: .linkActivity)

        // Discover services
        peripheral.discoverServices([SERVICE_UUID])
    }
    
    public func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        print("[BleManager] Failed to connect to peripheral: \(error?.localizedDescription ?? "unknown")")
        
        // Increment retry count and calculate backoff
        let retryCount = (connectionRetryCount[peripheral.identifier] ?? 0) + 1
        connectionRetryCount[peripheral.identifier] = retryCount
        
        emitDiagnostic("error", "Failed to connect to BLE peripheral", context: [
            "identifier": peripheral.identifier.uuidString,
            "error": error?.localizedDescription ?? "unknown",
            "retryCount": retryCount
        ])
        connectionAttemptTimestamps.removeValue(forKey: peripheral.identifier)
        connectTimeoutTokens.removeValue(forKey: peripheral.identifier)
        _ = connections.consumePendingRole(for: peripheral.identifier)

        // The same rule as `didDisconnectPeripheral`: a peer linked on
        // another identifier is not redialled here (the dial cannot complete
        // while that link stands), and this identifier is retired.
        if retireIfLinkedElsewhere(peripheral.identifier, wasConnected: false) {
            return
        }
        
        // Give up after max retries
        guard retryCount <= MAX_CONNECTION_RETRIES else {
            print("[BleManager] Max retries (\(MAX_CONNECTION_RETRIES)) exceeded for \(peripheral.identifier), giving up")
            emitDiagnostic("warning", "Max connection retries exceeded", context: [
                "identifier": peripheral.identifier.uuidString,
                "retryCount": retryCount
            ])
            connectionRetryCount.removeValue(forKey: peripheral.identifier)
            return
        }
        
        // Exponential backoff: 5s, 10s, 20s, 40s, 60s (capped)
        let backoffInterval = min(MAX_RECONNECT_INTERVAL, MIN_RECONNECT_INTERVAL * pow(2.0, Double(retryCount - 1)))
        
        DispatchQueue.main.asyncAfter(deadline: .now() + backoffInterval) { [weak self] in
            guard let self = self, self.state == .running else { return }
            // Mirrors the disconnect retry below. A peripheral no longer in
            // `discoveredPeripherals` was dropped deliberately — by `stop()`,
            // or by the restoration age-out, which cancels the OS-side connect
            // request precisely so it stops being retried. Reconnecting here
            // re-arms what the age-out just cleared. (CoreBluetooth reports a
            // cancelled pending connect through `didDisconnectPeripheral`;
            // this guard holds whichever callback a cancel arrives on.)
            guard self.discoveredPeripherals[peripheral.identifier] != nil else { return }
            self.attemptConnection(to: peripheral, reason: "retry_fail")
        }
    }
    
    public func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        let wasConnected = connections.connectedPeripheral(for: peripheral.identifier) != nil
        _ = connections.removePeripheral(peripheral.identifier)
        connectTimeoutTokens.removeValue(forKey: peripheral.identifier)
        // The link is gone, so is its write stall. A refusal between the
        // teardown verdict and this callback re-armed the clock, and the
        // identifier survives the reconnect.
        writeStallPolicy.forget(peripheral.identifier)

        // Drop the handshake state with the link. Keeping it would let a
        // reconnect pair a device id read from the previous connection with an
        // identity read from this one — a cross-connection join the binding
        // was never asked to reason about — and would leave the announce
        // suppressed by `announcedPeripherals` after a re-pair.
        advertisedDeviceIds.removeValue(forKey: peripheral.identifier)
        verifiedPeerAddresses.removeValue(forKey: peripheral.identifier)
        announcedPeripherals.remove(peripheral.identifier)
        helloWritten.remove(peripheral.identifier)
        rehandshaking.remove(peripheral.identifier)
        rehandshakingFrom.removeValue(forKey: peripheral.identifier)
        rehandshakeRuns.removeValue(forKey: peripheral.identifier)
        clearServiceInstanceSelection(for: peripheral.identifier)
        if logThrottler.shouldLog(key: "disconnect_\(peripheral.identifier.uuidString)", interval: 10) {
            let errorDescription = (error as NSError?)?.localizedDescription ?? "none"
            print("[BleManager] Disconnected from \(peripheral.identifier) error=\(errorDescription)")
            emitDiagnostic("warning", "Peripheral disconnected", context: [
                "identifier": peripheral.identifier.uuidString,
                "error": errorDescription,
                "willAttemptReconnect": wasConnected
            ])
        }
        
        // The peer is still reachable on another identifier: this one is an
        // address it left, or a second link to it. Retire it instead of
        // reporting the peer lost or redialling. Both branches below used to
        // do one of those, and in run 5 of the 2026-10-19 volume test a
        // redial of the link the stall teardown cancelled timed out, landed
        // here as "wasn't connected", and reported Android lost while the
        // iPhone held a second, working link to it: the core refused every
        // send for ten minutes. CoreBluetooth reports a cancelled connect
        // here, so this covers the connect timeout as well; `didFailToConnect`
        // applies the same rule in case a cancel ever arrives there.
        if retireIfLinkedElsewhere(peripheral.identifier, wasConnected: wasConnected) {
            return
        }

        // Don't remove from discovered list - keep trying to reconnect
        // Only remove RSSI if it's a permanent error
        if let error = error as? CBError, error.code == .connectionTimeout {
            peripheralRSSI.removeValue(forKey: peripheral.identifier)
        }
        
        // Try to reconnect if we were connected and it's not a permanent error
        if wasConnected {
            if let error = error as? CBError {
                // Don't reconnect on permanent errors
                var isPermanentError = error.code == .connectionTimeout
                if #available(iOS 13.4, *) {
                    isPermanentError = isPermanentError || error.code == .peerRemovedPairingInformation
                }
                if isPermanentError {
                    // Permanent error - notify peer lost
                    if let deviceId = connections.peripheralDeviceId(for: peripheral.identifier) {
                        notifyBlePeerLost(deviceId: deviceId)
                        meshController.registerDisconnection(peerId: deviceId)
                        refreshSelfMetrics()
                        connections.removeConnectionRole(for: deviceId)
                        connections.removePeripheralDeviceId(for: peripheral.identifier)
                        connections.removeCentralDeviceId(for: peripheral.identifier)
                        DispatchQueue.main.async {
                            self.refreshAdvertising(reason: "disconnect")
                        }
                        self.maybeHandleRebalance(reason: "disconnect")
                    }
                    return
                }
            }
            
            // Attempt reconnection with exponential backoff
            let retryCount = (connectionRetryCount[peripheral.identifier] ?? 0) + 1
            connectionRetryCount[peripheral.identifier] = retryCount
            
            // Give up after max retries
            guard retryCount <= MAX_CONNECTION_RETRIES else {
                print("[BleManager] Max retries (\(MAX_CONNECTION_RETRIES)) exceeded for \(peripheral.identifier) on disconnect, giving up")
                connectionRetryCount.removeValue(forKey: peripheral.identifier)
                // Notify peer lost since we're giving up
                if let deviceId = connections.peripheralDeviceId(for: peripheral.identifier) {
                    notifyBlePeerLost(deviceId: deviceId)
                    meshController.registerDisconnection(peerId: deviceId)
                    refreshSelfMetrics()
                    connections.removeConnectionRole(for: deviceId)
                    connections.removePeripheralDeviceId(for: peripheral.identifier)
                    connections.removeCentralDeviceId(for: peripheral.identifier)
                    DispatchQueue.main.async {
                        self.refreshAdvertising(reason: "disconnect_max_retries")
                    }
                    maybeHandleRebalance(reason: "disconnect_max_retries")
                }
                return
            }
            
            let backoffInterval = min(MAX_RECONNECT_INTERVAL, MIN_RECONNECT_INTERVAL * pow(2.0, Double(retryCount - 1)))

            // Until the redial, nobody else's hello takes the identifier: the
            // link's proof ended with it, and with another SDK app on that
            // phone the peer would be reported lost for a moment's signal. Not
            // so after a connection timeout, above: that peer is reported lost
            // at once and unmapped, so there is nobody to hold it for.
            if askedAfter[peripheral.identifier] == nil {
                askAfterKnownPeer(peripheral.identifier, holdDial: false)
            }

            DispatchQueue.main.asyncAfter(deadline: .now() + backoffInterval) { [weak self] in
                guard let self = self else { return }
                if self.state == .running && self.discoveredPeripherals[peripheral.identifier] != nil {
                    self.attemptConnection(to: peripheral, reason: "retry_disconnect")
                }
            }
        } else {
            // A dial that never connected: a reconnect that failed, or one the
            // connect timeout cancelled. The peer is reported lost once, and
            // the identifier is unmapped, so it is no longer "identified" and
            // the monitor re-dials it only while it is still advertising
            // (`PeerLinkResolution.monitorShouldRedial`). It stayed mapped
            // before, so a verified peer that had walked away was dialled,
            // cancelled at 10 s and reported lost again on every monitor
            // tick for as long as the app was in the foreground, restarting
            // the advertisement each time. A peer that comes back is
            // re-identified on its next verified link.
            if let deviceId = connections.peripheralDeviceId(for: peripheral.identifier) {
                notifyBlePeerLost(deviceId: deviceId)
                meshController.registerDisconnection(peerId: deviceId)
                refreshSelfMetrics()
                connections.removeConnectionRole(for: deviceId)
                connections.removePeripheralDeviceId(for: peripheral.identifier)
                if !isSubscribedCentral(peripheral.identifier) {
                    connections.removeCentralDeviceId(for: peripheral.identifier)
                }
                connectionRetryCount.removeValue(forKey: peripheral.identifier)
                DispatchQueue.main.async {
                    self.refreshAdvertising(reason: "disconnect")
                }
                maybeHandleRebalance(reason: "disconnect")
            }
        }
        _ = connections.consumePendingRole(for: peripheral.identifier)
    }
}

// MARK: - CBPeripheralDelegate

extension BleManager: CBPeripheralDelegate {
    
    public func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        if let error = error {
            print("[BleManager] Error discovering services: \(error)")
            emitDiagnostic("error", "Error discovering services", context: ["error": error.localizedDescription])
            if rehandshaking.contains(peripheral.identifier) {
                dropLinkForVanishedServiceInstance(peripheral)
                return
            }
            // Clean up failed connection to free the slot
            centralManager?.cancelPeripheralConnection(peripheral)
            _ = connections.removePeripheral(peripheral.identifier)
            return
        }
        
        guard let services = peripheral.services else { return }
        
        let hasOurService = services.contains { $0.uuid == SERVICE_UUID }
        
        if hasOurService {
            let instances = services.filter { $0.uuid == SERVICE_UUID }
            let binding = serviceInstanceBinding(for: peripheral.identifier)
            if case .dropping? = binding {
                // Being cancelled; the reconnect discovers afresh.
            } else if case .bound(let bound)? = binding {
                // Re-discovery on a link that already chose. Only the bound
                // instance is ever handshaken; if it is gone, so is the app
                // this link's identity came from.
                if !instances.contains(where: { $0 === bound }) {
                    dropLinkForVanishedServiceInstance(peripheral)
                } else if instances.count > 1, rehandshaking.contains(peripheral.identifier) {
                    // Another app is there too, and it may be ours.
                    beginServiceInstanceSelection(on: peripheral, instances: instances)
                } else {
                    peripheral.discoverCharacteristics([MESSAGE_CHAR_UUID, DEVICE_ID_CHAR_UUID, IDENTITY_CHAR_UUID, HELLO_CHAR_UUID], for: bound)
                }
            } else if instances.count > 1 {
                beginServiceInstanceSelection(on: peripheral, instances: instances)
            } else if rehandshaking.contains(peripheral.identifier),
                      let current = rehandshakingFrom[peripheral.identifier], instances.first !== current {
                // The app this link was with went while it was choosing, and
                // another is what is left. A redial gives it time to return.
                dropLinkForVanishedServiceInstance(peripheral)
            } else {
                // One instance. A selection still running from an earlier
                // discovery, when there were more, no longer has a choice to
                // make; for a link that never had several this clears nothing.
                clearServiceInstanceSelection(for: peripheral.identifier)
                for service in services where service.uuid == SERVICE_UUID {
                    peripheral.discoverCharacteristics([MESSAGE_CHAR_UUID, DEVICE_ID_CHAR_UUID, IDENTITY_CHAR_UUID, HELLO_CHAR_UUID], for: service)
                }
            }
            emitDiagnostic("info", "Discovered BLE services", context: ["peripheral": peripheral.identifier.uuidString])
        } else {
            // Non-mesh device: disconnect and add to negative cache
            print("[BleManager] Service UUID not found on \(peripheral.identifier). Disconnecting non-mesh device.")
            emitDiagnostic("warning", "Offline protocol service not found", context: [
                "identifier": peripheral.identifier.uuidString,
                "serviceCount": services.count
            ])
            if rehandshaking.contains(peripheral.identifier) {
                // The app is between two runs. The redial's backoff gives it
                // time to come back.
                dropLinkForVanishedServiceInstance(peripheral)
                return
            }
            // A peer verified here before is one whose app is between two
            // runs, not a device to ignore for `NON_MESH_CACHE_TTL`.
            if !connections.hasAnyDevice(for: peripheral.identifier) {
                verifiedNonMeshDevices[peripheral.identifier] = Date()
            }
            askedAfter.removeValue(forKey: peripheral.identifier)
            centralManager?.cancelPeripheralConnection(peripheral)
            _ = connections.removePeripheral(peripheral.identifier)
            discoveredPeripherals.removeValue(forKey: peripheral.identifier)
        }
    }
    
    public func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        if let error = error {
            print("[BleManager] Error discovering characteristics: \(error)")
            emitDiagnostic("error", "Error discovering characteristics", context: ["error": error.localizedDescription])
            // An instance of a multi-instance link that failed discovery can
            // never handshake. Recording it lets the choice complete now
            // rather than wait out SERVICE_INSTANCE_SELECTION_TIMEOUT for an
            // answer that already came.
            if !recordServiceInstanceDiscoveryFailure(service, on: peripheral),
               serviceInstanceCarriesLink(service, on: peripheral) {
                guard connections.hasAnyDevice(for: peripheral.identifier) else {
                    // Nobody was ever proved here, so there is nobody to
                    // redial for, and a connect that succeeds starts the
                    // retry count over: it would go on without end.
                    centralManager?.cancelPeripheralConnection(peripheral)
                    _ = connections.removePeripheral(peripheral.identifier)
                    return
                }
                // Outside a selection nothing asks again: the service stays in
                // `peripheral.services` with no characteristics, so the link
                // is up, never handshakes or sends, and is never redialled.
                dropLinkForVanishedServiceInstance(peripheral)
            }
            return
        }
        
        guard let characteristics = service.characteristics else { return }

        // A phone running several SDK apps presents one instance of this
        // service per app. Only the instance chosen for the link goes on to the
        // handshake; the other discoveries feed the choice. A link with one
        // instance passes straight through.
        guard serviceInstanceRunsHandshake(service, characteristics: characteristics, on: peripheral) else { return }

        // This callback fires more than once per link without an intervening
        // disconnect. The connection monitor re-invokes
        // `discoverCharacteristics` every CONNECTION_MONITOR_INTERVAL on any
        // peripheral it does not find in the connection registry, and
        // characteristic discovery replays from CoreBluetooth's cache when it
        // does, so a still-live link can arrive here indefinitely. Everything
        // below therefore has to be safe to reach on an established
        // connection, which is two separate questions: the subscription is
        // judged on the characteristic, and the join is judged on whether it
        // already finished.
        //
        // Subscribing asks the characteristic, because `isNotifying` is
        // present-tense evidence about the link. A real disconnect resets it,
        // and so would a service invalidation handing back fresh
        // characteristic objects on a peer we still consider announced, so
        // asking here keeps the subscription self-healing in both cases where
        // our own bookkeeping would not. There is no
        // `didUpdateNotificationStateFor` in this file, so the redundant call
        // was visible from two other places: it re-emitted the diagnostic
        // below, which made one link that subscribed once read as a link
        // re-subscribing every sweep, and, if CoreBluetooth forwards the CCCD
        // write rather than swallowing it, the peer's `didSubscribeTo` re-runs
        // its whole inbound admission path once per sweep —
        // `shouldAcceptInboundConnection`, which may evict a *different* peer
        // as an inbound_swap, and then `maybeHandleRebalance`.
        if let messageCharacteristic = characteristics.first(where: { $0.uuid == MESSAGE_CHAR_UUID }),
           BleMessageNotificationPolicy.shouldEnableNotifications(isNotifying: messageCharacteristic.isNotifying) {
            peripheral.setNotifyValue(true, for: messageCharacteristic)
            print("[BleManager] Enabled notifications for message characteristic")
            emitDiagnostic("info", "Enabled notifications for message characteristic", context: ["peripheral": peripheral.identifier.uuidString])
        }

        // The join below is one-shot per connection, and for an announced peer
        // it is finished. Re-reading DEVICE_ID and IDENTITY costs a GATT round
        // trip each, then a signature verification and an address derivation on
        // the main thread in `handleReceivedIdentity`, and ends at
        // `completePeerHandshake`'s own `announcedPeripherals` guard having
        // changed nothing. `didDisconnectPeripheral` clears the set, so a
        // reconnect still re-reads both halves and re-proves the peer from
        // scratch. Within one connection only a second handshake adopts another
        // identity (`handshakeAgain`), and it clears the set first. Returning here also keeps the
        // absence checks below from judging an established link on a cache
        // replay that came back partial.
        guard !announcedPeripherals.contains(peripheral.identifier) else { return }

        // Say who we are, once per connection, before the handshake reads and
        // so before any Message write: CoreBluetooth runs a peripheral's GATT
        // requests in the order they are issued, after the subscribe above.
        // A peer that cannot otherwise name this link (the Python service's
        // peripheral) refuses our key package without it. See BleHelloPolicy.
        if let helloCharacteristic = characteristics.first(where: { $0.uuid == HELLO_CHAR_UUID }),
           let hello = BleHelloPolicy.helloToWrite(
               identity: currentSignedIdentity()?.encode(),
               peerServesHello: true,
               alreadyWritten: helloWritten.contains(peripheral.identifier),
               // `.withoutResponse` is the single-packet payload (MTU - 3).
               // The `.withResponse` figure is 512 on iOS because CoreBluetooth
               // turns a longer write into a prepared write, which the chapter
               // forbids for a hello and a peripheral refuses.
               maximumWriteLength: peripheral.maximumWriteValueLength(for: .withoutResponse)
           ) {
            helloWritten.insert(peripheral.identifier)
            peripheral.writeValue(hello, for: helloCharacteristic, type: .withResponse)
            emitDiagnostic("info", "BLE hello written", context: [
                "peripheral": peripheral.identifier.uuidString,
                "length": hello.count,
            ])
        }

        // Both reads are issued here and complete in either order; the peer is
        // announced by whichever one lands second, through
        // `completePeerHandshake`. Neither is sufficient alone — see that
        // method for why the identity is no longer optional.
        for characteristic in characteristics {
            if characteristic.uuid == DEVICE_ID_CHAR_UUID {
                // Read device ID
                peripheral.readValue(for: characteristic)
            } else if characteristic.uuid == IDENTITY_CHAR_UUID {
                // Read identity (public key + signature)
                peripheral.readValue(for: characteristic)
            }
        }

        // A peer missing either characteristic can never complete the
        // handshake: `completePeerHandshake` waits for both halves and no
        // further read will ever be issued for the absent one. Reject here
        // rather than holding a connection open on a join that cannot finish
        // — both arms are required, so both are checked.
        if !characteristics.contains(where: { $0.uuid == DEVICE_ID_CHAR_UUID }) {
            rejectPeerHandshake(
                for: peripheral,
                reason: PeerIdentityBinding.Reason.missingDeviceId,
                detail: "peer exposes no device id characteristic"
            )
        } else if !characteristics.contains(where: { $0.uuid == IDENTITY_CHAR_UUID }) {
            rejectPeerHandshake(
                for: peripheral,
                reason: PeerIdentityBinding.Reason.unverifiedIdentity,
                detail: "peer exposes no identity characteristic"
            )
        }
    }
    
    public func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        // Read only while choosing among several instances, and never part of
        // the handshake: a failed read means "no tag", not a refusal.
        if characteristic.uuid == APP_TAG_CHAR_UUID {
            recordServiceInstanceTag(from: characteristic, error: error, on: peripheral)
            return
        }
        if characteristic.uuid == DEVICE_ID_CHAR_UUID,
           recordServiceInstanceDeviceId(from: characteristic, error: error, on: peripheral) {
            return
        }
        // An answer from an instance the choice passed over, or came too late
        // for, says nothing about this link.
        if characteristic.uuid == DEVICE_ID_CHAR_UUID || characteristic.uuid == IDENTITY_CHAR_UUID,
           let service = characteristic.service,
           !serviceInstanceCarriesLink(service, on: peripheral) {
            return
        }

        if let error = error {
            print("[BleManager] Error reading characteristic: \(error)")
            emitDiagnostic("error", "Error reading characteristic", context: ["error": error.localizedDescription])
            // Either read failing means the handshake can never complete: the
            // device id and the identity are both required, and neither is
            // re-issued. Reject explicitly so the link is dropped and the
            // failure is named, instead of leaving a connected peripheral that
            // is silently never announced.
            if characteristic.uuid == DEVICE_ID_CHAR_UUID {
                rejectPeerHandshake(
                    for: peripheral,
                    reason: PeerIdentityBinding.Reason.missingDeviceId,
                    detail: "device id read failed: \(error.localizedDescription)"
                )
            } else if characteristic.uuid == IDENTITY_CHAR_UUID {
                rejectPeerHandshake(
                    for: peripheral,
                    reason: PeerIdentityBinding.Reason.unverifiedIdentity,
                    detail: "identity read failed: \(error.localizedDescription)"
                )
            }
            return
        }

        guard let data = characteristic.value else { return }

        // A value arriving proves the link is alive. Without this the record
        // for a long-lived connection would only ever hold its `didConnect`
        // timestamp, so a link that stayed up for hours and dropped just
        // before iOS terminated us would age out and have its pending
        // reconnect cancelled at the next restoration.
        //
        // `.linkActivity` is load-bearing here. Traffic keeps flowing on a
        // live link while the app is backgrounded and the scan is stopped, so
        // if this moved the age-out cutoff one chatty peer would age out every
        // absent peer's pending connect — the only way iOS wakes this app when
        // one of them reappears. The write-through to the store is throttled
        // inside the policy, so this stays cheap on the message path.
        peripheralRestorationPolicy.recordSeen(uuid: peripheral.identifier, at: Date(), source: .linkActivity)

        if characteristic.uuid == DEVICE_ID_CHAR_UUID {
            // Record this half of the handshake. Nothing is announced here —
            // the advertised string is an unproven claim until the identity
            // read binds it to a key. `completePeerHandshake` is the only
            // place that acts on it.
            if let deviceId = String(data: data, encoding: .utf8) {
                print("[BleManager] Read advertised device id for peripheral \(peripheral.identifier): \(deviceId)")
                advertisedDeviceIds[peripheral.identifier] = deviceId
                completePeerHandshake(for: peripheral)
            } else {
                rejectPeerHandshake(
                    for: peripheral,
                    reason: PeerIdentityBinding.Reason.missingDeviceId,
                    detail: "device id characteristic is not valid UTF-8"
                )
            }
        } else if characteristic.uuid == MESSAGE_CHAR_UUID {
            // Handle received message fragment
            handleReceivedData(data, senderId: connections.peripheralDeviceId(for: peripheral.identifier), centralId: peripheral.identifier)
        } else if characteristic.uuid == IDENTITY_CHAR_UUID {
            // Handle received identity data
            handleReceivedIdentity(data, for: peripheral)
        }
    }

    /// Announces a peer, once both halves of its handshake are in and agree.
    ///
    /// This is the only place `blePeerDiscovered` is called from the central
    /// role, and it runs at most once per peripheral. Before it, a connected
    /// peripheral is invisible to the protocol layer: it has no entry in the
    /// Rust `peers` map, no MTU, no mesh registration, and no route.
    ///
    /// # Why the identity is no longer best-effort
    ///
    /// The announced id is load-bearing all the way down — it keys `peers` and
    /// `peer_mtus`, it is what the app puts in `Message.recipient`, and it
    /// comes back as `transport_peer_id` on every frame this peer sends, where
    /// the core matches it against `Message.sender`. Announcing a peer under a
    /// string it merely claimed is what let anyone advertise any name; and
    /// since the sender a peer stamps is its derived address, a claim that is
    /// anything else also makes its own control frames unroutable.
    ///
    /// So a peer that will not or cannot prove its id is not surfaced at all.
    /// That is a real availability cost — an older build advertising its
    /// profile becomes invisible rather than degraded — and it is the intended
    /// cutover: its control frames would be rejected by the core anyway.
    private func completePeerHandshake(for peripheral: CBPeripheral) {
        guard !announcedPeripherals.contains(peripheral.identifier) else { return }

        let advertised = advertisedDeviceIds[peripheral.identifier]
        let derived = verifiedPeerAddresses[peripheral.identifier]

        // Still waiting on the other read — not a failure, just incomplete.
        // Waiting is only ever bounded because every way a read can fail to
        // arrive rejects instead of leaving this pending: a characteristic
        // absent from the service (checked for BOTH uuids in
        // `didDiscoverCharacteristicsFor`), a read that errors, and a device
        // id that is not UTF-8. Adding a third required half means adding its
        // absence check there too, or this guard waits forever.
        guard advertised != nil, derived != nil else { return }

        let outcome = PeerIdentityBinding.resolve(
            advertisedDeviceId: advertised,
            derivedAddress: derived
        )
        guard case let .verified(peerId) = outcome else {
            if case let .rejected(reason) = outcome {
                rejectPeerHandshake(
                    for: peripheral,
                    reason: reason,
                    detail: "advertised=\(advertised ?? "nil") derived=\(derived ?? "nil")"
                )
            }
            return
        }

        announcedPeripherals.insert(peripheral.identifier)
        rehandshaking.remove(peripheral.identifier)
        rehandshakingFrom.removeValue(forKey: peripheral.identifier)
        rehandshakeRuns.removeValue(forKey: peripheral.identifier)
        askedAfter.removeValue(forKey: peripheral.identifier)
        markProved(peripheral.identifier)
        print("[BleManager] ✅ Verified peer \(peerId) for peripheral \(peripheral.identifier)")

        // `peerId` is the derived address, not the advertised string. They are
        // equal here by construction — the binding rejects anything else — but
        // every downstream key is taken from the proof so a future relaxation
        // of that comparison cannot leak an unproven id into the registry, the
        // MTU map, or the protocol layer.
        // Both roles: a peer known only by its hello is mapped as a central.
        let mapped = [
            connections.peripheralDeviceId(for: peripheral.identifier),
            connections.centralDeviceId(for: peripheral.identifier)
        ].compactMap { $0 }
        for displaced in Set(mapped) where displaced != peerId {
            releaseDisplacedPeer(displaced, on: peripheral.identifier, provedNow: peerId)
        }
        connections.setPeripheralDeviceId(peerId, for: peripheral.identifier)
        connections.setCentralDeviceId(peerId, for: peripheral.identifier)
        connectionAttemptTimestamps.removeValue(forKey: peripheral.identifier)
        retireSupersededPeripherals(of: peerId, verifiedOn: peripheral.identifier)

        // ORDERING INVARIANT — DO NOT REORDER.
        //
        // `bleSetPeerMtu` MUST run before `blePeerDiscovered`.
        // This is the entire point of commit ac8cce8: any
        // fragmenting send that lands between announcing the
        // peer to the protocol layer and flushing the MTU
        // into the Rust transport will key-miss `peer_mtus`,
        // fall back to the 185-byte floor, and silently
        // waste ~60% of the negotiated BLE 5 bandwidth for
        // every fragment in that window. The Rust side pins
        // this from its end via
        // `test_ble_golden_path_handshake_never_falls_back`
        // and the `ble_fragment_fallback_count` telemetry
        // counter, which fires the moment a registered peer
        // has to fall back.
        //
        // The identity cross-check moved BOTH of these later — they used to
        // run in the DEVICE_ID read handler, and now run here, once the peer
        // has proved its id. Their order relative to each other is unchanged
        // and must stay that way: the invariant is that no fragmenting send
        // can observe an announced peer that has no MTU on file, and the
        // window between these two calls is still the only place that could
        // happen.
        //
        // CoreBluetooth performs MTU negotiation automatically
        // on connect and exposes the already header-adjusted
        // max-write length as a stable property — we just
        // read it once, here, at the moment the peer becomes real to us.
        let maxPayload = peripheral.maximumWriteValueLength(for: .withoutResponse)
        let rssi = peripheralRSSI[peripheral.identifier] ?? -60

        // Both protocol calls in ONE serial block, off the main thread.
        // Every caller of this method is a CoreBluetooth delegate, so making
        // these inline meant taking the core protocol mutex on the main thread.
        // Keeping them in a single block also makes the ordering invariant
        // below structural rather than a matter of statement order in a method
        // that does plenty of unrelated local bookkeeping.
        onProtocolQueue { [weak self] in
            guard let self = self else { return }
            do {
                try self.protocolInstance.bleSetPeerMtu(peerId: peerId, maxPayload: UInt32(maxPayload))
                self.emitDiagnostic("info", "BLE per-peer MTU flushed to Rust", context: [
                    "deviceId": peerId,
                    "peripheral": peripheral.identifier.uuidString,
                    "maxPayload": maxPayload,
                ])
            } catch {
                // A UniFFI throw here (lock poisoning is the only
                // expected cause) is categorically different from
                // the ordering-invariant regression that
                // `ble_fragment_fallback_count` is designed to
                // surface: the peer will still be announced below
                // and, absent an MTU entry, the first fragmenting
                // send will tick the fallback counter. Tag the
                // diagnostic with `cause: "uniffi_throw"` and emit
                // at error level so dashboards can filter these
                // out of the ordering-invariant alarm.
                self.emitDiagnostic("error", "bleSetPeerMtu failed", context: [
                    "deviceId": peerId,
                    "error": error.localizedDescription,
                    "cause": "uniffi_throw",
                ])
            }

            // ORDERING INVARIANT: this line MUST come AFTER
            // `bleSetPeerMtu` above. See comment block preceding
            // the MTU flush. If you are tempted to move this
            // earlier "for clarity", don't.
            try? self.protocolInstance.blePeerDiscovered(peerId: peerId, rssi: rssi)
        }

        registerVerifiedLink(peerId: peerId, on: peripheral.identifier, rssi: rssi)

        //  Process any pending fragments for this device immediately
        // This is essential for Android → iOS messages that were queued while waiting for device ID
        // When Android writes to iOS, iOS receives the write with Android's central UUID
        // When iOS connects to Android to read device ID, it uses Android's peripheral UUID
        // Both UUIDs should be the same, but we process fragments for both to be safe
        print("[BleManager] 🔄 Processing pending fragments for device ID: \(peerId), peripheral: \(peripheral.identifier)")
        processPendingFragments(for: peripheral.identifier, deviceId: peerId)

        //  Also check all pending fragments and process any that match this device ID
        // This handles the case where Android wrote to iOS before iOS connected to Android
        // The central UUID (from write) might be the same as peripheral UUID, but we check all
        let pendingCentralIds: [UUID] = self.inboundFragments.pendingIds()
        for centralId in pendingCentralIds {
            // Check if this central ID now maps to the device ID we just resolved
            let centralDeviceId = self.connections.centralDeviceId(for: centralId)
            let peripheralDeviceId = self.connections.peripheralDeviceId(for: centralId)
            if centralDeviceId == peerId || peripheralDeviceId == peerId {
                print("[BleManager] 🔄 Processing pending fragments for central \(centralId) (now maps to device \(peerId))")
                processPendingFragments(for: centralId, deviceId: peerId)
            }
        }

        // The recipient -> peripheral mapping and MESSAGE characteristic
        // now exist, so flush any OUTBOUND fragments parked while this
        // connection was still forming. drainAndSendFragments previously
        // ran only on connect / onFragmentsAvailable, so the FIRST message
        // a user sent into a still-connecting peer (already popped out of
        // the Rust queue and parked in pendingOutboundFragments) had
        // nothing to re-trigger it and stalled until a later fragment
        // event or the 30s expiry — the iOS->Android first-message stall.
        self.drainAndSendFragments()
    }

    /// `identifier` still mapped to `displaced` from an earlier link, and has
    /// just proved to be `provedNow`: the app there started over with a new
    /// identity, or another app answers in its place. Unmaps the old peer, and
    /// reports it lost unless it holds a link elsewhere. Without this the core
    /// kept it as a neighbour nothing would ever report lost, and its frames
    /// went to whoever is there now. Main only.
    private func releaseDisplacedPeer(_ displaced: String, on identifier: UUID, provedNow: String) {
        print("[BleManager] \(identifier) is now \(provedNow); releasing \(displaced)")
        emitDiagnostic("info", "BLE link proved a new identity", context: [
            "identifier": identifier.uuidString,
            "previous": displaced,
            "peerId": provedNow
        ])
        connections.removePeripheralDeviceId(for: identifier)
        connections.removeCentralDeviceId(for: identifier)
        helloBoundCentrals.removeValue(forKey: identifier)
        guard otherLiveLinks(of: displaced, excluding: identifier).isEmpty else {
            // Its frames go over the link that is left, at that link's size.
            reflectEgressMtu(forDeviceId: displaced)
            return
        }
        cancelCentralLostReport(for: displaced)
        connections.removeConnectionRole(for: displaced)
        outboundFragments.removeAll(displaced)
        notifyFragments.removeAll(displaced)
        meshController.registerDisconnection(peerId: displaced)
        refreshSelfMetrics()
        notifyBlePeerLost(deviceId: displaced)
    }

    /// Counts a link that just proved its peer: the mesh controller's degree
    /// and the advertisement both follow it, and a pending loss report for
    /// the peer is cancelled. Both verified paths call it unconditionally,
    /// the central's handshake and the peripheral's hello.
    ///
    /// It is not left to `processPendingFragments`, which registers the
    /// connection only when fragments were queued: a central that writes its
    /// hello before its first Message write, as the chapter orders, has none,
    /// so the hello path never counted its link against the budget nor
    /// refreshed the advertisement. Main only.
    private func registerVerifiedLink(peerId: String, on identifier: UUID, rssi: Int16) {
        cancelCentralLostReport(for: peerId)
        let role = connections.consumePendingRole(for: identifier) ?? connections.connectionRole(for: peerId) ?? .member
        meshController.registerConnection(peerId: peerId, role: role)
        connections.setConnectionRole(role, for: peerId)
        meshController.markPeerActive(peerId)
        meshController.markPeerActive(self.deviceId)
        refreshSelfMetrics()
        meshController.updatePeerMetrics(peerId: peerId, metrics: MeshController.PeerMetrics(rssi: Int(rssi)))
        DispatchQueue.main.async {
            self.refreshAdvertising(reason: "membership_change")
        }
    }

    /// Abandons a handshake that can never complete, and drops the link.
    ///
    /// Called for a failed or absent read on either characteristic, a
    /// non-UTF-8 device id, and — the case this all exists for — an advertised
    /// id that the peer's own key does not derive to. On a first handshake
    /// nothing about the peer reaches the protocol layer: no announce has
    /// happened yet, so there is nothing to retract. On a second one
    /// (`handshakeAgain`) the peer is announced already, and the link is
    /// dropped to be redialled, which reports it lost if it does not return.
    ///
    /// The connection is closed rather than left open unannounced. A live link
    /// we will never use still costs a connection slot on both ends, and
    /// dropping it lets the peer's own reconnect logic retry — which is what
    /// recovers the case where the peer simply had not finished initializing
    /// its identity yet.
    private func rejectPeerHandshake(for peripheral: CBPeripheral, reason: String, detail: String) {
        // Clear the half-state so a reconnect starts a fresh join rather than
        // pairing a stale device id with a newly read identity.
        advertisedDeviceIds.removeValue(forKey: peripheral.identifier)
        verifiedPeerAddresses.removeValue(forKey: peripheral.identifier)
        let again = rehandshaking.contains(peripheral.identifier)
        if !again { retireServiceInstanceSelection(for: peripheral.identifier) }

        print("[BleManager] ⚠️ Refusing peer \(peripheral.identifier): \(reason) (\(detail))")
        emitDiagnostic("warning", "BLE peer refused: unproven identity", context: [
            "peripheral": peripheral.identifier.uuidString,
            "reason": reason,
            "detail": detail,
        ])

        if again {
            dropLinkForVanishedServiceInstance(peripheral)
            return
        }
        askedAfter.removeValue(forKey: peripheral.identifier)
        centralManager?.cancelPeripheralConnection(peripheral)
        _ = connections.removePeripheral(peripheral.identifier)
    }

    // MARK: Service instance selection

    /// Starts choosing among several instances of the service on one link:
    /// discovers each instance's characteristics, including APP_TAG, and
    /// chooses once all are in or `SERVICE_INSTANCE_SELECTION_TIMEOUT` passes.
    private func beginServiceInstanceSelection(on peripheral: CBPeripheral, instances: [CBService]) {
        let identifier = peripheral.identifier
        serviceInstanceDeadlines.removeValue(forKey: identifier)?.cancel()
        var probe = ServiceInstanceProbe(instances: instances)
        probe.knownPeer = askedAfter[identifier]?.peerId
        if probe.knownPeer == nil, rehandshaking.contains(identifier) {
            probe.knownPeer = connections.peripheralDeviceId(for: identifier)
        }
        serviceInstanceProbes[identifier] = probe
        setServiceInstanceBinding(.choosing, for: identifier)

        emitDiagnostic("info", "BLE peer serves several service instances; choosing one", context: [
            "peripheral": identifier.uuidString,
            "instances": instances.count,
        ])
        for instance in instances {
            peripheral.discoverCharacteristics(
                [MESSAGE_CHAR_UUID, DEVICE_ID_CHAR_UUID, IDENTITY_CHAR_UUID, HELLO_CHAR_UUID, APP_TAG_CHAR_UUID],
                for: instance
            )
        }

        let generation = probe.generation
        let deadline = DispatchWorkItem { [weak self, weak peripheral] in
            guard let self = self, let peripheral = peripheral,
                  self.serviceInstanceProbes[identifier]?.generation == generation else { return }
            self.finishServiceInstanceSelection(on: peripheral, timedOut: true)
        }
        serviceInstanceDeadlines[identifier] = deadline
        DispatchQueue.main.asyncAfter(deadline: .now() + SERVICE_INSTANCE_SELECTION_TIMEOUT, execute: deadline)
    }

    /// Whether a characteristic discovery for `service` goes on to the
    /// handshake. Always, for a link with one instance. For a link with
    /// several: only the bound instance's, and a discovery that arrives while
    /// the link is still choosing is recorded as a probe instead.
    private func serviceInstanceRunsHandshake(
        _ service: CBService,
        characteristics: [CBCharacteristic],
        on peripheral: CBPeripheral
    ) -> Bool {
        let identifier = peripheral.identifier
        if var probe = serviceInstanceProbes[identifier] {
            let key = ObjectIdentifier(service)
            guard probe.instances.contains(where: { $0 === service }),
                  !probe.characteristicsKnown.contains(key) else { return false }
            probe.characteristicsKnown.insert(key)
            probe.canHandshake[key] = characteristics.contains { $0.uuid == DEVICE_ID_CHAR_UUID }
                && characteristics.contains { $0.uuid == IDENTITY_CHAR_UUID }
            if probe.knownPeer != nil,
               let deviceId = characteristics.first(where: { $0.uuid == DEVICE_ID_CHAR_UUID }) {
                probe.pendingDeviceIdReads.insert(key)
                peripheral.readValue(for: deviceId)
            }
            if let tagCharacteristic = characteristics.first(where: { $0.uuid == APP_TAG_CHAR_UUID }) {
                probe.pendingTagReads.insert(key)
                peripheral.readValue(for: tagCharacteristic)
            }
            serviceInstanceProbes[identifier] = probe
            if probe.isComplete {
                finishServiceInstanceSelection(on: peripheral, timedOut: false)
            }
            return false
        }
        switch serviceInstanceBinding(for: identifier) {
        case nil:
            return true
        case .choosing?, .dropping?:
            return false
        case .bound(let bound)?:
            return service === bound
        }
    }

    /// Whether `service` is the instance this link talks to: the bound one, or
    /// the only one on a link that never had to choose. A late failure from an
    /// instance passed over says nothing about the link.
    private func serviceInstanceCarriesLink(_ service: CBService, on peripheral: CBPeripheral) -> Bool {
        guard let binding = serviceInstanceBinding(for: peripheral.identifier) else { return true }
        if case .bound(let bound) = binding { return bound === service }
        return false
    }

    /// Records an instance whose characteristic discovery failed while its
    /// link is choosing: known, unable to handshake, and with no tag to read.
    /// Returns whether a selection was running to take it.
    private func recordServiceInstanceDiscoveryFailure(_ service: CBService, on peripheral: CBPeripheral) -> Bool {
        let identifier = peripheral.identifier
        guard var probe = serviceInstanceProbes[identifier] else { return false }
        let key = ObjectIdentifier(service)
        guard probe.instances.contains(where: { $0 === service }),
              !probe.characteristicsKnown.contains(key) else { return true }
        probe.characteristicsKnown.insert(key)
        probe.canHandshake[key] = false
        serviceInstanceProbes[identifier] = probe
        if probe.isComplete {
            finishServiceInstanceSelection(on: peripheral, timedOut: false)
        }
        return true
    }

    /// Records one instance's APP_TAG read. An error or an empty value counts
    /// as no tag; any other value is kept as served, so a tag of the wrong
    /// length is simply one that is not ours.
    private func recordServiceInstanceTag(from characteristic: CBCharacteristic, error: Error?, on peripheral: CBPeripheral) {
        let identifier = peripheral.identifier
        guard var probe = serviceInstanceProbes[identifier],
              let service = characteristic.service else { return }
        let key = ObjectIdentifier(service)
        guard probe.pendingTagReads.remove(key) != nil else { return }
        if let error = error {
            emitDiagnostic("debug", "BLE app tag read failed; treating the instance as untagged", context: [
                "peripheral": identifier.uuidString,
                "error": error.localizedDescription,
            ])
        } else if let tag = characteristic.value, !tag.isEmpty {
            probe.tags[key] = tag
        }
        serviceInstanceProbes[identifier] = probe
        if probe.isComplete {
            finishServiceInstanceSelection(on: peripheral, timedOut: false)
        }
    }

    /// Records one instance's DEVICE_ID while its link is choosing. Returns
    /// false when the read was not the choice's, which the handshake takes.
    private func recordServiceInstanceDeviceId(
        from characteristic: CBCharacteristic,
        error: Error?,
        on peripheral: CBPeripheral
    ) -> Bool {
        let identifier = peripheral.identifier
        guard var probe = serviceInstanceProbes[identifier],
              let service = characteristic.service,
              probe.pendingDeviceIdReads.remove(ObjectIdentifier(service)) != nil else { return false }
        if error == nil, let value = characteristic.value {
            probe.deviceIds[ObjectIdentifier(service)] = String(data: value, encoding: .utf8)
        }
        serviceInstanceProbes[identifier] = probe
        if probe.isComplete {
            finishServiceInstanceSelection(on: peripheral, timedOut: false)
        }
        return true
    }

    /// Chooses the instance, binds the link to it, and re-issues its
    /// characteristic discovery so the handshake runs on it exactly as it
    /// runs on a link with one instance.
    private func finishServiceInstanceSelection(on peripheral: CBPeripheral, timedOut: Bool) {
        let identifier = peripheral.identifier
        guard let probe = serviceInstanceProbes.removeValue(forKey: identifier) else { return }
        serviceInstanceDeadlines.removeValue(forKey: identifier)?.cancel()

        let candidates = probe.instances.map { instance -> BleServiceInstanceSelection.Candidate in
            let key = ObjectIdentifier(instance)
            return BleServiceInstanceSelection.Candidate(
                tag: probe.tags[key],
                canHandshake: probe.canHandshake[key] ?? false,
                namesKnownPeer: probe.knownPeer != nil && probe.deviceIds[key] == probe.knownPeer
            )
        }
        let selection = BleServiceInstanceSelection.select(candidates, ownTag: appTag)
        // Out of time, a second handshake has too little to leave its app on.
        let kept = timedOut && rehandshaking.contains(identifier)
            ? rehandshakingFrom[identifier].flatMap { current in probe.instances.first { $0 === current } }
            : nil
        let chosen = kept ?? probe.instances[selection.index]
        if rehandshaking.contains(identifier),
           let current = rehandshakingFrom[identifier], current !== chosen {
            // Our own app is back beside the one this link settled on. A new
            // link goes to it, rather than this one: the link is announced
            // under the other's identity and subscribed to it.
            dropLinkForVanishedServiceInstance(peripheral)
            return
        }
        setServiceInstanceBinding(.bound(chosen), for: identifier)

        print("[BleManager] Chose service instance \(selection.index + 1) of \(probe.instances.count) on \(identifier) (\(selection.reason))")
        emitDiagnostic("info", "BLE service instance chosen", context: [
            "peripheral": identifier.uuidString,
            "instances": probe.instances.count,
            "index": selection.index,
            "reason": selection.reason,
            "tagged": probe.tags.count,
            "timedOut": timedOut,
        ])
        peripheral.discoverCharacteristics([MESSAGE_CHAR_UUID, DEVICE_ID_CHAR_UUID, IDENTITY_CHAR_UUID, HELLO_CHAR_UUID], for: chosen)
    }

    /// Drops everything selection holds for one link. A no-op for a link that
    /// never presented several instances.
    private func clearServiceInstanceSelection(for identifier: UUID) {
        serviceInstanceDeadlines.removeValue(forKey: identifier)?.cancel()
        serviceInstanceProbes.removeValue(forKey: identifier)
        setServiceInstanceBinding(nil, for: identifier)
    }

    /// For a link about to be cancelled: stops any selection and, if the link
    /// presented several instances, parks it at `.dropping` until the
    /// disconnect clears it. A link that never had a binding keeps none.
    private func retireServiceInstanceSelection(for identifier: UUID) {
        serviceInstanceDeadlines.removeValue(forKey: identifier)?.cancel()
        serviceInstanceProbes.removeValue(forKey: identifier)
        if serviceInstanceBinding(for: identifier) != nil {
            setServiceInstanceBinding(.dropping, for: identifier)
        }
    }

    /// The instance this link talks to is gone, and with it the app whose
    /// identity the link was announced under. Rebinding to another instance
    /// would send that identity's frames to a different app, so the link is
    /// dropped instead and the reconnect path handshakes afresh.
    ///
    /// The binding moves to `.dropping`, whether or not the link had several
    /// instances to choose from: until the disconnect lands, a late discovery
    /// must not fall through to the handshake as if the link were new, and the
    /// send path must not write. `didDisconnectPeripheral` clears it.
    private func dropLinkForVanishedServiceInstance(_ peripheral: CBPeripheral) {
        let identifier = peripheral.identifier
        if case .dropping? = serviceInstanceBinding(for: identifier) { return }
        print("[BleManager] Service instance vanished on \(identifier); reconnecting")
        emitDiagnostic("warning", "BLE service instance vanished; reconnecting", context: [
            "peripheral": identifier.uuidString,
        ])
        retireServiceInstanceSelection(for: identifier)
        setServiceInstanceBinding(.dropping, for: identifier)
        askAfterKnownPeer(identifier, holdDial: true)
        centralManager?.cancelPeripheralConnection(peripheral)
    }

    /// An app on the remote phone changed its service. Losing the instance the
    /// link talks to drops the link, and a selection still running starts over
    /// on the current set.
    ///
    /// A link with one instance used to be left as it was, and nothing it held
    /// was true any more. The app behind it had quit, restarted, or started
    /// over with a new identity, and the handshake runs once per connection:
    /// the new process was never told who we are, and an identity it had
    /// changed was never read, so the peer stayed bound to an address that no
    /// longer existed. A rediscovery cut short by the restart left the service
    /// listed without its characteristics, and every send then failed with
    /// "Message characteristic not found" until the transport was restarted.
    public func peripheral(_ peripheral: CBPeripheral, didModifyServices invalidatedServices: [CBService]) {
        let identifier = peripheral.identifier
        if case .bound(let bound)? = serviceInstanceBinding(for: identifier),
           invalidatedServices.contains(where: { $0 === bound }) {
            dropLinkForVanishedServiceInstance(peripheral)
            return
        }
        let affectsProbe = serviceInstanceProbes[identifier]?.instances.contains { instance in
            invalidatedServices.contains { $0 === instance }
        } ?? false
        if affectsProbe {
            peripheral.discoverServices([SERVICE_UUID])
            return
        }
        if serviceInstanceBinding(for: identifier) == nil,
           invalidatedServices.contains(where: { $0.uuid == SERVICE_UUID }) {
            dropLinkForVanishedServiceInstance(peripheral)
        }
    }

    /// Verifies a peer's signed identity and records the address it proves.
    ///
    /// This is the half of the handshake that establishes *what the peer can
    /// prove*; `completePeerHandshake` decides whether that matches what it
    /// claimed. Every failure below leaves `verifiedPeerAddresses` unset, which
    /// is what makes the binding refuse the peer — so an unverifiable identity
    /// and an absent one are the same thing to the gate, deliberately.
    private func handleReceivedIdentity(_ data: Data, for peripheral: CBPeripheral) {
        // One call does the parse, the signature check and the derivation, in
        // the core, with the strict check every carrier shares. It replaced a
        // local split plus the permissive `verifySignature`, which accepted
        // assertions the peer-stream managers' verifier refuses.
        let derivedAddress: String
        do {
            derivedAddress = try verifyIdentityAssertion(assertion: [UInt8](data))
        } catch {
            print("[BleManager] ⚠️ Identity assertion did not verify for \(peripheral.identifier): \(error)")
            rejectPeerHandshake(
                for: peripheral,
                reason: PeerIdentityBinding.Reason.unverifiedIdentity,
                detail: "identity assertion did not verify: \(error.localizedDescription)"
            )
            return
        }

        print("[BleManager] ✅ Verified peer identity: \(derivedAddress) for \(peripheral.identifier)")
        emitDiagnostic("info", "Verified peer identity", context: [
            "peripheral": peripheral.identifier.uuidString,
            "derivedAddress": derivedAddress
        ])

        // Record the proof and join it against the advertised id. The route
        // is seeded there rather than here: learning a route to a peer the
        // protocol layer has not been told about put an address in the
        // routing table that `peers` had no entry for.
        verifiedPeerAddresses[peripheral.identifier] = derivedAddress
        completePeerHandshake(for: peripheral)
    }
    
    public func peripheral(_ peripheral: CBPeripheral, didWriteValueFor characteristic: CBCharacteristic, error: Error?) {
        if characteristic.uuid == HELLO_CHAR_UUID {
            // Best effort: a refused hello leaves the link as it was.
            if let error = error {
                emitDiagnostic("info", "BLE hello refused", context: [
                    "peripheral": peripheral.identifier.uuidString,
                    "error": error.localizedDescription,
                ])
            }
            return
        }
        if let error = error {
            print("[BleManager] Error writing characteristic: \(error)")
            emitDiagnostic("error", "Error writing characteristic", context: ["error": error.localizedDescription])
        }
    }
    
    /// Flow-control signal: the BLE write buffer has drained for this peripheral.
    /// Resume sending queued fragments instead of waiting for a timer tick.
    public func peripheralIsReady(toSendWriteWithoutResponse peripheral: CBPeripheral) {
        writeStallPolicy.noteWritable(peripheral.identifier)
        guard let recipientId = connections.peripheralDeviceId(for: peripheral.identifier) else { return }
        if logThrottler.shouldLog(key: "flow_ready_\(recipientId)", interval: 1.0) {
            emitDiagnostic("debug", "BLE write buffer drained, resuming sends", context: ["recipientId": recipientId])
        }
        drainAndSendFragments()
    }
}

// MARK: - CBPeripheralManagerDelegate

extension BleManager: CBPeripheralManagerDelegate {
    
    /// State restoration for the peripheral (GATT server) side.
    /// Re-registers services if needed after app relaunch.
    public func peripheralManager(_ peripheral: CBPeripheralManager, willRestoreState dict: [String: Any]) {
        print("[BleManager] Restoring peripheral manager state")
        emitDiagnostic("info", "Peripheral manager restoring state", context: [
            "keys": Array(dict.keys)
        ])
        
        // If services were restored, mark GATT as ready
        if let services = dict[CBPeripheralManagerRestoredStateServicesKey] as? [CBMutableService] {
            let hasOurService = services.contains { $0.uuid == SERVICE_UUID }
            if hasOurService {
                isGattServiceReady = true
                print("[BleManager] GATT service restored from state restoration")
                emitDiagnostic("info", "GATT service restored")
            }
        }
    }
    
    public func peripheralManagerDidUpdateState(_ peripheral: CBPeripheralManager) {
        let stateString: String
        var authStatus = "unknown"
        
        if #available(iOS 13.1, *) {
            let authorization = CBPeripheralManager.authorization
            switch authorization {
            case .notDetermined:
                authStatus = "notDetermined"
            case .restricted:
                authStatus = "restricted"
            case .denied:
                authStatus = "denied"
            case .allowedAlways:
                authStatus = "allowedAlways"
            @unknown default:
                authStatus = "unknown"
            }
        }
        
        switch peripheral.state {
        case .unknown:
            stateString = "unknown"
        case .resetting:
            stateString = "resetting"
        case .unsupported:
            stateString = "unsupported"
        case .unauthorized:
            stateString = "unauthorized"
        case .poweredOff:
            stateString = "poweredOff"
        case .poweredOn:
            stateString = "poweredOn"
        @unknown default:
            stateString = "unknown"
        }
        
        print("[BleManager] Peripheral state: \(stateString), authorization: \(authStatus)")
        emitDiagnostic("info", "Peripheral manager state changed", context: [
            "state": stateString,
            "stateRaw": peripheral.state.rawValue,
            "authorization": authStatus
        ])
        
        switch peripheral.state {
        case .poweredOn:
            // Check authorization status on iOS 13.1+
            if #available(iOS 13.1, *) {
                let authorization = CBPeripheralManager.authorization
                switch authorization {
                case .denied, .restricted:
                    print("[BleManager] ⚠️ Bluetooth peripheral permission denied or restricted")
                    emitDiagnostic("error", "Bluetooth peripheral permission denied", context: ["authorization": authStatus])
                    peripheralReady = false
                    updateState(.unavailable)
                    notifyBleStatus(false)
                    return
                    
                case .notDetermined:
                    print("[BleManager] 🔔 Bluetooth peripheral permission not determined yet, waiting for user response...")
                    emitDiagnostic("info", "Waiting for Bluetooth peripheral permission", context: ["authorization": authStatus])
                    // Permission prompt should be showing now
                    // Will get called again when user responds
                    return
                    
                case .allowedAlways:
                    print("[BleManager] ✅ Bluetooth peripheral permission granted")
                    emitDiagnostic("info", "Bluetooth peripheral permission granted", context: ["authorization": authStatus])
                    
                @unknown default:
                    print("[BleManager] ⚠️ Unknown peripheral authorization state")
                    emitDiagnostic("warning", "Unknown peripheral authorization state", context: ["authorization": authStatus])
                }
            }
            
            peripheralReady = true
            startAdvertising(reason: "state_powered_on")
            emitDiagnostic("info", "Peripheral manager powered on and ready")
            
            // If both central and peripheral are ready, mark as running
            // `.unavailable` too: after Bluetooth is powered off and back on, the
            // core must hear bleStatusChanged(true) again or it never routes
            // outbound traffic to BLE (inbound still arrives via the delegates).
            if centralReady && (state == .starting || state == .unavailable) {
                updateState(.running)
                print("[BleManager] ✅ BLE Manager ready (peripheral) - dispatching bleStatusChanged(true)")
                // See the central-side note: dispatched, not completed.
                notifyBleStatus(true)
                emitDiagnostic("info", "Dispatched protocol.bleStatusChanged(true) from peripheral")
            }
            
        // `.resetting` too: any state below poweredOff clears the local GATT
        // database, and a reset can return straight to poweredOn.
        case .poweredOff, .resetting:
            print("[BleManager] ⚠️ Bluetooth peripheral is \(stateString)")
            peripheralReady = false
            stopAdvertising()
            // Powering off unpublishes our GATT service. Without this, power-on
            // advertises the UUID with no service behind it (setupGattServer
            // sees the stale flag and skips re-adding), so peers connect and drop.
            isGattServiceReady = false
            pendingAdvertiseAfterServiceReady = false
            dropLinksAfterRadioLoss()
            updateState(.unavailable)
            notifyBleStatus(false)
            emitDiagnostic("warning", "Bluetooth peripheral is powered off or resetting", context: ["state": stateString])
            
        case .unauthorized:
            print("[BleManager] ⚠️ Bluetooth peripheral is unauthorized")
            peripheralReady = false
            stopAdvertising()
            updateState(.unavailable)
            notifyBleStatus(false)
            emitDiagnostic("error", "Bluetooth peripheral is unauthorized", context: ["state": stateString, "authorization": authStatus])
            
        case .unsupported:
            print("[BleManager] ⚠️ Bluetooth peripheral is not supported on this device")
            peripheralReady = false
            stopAdvertising()
            updateState(.unavailable)
            notifyBleStatus(false)
            emitDiagnostic("error", "Bluetooth peripheral is not supported", context: ["state": stateString])
            
        case .unknown:
            print("[BleManager] ❓ Bluetooth peripheral state is unknown")
            emitDiagnostic("info", "Bluetooth peripheral state is unknown", context: ["state": stateString])
            
        @unknown default:
            print("[BleManager] ❓ Bluetooth peripheral state is unknown (default)")
            emitDiagnostic("warning", "Unknown Bluetooth peripheral state", context: ["state": stateString])
        }
    }
    
    public func peripheralManagerDidStartAdvertising(_ peripheral: CBPeripheralManager, error: Error?) {
        if let error = error {
            print("[BleManager] Error starting advertising: \(error)")
            emitDiagnostic("error", "Error starting BLE advertising", context: ["error": error.localizedDescription])
        } else {
            print("[BleManager] Advertising started successfully")
            emitDiagnostic("info", "BLE advertising started successfully")
        }
    }
    
    public func peripheralManager(_ peripheral: CBPeripheralManager, didAdd service: CBService, error: Error?) {
        if let error = error {
            print("[BleManager] ❌ Error adding GATT service: \(error)")
            emitDiagnostic("error", "Error adding GATT service", context: [
                "error": error.localizedDescription,
                "serviceUUID": service.uuid.uuidString
            ])
            isGattServiceReady = false
            return
        }
        
        print("[BleManager] ✅ GATT service added successfully: \(service.uuid)")
        emitDiagnostic("info", "GATT service registered successfully", context: [
            "serviceUUID": service.uuid.uuidString
        ])
        
        isGattServiceReady = true
        
        // Start advertising now that the service is ready
        if pendingAdvertiseAfterServiceReady {
            pendingAdvertiseAfterServiceReady = false
            print("[BleManager] 📡 Starting deferred advertising after GATT service ready")
            startAdvertising(reason: "gatt_service_ready")
        }
    }
    
    public func peripheralManager(_ peripheral: CBPeripheralManager, didReceiveWrite requests: [CBATTRequest]) {
        let helloRequests = requests.filter { $0.characteristic.uuid == HELLO_CHAR_UUID }.count
        for request in requests {
            noteCentralHeard(request.central.identifier)
            if request.characteristic.uuid == HELLO_CHAR_UUID {
                let value = request.value ?? Data()
                switch BlePeripheralHelloPolicy.verdict(
                    length: value.count,
                    offset: request.offset,
                    requestsForHello: helloRequests
                ) {
                case .accept:
                    peripheral.respond(to: request, withResult: .success)
                    handleInboundHello(value, from: request.central)
                case .invalidOffset:
                    peripheral.respond(to: request, withResult: .invalidOffset)
                case .invalidLength:
                    peripheral.respond(to: request, withResult: .invalidAttributeValueLength)
                }
                continue
            }
            print("[BleManager] 📨 GATT WRITE REQUEST from \(request.central.identifier), char: \(request.characteristic.uuid), size: \(request.value?.count ?? 0)")
            emitDiagnostic("info", "GATT write request received", context: [
                "centralId": request.central.identifier.uuidString,
                "characteristicUuid": request.characteristic.uuid.uuidString,
                "dataSize": request.value?.count ?? 0
            ])
            
            if request.characteristic.uuid == MESSAGE_CHAR_UUID, let value = request.value {
                print("[BleManager] 📥 MESSAGE CHARACTERISTIC WRITE from \(request.central.identifier), processing...")
                let senderId = connections.centralDeviceId(for: request.central.identifier) ?? connections.peripheralDeviceId(for: request.central.identifier)
                
                //  Ensure device ID resolution happens immediately and fragments are processed
                // When Android sends to iOS, iOS might not have Android's device ID yet
                // We must queue the fragment AND aggressively try to resolve the device ID
                if senderId == nil {
                    if logThrottler.shouldLog(key: "missing_sender_\(request.central.identifier.uuidString)", interval: 10) {
                        print("[BleManager] ⚠️ Received write without known sender for central \(request.central.identifier) - will queue and resolve device ID")
                        emitDiagnostic("warning", "Received BLE fragment without sender ID - resolving", context: [
                            "central": request.central.identifier.uuidString,
                            "length": value.count
                        ])
                    }
                    // Aggressively try to resolve device ID - this is impo for Android → iOS messages
                    ensureDeviceId(for: request.central.identifier)
                    // Queue fragment to be processed once device ID is resolved
                    // handleReceivedData will queue it if senderId is nil
                }
                
                // Process the fragment (will queue if senderId is nil, process immediately if known)
                handleReceivedData(value, senderId: senderId, centralId: request.central.identifier)
            } else {
                print("[BleManager] ❌ Unknown characteristic write: \(request.characteristic.uuid)")
            }
            
            // Respond to write request
            peripheral.respond(to: request, withResult: .success)
            print("[BleManager] ✅ Sent success response to \(request.central.identifier)")
        }
    }
    
    /// A central named itself by writing its identity assertion to Hello.
    ///
    /// The peripheral half of the chapter's Hello rule, and the iOS copy of
    /// Android's `handleInboundHelloOnBleThread`: verify, bind the central to
    /// the derived address (never to anything the central claimed), flush
    /// the per-peer MTU before the core hears of the peer, announce it once,
    /// then deliver whatever it wrote before it said hello. A hello that does
    /// not verify is ignored, and one naming a different peer than the link
    /// is already bound to never rebinds it: a link is bound once.
    ///
    /// Only a central this peripheral kept is named. Every shipped central
    /// subscribes before it writes its hello, and `didSubscribeTo` keeps a
    /// central only when the mesh admits it and the connection cap has room.
    /// A central turned away there has no notify target here, so announcing
    /// it would hand the core a peer every send to which goes nowhere.
    /// Android's handler refuses a hello from an address with no server
    /// connection for the same reason.
    private func handleInboundHello(_ value: Data, from central: CBCentral) {
        guard isSubscribedCentral(central.identifier) else {
            emitDiagnostic("info", "BLE hello from a central that is not subscribed", context: [
                "central": central.identifier.uuidString
            ])
            return
        }
        let peerId: String
        do {
            peerId = try verifyIdentityAssertion(assertion: [UInt8](value))
        } catch {
            emitDiagnostic("warning", "BLE hello failed verification", context: [
                "central": central.identifier.uuidString,
                "reason": error.localizedDescription
            ])
            return
        }
        // This device's own assertion, replayed at it, names no peer.
        if peerId == currentLocalAddress() { return }
        let resolution = PeerLinkResolution.resolveHello(
            peerId: peerId,
            mapped: connections.centralDeviceId(for: central.identifier)
                ?? connections.peripheralDeviceId(for: central.identifier),
            provedOnThisLink: helloBoundCentrals[central.identifier] != nil
                || announcedPeripherals.contains(central.identifier)
                || rehandshaking.contains(central.identifier),
            // Our own link reads the identity itself, if it has not yet:
            // another app's hello must not settle it first.
            ownLinkUp: connections.connectedPeripheral(for: central.identifier) != nil,
            waitedFor: askedAfter[central.identifier].flatMap { $0.isWaitedFor(at: Date()) ? $0.peerId : nil }
        )
        switch resolution {
        case .refuse(let bound):
            emitDiagnostic("warning", "BLE hello names a different peer than this link", context: [
                "central": central.identifier.uuidString,
                "bound": bound,
                "hello": peerId
            ])
            readIdentityAgain(on: central.identifier)
            return
        case .known:
            // Not a proof that answers a refused hello: that this peer is still
            // here says nothing about our own app beside it.
            helloBoundCentrals[central.identifier] = peerId
            return
        case .bind(let displaced):
            if let displaced = displaced {
                askedAfter.removeValue(forKey: central.identifier)
                releaseDisplacedPeer(displaced, on: central.identifier, provedNow: peerId)
            }
        }
        markProved(central.identifier)
        helloBoundCentrals[central.identifier] = peerId
        let alreadyAnnounced = !otherLiveLinks(of: peerId, excluding: central.identifier).isEmpty
        print("[BleManager] ✅ Hello from central \(central.identifier) verified as \(peerId)")
        connections.setCentralDeviceId(peerId, for: central.identifier)

        // ORDERING INVARIANT, as in `completePeerHandshake`: the per-peer
        // MTU reaches the core before the peer does, in one serial block, so
        // no fragmenting send sees an announced peer with no MTU on file.
        let maxPayload = central.maximumUpdateValueLength
        let rssi = peripheralRSSI[central.identifier] ?? -60
        onProtocolQueue { [weak self] in
            guard let self = self else { return }
            do {
                try self.protocolInstance.bleSetPeerMtu(peerId: peerId, maxPayload: UInt32(maxPayload))
            } catch {
                self.emitDiagnostic("error", "bleSetPeerMtu failed", context: [
                    "deviceId": peerId,
                    "error": error.localizedDescription,
                    "cause": "uniffi_throw",
                ])
            }
            if !alreadyAnnounced {
                try? self.protocolInstance.blePeerDiscovered(peerId: peerId, rssi: rssi)
            }
        }

        registerVerifiedLink(peerId: peerId, on: central.identifier, rssi: rssi)

        // Reflects the egress MTU and delivers the fragments this central
        // wrote before its hello, if it wrote any.
        processPendingFragments(for: central.identifier, deviceId: peerId)
        self.drainAndSendFragments()
    }

    /// A hello named another peer than the one this live link proved. Either
    /// two SDK apps share the peer's link, or its app started over with a new
    /// identity, and the hello cannot say which: it never rebinds a link. The
    /// peer's own Identity characteristic can, so this device reads it, over
    /// its own link if it has one and by dialling back if not, and the
    /// handshake releases the old peer if it is gone.
    ///
    /// Its own link is read in place and never dropped for this. With two SDK
    /// apps on the peer the old identity is still there, every hello of the
    /// second app asks again, and each one cost a working link when the answer
    /// was a reconnect: both sides redialled, said hello and began again. At
    /// most one read runs per `MIN_RECONNECT_INTERVAL`, however often it is
    /// asked for, and one asked for meanwhile runs when that is over. With no
    /// link of its own the known peer is first given time to come back, as
    /// before a redial: its app may be restarting with another SDK app open
    /// beside it. A redial already going to ask is not hurried, and this runs
    /// only if that got no answer.
    ///
    /// Nothing else would tell. Android keeps the Bluetooth link when an app
    /// closes its side, so the old identity's central neither unsubscribes nor
    /// disconnects, and without this the new one was refused for as long as
    /// the link lasted (two phones, 2026-12-28). Main only.
    private func readIdentityAgain(on identifier: UUID) {
        // One already waiting takes this one's time: what answered the older
        // hello says nothing about the newer.
        let waiting = identityRereads.updateValue(IdentityQuestion(askedAt: Date()), forKey: identifier) != nil
        if !waiting { queueIdentityRead(on: identifier, minWait: 0) }
    }

    /// Asks once the identifier may be asked, and again until somebody is
    /// proved there: the hello is not repeated, and an attempt can end with no
    /// answer in more ways than one (a dial that times out, a first or a second
    /// handshake that fails). Gives up after `IdentityQuestion.attempts` tries
    /// or its `lifetime`. Main only.
    private func queueIdentityRead(on identifier: UUID, minWait: TimeInterval) {
        let now = Date()
        identityReadAgainAt = identityReadAgainAt.filter { now.timeIntervalSince($0.value) < MIN_RECONNECT_INTERVAL }
        let linked = connections.connectedPeripheral(for: identifier) != nil
        // A dial inside the cooldown is refused, and this hello is not repeated.
        let last = max(connectionAttemptTimestamps[identifier] ?? .distantPast, identityReadAgainAt[identifier] ?? .distantPast)
        var wait = max(minWait, MIN_RECONNECT_INTERVAL - now.timeIntervalSince(last))
        if !linked {
            if let known = askedAfter[identifier], known.isWaitedFor(at: now) {
                wait = max(wait, known.waitUntil.timeIntervalSince(now))
            } else {
                askAfterKnownPeer(identifier, holdDial: true)
                wait = max(wait, MIN_RECONNECT_INTERVAL)
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + wait + 0.1) { [weak self] in
            guard let self = self, let question = self.identityRereads[identifier] else { return }
            let ranAt = Date()
            let answered = self.provedAt[identifier].map { $0 >= question.askedAt } ?? false
            // Answered, too old, or nobody is known there any more: the
            // identifier was given up, and dialling it would undo that.
            guard self.state == .running, !answered,
                  ranAt.timeIntervalSince(question.askedAt) <= IdentityQuestion.lifetime,
                  self.connections.hasAnyDevice(for: identifier) else {
                self.identityRereads.removeValue(forKey: identifier)
                return
            }
            let own = self.connections.connectedPeripheral(for: identifier)
            if own == nil, linked, self.askedAfter[identifier]?.isWaitedFor(at: ranAt) == true {
                // The link was dropped to ask while this waited.
                self.queueIdentityRead(on: identifier, minWait: 0)
                return
            }
            // A handshake on its way reads the identity itself.
            if own == nil || self.announcedPeripherals.contains(identifier) {
                self.identityReadAgainAt[identifier] = ranAt
                let left = question.attemptsLeft - 1
                self.identityRereads[identifier] = left > 0
                    ? IdentityQuestion(askedAt: question.askedAt, attemptsLeft: left)
                    : nil
                self.readIdentityNow(on: identifier, over: own)
                if left == 0 { return }
            }
            self.queueIdentityRead(on: identifier, minWait: self.MIN_RECONNECT_INTERVAL)
        }
    }

    private func readIdentityNow(on identifier: UUID, over own: CBPeripheral?) {
        if let own = own {
            handshakeAgain(on: own)
            return
        }
        guard let peripheral = centralManager?.retrievePeripherals(withIdentifiers: [identifier]).first else { return }
        discoveredPeripherals[identifier] = peripheral
        askAfterKnownPeer(identifier, holdDial: false)
        attemptConnection(to: peripheral, reason: "hello_conflict")
        // Behind the attempt on the same queue. Refused by a gate, the next
        // connection here is an ordinary one.
        DispatchQueue.main.async { [weak self] in
            if peripheral.state == .disconnected { self?.askedAfter.removeValue(forKey: identifier) }
        }
    }

    /// Runs the whole handshake again on a live link, from service discovery
    /// to our hello. The link keeps its peer until the reads say otherwise:
    /// `rehandshaking` stands in for the proof cleared here, so a hello that
    /// lands meanwhile cannot take the link. Any step that fails drops the
    /// link to be redialled. Main only.
    ///
    /// The link stays bound to its instance, or is bound to the only one it
    /// had, until the discovery says who is there: with no binding, what is
    /// sent meanwhile goes to whichever instance is listed first. With several
    /// the choice is made as on a redial, our own app first and then the peer
    /// this link has, and another instance winning drops the link to be
    /// redialled. So does the instance having gone.
    private func handshakeAgain(on peripheral: CBPeripheral) {
        let identifier = peripheral.identifier
        // A first handshake still running reads the identity anyway.
        guard announcedPeripherals.contains(identifier) || rehandshaking.contains(identifier) else { return }
        switch serviceInstanceBinding(for: identifier) {
        case .choosing?, .dropping?:
            return
        case .bound?:
            break
        case nil:
            guard let only = handshakeService(on: peripheral) else {
                dropLinkForVanishedServiceInstance(peripheral)
                return
            }
            setServiceInstanceBinding(.bound(only), for: identifier)
        }
        rehandshakingFrom[identifier] = handshakeService(on: peripheral)
        let run = UUID()
        rehandshakeRuns[identifier] = run
        DispatchQueue.main.asyncAfter(deadline: .now() + SECOND_HANDSHAKE_DEADLINE) { [weak self, weak peripheral] in
            guard let self = self, let peripheral = peripheral,
                  self.rehandshakeRuns[identifier] == run,
                  self.rehandshaking.contains(identifier) else { return }
            self.dropLinkForVanishedServiceInstance(peripheral)
        }
        print("[BleManager] Running the handshake again on \(identifier)")
        emitDiagnostic("info", "BLE link running the handshake again", context: [
            "peripheral": identifier.uuidString,
        ])
        rehandshaking.insert(identifier)
        advertisedDeviceIds.removeValue(forKey: identifier)
        verifiedPeerAddresses.removeValue(forKey: identifier)
        announcedPeripherals.remove(identifier)
        helloWritten.remove(identifier)
        peripheral.discoverServices([SERVICE_UUID])
    }

    //  When a central subscribes to notifications, try to read its device ID
    // This helps resolve device IDs for Android devices that wrote to iOS before iOS connected to them
    public func peripheralManager(_ peripheral: CBPeripheralManager, central: CBCentral, didSubscribeTo characteristic: CBCharacteristic) {
        let observation = lastSeenMeshAdvertisements[central.identifier]
        let decision = meshController.shouldAcceptInboundConnection(
            remoteId: connections.peripheralDeviceId(for: central.identifier),
            metadata: observation?.advertisement,
            rssi: observation?.rssi
        )
        if let evictPeerId = decision.evictPeerId {
            self.evictPeer(evictPeerId, reason: "inbound_swap")
        }
        guard decision.intent != .rejected else {
            emitDiagnostic("info", "Rejecting inbound subscription", context: [
                "central": central.identifier.uuidString,
                "reason": decision.reason
            ])
            return
        }
        // A device this one has dialled already is counted.
        let alreadyLinked = connections.connectedPeripheral(for: central.identifier) != nil
        guard meshController.connectionBudgetAvailable() || decision.evictPeerId != nil else {
            emitDiagnostic("info", "Inbound rejected due to budget", context: [
                "central": central.identifier.uuidString
            ])
            return
        }
        guard alreadyLinked || currentConnectionCount() < MAX_CONNECTIONS_PER_DEVICE else {
            emitDiagnostic("info", "Inbound rejected due to device connection cap", context: [
                "central": central.identifier.uuidString
            ])
            return
        }
        
        // Retain this central so we can NOTIFY it (peripheral-role egress) and so it
        // counts toward the connection budget. Stored under `notifyLock` because the
        // fragment drain tests notify-reachability off the main queue.
        notifyLock.lock()
        subscribedCentralsById[central.identifier] = central
        centralLastHeardAt[central.identifier] = Date()
        notifyLock.unlock()
        print("[BleManager] Central subscribed: \(central.identifier)")
        emitDiagnostic("info", "Central subscribed to characteristic", context: [
            "central": central.identifier.uuidString,
            "totalSubscribed": subscribedCentralCount()
        ])

        if connections.centralDeviceId(for: central.identifier) == nil && connections.peripheralDeviceId(for: central.identifier) == nil {
            resolveDeviceIdUnlessHelloArrives(for: central.identifier)
        } else if let deviceId = connections.peripheralDeviceId(for: central.identifier) {
            connections.setCentralDeviceId(deviceId, for: central.identifier)
            cancelCentralLostReport(for: deviceId)
            // Process any pending fragments
            processPendingFragments(for: central.identifier, deviceId: deviceId)
        }
        maybeHandleRebalance(reason: "inbound")
    }

    /// Dials a subscribed central back to read its identity, unless it names
    /// itself with a hello first (`HELLO_WAIT_BEFORE_DIAL_BACK`).
    /// `ensureDeviceId` checks the binding again when it runs, so a central
    /// that wrote its hello in the meantime is never dialled. A Message write
    /// from a central nobody has named still dials at once: by the chapter's
    /// order a central that writes before its hello has none. Main only.
    private func resolveDeviceIdUnlessHelloArrives(for centralId: UUID) {
        DispatchQueue.main.asyncAfter(deadline: .now() + HELLO_WAIT_BEFORE_DIAL_BACK) { [weak self] in
            guard let self = self, self.state == .running else { return }
            self.ensureDeviceId(for: centralId)
        }
    }

    /// Reports `deviceId` lost `CENTRAL_LOST_GRACE` from now, unless a link
    /// to it is up again by then. For a central that left this peripheral
    /// when it was the peer's last link: no central-manager disconnect
    /// callback covers that link, and a central named by its hello never had
    /// any other. Without this the peer stays a neighbour in the core, its
    /// per-peer MTU stays on file, and every send to it goes to a link that
    /// is gone. Does nothing while another link is up or a report is already
    /// pending, so the deadline runs from the first link to drop with nothing
    /// left. Main only.
    private func scheduleCentralLostReport(for deviceId: String, departed centralId: UUID) {
        guard centralLostReports[deviceId] == nil,
              !peerStillLinked(deviceId, afterCentralLeft: centralId) else { return }
        let report = DispatchWorkItem { [weak self] in
            guard let self = self else { return }
            self.centralLostReports.removeValue(forKey: deviceId)
            guard self.state == .running,
                  !self.peerStillLinked(deviceId, afterCentralLeft: centralId) else { return }
            self.notifyBlePeerLost(deviceId: deviceId)
            self.meshController.registerDisconnection(peerId: deviceId)
            self.connections.removeConnectionRole(for: deviceId)
            self.refreshSelfMetrics()
            self.refreshAdvertising(reason: "central_lost")
            self.maybeHandleRebalance(reason: "central_lost")
            self.emitDiagnostic("info", "BLE peer lost with its last subscribed central", context: [
                "central": centralId.uuidString,
                "deviceId": deviceId
            ])
        }
        centralLostReports[deviceId] = report
        DispatchQueue.main.asyncAfter(deadline: .now() + CENTRAL_LOST_GRACE, execute: report)
    }

    /// Whether `deviceId` still holds a link once the central `centralId`
    /// left this peripheral: on another identifier, or on this same one,
    /// either because this device's own dial to it is still connected or
    /// because the central came back, subscribed and bound to the same peer.
    /// `otherLiveLinks` excludes the departed identifier on both roles, so it
    /// alone would miss the same-identifier cases.
    private func peerStillLinked(_ deviceId: String, afterCentralLeft centralId: UUID) -> Bool {
        if connections.connectedPeripheral(for: centralId) != nil,
           connections.peripheralDeviceId(for: centralId) == deviceId {
            return true
        }
        if isSubscribedCentral(centralId), connections.centralDeviceId(for: centralId) == deviceId {
            return true
        }
        return !otherLiveLinks(of: deviceId, excluding: centralId).isEmpty
    }

    private func cancelCentralLostReport(for deviceId: String) {
        centralLostReports.removeValue(forKey: deviceId)?.cancel()
    }
    
    public func peripheralManager(_ peripheral: CBPeripheralManager, central: CBCentral, didUnsubscribeFrom characteristic: CBCharacteristic) {
        print("[BleManager] Central unsubscribed from characteristic: \(characteristic.uuid)")
        let deviceId = connections.centralDeviceId(for: central.identifier)
            ?? connections.peripheralDeviceId(for: central.identifier)
        notifyLock.lock()
        subscribedCentralsById.removeValue(forKey: central.identifier)
        centralLastHeardAt.removeValue(forKey: central.identifier)
        notifyLock.unlock()
        helloBoundCentrals.removeValue(forKey: central.identifier)
        emitDiagnostic("info", "Central unsubscribed", context: [
            "central": central.identifier.uuidString,
            "characteristic": characteristic.uuid.uuidString,
            "remainingSubscribed": subscribedCentralCount()
        ])
        connections.removeCentralDeviceId(for: central.identifier)
        if !connections.hasAnyDevice(for: central.identifier) {
            // Nobody is known here any more, so there is nobody to ask after,
            // and nobody to refuse the next hello for.
            askedAfter.removeValue(forKey: central.identifier)
        }
        // The NOTIFY link to this peer is gone: drop anything queued for it and
        // re-report the per-peer MTU (now only a central-write link, if any, binds).
        if let deviceId = deviceId {
            notifyFragments.removeAll(deviceId)
            reflectEgressMtu(forDeviceId: deviceId)
            // If it was the peer's last link, nothing else reports it lost.
            scheduleCentralLostReport(for: deviceId, departed: central.identifier)
        }
    }

    /// CoreBluetooth signals the peripheral transmit queue has space again after a
    /// prior `updateValue` returned false (transmit-queue-full backpressure). Resume
    /// draining queued NOTIFY fragments. Without this, a multi-fragment NOTIFY (an
    /// MLS Welcome) that hits backpressure would stall until the next unrelated
    /// drain. Mirrors the central-side `peripheralIsReady(toSendWriteWithoutResponse:)`.
    // iOS 26.5 SDK renamed the Swift import of this delegate method to
    // `peripheralManagerIsReady(toUpdateSubscribers:)` and marked the old
    // auto-imported name unavailable, so the old spelling is a hard compile error
    // on new Xcode. The underlying ObjC selector is unchanged, so pin it with an
    // explicit `@objc(...)`: that keeps CoreBluetooth dispatching to this method on
    // older SDKs (where the new Swift name is not the protocol requirement) while
    // satisfying the renamed requirement on 26.5+.
    @objc(peripheralManagerIsReadyToUpdateSubscribers:)
    public func peripheralManagerIsReady(toUpdateSubscribers peripheral: CBPeripheralManager) {
        pumpNotifyOutbound()
        // The drain stops pulling from Rust once a NOTIFY queue reaches its
        // mark; the pump that just ran is what brings it back under, so this is
        // that stop's wake-up, as peripheralIsReady(toSendWriteWithoutResponse:)
        // is for the central path.
        drainAndSendFragments()
    }
}

extension BleManager: @unchecked Sendable {}

// MARK: - Bundle Extension for Display Name
extension Bundle {
    var displayName: String? {
        return object(forInfoDictionaryKey: "CFBundleDisplayName") as? String
            ?? object(forInfoDictionaryKey: "CFBundleName") as? String
    }
}

