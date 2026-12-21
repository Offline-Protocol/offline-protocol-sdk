package com.offlineprotocol

import android.Manifest
import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.wifi.WifiManager
import android.net.wifi.p2p.*
import android.os.Build
import android.os.Handler
import android.os.SystemClock
import android.util.Log
import android.net.wifi.p2p.nsd.WifiP2pDnsSdServiceInfo
import android.net.wifi.p2p.nsd.WifiP2pDnsSdServiceRequest
import androidx.core.content.ContextCompat
import uniffi.offline_protocol.FastLinkDirective
import uniffi.offline_protocol.OfflineProtocol
import uniffi.offline_protocol.WebrtcDirectEventKind
import uniffi.offline_protocol.verifyIdentityAssertion
import java.io.*
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.*
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * WiFi Direct Manager implementing TransportManager for WiFi P2P communication
 *
 * ## Every socket proves its peer before it carries anything
 *
 * The engine registers this transport as its peer-stream slot, and
 * `docs/spec/stream-framing.md` is the contract. Each socket, accepted by the
 * group owner or opened by a client toward it, sends this device's identity
 * assertion as its first frame and reads the peer's. The peer's assertion is
 * checked by `verifyIdentityAssertion`, the one verifier every platform uses,
 * and the address it derives is the only id this manager ever hands the core:
 * to `wifiDirectPeerConnected`, as the `senderId` of each body, and to
 * `wifiDirectPeerDisconnected`. A socket endpoint, a device name or a MAC
 * never reaches the core. They did once, and a TCP endpoint in `known_peers`
 * evicted real neighbours and started key exchanges toward a string.
 *
 * What the chapter asks of a receiver lives in [PeerStreamSockets], which
 * this manager hands each socket and each outbound body: the preamble under
 * one deadline, the frame bounds (the ceiling is inclusive, and a refused
 * length closes the socket rather than reading on; the reader this replaced
 * got both wrong), one announced stream per address with the one the lower
 * address opened kept, a per-stream writer, and the ordering that keeps a delivery
 * from landing after a loss report. It is framework-free and tested on real
 * loopback sockets. What stays here is the group: the listener, the one
 * outbound socket a client opens to its owner, and reconnecting that socket
 * while the group lasts.
 *
 * A third source of streams is a page that dialled this device's WebRTC
 * Direct listener ([openWebrtcDirect], ADR 0039): [WebrtcDirectListener]
 * runs its socket and the engine's listener, and each stream it proves is a
 * row in the same [PeerStreamSockets] table (docs/bridges/kotlin.md K10).
 *
 * Forming the group is opt-in. With [formGroups] (`wifiDirect.autoAccept`)
 * on Android 10 and later, the manager finds devices of the same application
 * over Wi-Fi P2P service discovery and forms or joins one group by derived
 * credentials, with no system dialog on either phone; the rules are in
 * [WifiDirectGroupFormation]. Without it the manager never calls
 * `WifiP2pManager.connect` or `createGroup`: a group comes from the system's
 * Wi-Fi Direct settings or from another app. Either way the socket layer joins
 * when `WIFI_P2P_CONNECTION_CHANGED_ACTION` says a group exists, or at start
 * when one already does (see [adoptExistingGroup]).
 */
class WifiDirectManager(
    private val context: Context,
    private val protocol: OfflineProtocol,
    private val deviceId: String,
    // The application id, from which the group passphrase is derived; see
    // [WifiDirectGroupFormation].
    private val appId: String = "",
    private val diagnosticEmitter: ((String, String, Map<String, Any?>) -> Unit)? = null
) : TransportManager {

    // MARK: - TransportManager Implementation
    
    override val transportId = "wifi_direct"
    override val transportName = "WiFi Direct (P2P)"
    // Volatile: written on the transport thread (updateState) but read from
    // RN threads and the socket executor. The other three managers already
    // declared this; this one did not, and the drain and poll both branch on
    // it from a different thread than the lifecycle that writes it.
    @Volatile override var state: TransportState = TransportState.UNAVAILABLE
        private set
    override var listener: TransportManagerListener? = null

    companion object {
        private const val TAG = "WifiDirectManager"
        // How often a hotspot listener checks its interface is still up with its address.
        private const val WEBRTC_HOTSPOT_CHECK_MS = 2_000L
        // NetworkCapabilities.NET_CAPABILITY_LOCAL_NETWORK, API 35: a
        // network that reaches only the local link, as a tethering
        // downstream is. Literal because the module compiles against 34.
        private const val NET_CAPABILITY_LOCAL_NETWORK = 36
        internal const val FAST_LINK_PREFS = "offline_protocol_fast_link"
        private const val HOSTED_FAST_LINK_GROUP = "hosted_group"
        
        // Fallback interval for message polling. Primary send path is event-driven
        // via onMessagesAvailable(); this timer only catches edge cases.
        private const val MESSAGE_POLL_INTERVAL_MS = 2000L
        private const val CONNECTION_TIMEOUT_MS = 30000L
        // Name of the private looper this manager confines itself to. Shared
        // process-wide under this key, so a manager rebuilt after stop()
        // inherits the same ordered queue.
        private const val CONFINEMENT_THREAD = "offline-wifidirect"
        // Messages one drain pass sends before yielding the transport looper
        // back to the framework callbacks that share it — see
        // [drainAndSendMessages]. A fairness budget, not a limit: the pass
        // reposts itself when it spends the budget with the queue non-empty.
        private const val MAX_DRAIN_BATCH = 32
        private const val SOCKET_TIMEOUT_MS = 5000
        // Reconnect delays for a client whose stream to the group owner ended
        // while the group is still up. Doubled after an attempt that proved
        // no peer, reset by one that did.
        private const val RECONNECT_INITIAL_DELAY_MS = 1_000L
        private const val RECONNECT_MAX_DELAY_MS = 60_000L
        // Group formation (opt-in, [formGroups]). A step runs on this period;
        // after it acts it waits at least the retry delay, doubled on each
        // failure up to the ceiling, so a forged or stale record cannot keep
        // the radio busy. A record not heard again within the TTL is dropped.
        private const val FORMATION_TICK_MS = 10_000L
        private const val FORMATION_RETRY_MS = 30_000L
        private const val FORMATION_MAX_BACKOFF_MS = 120_000L
        // The progress diagnostic for a formation attempt
        // ([WifiDirectFormationProgress]). The message is matched by exact
        // string in the React Native hints (transportDiagnostics.ts) and pinned
        // by transport_expectation_diagnostics_are_pinned_for_rn_hints.
        const val DIAG_WIFI_DIRECT_FORMATION_PROGRESS =
            "transport_expectation_wifi_direct_formation_progress"
        private const val ADVERT_TTL_MS = 180_000L
        // How often service discovery is asked again is
        // WifiDirectGroupFormation.discoveryPeriodMs: each call cancels and
        // re-queues the supplicant's query and restarts its search, so it is
        // not asked on every step, and less often the longer it hears nothing.
        // How long a group this manager formed may stay without clients,
        // randomised up to twice this per group so that two owners that
        // formed at once do not dissolve in step. Dissolved, the owner joins
        // first, so two groups merge; and an owner answers no service
        // discovery query, so an empty group also hides it from new peers.
        private const val OWNER_IDLE_MS = 30_000L
        // How long one join attempt may run before it is cancelled. A device
        // that is joining answers no service discovery query, so a join left
        // running hides the joiner from the very peer that has to hear it
        // before it creates the group: on two phones that kept a pair apart
        // for minutes. Cancelled, the joiner is discoverable again until the
        // next attempt.
        // Fifteen and not less: a join that has no fresh scan result scans for
        // about six seconds before it associates, and the supplicant retries a
        // rejected association; an eight-second window cut that retry off.
        private const val JOIN_WINDOW_MS = 15_000L
        // Fast-link directives one drain pass runs; the engine queues at most
        // a few per link.
        private const val MAX_FAST_LINK_DIRECTIVES = 8
    }

    /**
     * Whether this manager forms and joins groups itself (Android 10 and
     * later), from `wifiDirect.autoAccept`. Off by default: then a group comes
     * from the system settings, as before. Set before [start], and only while
     * stopped: [stop] undoes what the run did whatever this reads by then,
     * but [start] reads it once.
     */
    @Volatile var formGroups: Boolean = false

    /**
     * `wifiDirect.fastLink` (ADR 0038): whether this application takes part
     * in fast links a peer starts ([FastLinkMode]). Set before [start], which
     * declares it with the roles.
     */
    @Volatile var fastLinkMode: FastLinkMode = FastLinkMode.ANY

    // MARK: - Properties
    
    private val wifiP2pManager: WifiP2pManager? = 
        context.getSystemService(Context.WIFI_P2P_SERVICE) as? WifiP2pManager
    private var channel: WifiP2pManager.Channel? = null
    
    // The one thread this manager runs on.
    //
    // This used to be the app's main looper, which put two UniFFI paths on it:
    // the 2s fallback poll, and the event-driven drain, whose `while (true)`
    // takes the global protocol mutex once per queued message with no batch
    // bound. The Wi-Fi P2P framework callbacks landed there too, since the
    // channel was initialized with the main looper and the broadcast receiver
    // registered without a scheduler — so a WIFI_P2P_STATE_CHANGED broadcast
    // called into the protocol on the main thread as well. All of it moves
    // here; see [TransportConfinement] for why a private looper is the same
    // ordering primitive without the ANR exposure.
    private val confinement = TransportConfinement.shared(CONFINEMENT_THREAD)
    private val transportHandler = confinement.handler
    
    // Executor for socket operations
    private val socketExecutor = Executors.newCachedThreadPool()
    
    // Server socket for receiving connections. Volatile because it crosses
    // two threads with no lock: start() binds and publishes it, the socket
    // executor accepts on it, and stopServerSocket() closes and nulls it —
    // the close is what unblocks a parked accept(), so a stale read there
    // skips the one call that ends the loop early.
    @Volatile private var serverSocket: ServerSocket? = null
    private var serverRunning = AtomicBoolean(false)
    // Whether the listener holds the port a group's clients dial. Written at
    // start, read by formation on the transport thread.
    private var ownsGroupPort = false
    
    // Every socket from its first byte to its end: the preamble, the framing,
    // one announced stream per address, the writers. This manager owns the
    // group and the connect; see [PeerStreamSockets] for the rest.
    private val sockets = PeerStreamSockets(object : PeerStreamSockets.Host {
        override fun identityAssertion(): ByteArray =
            protocol.identityAssertion(emptyList()).map { it.toByte() }.toByteArray()

        override fun localAddress(): String? = protocol.localAddress()

        override fun verify(assertion: ByteArray): String =
            verifyIdentityAssertion(assertion.map { it.toUByte() })

        override fun peerConnected(address: String) {
            supersedeFastLinkFor(address)
            protocol.wifiDirectPeerConnected(address)
        }

        override fun messageReceived(address: String, body: ByteArray) =
            protocol.wifiDirectMessageReceived(address, body.map { it.toUByte() })

        override fun peerDisconnected(address: String) =
            protocol.wifiDirectPeerDisconnected(address)

        override fun diagnostic(level: String, message: String, context: Map<String, Any?>) =
            emitDiagnostic(level, message, context)
    })
    // True while this device's one outbound socket (a client's, toward the
    // group owner) is connecting or open, so a repeated CONNECTION_CHANGED
    // does not open a second one to the same owner.
    private val outboundOpen = AtomicBoolean(false)
    private val discoveredPeers = ConcurrentHashMap<String, WifiP2pDevice>()

    // Group formation state. Confined to the transport thread: the framework
    // delivers every listener on the channel's looper, which is this one.
    private val adverts = HashMap<String, WifiDirectGroupFormation.Advert>()
    private var inGroup = false
    private var ownerClients = 0
    private var createdNetwork: String? = null
    private var nextFormationAtMs = 0L
    private var formationBackoffMs = FORMATION_RETRY_MS
    private var cachedLocalAddress: String? = null
    private var advertPublished = false
    private var nextServiceDiscoveryAtMs = 0L
    // True while this device owns a group under the name it would derive,
    // which is the only kind of group formation ever dissolves.
    private var ownsFormationGroup = false
    // True while this device is in a group under the application's name, as
    // owner or client. Volatile: the socket thread reads it when a client's
    // dials keep failing, to decide whether the group is ours to leave.
    @Volatile private var inAppGroup = false
    // A client's dials in a row toward an owner that proved nothing while the
    // redial ladder sat at its ceiling; see [GroupOwnerRedial.shouldLeave].
    private val unprovedAtCeiling = AtomicInteger(0)
    private var nextPublishAtMs = 0L
    private var ownerIdleSinceMs = 0L
    private var failedJoins = 0
    private var ownerIdleLimitMs = OWNER_IDLE_MS
    private var lastJoinAtMs = 0L
    private var joinFirstRemaining = 0
    // True while this run has a service request and a local service
    // registered, so stop() clears exactly what start registered, whatever
    // [formGroups] says by then.
    private var formationRegistered = false
    // The formation attempt the progress diagnostic reports on; see
    // [WifiDirectFormationProgress] for what counts as one.
    private var formationProgress = WifiDirectFormationProgress.IDLE
    // Discovery backoff: rounds in a row that heard no record, and whether a
    // record arrived since the last round was asked.
    private var quietDiscoveryRounds = 0
    private var heardSinceLastDiscovery = true
    // Probe backoff: probes in a row toward an owner nobody vouched for that
    // found no group, and whether the join in flight is one. When each owner
    // was last in the peer list, so only an owner new or long gone starts the
    // backoff over (WifiDirectGroupFormation.ownersNewlySeen).
    private var failedProbes = 0
    private var joinIsProbe = false
    private val ownerLastSeenMs = HashMap<String, Long>()
    // Every Wi-Fi Direct group owner in the peer list, of any application.
    // An owner answers no service discovery query, so this is how a device
    // that heard no record still learns there is a group it might join.
    private var nearbyOwners: Set<String> = emptySet()
    // Owners this device left because they proved nothing, by device address,
    // with when, until WifiDirectGroupFormation.DEAD_OWNER_TTL_MS. Not an
    // owner nearby while remembered, and a join that lands in one's group
    // leaves at once (refreshGroupForFormation): a join cannot be steered
    // away from it. Kept across stop(): it is a fact about the radio, not
    // this run.
    private val deadOwners = HashMap<String, Long>()
    // The device address of the owner of the application's group this device
    // is a client of, so a leave knows whom to avoid.
    private var appGroupOwnerDevice: String? = null
    private val appTag: String by lazy { WifiDirectGroupFormation.appTag(appId) }
    private val appNetwork: String by lazy { WifiDirectGroupFormation.networkName(appId) }
    
    // State tracking. Volatile: written on the transport thread, read by the
    // socket thread that decides whether a client reconnects.
    @Volatile private var isGroupOwner = false
    // What the core was last told of the stream layer: up while either
    // carrier is or a WebRTC Direct listener is open ([reportLayer]). Wi-Fi
    // P2P going off with no LAN reports it down; coming back on has to
    // report it up again, or the core keeps the slot down while streams
    // prove peers over it. Transport thread only.
    private val layer = PeerStreamLayer(
        carriers = { PeerStreamLayer.Carriers(p2p = p2pUp, lan = lanUp, listener = webrtc != null) },
        report = { up ->
            try {
                protocol.wifiDirectStatusChanged(up)
            } catch (e: Exception) {
                Log.e(TAG, "Error notifying protocol", e)
            }
        },
    )
    // Whether Wi-Fi P2P is on, and whether this device is on a Wi-Fi network
    // it can find LAN peers on.
    @Volatile private var p2pUp = false
    @Volatile private var lanUp = false
    // The Wi-Fi network's own addresses: a socket accepted on one of them is
    // a LAN stream, any other a group stream.
    @Volatile private var lanAddresses: Set<InetAddress> = emptySet()
    // The LAN carrier, between start and stop. Transport thread only.
    private var lan: LanPeerDiscovery? = null
    @Volatile private var groupOwnerAddress: String? = null
    // The owner's proved address while another stream holds it and this
    // client's own dial is parked; see [scheduleReconnect].
    @Volatile private var heldOwnerAddress: String? = null
    // The client's next reconnect delay; see [RECONNECT_INITIAL_DELAY_MS].
    private val reconnectDelayMs = AtomicLong(RECONNECT_INITIAL_DELAY_MS)

    // True between pause() and resume(). Mirrors InternetManager's flag of the
    // same name, and exists for the same reason: stopping the poll timer is not
    // the same as pausing the transport.
    //
    // The timer [pause] removes is the 2s *fallback*. The primary send path is
    // [onMessagesAvailable] → [drainAndSendMessages], which gated only on
    // `state` — and pause does not change `state` — so a paused transport went
    // on draining batches of [MAX_DRAIN_BATCH], each message a global-mutex
    // acquisition. Worse, a budget-spent pass reposts itself as an anonymous
    // lambda, which `removeCallbacks` cannot target: nothing but this flag can
    // stop a continuation already in flight.
    //
    // Volatile although every current access is confined to the transport
    // thread: writes come from `runSync` blocks and reads from posted blocks
    // — this manager's [onMessagesAvailable] posts unconditionally and never
    // reads the flag itself. Kept volatile because this is exactly the kind
    // of flag a future callback will read from the core's thread, as Nostr's
    // and Reticulum's already do.
    @Volatile private var isPaused = false

    // True while a budget-spent drain pass has queued its own continuation.
    // Confined to the transport thread — [drainAndSendMessages] and the block
    // in [onMessagesAvailable] are its only reader and writer, and both run
    // there — so a plain Boolean is enough; @Volatile would advertise a
    // cross-thread access that must not exist.
    private var drainContinuationQueued = false

    // Message polling
    private val messagePollingRunnable = object : Runnable {
        override fun run() {
            // Returning here also stops the repost, so a paused transport's
            // poll chain terminates itself rather than relying on the
            // `removeCallbacks` in [pause] having landed first.
            if (isPaused) return
            pollAndSendMessages()
            if (state == TransportState.RUNNING) {
                transportHandler.postDelayed(this, MESSAGE_POLL_INTERVAL_MS)
            }
        }
    }
    
    // Broadcast receiver for WiFi P2P events
    private val p2pReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                WifiP2pManager.WIFI_P2P_STATE_CHANGED_ACTION -> {
                    val state = intent.getIntExtra(WifiP2pManager.EXTRA_WIFI_STATE, -1)
                    handleWifiP2pStateChanged(state == WifiP2pManager.WIFI_P2P_STATE_ENABLED)
                }
                WifiP2pManager.WIFI_P2P_PEERS_CHANGED_ACTION -> {
                    handlePeersChanged()
                }
                WifiP2pManager.WIFI_P2P_CONNECTION_CHANGED_ACTION -> {
                    val networkInfo = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableExtra(WifiP2pManager.EXTRA_NETWORK_INFO, android.net.NetworkInfo::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableExtra(WifiP2pManager.EXTRA_NETWORK_INFO)
                    }
                    handleConnectionChanged(networkInfo?.isConnected == true)
                }
                WifiP2pManager.WIFI_P2P_THIS_DEVICE_CHANGED_ACTION -> {
                    val device = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableExtra(WifiP2pManager.EXTRA_WIFI_P2P_DEVICE, WifiP2pDevice::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableExtra(WifiP2pManager.EXTRA_WIFI_P2P_DEVICE)
                    }
                    device?.let { handleThisDeviceChanged(it) }
                }
            }
        }
    }

    // MARK: - TransportManager Implementation

    override fun isAvailable(): Boolean = p2pAllowed() || hasWifi()

    /** Wi-Fi P2P is usable. The LAN carrier needs none of its permissions. */
    private fun p2pAllowed(): Boolean = wifiP2pManager != null && hasRequiredPermissions()

    private fun hasWifi(): Boolean =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_WIFI)

    @SuppressLint("MissingPermission")
    override fun start() {
        confinement.runSync { startUnsafe() }
    }

    @SuppressLint("MissingPermission")
    private fun startUnsafe() {
        if (state == TransportState.RUNNING) {
            throw TransportException.AlreadyRunning()
        }

        if (!isAvailable()) {
            throw TransportException.NotAvailable("Neither Wi-Fi P2P nor Wi-Fi is available on this device")
        }
        val p2p = p2pAllowed()

        Log.i(TAG, "Starting WiFi Direct transport for device: $deviceId")
        emitDiagnostic("info", "Starting WiFi Direct transport", mapOf(
            "deviceId" to deviceId
        ))

        // Bind the peer-stream port before anything below that would need
        // unwinding. The LAN advert carries the port it got, so a start with
        // no port fails, and it fails here, where there is nothing to undo
        // yet: no channel, no receiver, no discovery. A bind is a local call
        // with no network round trip, so it may run on the transport thread.
        val listener = PeerStreamListener.bind()
            ?: throw TransportException.StartFailed("no port to listen for peer streams on")
        // The accept timeout is set here too, not in the accept task: a stop()
        // that closes the socket before that task runs would make the setter
        // throw there and report a start failure that never happened.
        try {
            listener.socket.soTimeout = SOCKET_TIMEOUT_MS
        } catch (e: IOException) {
            listener.socket.close()
            throw TransportException.StartFailed("peer stream listener: ${e.message ?: "unknown"}")
        }

        // Everything after the bind unwinds on a throw. The listener is not
        // in [serverSocket] until [startServerSocket], so [stopUnsafe] alone
        // would not close it: a throw before then (a state listener, the
        // receiver registration, discovery) stranded the socket for the life
        // of the process, still holding the group port, so every later start
        // landed on an ephemeral port with `canOwn = false` and this device
        // never formed a group again. The channel, receiver and discovery a
        // partial start brought up are undone by [stopUnsafe], which accepts
        // STARTING.
        //
        // [stopUnsafe] runs first and the listener is closed after it. Once
        // [startServerSocket] has run, the accept task may be in accept():
        // closing the socket while `serverRunning` is still true makes it
        // report an "Error accepting connection" that never happened, and
        // [stopUnsafe] clears the flag before it closes the socket. The close
        // below covers a throw before the socket was published, and a
        // [stopUnsafe] that itself throws, which is why it is in `finally`.
        try {
            startBound(p2p, listener)
        } catch (e: Throwable) {
            try {
                stopUnsafe()
            } catch (cleanup: Throwable) {
                e.addSuppressed(cleanup)
            } finally {
                try { listener.socket.close() } catch (_: IOException) {}
            }
            throw e
        }
    }

    /** The part of [startUnsafe] after the bind; [startUnsafe] unwinds it on a throw. */
    @SuppressLint("MissingPermission")
    private fun startBound(p2p: Boolean, listener: PeerStreamListener.Bound) {
        updateState(TransportState.STARTING)

        // An explicit start() means "run": a pause() from a previous session
        // must not leave this fresh transport connected-but-mute. Mirrors
        // InternetManager.startUnsafe.
        isPaused = false

        // Initialize the channel on the transport looper: `srcLooper` is the
        // thread every ActionListener / PeerListListener / ConnectionInfoListener
        // callback is delivered on, and those callbacks share this manager's
        // state with the drain and the poll. Passing the main looper here was
        // what put the framework's half of this transport on the UI thread.
        if (p2p) {
            channel = wifiP2pManager?.initialize(context, confinement.looper) {
                emitDiagnostic("warning", "WiFi P2P channel disconnected")
            }
        } else {
            emitDiagnostic("warning", "Wi-Fi P2P unavailable or not permitted: LAN only")
        }

        // Register broadcast receiver. The scheduler overload delivers
        // onReceive on the transport thread instead of main — without it a
        // WIFI_P2P_STATE_CHANGED broadcast would still call
        // wifiDirectStatusChanged (a UniFFI call, so the global protocol
        // mutex) on the UI thread, which is the defect this manager is being
        // moved off main to fix.
        val intentFilter = IntentFilter().apply {
            addAction(WifiP2pManager.WIFI_P2P_STATE_CHANGED_ACTION)
            addAction(WifiP2pManager.WIFI_P2P_PEERS_CHANGED_ACTION)
            addAction(WifiP2pManager.WIFI_P2P_CONNECTION_CHANGED_ACTION)
            addAction(WifiP2pManager.WIFI_P2P_THIS_DEVICE_CHANGED_ACTION)
        }

        if (!p2p) {
            // Nothing to hear: no channel to act on what it would say.
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.registerReceiver(
                p2pReceiver,
                intentFilter,
                null,
                transportHandler,
                Context.RECEIVER_NOT_EXPORTED,
            )
        } else {
            context.registerReceiver(p2pReceiver, intentFilter, null, transportHandler)
        }

        // Start peer discovery
        startPeerDiscovery()

        // Start server socket on the port bound above.
        startServerSocket(listener)

        // A fast-link host admits only its invitee on the network it made.
        sockets.admitsInbound = { address, carrier ->
            val hosted = fastLinkHosted
            carrier != PeerStreamSockets.Carrier.P2P || hosted == null || hosted.peer == address
        }
        declareFastLinkRoles(p2p)

        updateState(TransportState.RUNNING)

        // Notify protocol. Wi-Fi P2P off at start arrives next as the
        // sticky state broadcast, which reports it. With no P2P the layer
        // comes up when the LAN does.
        p2pUp = p2p
        reportLayer()

        // Assigned before it starts, so a throw from start() leaves it where
        // the unwind in [startUnsafe] can stop it; `.also { it.start() }`
        // assigned only after start() returned.
        val discovery = LanPeerDiscovery(
            context = context,
            handler = transportHandler,
            executor = socketExecutor,
            sockets = sockets,
            port = listener.socket.localPort,
            localAddress = ::localAddressOrNull,
            running = { state == TransportState.RUNNING },
            networkChanged = ::lanNetworkChanged,
            diagnostic = ::emitDiagnostic,
        )
        lan = discovery
        discovery.start()
        sockets.onLost = { address ->
            transportHandler.post {
                lan?.peerLost(address)
                ownerStreamLost(address)
            }
        }

        // Start message polling
        transportHandler.post(messagePollingRunnable)

        adoptExistingGroup()
        startGroupFormation()

        emitDiagnostic("info", "WiFi Direct transport started")
    }

    /**
     * Joins the socket layer to a group that formed before this start.
     *
     * Since Android 10 `WIFI_P2P_CONNECTION_CHANGED_ACTION` is not sticky, so
     * the receiver registered above hears nothing about a group that already
     * exists. Without this, an app restarted while its device was still
     * grouped (the group belongs to the system, not the process) neither
     * listened for its peer as owner nor dialled its owner as client, and
     * stayed unreachable until someone tore the group down by hand. The
     * answer arrives on the transport looper, like every other P2P callback.
     */
    @SuppressLint("MissingPermission")
    private fun adoptExistingGroup() {
        if (channel == null) return
        wifiP2pManager?.requestConnectionInfo(channel) { info ->
            if (info?.groupFormed == true && state == TransportState.RUNNING) {
                val adopt = {
                    emitDiagnostic("info", "Joining a group formed before start")
                    handleConnectionChanged(true)
                }
                val leftover = fastLinkPrefs.getString(HOSTED_FAST_LINK_GROUP, null)
                if (leftover == null || !info.isGroupOwner) {
                    adopt()
                } else {
                    wifiP2pManager?.requestGroupInfo(channel) { group ->
                        if (group != null && group.isGroupOwner && group.networkName == leftover) {
                            // A fast link's group from a process that died:
                            // its link went with the process, and adopted it
                            // would stay on the air with no timer, refusing
                            // every later link.
                            recordHostedFastLinkGroup(null)
                            emitDiagnostic("info", "Fast link: removing a group left by an earlier run")
                            wifiP2pManager?.removeGroup(channel, quietListener("remove leftover fast-link group"))
                        } else {
                            adopt()
                        }
                    }
                }
            } else if (state == TransportState.RUNNING) {
                recordHostedFastLinkGroup(null)
            }
        }
    }

    override fun stop() {
        confinement.runSync { stopUnsafe() }
    }

    private fun stopUnsafe() {
        if (state != TransportState.RUNNING && state != TransportState.STARTING) {
            return
        }

        updateState(TransportState.STOPPING)

        // Stop message polling
        transportHandler.removeCallbacks(messagePollingRunnable)

        // Stop peer discovery
        stopPeerDiscovery()

        // Stop server socket
        stopServerSocket()

        endFastLinkOnStop()

        // Before the streams: the listener's Closed events end its dialled
        // streams through the table, each reported lost once. Not through
        // [closeWebrtcDirect], which reports the layer: stop reports it down
        // itself, once, after every stream below has ended.
        synchronized(webrtcLock) { closeWebrtcDirectLocked(WebrtcDirectListener.CLOSED_STOPPED) }

        lan?.stop()
        lan = null

        // Close all connections
        closeAllConnections()
        stopGroupFormation()
        // Forget the group, so a reconnect already posted finds nothing to
        // dial and a later start() waits for its own CONNECTION_CHANGED.
        isGroupOwner = false
        groupOwnerAddress = null
        heldOwnerAddress = null
        reconnectDelayMs.set(RECONNECT_INITIAL_DELAY_MS)

        // Unregister receiver
        try {
            context.unregisterReceiver(p2pReceiver)
        } catch (e: Exception) {
            // Ignore - might not be registered
        }

        // Release the framework channel. start() creates a fresh one every
        // time, so an unclosed channel leaks its binder connection once per
        // start()/stop() cycle. close() exists since API 27; below that the
        // framework offers no release and the leak is unavoidable.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            try { channel?.close() } catch (_: Exception) {}
        }
        channel = null

        // Notify protocol
        p2pUp = false
        lanUp = false
        lanAddresses = emptySet()
        layer.stopped()
        try {
            protocol.wifiDirectStatusChanged(false)
        } catch (e: Exception) {
            Log.e(TAG, "Error notifying protocol of stop", e)
        }

        updateState(TransportState.STOPPED)
        emitDiagnostic("info", "WiFi Direct transport stopped")
    }

    override fun pause() {
        confinement.runSync {
            // Set before the removal, and the only thing that stops a drain
            // continuation already queued — those are posted as anonymous
            // lambdas, which removeCallbacks cannot target. See [isPaused].
            isPaused = true
            transportHandler.removeCallbacks(messagePollingRunnable)
            stopPeerDiscovery()
            lan?.pause()
        }
    }

    override fun resume() {
        confinement.runSync {
            isPaused = false
            if (state == TransportState.RUNNING) {
                lan?.resume()
                startPeerDiscovery()
                // Drain what queued during the pause. Unlike the other three
                // managers, restarting the timer is not enough here: a poll
                // tick sends one message every 2s, and the core does not
                // re-issue [onMessagesAvailable] for messages it already
                // announced, so a backlog would trickle out at that rate.
                //
                // Posted, not inline. This block already runs on the
                // transport thread, so an inline call would be correct — but
                // the `runSync` wrapping it holds the caller until the whole
                // block finishes, and the caller is the RN native-modules
                // thread ([OfflineProtocolModule.resume]). Inline, that
                // thread waits through up to [MAX_DRAIN_BATCH] global-mutex
                // acquisitions; posted, it is released after the cheap
                // lifecycle work and the drain runs on this same thread a
                // moment later. Ordering is preserved: this post is enqueued
                // ahead of the polling runnable below, so the backlog still
                // goes out before the first fallback tick.
                //
                // Carries [onMessagesAvailable]'s continuation check for the
                // same reason it does, and skipping it here would not have
                // been harmless. The reachable ordering is this one: a
                // continuation queued before the pause is still ahead of us
                // on the looper when `resume()` posts this lambda — it does
                // *not* self-cancel, because by the time it runs the flag is
                // already false again — so it drains, spends its budget, and
                // reposts. Without the check this lambda then starts a second
                // self-reposting chain alongside it, two [MAX_DRAIN_BATCH]
                // budgets deep, which is exactly the state
                // [drainContinuationQueued] exists to make impossible. That
                // continuation drains this backlog anyway, so returning here
                // loses nothing.
                transportHandler.post {
                    if (drainContinuationQueued) return@post
                    drainAndSendMessages()
                }
                // Removed before posting, which is the idiom the other three
                // managers keep in their startMessagePolling helpers. This
                // runnable reposts itself, and [startUnsafe] already posted one
                // — so a resume() that does not follow a pause() (two in a row,
                // or one against a transport that never paused) leaves two
                // self-reposting chains running and doubles the FFI rate until
                // the next stop(). Same-thread, so removeCallbacks is exact
                // here rather than racing an in-flight repost.
                transportHandler.removeCallbacks(messagePollingRunnable)
                transportHandler.post(messagePollingRunnable)
            }
        }
    }

    // MARK: - Permission Helpers

    private fun hasRequiredPermissions(): Boolean {
        // On 13+ the module's manifest declares NEARBY_WIFI_DEVICES with
        // neverForLocation, which is what lets every P2P call run without a
        // location grant there; demanding one anyway made an app ask for
        // location it does not use, or lose the transport without it.
        val permissions = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            listOf(Manifest.permission.NEARBY_WIFI_DEVICES)
        } else {
            listOf(
                Manifest.permission.ACCESS_FINE_LOCATION,
                Manifest.permission.ACCESS_WIFI_STATE,
                Manifest.permission.CHANGE_WIFI_STATE
            )
        }

        return permissions.all {
            ContextCompat.checkSelfPermission(context, it) == PackageManager.PERMISSION_GRANTED
        }
    }

    // MARK: - P2P Discovery

    @SuppressLint("MissingPermission")
    private fun startPeerDiscovery() {
        // No channel: Wi-Fi P2P was unusable at start, and every call would throw.
        if (channel == null) return
        if (!hasRequiredPermissions()) {
            emitDiagnostic("warning", "Missing permissions for peer discovery")
            return
        }

        wifiP2pManager?.discoverPeers(channel, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {
                emitDiagnostic("info", "Peer discovery started")
            }

            override fun onFailure(reason: Int) {
                emitDiagnostic("error", "Failed to start peer discovery", mapOf(
                    "reason" to reasonToString(reason)
                ))
            }
        })
    }

    private fun stopPeerDiscovery() {
        if (channel == null) return
        wifiP2pManager?.stopPeerDiscovery(channel, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {
                emitDiagnostic("info", "Peer discovery stopped")
            }

            override fun onFailure(reason: Int) {
                emitDiagnostic("warning", "Failed to stop peer discovery", mapOf(
                    "reason" to reasonToString(reason)
                ))
            }
        })
    }

    // MARK: - P2P Event Handlers

    private fun handleWifiP2pStateChanged(enabled: Boolean) {
        emitDiagnostic("info", "WiFi P2P state changed", mapOf(
            "enabled" to enabled
        ))

        if (!enabled && state == TransportState.RUNNING) {
            // WiFi P2P was disabled.
            //
            // Posted rather than called inline, even though this already runs
            // on the transport thread. This body *is* the broadcast receiver's
            // onReceive — [startUnsafe] registers with this handler as the
            // scheduler — and wifiDirectStatusChanged is a UniFFI call that
            // waits on the core's global protocol mutex, seconds of it under
            // contention. Holding a receiver's dispatch window open for that is
            // the hazard [drainAndSendMessages] spends a batch budget to avoid,
            // reached through the framework's door instead of ours. Posting
            // lets onReceive return and runs the call as the next item on the
            // same queue, so the ordering is unchanged.
            //
            // Re-read inside, because a stop() fits in the gap the post opens.
            transportHandler.post {
                if (state != TransportState.RUNNING) return@post
                // Streams first, so each announced peer is reported lost
                // while the core still holds its link. A stream left open
                // across the flip would keep delivering, and every body
                // re-adds a neighbour the flip just cleared. LAN streams do
                // not ride P2P and stay.
                sockets.closeCarrier(PeerStreamSockets.Carrier.P2P)
                p2pUp = false
                reportLayer()
            }
        } else if (enabled && state == TransportState.RUNNING) {
            // Wi-Fi P2P came back (Wi-Fi turned on, or the app started with it
            // off). Nothing else undoes the branch above: the core kept the
            // slot down, discovery had stopped, and the framework had dropped
            // every local service and service request with the P2P state.
            // Posted for the same reason as above; the flag makes a broadcast
            // that repeats the current state a no-op.
            transportHandler.post {
                if (state != TransportState.RUNNING || p2pUp) return@post
                p2pUp = true
                reportLayer()
                startPeerDiscovery()
                resumeGroupFormationAfterP2pReturned()
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun handlePeersChanged() {
        if (!hasRequiredPermissions()) return

        wifiP2pManager?.requestPeers(channel) { peers ->
            val deviceList = peers?.deviceList ?: return@requestPeers

            val owners = deviceList.filter { it.isGroupOwner }.map { it.deviceAddress }.toSet()
            // A new owner may be this application's group: probe it at once.
            // Not one that only flickered out of the list and back.
            val now = SystemClock.elapsedRealtime()
            if (WifiDirectGroupFormation.ownersNewlySeen(owners - deadOwners.keys, ownerLastSeenMs, now).isNotEmpty()) {
                failedProbes = 0
            }
            owners.forEach { ownerLastSeenMs[it] = now }
            ownerLastSeenMs.values.removeAll { now - it >= WifiDirectGroupFormation.OWNER_MEMORY_MS }
            nearbyOwners = owners
            // A client leaving changes the peer list, and may not change the
            // connection: recount, or an owner whose last client left stays
            // "settled" and never dissolves its empty group.
            if (inGroup && isGroupOwner) refreshGroupForFormation()

            // Update discovered peers
            val currentPeers = mutableSetOf<String>()
            for (device in deviceList) {
                currentPeers.add(device.deviceAddress)
                if (!discoveredPeers.containsKey(device.deviceAddress)) {
                    discoveredPeers[device.deviceAddress] = device
                    // Someone new is in range: ask for records now, and at
                    // full rate after.
                    quietDiscoveryRounds = 0
                    nextServiceDiscoveryAtMs = 0L
                    emitDiagnostic("info", "Discovered peer", mapOf(
                        "name" to device.deviceName,
                        "address" to device.deviceAddress
                    ))
                }
            }

            // Remove lost peers
            val lostPeers = discoveredPeers.keys - currentPeers
            for (address in lostPeers) {
                discoveredPeers.remove(address)
                emitDiagnostic("info", "Lost peer", mapOf(
                    "address" to address
                ))
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun handleConnectionChanged(connected: Boolean) {
        emitDiagnostic("info", "Connection changed", mapOf(
            "connected" to connected
        ))
        inGroup = connected
        if (connected) {
            transportHandler.removeCallbacks(joinWindowTimeout)
            formationBackoffMs = FORMATION_RETRY_MS
            // The join counters are settled in refreshGroupForFormation, once
            // the group's owner is known: a group owned by a device this one
            // left is a join that found no group, and resetting here would
            // zero the count every time the dead owner captured the device.
        }

        if (connected && hasRequiredPermissions()) {
            wifiP2pManager?.requestConnectionInfo(channel) { info ->
                info?.let {
                    val previousOwner = groupOwnerAddress
                    isGroupOwner = it.isGroupOwner
                    groupOwnerAddress = it.groupOwnerAddress?.hostAddress
                    // A new connection starts its redial ladder from the
                    // bottom. The delay doubles on each failed dial and was
                    // reset only by a proved stream or stop(), so a new group's
                    // first failed dial waited out the old group's backoff.
                    // Group owners on Android nearly always take the same
                    // address, so this compares against the null the
                    // disconnect branch below leaves, not one owner with
                    // another: it resets on every connection after a
                    // disconnect, the same group rejoined included.
                    if (groupOwnerAddress != previousOwner) {
                        reconnectDelayMs.set(RECONNECT_INITIAL_DELAY_MS)
                    }

                    emitDiagnostic("info", "Connection info", mapOf(
                        "isGroupOwner" to isGroupOwner,
                        "groupOwnerAddress" to (groupOwnerAddress ?: "null")
                    ))

                    if (isGroupOwner) fastLinkGroupChanged()
                    if (!isGroupOwner && groupOwnerAddress != null) {
                        fastLinkJoined?.connected = true
                        // Connect to group owner
                        connectToGroupOwner(groupOwnerAddress!!)
                    }
                    refreshGroupForFormation()
                }
            }
        } else {
            isGroupOwner = false
            groupOwnerAddress = null
            heldOwnerAddress = null
            ownerClients = 0
            createdNetwork = null
            ownsFormationGroup = false
            inAppGroup = false
            appGroupOwnerDevice = null
            unprovedAtCeiling.set(0)
            ownerIdleSinceMs = 0L
            // Posted for the reason the stream close below is: an FFI call.
            transportHandler.post { fastLinkGroupGone() }
            // Posted: this is the broadcast receiver's onReceive, and ending
            // an announced stream is an FFI call. Same reasoning as the post
            // in [handleWifiP2pStateChanged]. Leaving the group ends only the
            // group's streams.
            transportHandler.post { sockets.closeCarrier(PeerStreamSockets.Carrier.P2P) }
        }
    }

    private fun handleThisDeviceChanged(device: WifiP2pDevice) {
        emitDiagnostic("debug", "This device changed", mapOf(
            "name" to device.deviceName,
            "status" to device.status
        ))
    }

    // MARK: - Group formation (opt-in; see WifiDirectGroupFormation)

    private val formationSupported: Boolean
        get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q

    private val formationTick = object : Runnable {
        override fun run() {
            if (state != TransportState.RUNNING || !formGroups) return
            reportFormationProgress()
            if (!isPaused) formationStep()
            transportHandler.postDelayed(this, FORMATION_TICK_MS)
        }
    }

    /**
     * Reports a formation attempt that is taking a while, a bounded number of
     * times. Only an attempt that can actually end in a group counts: a lone
     * device, P2P off, a paused transport, or a slot already carrying a peer
     * (over a group or the LAN) is not one, and a report then would tell the
     * developer formation is running when nothing is forming.
     */
    private fun reportFormationProgress() {
        val address = localAddressOrNull()
        val live = formationRegistered && p2pUp && !isPaused && !inAppGroup &&
            sockets.isEmpty() &&
            adverts.values.any { it.app == appTag && it.address != address }
        val (next, report) = WifiDirectFormationProgress.step(
            formationProgress, live, SystemClock.elapsedRealtime(),
        )
        formationProgress = next
        if (report != null) {
            emitDiagnostic(
                "info",
                DIAG_WIFI_DIRECT_FORMATION_PROGRESS,
                mapOf("elapsedMs" to report.elapsedMs, "report" to report.number),
            )
        }
    }

    @SuppressLint("MissingPermission")
    private fun startGroupFormation() {
        if (!formGroups || channel == null) return
        if (!formationSupported) {
            emitDiagnostic("info", "Wi-Fi Direct group formation needs Android 10; join a group from the system settings")
            return
        }
        val p2p = wifiP2pManager ?: return
        p2p.setDnsSdResponseListeners(
            channel,
            { _, _, _ -> },
            { domain, txt, device ->
                if (!domain.contains(WifiDirectGroupFormation.SERVICE_TYPE)) return@setDnsSdResponseListeners
                val advert = WifiDirectGroupFormation.parse(
                    device.deviceAddress, txt, SystemClock.elapsedRealtime()
                ) ?: return@setDnsSdResponseListeners
                heardSinceLastDiscovery = true
                quietDiscoveryRounds = 0
                // A device left for proving nothing whose record is heard
                // again has its application back: its stale group is being
                // dissolved, or carries a listener again.
                if (deadOwners.remove(device.deviceAddress) != null) {
                    emitDiagnostic("debug", "Wi-Fi Direct owner left earlier is back", mapOf("address" to advert.address))
                }
                if (adverts.put(device.deviceAddress, advert) == null) {
                    // A new peer: the next round is due now, not at the end
                    // of a period backed off while nothing was heard.
                    nextServiceDiscoveryAtMs = 0L
                    emitDiagnostic("debug", "Wi-Fi Direct peer record", mapOf("address" to advert.address))
                }
            },
        )
        formationRegistered = true
        formationProgress = WifiDirectFormationProgress.IDLE
        heardSinceLastDiscovery = true
        quietDiscoveryRounds = 0
        addServiceRequest()
        publishAdvert()
        // The first step runs at once and the publish above has not answered
        // yet: without this it publishes again, and the two clear-and-add
        // chains interleave.
        nextPublishAtMs = SystemClock.elapsedRealtime() + FORMATION_RETRY_MS
        transportHandler.removeCallbacks(formationTick)
        transportHandler.post(formationTick)
        // Matched by exact string in the React Native hints; see
        // DIAG_WIFI_DIRECT_FORMATION_PROGRESS.
        emitDiagnostic("info", "Wi-Fi Direct group formation started")
    }

    /**
     * A TXT query for the one instance name every device of this protocol
     * publishes. A query by service type alone asks only for the PTR record,
     * whose answer reaches the service listener but never the TXT listener, and
     * the TXT record is where the address and the group name are.
     */
    @SuppressLint("MissingPermission")
    private fun addServiceRequest() {
        wifiP2pManager?.addServiceRequest(
            channel,
            WifiP2pDnsSdServiceRequest.newInstance(
                WifiDirectGroupFormation.INSTANCE_NAME,
                WifiDirectGroupFormation.SERVICE_TYPE,
            ),
            quietListener("add service request"),
        )
    }

    /** The framework drops local services and service requests with P2P. */
    private fun resumeGroupFormationAfterP2pReturned() {
        if (!formGroups || !formationSupported) return
        addServiceRequest()
        advertPublished = false
        nextPublishAtMs = 0L
        nextServiceDiscoveryAtMs = 0L
        quietDiscoveryRounds = 0
        heardSinceLastDiscovery = true
        // Matched by exact string in the React Native hints; see
        // DIAG_WIFI_DIRECT_FORMATION_PROGRESS.
        emitDiagnostic("info", "Wi-Fi Direct group formation resumed")
    }

    /**
     * Undoes what this run did, decided by what it did and never by
     * [formGroups]: the flag can change between [start] and here, and a check
     * on it once left a created group up (and the device hidden behind it)
     * after formation was switched off.
     */
    @SuppressLint("MissingPermission")
    private fun stopGroupFormation() {
        transportHandler.removeCallbacks(formationTick)
        // A join timeout from this run would otherwise land on the next run's
        // channel, count a failure it did not see, and cancel its join.
        transportHandler.removeCallbacks(joinWindowTimeout)
        wifiP2pManager?.let { p2p ->
            if (formationRegistered) {
                p2p.clearServiceRequests(channel, quietListener("clear service requests"))
                p2p.clearLocalServices(channel, quietListener("clear local services"))
            }
            // A group this manager made goes with it. One the system formed, or
            // one adopted at start, is not this run's to remove.
            if (createdNetwork != null) p2p.removeGroup(channel, quietListener("remove group"))
        }
        formationRegistered = false
        formationProgress = WifiDirectFormationProgress.IDLE
        createdNetwork = null
        ownsFormationGroup = false
        inAppGroup = false
        appGroupOwnerDevice = null
        unprovedAtCeiling.set(0)
        ownerIdleSinceMs = 0L
        adverts.clear()
        inGroup = false
        ownerClients = 0
        advertPublished = false
        nextPublishAtMs = 0L
        failedJoins = 0
        joinFirstRemaining = 0
        joinIsProbe = false
        failedProbes = 0
        quietDiscoveryRounds = 0
        heardSinceLastDiscovery = true
        nearbyOwners = emptySet()
        ownerLastSeenMs.clear()
    }

    /** One step: refresh what is known, and act on it if the backoff allows. */
    @SuppressLint("MissingPermission")
    private fun formationStep() {
        val p2p = wifiP2pManager ?: return
        // Nothing to form over while Wi-Fi P2P is off: every call would fail
        // BUSY, and a join attempted then is refused with no group to find.
        if (!p2pUp) return
        // A fast link holds the one group this device can own or join, from
        // its createGroup or connect on, which is before `inGroup` says so.
        if (fastLinkHosted != null || fastLinkJoined != null) return
        val now = SystemClock.elapsedRealtime()
        adverts.values.removeAll { now - it.seenAtMs > ADVERT_TTL_MS }
        deadOwners.values.removeAll { now - it >= WifiDirectGroupFormation.DEAD_OWNER_TTL_MS }
        val address = localAddressOrNull() ?: return

        // Paced like a formation retry: a framework that keeps refusing the
        // record is not asked again on every step.
        if (!advertPublished && now >= nextPublishAtMs) {
            nextPublishAtMs = now + FORMATION_RETRY_MS
            publishAdvert()
        }

        if (inGroup && isGroupOwner && ownsFormationGroup && ownerClients == 0) {
            if (ownerIdleSinceMs == 0L) {
                ownerIdleSinceMs = now
                ownerIdleLimitMs = OWNER_IDLE_MS + (Math.random() * OWNER_IDLE_MS).toLong()
            } else if (now - ownerIdleSinceMs > ownerIdleLimitMs) {
                ownerIdleSinceMs = 0L
                emitDiagnostic("info", "Dissolving an empty Wi-Fi Direct group")
                p2p.removeGroup(channel, quietListener("remove empty group"))
                // Join before creating again: another owner's group may be up.
                failedJoins = 0
                joinFirstRemaining = 2
                nextFormationAtMs = now + FORMATION_TICK_MS
                return
            }
        } else {
            ownerIdleSinceMs = 0L
        }

        // Service discovery is one-shot on Android, so it is asked again while
        // there is anything to find. Only it: it runs its own peer search, and
        // a discoverPeers issued beside it is refused by the supplicant as a
        // second pending scan.
        val settled = inGroup && (!isGroupOwner || ownerClients > 0)
        if (!settled && now >= nextServiceDiscoveryAtMs) {
            // The round that just ended heard nothing: wait longer next time.
            if (!heardSinceLastDiscovery) quietDiscoveryRounds++
            heardSinceLastDiscovery = false
            nextServiceDiscoveryAtMs =
                now + WifiDirectGroupFormation.discoveryPeriodMs(quietDiscoveryRounds)
            p2p.discoverServices(channel, object : WifiP2pManager.ActionListener {
                override fun onSuccess() {}
                override fun onFailure(reason: Int) {
                    // The request was lost (P2P went off and on between our
                    // broadcasts, say): register it again for the next round.
                    if (reason == WifiP2pManager.NO_SERVICE_REQUESTS) addServiceRequest()
                    emitDiagnostic("debug", "Wi-Fi Direct discover services failed", mapOf(
                        "reason" to reasonToString(reason)
                    ))
                }
            })
        }
        if (now < nextFormationAtMs) return
        // An owner this device left is not "an owner nearby": probing it is
        // how the device was captured again.
        val liveOwners = nearbyOwners - deadOwners.keys
        val action = WifiDirectGroupFormation.decide(
            WifiDirectGroupFormation.Local(
                address, appTag, inGroup, failedJoins, liveOwners.isNotEmpty(),
                ownerProbeDue = now - lastJoinAtMs >=
                    WifiDirectGroupFormation.probePeriodMs(failedProbes),
                joinFirst = joinFirstRemaining > 0,
                canOwn = ownsGroupPort,
            ),
            adverts.values,
        )
        when (action) {
            WifiDirectGroupFormation.Action.Wait -> return
            WifiDirectGroupFormation.Action.Create -> createGroup(appNetwork)
            WifiDirectGroupFormation.Action.Join -> {
                lastJoinAtMs = now
                // A join with no record of this application heard is a probe
                // toward an owner nobody vouched for (rule 4).
                joinIsProbe = adverts.values.none { it.app == appTag && it.address != address }
                // By name only. Which owner it lands on is the supplicant's
                // choice; one this device left is handled on arrival, in
                // refreshGroupForFormation (see WifiDirectGroupFormation).
                joinGroup(appNetwork)
            }
        }
        nextFormationAtMs = now + formationBackoffMs
    }

    /**
     * The application's group, for creating it and for joining it alike.
     *
     * Never with `setDeviceAddress`: on a join by credentials the supplicant
     * takes it as the owner's BSSID (its P2P interface address), while every
     * address an application sees is the owner's device address, so a join
     * named that way matches no network and fails.
     */
    private fun formationConfig(network: String): WifiP2pConfig? {
        // In-function, like the callers', so lint's NewApi check sees it.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return null
        return WifiP2pConfig.Builder()
            .setNetworkName(network)
            .setPassphrase(WifiDirectGroupFormation.passphrase(appId, network))
            .enablePersistentMode(false)
            .build()
    }

    @SuppressLint("MissingPermission")
    private fun createGroup(network: String) {
        // Here and not only in the caller, so lint's NewApi check sees it.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        val config = formationConfig(network) ?: return
        val ch = channel ?: return
        emitDiagnostic("info", "Creating a Wi-Fi Direct group", mapOf("network" to network))
        wifiP2pManager?.createGroup(ch, config, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {
                createdNetwork = network
            }
            override fun onFailure(reason: Int) = formationFailed("create group", reason)
        })
    }

    @SuppressLint("MissingPermission")
    private fun joinGroup(network: String) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        val config = formationConfig(network) ?: return
        val ch = channel ?: return
        emitDiagnostic("info", "Joining a Wi-Fi Direct group", mapOf("network" to network))
        wifiP2pManager?.connect(ch, config, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {
                transportHandler.removeCallbacks(joinWindowTimeout)
                transportHandler.postDelayed(joinWindowTimeout, JOIN_WINDOW_MS)
            }
            override fun onFailure(reason: Int) {
                // A join the framework refused outright found no group either.
                // Counted here as well as on the timeout, or a device whose
                // joins keep failing BUSY never reaches the takeover.
                joinFoundNoGroup()
                formationFailed("join group", reason)
            }
        })
    }

    // A named field, not a lambda per join, so stopGroupFormation can remove
    // it. See JOIN_WINDOW_MS.
    private val joinWindowTimeout = Runnable {
        if (state == TransportState.RUNNING && !inGroup) {
            joinFoundNoGroup()
            wifiP2pManager?.cancelConnect(channel, quietListener("cancel join"))
        }
    }

    /** A join ended without a group, by timeout or by refusal. */
    private fun joinFoundNoGroup() {
        failedJoins++
        if (joinFirstRemaining > 0) joinFirstRemaining--
        if (joinIsProbe) failedProbes++
        joinIsProbe = false
    }

    private fun formationFailed(what: String, reason: Int) {
        formationBackoffMs = minOf(formationBackoffMs * 2, FORMATION_MAX_BACKOFF_MS)
        nextFormationAtMs = SystemClock.elapsedRealtime() + formationBackoffMs
        emitDiagnostic("warning", "Wi-Fi Direct group formation: $what failed", mapOf(
            "reason" to reasonToString(reason),
            "retryInMs" to formationBackoffMs,
        ))
    }

    /**
     * After any group change: count this owner's clients, and note whether the
     * group is the application's, the only kind formation ever dissolves or
     * leaves.
     *
     * An application's group this device owns is this application's to
     * remove on [stop], even one adopted at start rather than created by this
     * run: no other application derives the name, and the group can outlive
     * the process (the framework removes it only when no application on the
     * phone still holds Wi-Fi P2P). Left up after the process that served it
     * died, it is an owner with no listener that answers no service discovery
     * query, and every device of the application that probes it joins a group
     * that carries nothing.
     *
     * Also where a join's counters are settled, because only here is the
     * owner known. A client that landed in the group of an owner it left for
     * proving nothing leaves at once, and the join counts as one that found
     * no group, so the takeover still arrives; any other group starts the
     * counters over.
     */
    @SuppressLint("MissingPermission")
    private fun refreshGroupForFormation() {
        if (!formGroups || !formationSupported) return
        wifiP2pManager?.requestGroupInfo(channel) { group ->
            inAppGroup = group?.networkName == appNetwork
            var leftOwner = false
            if (isGroupOwner) {
                ownerClients = group?.clientList?.size ?: 0
                ownsFormationGroup = inAppGroup
                if (ownsFormationGroup && createdNetwork == null) createdNetwork = appNetwork
            } else {
                ownerClients = 0
                ownsFormationGroup = false
                appGroupOwnerDevice = if (inAppGroup) group?.owner?.deviceAddress else null
                leftOwner = WifiDirectGroupFormation.joinedLeftOwner(inAppGroup, appGroupOwnerDevice, deadOwners.keys)
            }
            failedJoins = WifiDirectGroupFormation.failedJoinsAfterGroupJoined(failedJoins, leftOwner)
            if (leftOwner) {
                if (joinFirstRemaining > 0) joinFirstRemaining--
                joinIsProbe = false
                emitDiagnostic("info", "Wi-Fi Direct join landed on an owner left for proving nothing", mapOf(
                    "owner" to appGroupOwnerDevice,
                    "failedJoins" to failedJoins,
                ))
                leaveDeadApplicationGroup()
            } else {
                joinFirstRemaining = 0
                failedProbes = 0
            }
        }
    }

    /**
     * Leaves an application's group whose owner proves nothing, so formation
     * decides again, and remembers the owner (see [WifiDirectGroupFormation],
     * "An owner that was left is never stayed with"). Runs on the transport
     * thread; re-reads everything, because the group can change between the
     * socket thread's decision and here.
     *
     * Not join-first: the only owner of the application's name in sight is
     * usually the one just left. The failed-join count is left alone: a
     * capture by a remembered owner has just counted toward the takeover.
     * If the removal fails the client is still in the group, the redial goes
     * on, and its next unproved dial at the ceiling asks again.
     */
    @SuppressLint("MissingPermission")
    private fun leaveDeadApplicationGroup() {
        if (state != TransportState.RUNNING || !formationRegistered) return
        if (!inGroup || isGroupOwner || !inAppGroup) return
        val now = SystemClock.elapsedRealtime()
        val owner = appGroupOwnerDevice
        if (owner != null) deadOwners[owner] = now
        emitDiagnostic("info", "Leaving a Wi-Fi Direct group whose owner proves nothing", mapOf(
            "owner" to (owner ?: "unknown"),
        ))
        wifiP2pManager?.removeGroup(channel, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {}
            override fun onFailure(reason: Int) {
                emitDiagnostic("warning", "Wi-Fi Direct leave of a dead group failed; retried on the next dial", mapOf(
                    "reason" to reasonToString(reason),
                ))
            }
        })
        nextFormationAtMs = now + FORMATION_TICK_MS
    }

    @SuppressLint("MissingPermission")
    private fun publishAdvert() {
        if (!formGroups || !formationSupported) return
        val p2p = wifiP2pManager ?: return
        val address = localAddressOrNull() ?: return
        val info = WifiP2pDnsSdServiceInfo.newInstance(
            WifiDirectGroupFormation.INSTANCE_NAME,
            WifiDirectGroupFormation.SERVICE_TYPE,
            WifiDirectGroupFormation.txtRecord(address, appTag),
        )
        val added = object : WifiP2pManager.ActionListener {
            override fun onSuccess() {
                advertPublished = true
                emitDiagnostic("debug", "Wi-Fi Direct record published")
            }
            override fun onFailure(reason: Int) {
                advertPublished = false
                emitDiagnostic("debug", "Wi-Fi Direct add local service failed", mapOf("reason" to reasonToString(reason)))
            }
        }
        // Replaced whole: a record is a set of TXT entries, not a field to edit.
        p2p.clearLocalServices(channel, object : WifiP2pManager.ActionListener {
            override fun onSuccess() = p2p.addLocalService(channel, info, added)
            override fun onFailure(reason: Int) = p2p.addLocalService(channel, info, added)
        })
    }

    private fun localAddressOrNull(): String? {
        cachedLocalAddress?.let { return it }
        return try {
            protocol.localAddress()?.also { cachedLocalAddress = it }
        } catch (_: Exception) {
            null
        }
    }

    private fun quietListener(what: String) = object : WifiP2pManager.ActionListener {
        override fun onSuccess() {}
        override fun onFailure(reason: Int) {
            emitDiagnostic("debug", "Wi-Fi Direct $what failed", mapOf("reason" to reasonToString(reason)))
        }
    }

    // MARK: - Fast link (ADR 0038)

    /** A network this device brought up for one peer. Transport thread. */
    private class FastLinkHosted(val linkId: String, val peer: String, val ssid: String) {
        var reported = false
        var sawClient = false
    }

    /** A network this device joins for one peer. */
    private class FastLinkJoined(
        val linkId: String,
        val peer: String,
        // The offer's port. Its host is not kept: the dial goes to the
        // owner's address the group reports ([connectToGroupOwner]).
        val port: Int,
    ) {
        @Volatile var connected = false
    }

    // Written on the transport thread; read by the socket threads (the
    // admission check, the dial).
    @Volatile private var fastLinkHosted: FastLinkHosted? = null
    @Volatile private var fastLinkJoined: FastLinkJoined? = null
    // A fast link's group is being removed (transport thread). Removal is
    // asynchronous, so a join that follows a close in one drain finds the
    // device still in that group.
    private var fastLinkLeaving = false
    // A join waiting for [fastLinkLeaving] to clear (written on the transport
    // thread; read on a socket thread by [supersedeFastLinkFor]).
    @Volatile private var parkedFastLinkJoin: FastLinkDirective? = null
    // The name of a fast-link group closed before it came up (transport
    // thread). Its removeGroup can lose to the negotiation, answered BUSY, and
    // the group then appears with nothing tracking it; seen, it is removed.
    private var orphanedFastLinkSsid: String? = null

    /** A group by name and passphrase, for creating or joining: Android 10. */
    private val fastLinkSupported: Boolean
        get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q

    /**
     * Tells the engine what this device can do: with Wi-Fi P2P permitted on
     * Android 10 and later, both host and join.
     */
    private fun declareFastLinkRoles(p2p: Boolean) {
        val able = p2p && fastLinkSupported && fastLinkMode != FastLinkMode.OFF
        try {
            protocol.wifiDirectSetFastLinkRoles(able, able, fastLinkMode == FastLinkMode.ANY)
        } catch (e: Exception) {
            Log.w(TAG, "Could not declare fast-link roles", e)
        }
    }

    /**
     * The engine's wake-up, for its fast-link directives: posted like the
     * body drain. Separate from [onMessagesAvailable], whose drain stops at
     * "no stream yet", because a directive is what brings the first stream
     * up. Not paused with it: a `close` must take a group down while the app
     * is in the background, or the group stays on the air, and blocks every
     * later link, until the app returns. What a pause refuses is a new
     * network ([drainFastLinkDirectives]).
     */
    fun onFastLinkWake() {
        transportHandler.post { drainFastLinkDirectives() }
    }

    /** Runs what the engine asked for. Transport thread. */
    private fun drainFastLinkDirectives() {
        if (state != TransportState.RUNNING) return
        repeat(MAX_FAST_LINK_DIRECTIVES) {
            val directive = try {
                protocol.wifiDirectNextFastLinkDirective()
            } catch (e: Exception) {
                null
            } ?: return
            // One directive never takes the process down: everything below
            // runs on the transport looper, where an exception is a crash.
            try {
                when {
                    directive.kind == "close" -> closeFastLink(directive.linkId)
                    // No new network from the background: the user is not
                    // looking, and the engine's timers would end it anyway.
                    isPaused -> fastLinkEnded(directive.linkId, "background")
                    directive.kind == "host" -> hostFastLink(directive)
                    directive.kind == "join" -> joinFastLink(directive)
                }
            } catch (e: Exception) {
                emitDiagnostic("warning", "Fast link: a directive failed", mapOf(
                    "kind" to directive.kind,
                    "error" to (e.javaClass.simpleName),
                ))
                if (fastLinkHosted?.linkId == directive.linkId) fastLinkHosted = null
                if (fastLinkJoined?.linkId == directive.linkId) fastLinkJoined = null
                if (directive.kind != "close") fastLinkEnded(directive.linkId, "failed")
            }
        }
    }

    /**
     * A stream that is not the fast link's own, one over the shared LAN,
     * proved the peer of a link not yet up (both devices back on one home
     * network): the link is ended `superseded` before the stream is
     * announced. Announced first, the engine took it for the link's and
     * marked the link up, the joiner never dialled the group, and leaving the
     * home network for it then lost both. Called on a socket thread, before
     * the announcement: the link's fields are read once, and the group is
     * let go on the transport looper.
     */
    private fun supersedeFastLinkFor(address: String) {
        if (sockets.carrierOf(address) != PeerStreamSockets.Carrier.LAN) return
        val linkId = fastLinkHosted?.takeIf { it.peer == address }?.linkId
            ?: fastLinkJoined?.takeIf { it.peer == address }?.linkId
            ?: parkedFastLinkJoin?.takeIf { it.peerId == address }?.linkId
            ?: return
        emitDiagnostic("info", "Fast link: another stream reached the peer first", mapOf(
            "linkId" to linkId,
        ))
        fastLinkEnded(linkId, "superseded")
        transportHandler.post { closeFastLink(linkId) }
    }

    private fun fastLinkEnded(linkId: String, reason: String) {
        try {
            protocol.wifiDirectFastLinkEnded(linkId, reason)
        } catch (e: Exception) {
            Log.w(TAG, "Could not report a fast-link end", e)
        }
    }

    private fun fastLinkConfig(ssid: String, passphrase: String): WifiP2pConfig? =
        FastLinkGroupConfig.build(ssid, passphrase)


    /**
     * Brings up a group with the engine's credentials. Reported to the engine
     * from [fastLinkGroupChanged], once the group exists and has an address.
     * Never while another group is held: a device owns at most one.
     */
    @SuppressLint("MissingPermission")
    private fun hostFastLink(directive: FastLinkDirective) {
        if (sockets.holds(directive.peerId)) {
            // A stream already reaches the peer and carries what the link
            // would; a group now would only lock out formation for nothing.
            fastLinkEnded(directive.linkId, "superseded")
            return
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            // A named group needs Android 10, and [fastLinkSupported] declares
            // no host role below it; this says so where the call is made.
            fastLinkEnded(directive.linkId, "host_failed")
            return
        }
        val ssid = directive.ssid
        val passphrase = directive.passphrase
        val p2p = wifiP2pManager
        val ch = channel
        val config = if (ssid != null && passphrase != null) fastLinkConfig(ssid, passphrase) else null
        if (config == null || ssid == null || p2p == null || ch == null || inGroup ||
            fastLinkHosted != null || fastLinkJoined != null
        ) {
            fastLinkEnded(directive.linkId, "host_failed")
            return
        }
        val hosted = FastLinkHosted(directive.linkId, directive.peerId, ssid)
        fastLinkHosted = hosted
        recordHostedFastLinkGroup(ssid)
        emitDiagnostic("info", "Fast link: bringing up a network", mapOf("linkId" to directive.linkId))
        p2p.createGroup(ch, config, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {}
            override fun onFailure(reason: Int) {
                if (fastLinkHosted !== hosted) return
                fastLinkHosted = null
                recordHostedFastLinkGroup(null)
                emitDiagnostic("warning", "Fast link: the network did not come up", mapOf(
                    "reason" to reasonToString(reason),
                ))
                fastLinkEnded(hosted.linkId, "host_failed")
            }
        })
    }

    /**
     * Joins the offered group by name and passphrase. Once in it,
     * [connectToGroupOwner] dials the offered address and port, claiming the
     * host.
     */
    @SuppressLint("MissingPermission")
    private fun joinFastLink(directive: FastLinkDirective) {
        if (sockets.holds(directive.peerId)) {
            // A stream already reaches the peer and carries what the link
            // would.
            fastLinkEnded(directive.linkId, "superseded")
            return
        }
        val ssid = directive.ssid
        val passphrase = directive.passphrase
        val host = directive.host
        val port = directive.port?.toInt()
        val p2p = wifiP2pManager
        val ch = channel
        val config = if (ssid != null && passphrase != null) fastLinkConfig(ssid, passphrase) else null
        if (config == null && ssid != null && passphrase != null && fastLinkSupported) {
            // An offer whose network Android cannot join by name.
            fastLinkEnded(directive.linkId, "invalid")
            return
        }
        if (config != null && inGroup && fastLinkLeaving && parkedFastLinkJoin == null) {
            // Both devices hosted for each other, and this one, the higher
            // address, closed its group to join the other's (ADR 0038). The
            // close and the join arrive in one drain, before the removal
            // lands: the join waits for the group to go, within its lifetime.
            parkedFastLinkJoin = directive
            transportHandler.postDelayed({
                if (parkedFastLinkJoin === directive) {
                    parkedFastLinkJoin = null
                    fastLinkEnded(directive.linkId, "failed")
                }
            }, directive.expiresInMs.toLong())
            return
        }
        if (config == null || host == null || port == null || p2p == null || ch == null || inGroup ||
            fastLinkHosted != null || fastLinkJoined != null
        ) {
            fastLinkEnded(directive.linkId, "failed")
            return
        }
        val joined = FastLinkJoined(directive.linkId, directive.peerId, port)
        fastLinkJoined = joined
        emitDiagnostic("info", "Fast link: joining a network", mapOf("linkId" to directive.linkId))
        p2p.connect(ch, config, object : WifiP2pManager.ActionListener {
            override fun onSuccess() {}
            override fun onFailure(reason: Int) {
                if (fastLinkJoined !== joined) return
                fastLinkJoined = null
                emitDiagnostic("warning", "Fast link: the join was refused", mapOf(
                    "reason" to reasonToString(reason),
                ))
                fastLinkEnded(joined.linkId, "failed")
            }
        })
    }

    /** Ends what this device holds for the link: leaves or removes the group. */
    @SuppressLint("MissingPermission")
    private fun closeFastLink(linkId: String) {
        // The link's fields are cleared even with no manager or channel to
        // act through: left set, every later host or join would be refused
        // as if this link still held the radio, until the manager restarted.
        val p2p = wifiP2pManager
        val ch = channel
        val hosted = fastLinkHosted
        val joined = fastLinkJoined
        if (parkedFastLinkJoin?.linkId == linkId) parkedFastLinkJoin = null
        if (hosted?.linkId == linkId) {
            fastLinkHosted = null
            fastLinkLeaving = inGroup && p2p != null && ch != null
            if (!hosted.reported) orphanedFastLinkSsid = hosted.ssid
            if (p2p != null && ch != null) p2p.removeGroup(ch, quietListener("remove fast-link group"))
        }
        if (joined?.linkId == linkId) {
            fastLinkJoined = null
            fastLinkLeaving = inGroup && p2p != null && ch != null
            if (p2p != null && ch != null) {
                if (!joined.connected) p2p.cancelConnect(ch, quietListener("cancel fast-link join"))
                p2p.removeGroup(ch, quietListener("leave fast-link group"))
            }
        }
    }

    /**
     * The group this device owns changed. The first time the fast link's
     * group is seen with an address, the engine is told and the offer goes
     * out; after that a group whose client has gone means the joiner left the
     * network, so its stream is ended now rather than when keepalive notices,
     * about 40 s later.
     */
    @SuppressLint("MissingPermission")
    private fun fastLinkGroupChanged() {
        val hosted = fastLinkHosted
        if (hosted == null) {
            removeOrphanedFastLinkGroup()
            return
        }
        wifiP2pManager?.requestGroupInfo(channel) { group ->
            if (fastLinkHosted !== hosted || group == null || !group.isGroupOwner ||
                group.networkName != hosted.ssid
            ) {
                return@requestGroupInfo
            }
            val clients = group.clientList.size
            if (clients > 0) hosted.sawClient = true
            if (!hosted.reported) {
                val port = serverSocket?.localPort
                val host = groupOwnerAddress
                if (port == null || host == null) return@requestGroupInfo
                hosted.reported = true
                // Recorded again now the group is seen: Android reports the
                // device out of any group while createGroup is still forming
                // one, and [fastLinkGroupGone] clears the record written
                // before it, so a process that died while hosting left the
                // group with no name on disk and the next start adopted it.
                recordHostedFastLinkGroup(hosted.ssid)
                try {
                    protocol.wifiDirectFastLinkHosting(hosted.linkId, host, port.toUShort())
                } catch (e: Exception) {
                    emitDiagnostic("warning", "Fast link: the engine refused the network", mapOf(
                        "error" to (e.message ?: "unknown"),
                    ))
                }
            } else if (hosted.sawClient && clients == 0) {
                sockets.closeCarrier(PeerStreamSockets.Carrier.P2P)
            }
        }
    }

    /**
     * The name of the group this device brought up for a fast link, kept on
     * disk until the group is seen gone. The group belongs to the system, not
     * the process, so one left by a process that died outlives it, and on the
     * next start [adoptExistingGroup] removes it rather than adopting it.
     */
    private val fastLinkPrefs by lazy {
        context.getSharedPreferences(FAST_LINK_PREFS, Context.MODE_PRIVATE)
    }

    private fun recordHostedFastLinkGroup(ssid: String?) {
        val edit = fastLinkPrefs.edit()
        if (ssid == null) edit.remove(HOSTED_FAST_LINK_GROUP) else edit.putString(HOSTED_FAST_LINK_GROUP, ssid)
        edit.apply()
    }

    /** Removes the group a closed link brought up after it was closed. */
    @SuppressLint("MissingPermission")
    private fun removeOrphanedFastLinkGroup() {
        val orphan = orphanedFastLinkSsid ?: return
        wifiP2pManager?.requestGroupInfo(channel) { group ->
            if (group == null || !group.isGroupOwner || group.networkName != orphan) return@requestGroupInfo
            orphanedFastLinkSsid = null
            emitDiagnostic("info", "Fast link: removing a group that came up after its link closed")
            wifiP2pManager?.removeGroup(channel, quietListener("remove orphaned fast-link group"))
        }
    }

    /** This device left whatever group it was in. */
    private fun fastLinkGroupGone() {
        fastLinkLeaving = false
        // Not while a hosted group is still forming: Android reports the
        // device out of any group while createGroup brings one up, and
        // clearing the name then left a host killed before the group was
        // seen with its group on the air and nothing on disk. The group was
        // never seen, so this cannot be it going; a failed createGroup clears
        // the name itself.
        if (fastLinkHosted?.reported != false) recordHostedFastLinkGroup(null)
        parkedFastLinkJoin?.let { parked ->
            parkedFastLinkJoin = null
            try {
                joinFastLink(parked)
            } catch (e: Exception) {
                fastLinkEnded(parked.linkId, "failed")
            }
        }
        val hosted = fastLinkHosted
        if (hosted != null && hosted.reported) {
            fastLinkHosted = null
            fastLinkEnded(hosted.linkId, "lost")
        }
        val joined = fastLinkJoined
        if (joined != null && joined.connected) {
            fastLinkJoined = null
            fastLinkEnded(joined.linkId, "lost")
        }
    }

    /**
     * The transport is stopping: anything held for a link goes with it,
     * reported `closed`, this device's own end, which never counts against
     * the peer the way a failure might.
     */
    @SuppressLint("MissingPermission")
    private fun endFastLinkOnStop() {
        val hosted = fastLinkHosted
        val joined = fastLinkJoined
        val parked = parkedFastLinkJoin
        fastLinkHosted = null
        fastLinkJoined = null
        parkedFastLinkJoin = null
        fastLinkLeaving = false
        orphanedFastLinkSsid = null
        parked?.let { fastLinkEnded(it.linkId, "closed") }
        val ch = channel
        if ((hosted != null || joined != null) && ch != null) {
            wifiP2pManager?.removeGroup(ch, quietListener("end fast link on stop"))
        }
        hosted?.let { fastLinkEnded(it.linkId, "closed") }
        joined?.let { fastLinkEnded(it.linkId, "closed") }
        try {
            protocol.wifiDirectSetFastLinkRoles(false, false, false)
        } catch (_: Exception) {}
    }

    // MARK: - Socket Operations

    private fun startServerSocket(listener: PeerStreamListener.Bound) {
        serverRunning.set(true)
        val server = listener.socket
        serverSocket = server
        ownsGroupPort = listener.ownsGroupPort

        socketExecutor.execute {
            // The finally closes exactly the socket this task was handed,
            // whichever way the loop ends: a stop() that lands before the loop
            // starts closes it too, and one leaked would hold the port and
            // fail the next start() with BindException.
            try {
                emitDiagnostic("info", "Server socket started on port ${server.localPort}", mapOf(
                    "ownsGroupPort" to listener.ownsGroupPort,
                ))
                
                // `serverRunning` alone is the wrong question, because it is
                // process state and this loop is asking about *its* socket. A
                // stop() clears the flag and closes the socket; a start()
                // landing before this thread is next scheduled sets the flag
                // back — and there is room for one, since stopUnsafe still has
                // closeAllConnections, unregisterReceiver, channel.close() and
                // a status FFI under the global mutex to get through. The
                // accept then throws on the closed socket, the catch reads a
                // flag that is true again, and this spins at full tilt emitting
                // a diagnostic per turn, never reaching the finally.
                while (serverRunning.get() && !server.isClosed) {
                    try {
                        handleClientConnection(server.accept())
                    } catch (e: java.net.SocketTimeoutException) {
                        // Expected timeout, continue
                    } catch (e: Exception) {
                        if (serverRunning.get()) {
                            emitDiagnostic("error", "Error accepting connection", mapOf(
                                "error" to (e.message ?: "unknown")
                            ))
                        }
                    }
                }
            } catch (e: Exception) {
                emitDiagnostic("error", "Failed to start server socket", mapOf(
                    "error" to (e.message ?: "unknown")
                ))
            } finally {
                try { server.close() } catch (_: Exception) {}
            }
        }
    }

    private fun stopServerSocket() {
        serverRunning.set(false)
        try {
            serverSocket?.close()
        } catch (e: Exception) {
            // Ignore
        }
        serverSocket = null
    }

    private fun handleClientConnection(socket: Socket) {
        socketExecutor.execute {
            val carrier = if (socket.localAddress in lanAddresses) {
                PeerStreamSockets.Carrier.LAN
            } else {
                PeerStreamSockets.Carrier.P2P
            }
            sockets.run(socket, outbound = false, carrier) { state == TransportState.RUNNING }
        }
    }

    private fun connectToGroupOwner(address: String) {
        // One outbound socket at a time. CONNECTION_CHANGED fires for every
        // change to the group, not only for our joining it, and each used to
        // open another socket to the same owner.
        if (!outboundOpen.compareAndSet(false, true)) return
        socketExecutor.execute {
            var ran = PeerStreamSockets.Ran(proved = null, heard = false)
            try {
                // A fast link's offer names the owner's port and identity;
                // any other group's owner is dialled on the group port and
                // proves whoever it is. The address is always the owner's
                // own, from the group: never the offer's, which could name a
                // host on the Wi-Fi network this device also stays on, and
                // send the dial off the group (ADR 0038, decision 6).
                val joined = fastLinkJoined
                val socket = Socket()
                try {
                    socket.connect(
                        InetSocketAddress(
                            address,
                            joined?.port ?: PeerStreamListener.GROUP_OWNER_PORT,
                        ),
                        CONNECTION_TIMEOUT_MS.toInt(),
                    )
                } catch (e: Exception) {
                    try { socket.close() } catch (_: Exception) {}
                    emitDiagnostic("error", "Failed to connect to group owner", mapOf(
                        "address" to address,
                        "error" to (e.message ?: "unknown")
                    ))
                    return@execute
                }
                emitDiagnostic("info", "Connected to group owner", mapOf(
                    "address" to address
                ))
                // Outside a fast link there is no claim to compare against:
                // the owner's IP says nothing about who it is, so the address
                // its preamble derives is its id (stream-framing.md, "The
                // preamble"). A fast link's offer names the host, and a
                // preamble proving anyone else closes the stream.
                ran = sockets.run(socket, outbound = true, expected = joined?.peer) {
                    state == TransportState.RUNNING
                }
            } finally {
                outboundOpen.set(false)
                scheduleReconnect(address, ran)
            }
        }
    }

    /**
     * Dials the group owner again after this client's stream to [ended]
     * closed; see [GroupOwnerRedial] for the decision.
     *
     * The owner dialled is the one the group has now, not [ended]. On a group
     * switch the new owner's [connectToGroupOwner] runs while the old stream
     * is still winding down, loses [outboundOpen] to it, and returns; this is
     * then the only dial left, so a check that the owner is still [ended]
     * would leave the client with no stream for the whole of the new group.
     */
    private fun scheduleReconnect(ended: String, ran: PeerStreamSockets.Ran) {
        // Another stream (a LAN one, say) holds the owner's address: this
        // dial was refused for it, or superseded by it. The owner is alive
        // and reachable, so there is nothing to redial until that stream is
        // lost ([ownerStreamLost]). Published before the check, because the
        // loss is handled on the transport thread: a stream lost between a
        // check and a later write found nothing to redial, and parked this
        // client with no stream until the group changed. In this order a
        // loss either lands before the check, which then sees nothing held
        // and redials below, or after it, and finds the address.
        ran.proved?.let { heldOwnerAddress = it }
        val held = ran.proved?.let { sockets.holds(it) } == true
        if (!held && ran.proved != null && heldOwnerAddress == ran.proved) heldOwnerAddress = null
        val unproved = unprovedAtCeiling.updateAndGet {
            GroupOwnerRedial.unprovedAtCeilingAfter(
                count = it,
                proved = ran.proved != null,
                sameOwner = groupOwnerAddress == ended,
                currentDelayMs = reconnectDelayMs.get(),
                maxDelayMs = RECONNECT_MAX_DELAY_MS,
            )
        }
        // The redial below goes on after a leave is asked for: the leave can
        // fail (BUSY during a group transition), and a client in a group with
        // no redial posted has nothing left that would ever fire. A leave that
        // succeeds ends the group, resets the count, and the redial finds no
        // owner to dial.
        if (!isGroupOwner && GroupOwnerRedial.shouldLeave(unproved, applicationGroup = inAppGroup)) {
            transportHandler.post { leaveDeadApplicationGroup() }
        }
        val plan = GroupOwnerRedial.next(
            ended = ended,
            carried = ran.carried,
            held = held,
            running = state == TransportState.RUNNING,
            isGroupOwner = isGroupOwner,
            owner = groupOwnerAddress,
            currentDelayMs = reconnectDelayMs.get(),
            initialDelayMs = RECONNECT_INITIAL_DELAY_MS,
            maxDelayMs = RECONNECT_MAX_DELAY_MS,
        )
        if (plan == null) {
            if (ran.carried) reconnectDelayMs.set(RECONNECT_INITIAL_DELAY_MS)
            return
        }
        reconnectDelayMs.set(plan.nextDelayMs)
        transportHandler.postDelayed({
            // Not gated on pause: a paused transport keeps its open streams,
            // so it keeps reconnecting one that dropped. Re-read, because the
            // group can change again inside the delay.
            val owner = groupOwnerAddress
            if (state == TransportState.RUNNING && !isGroupOwner && owner != null) {
                connectToGroupOwner(owner)
            }
        }, plan.delayMs)
    }

    /**
     * Ends every stream, reporting each announced one lost. Runs on the
     * transport thread and makes FFI calls, so a broadcast receiver posts it
     * rather than calling it inline (see [handleWifiP2pStateChanged]).
     */
    private fun closeAllConnections() {
        sockets.closeAll()
    }

    /**
     * An announced stream to [address] ended. If it was the one that held the
     * group owner's address when this client's own dial was refused, the
     * client dials its owner again. Transport thread.
     */
    private fun ownerStreamLost(address: String) {
        if (address != heldOwnerAddress) return
        heldOwnerAddress = null
        val owner = groupOwnerAddress
        if (state == TransportState.RUNNING && !isGroupOwner && owner != null) {
            connectToGroupOwner(owner)
        }
    }

    /**
     * The LAN carrier's Wi-Fi network came up ([addresses] its own) or went
     * (null). Going ends the LAN streams before the layer is reported, so
     * each announced peer is reported lost while the core still holds it.
     */
    private fun lanNetworkChanged(addresses: Set<InetAddress>?) {
        if (state != TransportState.RUNNING) return
        // A listener bound to that network names an address no page can
        // reach once it went or lost the address. One on this device's own
        // hotspot does not depend on it, and its own check ends it.
        closeWifiWebrtcDirectUnlessHeld(addresses)
        if (addresses == null) {
            lanAddresses = emptySet()
            sockets.closeCarrier(PeerStreamSockets.Carrier.LAN)
            lanUp = false
        } else {
            lanAddresses = addresses
            lanUp = true
        }
        reportLayer()
    }

    /**
     * Tells the core the stream layer is up while either carrier is or a
     * WebRTC Direct listener is open, once per edge ([PeerStreamLayer]).
     * Runs on the transport thread: it is an FFI call.
     */
    private fun reportLayer() = layer.reportEdge()

    // MARK: - WebRTC Direct (ADR 0039)

    // The listener a page dials, between openWebrtcDirect and its close.
    // Written under [webrtcLock]; read without it to compare an address.
    // Lock order: [webrtcLock], then the listener's own, then a stream's.
    // Never held across [TransportConfinement.runSync]: the transport thread
    // takes it to close the listener when the network goes.
    private val webrtcLock = Any()
    @Volatile private var webrtc: WebrtcDirectListener? = null
    // The hotspot interface [webrtc] is bound to, or null when it is bound
    // to the Wi-Fi network (or none is open). Written with [webrtc].
    private var webrtcHotspot: String? = null

    /**
     * Ends a hotspot listener once its interface is down or its address
     * gone, its streams reported lost once, as the Wi-Fi network going does
     * for a listener bound there. Runs on the transport thread every
     * [WEBRTC_HOTSPOT_CHECK_MS] while one is open, and stops itself when
     * none is.
     *
     * A check rather than a broadcast: no public broadcast says a tethering
     * interface went. `WIFI_AP_STATE_CHANGED` is a hidden constant, covers
     * the Wi-Fi hotspot only (not USB or Bluetooth tethering), and says
     * nothing when the address changes, which it does when the system picks
     * a new subnet on a restart. A socket bound to an address that went does
     * not fail its receive either, so without this the listener would stay
     * open on a code no page can reach until each stream's consent ran out.
     */
    private val webrtcHotspotCheck = object : Runnable {
        override fun run() {
            val (listener, name, ip) = synchronized(webrtcLock) {
                val listener = webrtc ?: return
                val name = webrtcHotspot ?: return
                val ip = listener.boundAddress ?: return
                Triple(listener, name, ip)
            }
            // Outside the lock: it reads the system's interfaces.
            if (WebrtcDirectAddress.holds(WebrtcDirectAddress.interfaceNamed(name), ip)) {
                // At most one pending: an open that posted its own meanwhile is replaced.
                transportHandler.removeCallbacks(this)
                transportHandler.postDelayed(this, WEBRTC_HOTSPOT_CHECK_MS)
                return
            }
            emitDiagnostic("info", "WebRTC Direct hotspot went: closing the listener", mapOf(
                "interface" to name,
            ))
            closeWebrtcDirect(listener, WebrtcDirectListener.CLOSED_HOTSPOT)
        }
    }

    /** The engine's `webrtc_direct_*` methods; [WebrtcDirectListener] serialises every call. */
    private val webrtcEngine = object : WebrtcDirectListener.Engine {
        override fun open(localIp: String, localPort: Int): WebrtcDirectListener.Code {
            val code = protocol.webrtcDirectOpen(localIp, localPort.toUShort())
            return WebrtcDirectListener.Code(code.fragment, code.host, code.port.toInt(), code.address)
        }

        override fun close() = protocol.webrtcDirectClose()

        override fun datagramReceived(sourceIp: String, sourcePort: Int, data: ByteArray) =
            protocol.webrtcDirectDatagramReceived(sourceIp, sourcePort.toUShort(), data.map { it.toUByte() })

        override fun nextDatagram(): WebrtcDirectListener.Datagram? =
            protocol.webrtcDirectNextDatagram()?.let { d ->
                WebrtcDirectListener.Datagram(
                    d.destinationIp, d.destinationPort.toInt(),
                    ByteArray(d.data.size) { i -> d.data[i].toByte() },
                )
            }

        override fun nextEvent(): WebrtcDirectListener.Event? {
            val event = protocol.webrtcDirectNextEvent() ?: return null
            val stream = event.stream.toLong()
            return when (event.kind) {
                WebrtcDirectEventKind.PROVED -> WebrtcDirectListener.Event.Proved(
                    stream, event.address ?: "", event.remoteIp ?: "", event.remotePort?.toInt() ?: 0,
                )
                WebrtcDirectEventKind.BODY -> WebrtcDirectListener.Event.Body(
                    stream, event.data?.let { data -> ByteArray(data.size) { i -> data[i].toByte() } } ?: ByteArray(0),
                )
                WebrtcDirectEventKind.CLOSED -> WebrtcDirectListener.Event.Closed(stream)
            }
        }

        override fun send(stream: Long, body: ByteArray) =
            protocol.webrtcDirectSend(stream.toULong(), body.map { it.toUByte() })

        override fun closeStream(stream: Long) = protocol.webrtcDirectCloseStream(stream.toULong())

        override fun tick(): Long? = protocol.webrtcDirectTick()?.toLong()
    }

    /** The listener's events into the one stream table, beside the TCP streams. */
    private val webrtcSink = object : WebrtcDirectListener.Sink {
        override fun proved(listener: WebrtcDirectListener, stream: Long, address: String, remoteIp: String) {
            sockets.dialProved(listener, stream, address, remoteIp, accepting = { state == TransportState.RUNNING })
        }

        override fun body(stream: Long, data: ByteArray) = sockets.dialBody(stream, data)

        override fun closed(stream: Long) = sockets.dialClosed(stream)
    }

    /**
     * Opens a WebRTC Direct listener (ADR 0039) on one private IPv4 address
     * of this device, and returns its dial code. A page that can reach that
     * address dials the code, and each dial that proves an address is a
     * peer stream in this transport's one table. A listener already open is
     * replaced once the new one is open, its streams reported lost and its
     * code dead: the socket, certificate and credentials are fresh on every
     * open. An open that throws leaves the listener already open as it was.
     *
     * The address is the Wi-Fi network's when this device is a client of
     * one, else that of the hotspot this device shares, so a laptop or phone
     * that joined it can dial with no other network at all
     * ([WebrtcDirectAddress] has the rule and why). On the Wi-Fi network the
     * socket is bound to that `Network`, as LAN dials are (ADR 0028), so
     * nothing it sends follows the default network onto cellular. A hotspot
     * is no `Network`, so there the socket is bound to the hotspot's address
     * alone, and its replies leave from that address and the coded port.
     * Either way it is bound to the one address the code names, never a
     * wildcard. The listener closes, its streams reported lost once, when
     * the Wi-Fi network goes or loses the address, or when the hotspot's
     * interface goes down or loses it ([webrtcHotspotCheck]). Each of those
     * closes, a socket failure and a stop are reported to [onClosed] once with its reason
     * ([WebrtcDirectListener.CLOSED_NETWORK] and the others); a close of the
     * application's own ([closeWebrtcDirect]) or by the next open is not.
     *
     * An open listener holds the stream layer up ([PeerStreamLayer]): on a
     * hotspot neither carrier may be up, and a link proved while the layer
     * is down is one the core cannot use, so no MLS session would form.
     *
     * Blocks for the open (a certificate is made), so never on the main
     * thread. Throws when the transport is not running, the device has no
     * private address on a Wi-Fi network or a hotspot of its own, or the
     * engine refuses (no identity yet, or a library built without
     * `webrtc-direct`). The code's fragment carries the ICE password: the
     * caller shows it, and nothing here logs it.
     */
    internal fun openWebrtcDirect(onClosed: (reason: String) -> Unit = {}): WebrtcDirectListener.Code {
        if (state != TransportState.RUNNING) {
            throw IllegalStateException("start the Wi-Fi Direct transport before opening a WebRTC Direct listener")
        }
        // Read on the transport thread, which owns the LAN carrier.
        val wifi = confinement.runSync { lan?.wifiNetwork() }
        val wifiAddresses = wifi?.second?.linkAddresses?.map { it.address }
        val choice = WebrtcDirectAddress.choose(wifiAddresses, WebrtcDirectAddress::interfaces, ::knownNetworks)
        // The layer is reported after the lock is let go (the transport
        // thread takes it) and before the code is returned: up, so a page
        // cannot dial a listener whose streams the core holds unusable; down
        // when this open closed the only thing holding it up and then failed,
        // after that listener's streams were reported lost.
        try {
            val listener = openWebrtcDirectListener(choice, wifi?.first, onClosed)
            confinement.runSync { confirmWebrtcDirectOpened(listener) }?.let { refusal ->
                throw IllegalStateException(refusal)
            }
            return listener.code ?: throw IllegalStateException("the WebRTC Direct listener closed while it opened")
        } finally {
            confinement.runSync { reportLayer() }
        }
    }

    /**
     * Why the code of [listener], which an open just published, must not be
     * returned, or null when it may. Transport thread.
     *
     * - **It is no longer the open listener.** A stop, a network loss, a
     *   lost socket or another open closed or replaced it after it was
     *   published, and a close with a reason has already told the
     *   application. Returning its code then would hand out a code after
     *   its close, with nothing to follow.
     * - **Its Wi-Fi network went while it opened.** The network is read
     *   before the open and the listener published after, so a loss in
     *   between reached [closeWifiWebrtcDirectUnlessHeld] while [webrtc] was
     *   still the one it replaced (or none). It is closed here as the
     *   application's own close, so the throw is the one signal.
     *
     * Both closes take [webrtcLock], as this does, so none can land between
     * the check and its answer.
     */
    private fun confirmWebrtcDirectOpened(listener: WebrtcDirectListener): String? {
        synchronized(webrtcLock) {
            if (webrtc !== listener || !listener.isOpen) {
                return "the WebRTC Direct listener closed while it opened"
            }
            if (webrtcHotspot != null) return null
            val addresses = lan?.wifiNetwork()?.second?.linkAddresses?.map { it.address }
            if (addresses != null && listener.boundAddress in addresses) return null
            closeWebrtcDirectLocked()
            return "the Wi-Fi network went while the WebRTC Direct listener opened"
        }
    }

    /** Replaces the listener with one bound to [choice], under [webrtcLock]; see [openWebrtcDirect]. */
    private fun openWebrtcDirectListener(
        choice: WebrtcDirectAddress.Choice,
        wifiNetwork: Network?,
        onClosed: (reason: String) -> Unit,
    ): WebrtcDirectListener {
        val ip = choice.ip
        synchronized(webrtcLock) {
            // Bound before the listener open now is touched, so a failure
            // here leaves it, and its code, as it was.
            val socket = DatagramSocket(null)
            try {
                if (choice is WebrtcDirectAddress.Choice.WifiClient) {
                    // Non-null: the choice was made from its addresses.
                    wifiNetwork?.bindSocket(socket)
                }
                socket.bind(InetSocketAddress(ip, 0))
            } catch (e: Exception) {
                socket.close()
                throw IllegalStateException("WebRTC Direct could not bind ${ip.hostAddress}: ${e.message ?: e.javaClass.simpleName}")
            }
            val listener = WebrtcDirectListener(webrtcEngine, webrtcSink, ::emitDiagnostic, onClosed) { lost ->
                // The socket went without a close of ours: its streams end
                // now rather than at their consent timeout.
                transportHandler.post { closeWebrtcDirect(lost, WebrtcDirectListener.CLOSED_SOCKET) }
            }
            // The engine replaces its listener only once the new one exists
            // (`webrtc_direct_open`), so a refused open leaves the one open
            // now, and its code, live. Its lock is held across the open, and
            // it stops entering the engine in that same hold, so its own
            // threads cannot reach the engine (the new listener, once it
            // swaps) as it swaps or after.
            val previous = webrtc
            if (previous != null) previous.replacedBy { listener.open(socket) } else listener.open(socket)
            // The engine closed the replaced listener: its socket and clock
            // stop here, and its streams end through the `Closed` events
            // the new one hands on, or below.
            webrtc = null
            webrtcHotspot = null
            transportHandler.removeCallbacks(webrtcHotspotCheck)
            if (state != TransportState.RUNNING) {
                // Stopped while the listener opened; the stop found the
                // replaced listener still in place, or none, so it is
                // reported here.
                listener.close()
                previous?.retire(WebrtcDirectListener.CLOSED_STOPPED)
                sockets.closeDials()
                throw IllegalStateException("the Wi-Fi Direct transport stopped while the listener opened")
            }
            if (previous != null) {
                previous.retire()
                sockets.closeDials()
            }
            webrtc = listener
            webrtcHotspot = (choice as? WebrtcDirectAddress.Choice.Hotspot)?.interfaceName
            if (webrtcHotspot != null) {
                transportHandler.removeCallbacks(webrtcHotspotCheck)
                transportHandler.postDelayed(webrtcHotspotCheck, WEBRTC_HOTSPOT_CHECK_MS)
            }
            return listener
        }
    }

    /**
     * Every `Network` the connectivity service knows (cellular, a VPN, the
     * Wi-Fi client, and from Android 15 a tethering downstream as a local
     * network), for [WebrtcDirectAddress.choose]. Empty when they cannot be
     * read, which leaves every interface with a private address a candidate;
     * the Wi-Fi client, the one such network a device on no Wi-Fi network
     * has, was ruled out first.
     */
    private fun knownNetworks(): List<WebrtcDirectAddress.KnownNetwork> = try {
        val connectivity = context.getSystemService(ConnectivityManager::class.java)
        // allNetworks is deprecated for a callback, which would report the
        // same networks a moment later; this is read once, at an open.
        @Suppress("DEPRECATION")
        val networks = connectivity?.allNetworks.orEmpty()
        networks.mapNotNull { network ->
            val name = connectivity?.getLinkProperties(network)?.interfaceName ?: return@mapNotNull null
            val local = Build.VERSION.SDK_INT >= 35 &&
                connectivity.getNetworkCapabilities(network)?.hasCapability(NET_CAPABILITY_LOCAL_NETWORK) == true
            WebrtcDirectAddress.KnownNetwork(name, local)
        }
    } catch (_: Exception) {
        emptyList()
    }

    /**
     * Closes the WebRTC Direct listener, if one is open. Every dialled stream
     * ends and each that held an address is reported lost once, and then,
     * when nothing else holds the stream layer up, the layer is reported
     * down ([PeerStreamLayer]); the code admits nothing again. False when
     * none was open. Blocks for the transport thread, so never on the main
     * thread.
     */
    fun closeWebrtcDirect(): Boolean = confinement.runSync {
        layer.afterEnding { synchronized(webrtcLock) { closeWebrtcDirectLocked() } }
    }

    /** [closeWebrtcDirect] for [reason], if [only] is still the listener. Transport thread. */
    private fun closeWebrtcDirect(only: WebrtcDirectListener, reason: String) {
        layer.afterEnding { synchronized(webrtcLock) { if (webrtc === only) closeWebrtcDirectLocked(reason) } }
    }

    /**
     * Closes a listener bound to the Wi-Fi network unless the network still
     * gives this device its address ([addresses] null: the network went). A
     * hotspot listener is left to [webrtcHotspotCheck]. Its caller,
     * [lanNetworkChanged], reports the layer after this and the LAN streams.
     */
    private fun closeWifiWebrtcDirectUnlessHeld(addresses: Set<InetAddress>?) {
        synchronized(webrtcLock) {
            val listener = webrtc ?: return
            if (webrtcHotspot != null) return
            if (addresses == null || listener.boundAddress !in addresses) {
                closeWebrtcDirectLocked(WebrtcDirectListener.CLOSED_NETWORK)
            }
        }
    }

    /**
     * Closes the listener, if one is open. [reason] is null for a close the
     * application asked for (its own, or an open replacing the listener),
     * and otherwise the token the listener reports to the application once.
     */
    private fun closeWebrtcDirectLocked(reason: String? = null): Boolean {
        val listener = webrtc ?: return false
        webrtc = null
        webrtcHotspot = null
        transportHandler.removeCallbacks(webrtcHotspotCheck)
        // The listener reports every proved stream closed, and each ends
        // through the table as it is; any it did not report end here.
        listener.close(reason)
        sockets.closeDials()
        return true
    }

    // MARK: - Message Handling (Event-Driven)

    /**
     * Called by the Rust transport callback when new outgoing messages are available.
     * This is the primary send path, replacing the 100ms polling loop.
     *
     * The pre-post check mirrors [NostrManager.onMessagesAvailable] and
     * [ReticulumManager.onMessagesAvailable], and earns its keep for a reason
     * specific to this manager: [drainAndSendMessages] already refuses while
     * paused, so without this every core callback during a background stay
     * still posts a runnable onto [transportHandler] just to return. That
     * looper is not this manager's alone — [startUnsafe] hands it to
     * `WifiP2pManager.initialize` and to `registerReceiver`, and a broadcast
     * that misses Android's dispatch budget is an ANR wherever the receiver
     * lives. Not posting at all is strictly better than posting a no-op.
     */
    fun onMessagesAvailable() {
        if (isPaused) return
        transportHandler.post {
            // A pass that spent its budget has already queued a continuation,
            // and that continuation drains whatever this callback is
            // announcing. Without the check, every callback arriving against a
            // deep queue starts its own self-reposting chain of
            // [MAX_DRAIN_BATCH] mutex acquisitions apiece — several budgets
            // running concurrently, which is precisely the looper starvation
            // the budget exists to prevent.
            if (drainContinuationQueued) return@post
            drainAndSendMessages()
        }
    }

    /**
     * Drains the Rust message queue and sends each message over WiFi Direct.
     * Called from onMessagesAvailable() and from the fallback polling timer.
     *
     * Bounded, and reposting rather than looping past the bound, because this
     * looper is not this manager's alone. [startUnsafe] hands it to
     * `WifiP2pManager.initialize` as the callback looper and to
     * `registerReceiver` as the broadcast scheduler, so every P2P framework
     * callback queues behind whatever the drain is doing — and a broadcast
     * that does not reach `onReceive` inside Android's dispatch budget is an
     * ANR wherever the receiver lives, main or not. `stop()` waits on this
     * thread without a bound too ([TransportConfinement.runSync]), so an
     * unbounded drain would put a teardown behind an arbitrary number of
     * mutex acquisitions.
     *
     * Each iteration takes the global protocol mutex once, so the bound is a
     * fairness budget rather than a correctness one: a queue deeper than
     * [MAX_DRAIN_BATCH] finishes on the next posted pass, after everything
     * else sharing this looper has had its turn.
     *
     * There is at most one such chain at a time — [drainContinuationQueued] is
     * what makes the budget mean anything, since N concurrent chains spend N
     * budgets between the framework callbacks they were meant to make room for.
     */
    private fun drainAndSendMessages() {
        // Reached the front of the queue, so whatever continuation was pending
        // is this one. Cleared here rather than at each exit so that every way
        // out leaves it false — the stopped-transport return, the drained
        // return, a throwing send — and only the one path that actually queues
        // a successor sets it again. A chain that ends because the transport
        // stopped must not leave the flag suppressing the callbacks that the
        // next start() delivers.
        drainContinuationQueued = false

        // `isPaused` alongside the state, because pause() does not change the
        // state and this is the *primary* send path — the timer it removes is
        // the 2s fallback. Checked here rather than in [onMessagesAvailable]
        // alone so it also catches the self-posted continuation, which no
        // removeCallbacks can reach. Clearing the flag above first is what
        // keeps a pause from wedging the callback path: the pass exits with
        // drainContinuationQueued false, so resume()'s drain is not suppressed.
        if (isPaused || state != TransportState.RUNNING || sockets.isEmpty()) return

        try {
            var sent = 0
            while (sent < MAX_DRAIN_BATCH) {
                val message = protocol.wifiDirectGetNextMessage() ?: return
                sendMessage(message.recipientId, message.data.map { it.toByte() }.toByteArray())
                sent++
            }
            // Budget spent with the queue still non-empty: yield the looper and
            // come back, rather than starving the callbacks that share it.
            drainContinuationQueued = true
            transportHandler.post { drainAndSendMessages() }
        } catch (e: Exception) {
            emitDiagnostic("error", "Error in drainAndSendMessages", mapOf(
                "error" to (e.message ?: "unknown")
            ))
        }
    }

    private fun pollAndSendMessages() {
        drainFastLinkDirectives()
        if (state != TransportState.RUNNING || sockets.isEmpty()) return

        try {
            val message = protocol.wifiDirectGetNextMessage()
            if (message != null) {
                sendMessage(message.recipientId, message.data.map { it.toByte() }.toByteArray())
            }
        } catch (e: Exception) {
            emitDiagnostic("error", "Error polling messages", mapOf(
                "error" to (e.message ?: "unknown")
            ))
        }
    }

    /** Queues one body on the stream that proved [recipientId]; see [PeerStreamSockets.send]. */
    private fun sendMessage(recipientId: String, data: ByteArray) {
        val reason = when (sockets.send(recipientId, data)) {
            PeerStreamSockets.SendResult.QUEUED -> return
            PeerStreamSockets.SendResult.NO_STREAM -> "no stream holds the recipient"
            PeerStreamSockets.SendResult.OUT_OF_BOUNDS -> "outside the frame bounds"
            PeerStreamSockets.SendResult.QUEUE_FULL -> "the peer is stalled and its queue is full"
        }
        emitDiagnostic("warning", "Wi-Fi Direct body dropped: $reason", mapOf(
            "to" to recipientId,
            "size" to data.size
        ))
    }

    // MARK: - Utility

    private fun reasonToString(reason: Int): String {
        return when (reason) {
            WifiP2pManager.P2P_UNSUPPORTED -> "P2P_UNSUPPORTED"
            WifiP2pManager.BUSY -> "BUSY"
            WifiP2pManager.ERROR -> "ERROR"
            WifiP2pManager.NO_SERVICE_REQUESTS -> "NO_SERVICE_REQUESTS"
            else -> "UNKNOWN ($reason)"
        }
    }

    private fun updateState(newState: TransportState) {
        state = newState
        listener?.onTransportStateChanged(this, newState)
    }

    private fun emitDiagnostic(level: String, message: String, context: Map<String, Any?> = emptyMap()) {
        diagnosticEmitter?.invoke(level, message, context)
        listener?.onTransportDiagnostic(this, level, message, context)
    }
}

/**
 * When a group client dials its owner again after its stream ended, and after
 * how long. Pure, so [GroupOwnerRedialTest] pins it without a group.
 *
 * CONNECTION_CHANGED fires only when the group changes, so without a redial a
 * client whose stream dropped (the owner's app restarted, a write deadline
 * fired) stays unreachable for as long as the group lasts. The delay doubles
 * after an attempt toward the same owner that proved no peer, so an owner
 * that refuses us is not dialled in a loop. It starts over after an attempt
 * that proved one, and for an owner other than the one that ended: a group
 * switch is a new owner, not a retry.
 */
internal object GroupOwnerRedial {
    data class Plan(val owner: String, val delayMs: Long, val nextDelayMs: Long)

    /**
     * Dials in a row at the ladder's ceiling, each proving nothing, after
     * which a client leaves a group under the application's name. The group
     * can outlive the process that owned it, so an owner whose application died
     * holds its clients in a group that carries nothing, and a client in a
     * group never runs formation again. Three at the ceiling is about three
     * minutes past the ladder's climb.
     */
    const val LEAVE_AFTER_UNPROVED_AT_CEILING = 3

    /**
     * The count of unproved dials at the ceiling after one more dial ended.
     * A proved stream or a different owner starts it over; a dial below the
     * ceiling leaves it alone, so an owner restarting its application is not
     * mistaken for a dead one.
     */
    fun unprovedAtCeilingAfter(
        count: Int,
        proved: Boolean,
        sameOwner: Boolean,
        currentDelayMs: Long,
        maxDelayMs: Long,
    ): Int = when {
        proved || !sameOwner -> 0
        currentDelayMs >= maxDelayMs -> count + 1
        else -> count
    }

    /**
     * Whether a client leaves its group. Only a group under the application's
     * name: one paired in the system settings is the user's, not ours.
     */
    fun shouldLeave(unprovedAtCeiling: Int, applicationGroup: Boolean): Boolean =
        applicationGroup && unprovedAtCeiling >= LEAVE_AFTER_UNPROVED_AT_CEILING

    /**
     * The next dial toward the owner, or null for none. [carried] is
     * whether the stream that ended carried the owner
     * ([PeerStreamSockets.Ran.carried]), which starts the ladder over; a
     * proof alone does not, since a stream the owner refused proves it too. [held] is whether another
     * stream holds the owner's address now: then nothing is redialed.
     */
    fun next(
        ended: String,
        carried: Boolean,
        held: Boolean,
        running: Boolean,
        isGroupOwner: Boolean,
        owner: String?,
        currentDelayMs: Long,
        initialDelayMs: Long,
        maxDelayMs: Long,
    ): Plan? {
        if (!running || isGroupOwner || owner == null || held) return null
        val delay = if (carried || owner != ended) initialDelayMs else currentDelayMs
        return Plan(owner, delay, minOf(delay * 2, maxDelayMs))
    }
}

/**
 * When the formation progress diagnostic is reported. Pure, so
 * [WifiDirectFormationProgressTest] pins it without a device.
 *
 * An attempt starts on the first tick that is live (the manager decides what
 * live means) and ends on the first that is not, so its elapsed time is never
 * counted from a group that was up for an hour. It is reported at each of
 * [REPORT_AT_MS] and then never again: measured formation took up to about
 * four minutes, and past that a report saying "usually not a hang" would be
 * noise on every diagnostic listener, production included.
 */
internal object WifiDirectFormationProgress {
    data class State(val startedAtMs: Long?, val reported: Int)
    /** [number] is how many of [REPORT_AT_MS] the attempt has passed, 1 to 3. */
    data class Report(val elapsedMs: Long, val number: Int)

    val IDLE = State(startedAtMs = null, reported = 0)
    val REPORT_AT_MS = longArrayOf(60_000L, 120_000L, 240_000L)

    fun step(state: State, live: Boolean, nowMs: Long): Pair<State, Report?> {
        if (!live) return IDLE to null
        val startedAt = state.startedAtMs ?: return State(nowMs, 0) to null
        val elapsed = nowMs - startedAt
        // The marks passed so far, so a late tick (a stalled handler) reports
        // once however many marks it crossed, not once per mark in a burst.
        val passed = REPORT_AT_MS.count { elapsed >= it }
        if (passed <= state.reported) return state to null
        return State(startedAt, passed) to Report(elapsed, passed)
    }
}

/**
 * The Wi-Fi Direct group a fast link names (ADR 0038), or null where Android
 * cannot make one: below Android 10, or for a name or passphrase it refuses.
 * `WifiP2pConfig.Builder` throws for a name that does not start `DIRECT-` and
 * two characters, and for other names and passphrases it will not take. The
 * engine refuses an offer without the prefix, but the builder's rules are
 * Android's and may be stricter than the engine's, so nothing reaches it
 * unguarded: on the transport looper the throw is a crash.
 */
internal object FastLinkGroupConfig {
    fun build(ssid: String, passphrase: String): WifiP2pConfig? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return null
        return try {
            WifiP2pConfig.Builder()
                .setNetworkName(ssid)
                .setPassphrase(passphrase)
                .enablePersistentMode(false)
                .build()
        } catch (e: IllegalArgumentException) {
            null
        }
    }
}

/**
 * `wifiDirect.fastLink`: how far this application takes part in fast links
 * (ADR 0038). [ANY] hosts for a peer's request and joins an offer it did not
 * ask for; [REQUESTED_ONLY] takes part only in links it asked for, and
 * answers the peer's initiative `declined`; [OFF] declares no role.
 */
enum class FastLinkMode {
    OFF, REQUESTED_ONLY, ANY;

    companion object {
        /**
         * The mode a config value names, or [current] when it names none: an
         * enable that does not mention `fastLink` keeps the setting, as
         * `autoAccept` does. An unknown value is [OFF], so a typo never
         * widens what the application allowed.
         */
        fun parse(value: String?, current: FastLinkMode): FastLinkMode = when (value) {
            null -> current
            "any" -> ANY
            "requestedOnly" -> REQUESTED_ONLY
            else -> OFF
        }
    }
}
