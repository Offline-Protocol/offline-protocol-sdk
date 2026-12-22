package com.offlineprotocol

import android.content.Context
import android.os.Build
import android.util.Log
import com.offlineprotocol.ble.BleTransportFacade
import org.json.JSONArray
import org.json.JSONObject
import uniffi.offline_protocol.*
import java.net.URI

/**
 * Non-React host for the Offline Protocol engine: shared by React Native and Flutter.
 *
 * Holds the protocol handle, transport managers, mesh services, data store, and the
 * background process scheduler. Wrapper layers supply event and diagnostic callbacks.
 */
class ProtocolEngineHost(
    private val logTag: String,
    /**
     * Development-only ordering hints ([IntegratorLifecycleHints]), delivered
     * through [onDiagnostic] at level `warning`. Off unless the host asks:
     * a library's own `BuildConfig.DEBUG` is false in every published build,
     * so only the application knows whether it is a debug build. The Flutter
     * plugin passes the application's `FLAG_DEBUGGABLE`; React Native passes
     * false, because its TypeScript layer gives the same hints.
     */
    integratorLifecycleWarnings: Boolean = false,
    // Last, so a trailing lambda still binds to it.
    private val onDiagnostic: (level: String, message: String, context: Map<String, Any?>) -> Unit,
) {
    @Volatile
    var protocol: OfflineProtocol? = null
    var meshServices: MeshServices? = null
    var dataStore: DataStore? = null
    var bleTransport: BleTransportFacade? = null
    var internetManager: InternetManager? = null
    @Volatile
    var wifiDirectManager: WifiDirectManager? = null
    var reticulumManager: ReticulumManager? = null
    var nostrManager: NostrManager? = null
    var currentConfig: ProtocolConfig? = null

    // `transports.ble.advertiseNodeHash`, off by default: whether the
    // facade puts this device's node hash in its scan response (R29). Kept
    // from create so a facade `enableTransport` builds on demand advertises
    // the same way as the one create builds.
    @Volatile
    var bleAdvertiseNodeHash = false

    companion object {
        /**
         * Whether the application has hidden this device from nearby scanners
         * ([setBleVisibility]). Kept here, not only on the facade, so a facade
         * built later (`enableTransport`, a restart) starts in the same mode:
         * a phone that was told to hide must not come back on air because its
         * Bluetooth manager was rebuilt.
         *
         * Process-wide because a React Native reload builds a new module, and
         * with it a new host, in the same process: held per host, a reload
         * would silently put a hidden phone back on air.
         */
        @Volatile
        internal var bleHidden = false
    }

    /**
     * `everyone` (the default) advertises; `hidden` does not, while still
     * scanning and dialling. Anything else is refused, so a typo is an error
     * and not a phone left visible.
     */
    fun setBleVisibility(visibility: String) {
        val hidden = bleVisibilityIsHidden(visibility)
        bleHidden = hidden
        bleTransport?.setHidden(hidden)
        onDiagnostic("info", "BLE visibility set", mapOf("visibility" to visibility))
    }

    // `androidNotification`: the app's wording for the keep-alive
    // notification, or null for the SDK's. Kept from create because the host
    // starts the keep-alive at start(), which takes no config of its own.
    @Volatile
    var meshNotification: MeshNotificationConfig? = null

    val backgroundProcessor = ProtocolBackgroundProcessor(
        protocolProvider = { protocol },
        onDiagnostic = onDiagnostic,
        logTag = logTag,
    )

    private val lifecycleHints = IntegratorLifecycleHints(integratorLifecycleWarnings) { message ->
        onDiagnostic("warning", message, emptyMap())
    }

    private fun encryptionEnabledForHints(): Boolean =
        currentConfig?.encryptionEnabled ?: true

    private fun engineRunning(): Boolean = protocol?.getState() == ProtocolState.RUNNING

    private fun warnLifecycleNeedsEngine(context: String) {
        if (!lifecycleHints.enabled || protocol == null) return
        lifecycleHints.callBeforeEngineStart(context, engineRunning())
    }

    private fun warnLifecycleSendMls(context: String) {
        if (!lifecycleHints.enabled) return
        val proto = protocol ?: return
        lifecycleHints.sendWithoutMls(
            context,
            encryptionEnabledForHints(),
            proto.isMlsInitialized(),
            proto.getState() == ProtocolState.RUNNING,
        )
    }

    data class InternetTransportEventHandlers(
        val serverMessageEmitter: (String) -> Unit,
        val connectionStatusEmitter: (Boolean, Boolean) -> Unit,
        val supersededEmitter: (String?) -> Unit,
    )

    fun create(
        context: Context,
        configJson: String,
        eventCallback: EventCallback,
        internetHandlers: InternetTransportEventHandlers?,
    ): ProtocolConfig {
        val parsed = ProtocolConfigParser.parse(configJson)
        val config = parsed.coreConfig
        // Read before anything is built, so a bad value fails the create and a
        // device configured hidden is never on air first. An absent key
        // leaves the mode as it is: a device hidden by `setBleVisibility`
        // stays hidden when the engine is created again, because staying
        // hidden is the safe way to be wrong.
        val bleJson = parsed.rawJson.optJSONObject("transports")?.optJSONObject("ble")
        if (bleJson != null && bleJson.has("visibility")) {
            bleHidden = bleVisibilityIsHidden(bleJson.optString("visibility"))
        }
        val proto = OfflineProtocol(config)
        currentConfig = config
        bleAdvertiseNodeHash = parsed.rawJson.optJSONObject("transports")
            ?.optJSONObject("ble")?.optBoolean("advertiseNodeHash", false) ?: false
        meshNotification = MeshNotificationConfig.fromConfig(parsed.rawJson)
        onDiagnostic(
            "info",
            "Protocol core created",
            mapOf(
                "appLabel" to config.appLabel,
                "userId" to config.profile,
                "bleEnabled" to config.bleEnabled,
                "wifiDirectEnabled" to config.wifiDirectEnabled,
                "internetEnabled" to config.internetEnabled,
                "reticulumEnabled" to config.reticulumEnabled,
            ),
        )
        proto.setEventCallback(eventCallback)
        InitialRuntimeConfigApplier.apply(proto, parsed.rawJson) { level, message, ctx ->
            onDiagnostic(level, message, ctx ?: emptyMap())
        }
        protocol = proto
        meshServices = MeshServices(proto)
        dataStore = DataStore(proto)
        if (config.bleEnabled) {
            bleTransport = BleTransportFacade(
                context,
                proto,
                config.profile,
                config.appLabel,
                advertiseNodeHash = bleAdvertiseNodeHash,
                onDiagnostic,
                hidden = bleHidden,
            ).also { manager ->
                manager.listener = transportListener(manager)
            }
            Log.i(logTag, "BLE Manager initialized for user: ${config.profile}")
            onDiagnostic("info", "BLE manager initialized", mapOf("userId" to config.profile))
        } else {
            onDiagnostic("warning", "BLE disabled in configuration", mapOf("userId" to config.profile))
        }
        if (config.internetEnabled) {
            internetManager = InternetManager(context, proto, config.profile, config.appLabel, onDiagnostic)
                .also { manager ->
                    internetHandlers?.let { handlers ->
                        manager.serverMessageEmitter = handlers.serverMessageEmitter
                        manager.connectionStatusEmitter = handlers.connectionStatusEmitter
                        manager.supersededEmitter = handlers.supersededEmitter
                    }
                    manager.listener = transportListener(manager)
                }
            Log.i(logTag, "Internet Manager initialized for user: ${config.profile}")
            onDiagnostic("info", "Internet manager initialized", mapOf("userId" to config.profile))
        } else {
            onDiagnostic("info", "Internet disabled in configuration", mapOf("userId" to config.profile))
        }
        if (config.reticulumEnabled) {
            reticulumManager = createReticulumManager(context, proto, config.profile)
            Log.i(logTag, "Reticulum Manager initialized for user: ${config.profile}")
            onDiagnostic("info", "Reticulum manager initialized", mapOf("userId" to config.profile))
        } else {
            onDiagnostic("info", "Reticulum disabled in configuration", mapOf("userId" to config.profile))
        }
        if (config.nostrEnabled) {
            nostrManager = createNostrManager(context, proto)
            Log.i(logTag, "Nostr Manager initialized for user: ${config.profile}")
            onDiagnostic("info", "Nostr manager initialized", mapOf("userId" to config.profile))
        } else {
            onDiagnostic("info", "Nostr disabled in configuration", mapOf("userId" to config.profile))
        }
        wireTransportCallbacks(proto)
        backgroundProcessor.startProcessScheduler()
        onDiagnostic("info", "Protocol process scheduler started", emptyMap())
        return config
    }

    @Synchronized
    fun stopTransportsAndProtocol(onStopForegroundService: () -> Unit) {
        val teardown = TeardownSequence()
        teardown.step("process scheduler") { backgroundProcessor.stopProcessScheduler() }
        teardown.step("BLE manager") {
            bleTransport?.stop()
            Log.i(logTag, "BLE Manager stopped")
            onDiagnostic("info", "BLE manager stopped", emptyMap())
        }
        teardown.step("Internet manager") {
            internetManager?.stop()
            Log.i(logTag, "Internet Manager stopped")
            onDiagnostic("info", "Internet manager stopped", emptyMap())
        }
        teardown.step("WiFi Direct manager") {
            wifiDirectManager?.stop()
            Log.i(logTag, "WiFi Direct Manager stopped")
            onDiagnostic("info", "WiFi Direct manager stopped", emptyMap())
        }
        teardown.step("Reticulum manager") {
            reticulumManager?.stop()
            Log.i(logTag, "Reticulum Manager stopped")
            onDiagnostic("info", "Reticulum manager stopped", emptyMap())
        }
        teardown.step("Nostr manager") {
            nostrManager?.stop()
            Log.i(logTag, "Nostr Manager stopped")
            onDiagnostic("info", "Nostr manager stopped", emptyMap())
        }
        teardown.step("mesh foreground service") { onStopForegroundService() }
        teardown.step("protocol core") {
            protocol?.stop()
            onDiagnostic("info", "Protocol stopped", emptyMap())
        }
        for (failure in teardown.failures) {
            Log.e(logTag, "Teardown step failed: ${failure.step}", failure.cause)
            onDiagnostic(
                "error",
                "Teardown step failed",
                mapOf(
                    "step" to failure.step,
                    "message" to (failure.cause.message ?: "unknown"),
                    "exception" to failure.cause.javaClass.simpleName,
                ),
            )
        }
        teardown.firstFailureOrNull()?.let { throw it }
    }

    fun releaseHandlesAfterStop() {
        bleTransport = null
        internetManager = null
        wifiDirectManager = null
        reticulumManager = null
        nostrManager = null
        val store = dataStore
        dataStore = null
        try {
            store?.destroy()
        } catch (e: Exception) {
            Log.w(logTag, "Releasing the data store handle failed", e)
        }
        val handle = protocol
        protocol = null
        // Before the handle goes: the engine's last writes (the Lamport clock,
        // the dedup set, unflushed edits) otherwise happen when the native
        // object is freed, which waits for every call still in flight on
        // another thread and came up to a second after destroy() resolved.
        // An application that wiped in between found a record written back
        // into the account directory. After this, nothing reaches storage.
        try {
            handle?.closeStores()
        } catch (e: Exception) {
            Log.w(logTag, "Closing the stores failed; a late write is possible", e)
        }
        try {
            handle?.destroy()
        } catch (e: Exception) {
            Log.w(logTag, "Releasing the protocol handle failed", e)
        }
        meshServices = null
        currentConfig = null
        meshNotification = null
        bleAdvertiseNodeHash = false
        lifecycleHints.reset()
    }

    fun startProtocolCore() {
        if (lifecycleHints.enabled) {
            protocol?.let { lifecycleHints.startWithoutMls(encryptionEnabledForHints(), it.isMlsInitialized()) }
        }
        requireProtocol().start()
        onDiagnostic("info", "Protocol core started", emptyMap())
    }

    fun startBleTransportIfPresent() {
        bleTransport?.start()
    }

    fun pause() {
        backgroundProcessor.stopProcessScheduler()
        val teardown = TeardownSequence()
        teardown.step("BLE manager") { bleTransport?.pause() }
        teardown.step("Internet manager") { internetManager?.pause() }
        teardown.step("WiFi Direct manager") { wifiDirectManager?.pause() }
        teardown.step("Reticulum manager") { reticulumManager?.pause() }
        teardown.step("Nostr manager") { nostrManager?.pause() }
        teardown.step("protocol") { protocol?.pause() }
        teardown.firstFailureOrNull()?.let { throw it }
    }

    fun resume() {
        val teardown = TeardownSequence()
        teardown.step("protocol") { protocol?.resume() }
        teardown.step("BLE manager") { bleTransport?.resume() }
        teardown.step("Internet manager") { internetManager?.resume() }
        teardown.step("WiFi Direct manager") { wifiDirectManager?.resume() }
        teardown.step("Reticulum manager") { reticulumManager?.resume() }
        teardown.step("Nostr manager") { nostrManager?.resume() }
        teardown.step("process scheduler") {
            if (protocol?.getState() == ProtocolState.RUNNING) {
                backgroundProcessor.startProcessScheduler()
            }
        }
        teardown.firstFailureOrNull()?.let { throw it }
    }

    fun enableTransport(
        context: Context,
        type: String,
        config: JSONObject?,
        internetHandlers: InternetTransportEventHandlers?,
        onInternetTransportEnabled: (() -> Unit)? = null,
    ) {
        warnLifecycleNeedsEngine("enableTransport($type)")
        val proto = requireProtocol()
        when (type.lowercase()) {
            "internet" -> {
                if (internetManager == null) {
                    val coreConfig = currentConfig
                        ?: throw IllegalStateException("Cannot enable Internet transport before initialize(config)")
                    internetManager = InternetManager(context, proto, coreConfig.profile, coreConfig.appLabel, onDiagnostic)
                        .also { manager ->
                            internetHandlers?.let { handlers ->
                                manager.serverMessageEmitter = handlers.serverMessageEmitter
                                manager.connectionStatusEmitter = handlers.connectionStatusEmitter
                                manager.supersededEmitter = handlers.supersededEmitter
                            }
                        }
                    onDiagnostic("info", "Internet manager created on demand", emptyMap())
                }
                val manager = internetManager ?: throw IllegalStateException("Failed to create Internet manager")
                if (stopsBeforeEnable(manager.state)) {
                    manager.stop()
                }
                val json = config ?: JSONObject()
                InternetTransportBootstrap.configureAndStart(manager, json)
                onInternetTransportEnabled?.invoke()
                onDiagnostic("info", "Internet transport enabled", emptyMap())
            }
            "wifidirect", "wifi_direct" -> {
                if (wifiDirectManager == null) {
                    wifiDirectManager = WifiDirectManager(
                        context,
                        proto,
                        currentConfig?.profile ?: "unknown",
                        appId = currentConfig?.appLabel ?: "",
                        onDiagnostic,
                    )
                    onDiagnostic("info", "WiFi Direct manager created on demand", emptyMap())
                }
                val manager = wifiDirectManager ?: throw IllegalStateException("Failed to create WiFi Direct manager")
                val autoAccept = config?.let { json ->
                    if (json.has("autoAccept") && !json.isNull("autoAccept")) json.getBoolean("autoAccept") else null
                }
                if (stopsBeforeEnable(manager.state)) {
                    manager.stop()
                }
                manager.formGroups = WifiDirectGroupFormation.formGroupsAfterEnable(manager.formGroups, autoAccept)
                manager.fastLinkMode = FastLinkMode.parse(
                    config?.let { json -> if (json.has("fastLink") && !json.isNull("fastLink")) json.getString("fastLink") else null },
                    manager.fastLinkMode,
                )
                wireTransportCallbacks(proto)
                manager.start()
                onDiagnostic("info", "WiFi Direct transport enabled", emptyMap())
            }
            "ble" -> {
                if (bleTransport == null) {
                    bleTransport = BleTransportFacade(
                        context,
                        proto,
                        currentConfig?.profile ?: "unknown",
                        currentConfig?.appLabel ?: "",
                        advertiseNodeHash = bleAdvertiseNodeHash,
                        onDiagnostic,
                        hidden = bleHidden,
                    )
                    onDiagnostic("info", "BLE manager created on demand", emptyMap())
                }
                val manager = bleTransport ?: throw IllegalStateException("Failed to create BLE manager")
                wireTransportCallbacks(proto)
                if (manager.state != TransportState.RUNNING) {
                    manager.start()
                    onDiagnostic("info", "BLE transport enabled", emptyMap())
                }
            }
            "reticulum" -> {
                if (reticulumManager == null) {
                    reticulumManager = createReticulumManager(context, proto, currentConfig?.profile ?: "unknown")
                    onDiagnostic("info", "Reticulum manager created on demand", emptyMap())
                }
                val manager = reticulumManager ?: throw IllegalStateException("Failed to create Reticulum manager")
                if (stopsBeforeEnable(manager.state)) {
                    manager.stop()
                }
                configureAndStartReticulum(manager, config)
            }
            "nostr" -> {
                if (nostrManager == null) {
                    nostrManager = createNostrManager(context, proto)
                    onDiagnostic("info", "Nostr manager created on demand", emptyMap())
                }
                val manager = nostrManager ?: throw IllegalStateException("Failed to create Nostr manager")
                if (stopsBeforeEnable(manager.state)) {
                    manager.stop()
                }
                configureAndStartNostr(manager, config)
                wireTransportCallbacks(proto)
                onDiagnostic("info", "Nostr transport enabled", emptyMap())
            }
            else -> throw IllegalArgumentException("Unsupported transport type: $type")
        }
    }

    fun enableTransport(context: Context, type: String, configJson: String?) {
        val json = configJson?.let { JSONObject(it) }
        enableTransport(context, type, json, internetHandlers = null)
    }

    fun wireTransportCallbacks(proto: OfflineProtocol) {
        bleTransport?.let { manager ->
            try {
                proto.setBleTransportCallback(object : BleTransportCallback {
                    override fun onFragmentsAvailable() {
                        manager.onFragmentsAvailable()
                    }
                })
                Log.i(logTag, "BLE transport callback registered")
                onDiagnostic("info", "BLE transport callback wired", emptyMap())
            } catch (e: Throwable) {
                Log.w(logTag, "BLE transport callback not available", e)
                onDiagnostic("warning", "BLE callback wiring skipped (regenerate UniFFI bindings)", emptyMap())
            }
        }
        if (currentConfig?.wifiDirectEnabled == true) {
            try {
                proto.setWifiDirectTransportCallback(object : uniffi.offline_protocol.WifiDirectTransportCallback {
                    override fun onMessagesAvailable() {
                        wifiDirectManager?.onMessagesAvailable()
                        // The same wake carries fast-link directives (ADR 0038).
                        wifiDirectManager?.onFastLinkWake()
                    }
                })
                onDiagnostic("info", "WiFi Direct transport callback registered", emptyMap())
            } catch (e: Throwable) {
                Log.w(logTag, "WiFi Direct transport callback not available", e)
                onDiagnostic("warning", "WiFi Direct callback wiring skipped (regenerate UniFFI bindings)", emptyMap())
            }
        }
        reticulumManager?.let { manager ->
            try {
                proto.setReticulumTransportCallback(object : ReticulumTransportCallback {
                    override fun onMessagesAvailable() {
                        manager.onMessagesAvailable()
                    }
                })
                onDiagnostic("info", "Reticulum transport callback wired", emptyMap())
            } catch (e: Throwable) {
                Log.w(logTag, "Reticulum transport callback not available", e)
                onDiagnostic("warning", "Reticulum callback wiring skipped (regenerate UniFFI bindings)", emptyMap())
            }
        }
        nostrManager?.let { manager ->
            try {
                proto.setNostrTransportCallback(object : NostrTransportCallback {
                    override fun onMessagesAvailable() {
                        manager.onMessagesAvailable()
                    }
                })
                onDiagnostic("info", "Nostr transport callback wired", emptyMap())
            } catch (e: Throwable) {
                Log.w(logTag, "Nostr transport callback not available", e)
                onDiagnostic("warning", "Nostr callback wiring skipped (regenerate UniFFI bindings)", emptyMap())
            }
        }
    }

    // --- Telemetry ---

    fun enableTelemetry(config: Map<String, Any?>?, initialAppState: AppState) {
        requireProtocol().enableTelemetry(parseTelemetryConfig(config), initialAppState)
    }

    fun disableTelemetry() {
        requireProtocol().disableTelemetry()
    }

    fun flushTelemetry() {
        protocol?.flushTelemetry()
    }

    fun telemetryStats(): TelemetryStats? = protocol?.telemetryStats()

    fun endTelemetrySession() {
        protocol?.endTelemetrySession()
    }

    fun setTelemetryEnabled(enabled: Boolean) {
        protocol?.setTelemetryEnabled(enabled)
    }

    fun telemetryInstallId(): String? = requireProtocol().telemetryInstallId()

    fun parseTelemetryConfig(map: Map<String, Any?>?): TelemetryConfig {
        val m = map ?: emptyMap()
        val verbosity = (m["mlsVerbosity"] as? String)?.let { raw ->
            when (raw.lowercase()) {
                "off" -> MlsVerbosity.OFF
                "diagnostic" -> MlsVerbosity.DIAGNOSTIC
                "lifecycle" -> MlsVerbosity.LIFECYCLE
                else -> {
                    Log.w(
                        logTag,
                        "telemetry: unknown mlsVerbosity '$raw' — expected 'off', 'lifecycle', or 'diagnostic'.",
                    )
                    null
                }
            }
        }
        return TelemetryConfig(
            apiKey = m["apiKey"] as? String ?: "",
            appId = m["appId"] as? String ?: "",
            os = TelemetryOs.ANDROID,
            osMajor = Build.VERSION.SDK_INT.toUShort(),
            appVersion = m["appVersion"] as? String,
            debug = m["debug"] as? Boolean,
            flushIntervalMs = optionalNonNegativeLong(m["flushIntervalMs"])?.toULong(),
            maxBatchBytes = optionalNonNegativeLong(m["maxBatchBytes"])?.toULong(),
            maxBufferedRecords = optionalNonNegativeLong(m["maxBufferedRecords"])
                ?.coerceAtMost(UInt.MAX_VALUE.toLong())
                ?.toUInt(),
            includeDeviceId = m["includeDeviceId"] as? Boolean,
            scrubIds = m["scrubIds"] as? Boolean,
            mlsVerbosity = verbosity,
            metricsCadenceMs = optionalNonNegativeLong(m["metricsCadenceMs"])?.toULong(),
            routingDiagnostic = m["routingDiagnostic"] as? Boolean,
            mlsSamplingBypass = m["mlsSamplingBypass"] as? Boolean,
        )
    }

    fun telemetryStatsMap(stats: TelemetryStats): Map<String, Any?> = mapOf(
        "buffered" to stats.buffered.toLong().toDouble(),
        "sentEvents" to stats.sentEvents.toLong().toDouble(),
        "acceptedEvents" to stats.acceptedEvents.toLong().toDouble(),
        "dropped" to stats.dropped.toLong().toDouble(),
        "sessionId" to stats.sessionId,
        "lastError" to stats.lastError,
        "lastFlushAtMs" to stats.lastFlushAtMs?.toDouble(),
    )

    // --- Messaging ---

    fun sendMessage(recipient: String, content: String, priority: Int, replyToMsg: String?): String {
        warnLifecycleNeedsEngine("sendMessage")
        warnLifecycleSendMls("sendMessage")
        val msgPriority = messagePriorityFromInt(priority)
        return requireProtocol().sendMessage(recipient, content, msgPriority, replyToMsg)
    }

    fun sendMessageRich(recipient: String, content: String, options: SendMessageOptions): String {
        warnLifecycleNeedsEngine("sendMessageRich")
        warnLifecycleSendMls("sendMessageRich")
        return requireProtocol().sendMessageRich(recipient, content, options)
    }

    fun receiveMessage(): String? = protocol?.receiveMessage()

    // --- Data store ---

    private fun requireDataStore(): DataStore =
        dataStore ?: throw IllegalStateException("DataStore not initialized")

    /**
     * Runs [block] on the data store. When the engine refuses it for want of
     * storage, a debug host also gets the ordering hint: reacting to the
     * refusal is what keeps the hint off every valid order.
     */
    private inline fun <T> withDataStore(context: String, block: (DataStore) -> T): T {
        val store = requireDataStore()
        try {
            return block(store)
        } catch (e: ProtocolException.DataStorageUnavailable) {
            lifecycleHints.dataStorageUnavailable(context)
            throw e
        }
    }

    fun dataCreateDoc(spaceId: String, docId: String) = withDataStore("dataCreateDoc") { it.createDoc(spaceId, docId) }
    fun dataDeleteDoc(spaceId: String, docId: String) = withDataStore("dataDeleteDoc") { it.deleteDoc(spaceId, docId) }
    fun dataRemoveDoc(spaceId: String, docId: String) = withDataStore("dataRemoveDoc") { it.removeDoc(spaceId, docId) }
    fun dataRemoveSpace(spaceId: String) = withDataStore("dataRemoveSpace") { it.removeSpace(spaceId) }
    fun dataFetchAttachmentFrom(spaceId: String, peerId: String, hash: String) =
        withDataStore("dataFetchAttachmentFrom") { it.fetchAttachmentFrom(spaceId, peerId, hash) }

    fun dataSetInterest(spaceId: String, patterns: List<String>) {
        withDataStore("dataSetInterest") { it.setInterest(spaceId, patterns) }
        if (lifecycleHints.enabled) lifecycleHints.interestApplied(spaceId, patterns, engineRunning())
    }

    fun dataListDocs(spaceId: String): String = JSONArray(withDataStore("dataListDocs") { it.listDocs(spaceId) }).toString()
    fun dataListSpaces(): String = JSONArray(withDataStore("dataListSpaces") { it.listSpaces() }).toString()
    fun dataMapSet(spaceId: String, docId: String, collection: String, key: String, valueJson: String) =
        withDataStore("dataMapSet") { it.mapSet(spaceId, docId, collection, key, valueJson) }
    fun dataMapDelete(spaceId: String, docId: String, collection: String, key: String) =
        withDataStore("dataMapDelete") { it.mapDelete(spaceId, docId, collection, key) }
    fun dataMapGetJson(spaceId: String, docId: String, collection: String, key: String) =
        withDataStore("dataMapGetJson") { it.mapGetJson(spaceId, docId, collection, key) }
    fun dataListPush(spaceId: String, docId: String, collection: String, valueJson: String) =
        withDataStore("dataListPush") { it.listPush(spaceId, docId, collection, valueJson) }
    fun dataListDelete(spaceId: String, docId: String, collection: String, index: Double, count: Double) =
        withDataStore("dataListDelete") { it.listDelete(spaceId, docId, collection, index.toUInt(), count.toUInt()) }
    fun dataListLen(spaceId: String, docId: String, collection: String): Double =
        withDataStore("dataListLen") { it.listLen(spaceId, docId, collection) }.toDouble()
    fun dataTextInsert(spaceId: String, docId: String, collection: String, position: Double, text: String) =
        withDataStore("dataTextInsert") { it.textInsert(spaceId, docId, collection, position.toUInt(), text) }
    fun dataTextDelete(spaceId: String, docId: String, collection: String, position: Double, count: Double) =
        withDataStore("dataTextDelete") { it.textDelete(spaceId, docId, collection, position.toUInt(), count.toUInt()) }
    fun dataTextValue(spaceId: String, docId: String, collection: String) =
        withDataStore("dataTextValue") { it.textValue(spaceId, docId, collection) }
    fun dataCounterIncrement(spaceId: String, docId: String, collection: String, amount: Double) =
        withDataStore("dataCounterIncrement") { it.counterIncrement(spaceId, docId, collection, amount) }
    fun dataCounterValue(spaceId: String, docId: String, collection: String) =
        withDataStore("dataCounterValue") { it.counterValue(spaceId, docId, collection) }
    fun dataDocJson(spaceId: String, docId: String) = withDataStore("dataDocJson") { it.docJson(spaceId, docId) }
    fun dataExportRaw(spaceId: String, docId: String) = withDataStore("dataExportRaw") { it.exportRaw(spaceId, docId) }
    fun dataFlush(spaceId: String, docId: String) = withDataStore("dataFlush") { it.flush(spaceId, docId) }
    fun dataFlushAll() = withDataStore("dataFlushAll") { it.flushAll() }
    fun dataDocSize(spaceId: String, docId: String): Double =
        withDataStore("dataDocSize") { it.docSize(spaceId, docId) }.toLong().toDouble()
    fun dataAttachmentHash(bytesBase64: String): String {
        val bytes = android.util.Base64.decode(bytesBase64, android.util.Base64.DEFAULT)
        return withDataStore("dataAttachmentHash") { it.attachmentHash(bytes) }
    }
    fun dataFetchAttachment(spaceId: String, hash: String) = withDataStore("dataFetchAttachment") { it.fetchAttachment(spaceId, hash) }
    fun dataProvideAttachment(spaceId: String, peerId: String, hash: String, bytesBase64: String) {
        val bytes = android.util.Base64.decode(bytesBase64, android.util.Base64.DEFAULT)
        withDataStore("dataProvideAttachment") { it.provideAttachment(spaceId, peerId, hash, bytes) }
    }
    fun dataDeclineAttachment(spaceId: String, peerId: String, hash: String) =
        withDataStore("dataDeclineAttachment") { it.declineAttachment(spaceId, peerId, hash) }
    fun dataWipeAll() = withDataStore("dataWipeAll") { it.wipeAll() }

    // --- Mesh / MLS groups ---

    fun meshCreateGroup(name: String): Map<String, Any?> {
        val info = requireProtocol().createGroup(name)
        return groupInfoMap(info)
    }

    fun meshInviteToGroup(groupId: String, inviteeUserId: String) =
        requireProtocol().inviteToGroup(groupId, inviteeUserId)

    /** [ephemeral] sends once to every member holding a live direct link, never retried (ADR 0032). */
    fun meshSendGroupMessage(
        groupId: String,
        content: String,
        priority: String?,
        replyToMsg: String?,
        ephemeral: Boolean = false,
    ): List<String> {
        val msgPriority = priority?.let { messagePriorityFromString(it) }
        return requireProtocol().sendGroupMessageWith(
            groupId,
            content,
            GroupSendOptions(priority = msgPriority, replyToMsg = replyToMsg, ephemeral = ephemeral),
        )
    }

    fun meshForwardMessageToGroup(originalMessageJson: String, groupId: String, priority: String?): List<String> {
        val msgPriority = priority?.let { messagePriorityFromString(it) }
        return requireProtocol().forwardMessageToGroup(originalMessageJson, groupId, msgPriority)
    }

    fun meshRemoveFromGroup(groupId: String, memberId: String) =
        requireProtocol().removeFromGroup(groupId, memberId)

    fun meshLeaveGroup(groupId: String) = requireProtocol().leaveGroup(groupId)

    fun meshListGroups(): List<String> = requireProtocol().listGroups()

    fun meshGetGroupInfo(groupId: String): Map<String, Any?>? =
        requireProtocol().getGroupInfo(groupId)?.let { groupInfoMap(it) }

    fun meshGroupRichReadiness(groupId: String): Map<String, Any?> {
        val readiness = requireProtocol().groupRichReadiness(groupId)
        return mapOf(
            "ready" to readiness.ready,
            "unknownMembers" to readiness.unknownMembers,
        )
    }

    fun meshGroupRelaySyncState(groupId: String): String =
        requireProtocol().groupRelaySyncState(groupId).name.lowercase()

    fun meshRequestGroupRelayRegistration(groupId: String): Boolean =
        requireProtocol().requestGroupRelayRegistration(groupId)

    fun meshSetMemberRole(groupId: String, userId: String, role: String) =
        requireProtocol().setMemberRole(groupId, userId, role)

    fun meshGetMemberRole(groupId: String, userId: String): String? =
        requireProtocol().getMemberRole(groupId, userId)

    fun meshGetGroupRoles(groupId: String): Map<String, String> = requireProtocol().getGroupRoles(groupId)

    fun meshRenameGroup(groupId: String, newName: String) = requireProtocol().renameGroup(groupId, newName)

    /**
     * Opens the secure MLS store and the app-container protocol-state store for
     * this account and hands both to the core, through
     * [OfflineProtocolReferenceStorage] so native applications get the same
     * wiring.
     */
    fun initializeMlsWithSecureStorage(context: Context) {
        val proto = requireProtocol()
        val config = currentConfig ?: throw IllegalStateException("Protocol config not initialized")
        val adoption = OfflineProtocolReferenceStorage.initializeMls(proto, context, config.appLabel, config.profile)
        adoption.warning?.let { onDiagnostic("error", it, emptyMap()) }
        onDiagnostic("info", "MLS initialized with split secure and app-container storage", emptyMap())
    }

    fun requireProtocolBridge(): OfflineProtocol = requireProtocol()

    fun requireMeshServicesBridge(): MeshServices =
        meshServices ?: throw IllegalStateException("MeshServices not initialized")

    private fun requireProtocol(): OfflineProtocol =
        protocol ?: throw IllegalStateException("Protocol not initialized")

    private fun groupInfoMap(info: MlsGroupInfo): Map<String, Any?> = mapOf(
        "groupId" to info.groupId,
        "name" to info.name,
        "members" to info.members,
        "epoch" to info.epoch.toDouble(),
        "isSession" to info.isSession,
        "createdAtMs" to info.createdAtMs.toDouble(),
        "lastActivityMs" to info.lastActivityMs.toDouble(),
    )

    private fun messagePriorityFromInt(priority: Int): MessagePriority = when (priority) {
        0 -> MessagePriority.LOW
        1 -> MessagePriority.MEDIUM
        2 -> MessagePriority.HIGH
        3 -> MessagePriority.CRITICAL
        else -> MessagePriority.MEDIUM
    }

    private fun messagePriorityFromString(priority: String): MessagePriority? = when (priority.lowercase()) {
        "low" -> MessagePriority.LOW
        "medium" -> MessagePriority.MEDIUM
        "high" -> MessagePriority.HIGH
        "critical" -> MessagePriority.CRITICAL
        else -> null
    }

    private fun optionalNonNegativeLong(value: Any?): Long? {
        val number = (value as? Number)?.toLong() ?: return null
        if (number < 0L) {
            Log.w(logTag, "telemetry: ignoring negative value ($number)")
            return null
        }
        return number
    }

    private fun transportListener(manager: TransportManager): TransportManagerListener =
        object : TransportManagerListener {
            override fun onTransportStateChanged(manager: TransportManager, state: TransportState) {
                onDiagnostic(
                    "info",
                    "${manager.transportId} transport state changed",
                    mapOf("transport" to manager.transportId, "state" to state.name.lowercase()),
                )
            }

            override fun onTransportError(manager: TransportManager, error: Throwable) {
                onDiagnostic(
                    "error",
                    "${manager.transportId} transport error",
                    mapOf(
                        "transport" to manager.transportId,
                        "message" to (error.message ?: "unknown"),
                        "exception" to error.javaClass.simpleName,
                    ),
                )
            }

            override fun onTransportDiagnostic(
                manager: TransportManager,
                level: String,
                message: String,
                context: Map<String, Any?>,
            ) {
                val enriched = context.toMutableMap()
                enriched["transport"] = manager.transportId
                onDiagnostic(level, message, enriched)
            }
        }

    private fun createReticulumManager(context: Context, proto: OfflineProtocol, userId: String): ReticulumManager =
        ReticulumManager(context, proto, userId, onDiagnostic).also { manager ->
            manager.listener = transportListener(manager)
        }

    private fun configureAndStartReticulum(manager: ReticulumManager, config: JSONObject?) {
        val daemonAddress = config?.optStringCompat("daemonAddress", "daemon_address") ?: "localhost:4242"
        val autoReconnect = config?.optBooleanCompat("autoReconnect", "auto_reconnect") ?: true
        val maxRetries = config?.optIntCompat("maxReconnectAttempts", "max_reconnect_attempts") ?: 0
        manager.configure(daemonAddress, autoReconnect, maxRetries)
        manager.start()
        onDiagnostic(
            "info",
            "Reticulum transport enabled",
            mapOf("daemonAddress" to daemonAddress, "autoReconnect" to autoReconnect),
        )
    }

    private fun createNostrManager(context: Context, proto: OfflineProtocol): NostrManager =
        NostrManager(context, proto, onDiagnostic).also { manager ->
            manager.listener = transportListener(manager)
        }

    private fun configureAndStartNostr(manager: NostrManager, config: JSONObject?) {
        val relayUrls = mutableListOf<String>()
        config?.optJSONArrayCompat("relayUrls", "relay_urls")?.let { arr ->
            for (i in 0 until arr.length()) {
                arr.optString(i)?.takeIf { it.isNotEmpty() }?.let { relayUrls.add(it) }
            }
        }
        if (relayUrls.isEmpty()) {
            throw IllegalArgumentException("Nostr transport requires at least one relay URL")
        }
        val autoReconnect = config?.optBooleanCompat("autoReconnect", "auto_reconnect") ?: true
        val maxRetries = config?.optIntCompat("maxReconnectAttempts", "max_reconnect_attempts") ?: 0
        manager.configure(relayUrls, autoReconnect, maxRetries)
        manager.start()
        onDiagnostic("info", "Nostr transport enabled", mapOf("relayCount" to relayUrls.size))
    }
}

/**
 * Whether an enable stops the transport before it starts it again: when it is
 * RUNNING, and when it is STARTING too. Every enable branch that restarts a
 * manager (Internet, Wi-Fi Direct, Reticulum, Nostr) asks this one question,
 * and each of those managers accepts STARTING in `stop()`.
 *
 * STARTING is not a moment, it is a state a manager rests in. Reticulum and
 * Nostr stay in it until their connect answers, and their `start()` refuses
 * STARTING, so an enable with a new daemon or new relays during a connect
 * applied the new configuration and then failed with `AlreadyRunning`.
 * Wi-Fi Direct's `start()` checks only for RUNNING, so without the stop a
 * second start ran over what the first had brought up: a second broadcast
 * receiver over the first, and a second listener. BLE is not here: its enable starts a
 * stopped manager and never restarts one.
 */
internal fun stopsBeforeEnable(state: TransportState): Boolean =
    state == TransportState.RUNNING || state == TransportState.STARTING

/** `setBleVisibility`: advertise to every scanner in range. The default. */
internal const val BLE_VISIBILITY_EVERYONE = "everyone"

/** `setBleVisibility`: do not advertise; keep scanning and dialling. */
internal const val BLE_VISIBILITY_HIDDEN = "hidden"

/**
 * Whether a `visibility` value means hidden. Anything but the two known
 * values is refused, so a typo is an error and not a phone left visible.
 */
internal fun bleVisibilityIsHidden(visibility: String): Boolean = when (visibility) {
    BLE_VISIBILITY_EVERYONE -> false
    BLE_VISIBILITY_HIDDEN -> true
    else -> throw IllegalArgumentException(
        "visibility must be \"$BLE_VISIBILITY_EVERYONE\" or \"$BLE_VISIBILITY_HIDDEN\", got \"$visibility\"",
    )
}
