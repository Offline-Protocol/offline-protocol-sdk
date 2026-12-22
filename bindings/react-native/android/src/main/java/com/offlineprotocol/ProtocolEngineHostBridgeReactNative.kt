package com.offlineprotocol

import android.content.Context
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReadableArray
import com.facebook.react.bridge.ReadableMap

/**
 * React Native adapters for [ProtocolEngineHostBridge]. Every method listed in
 * `tools/gen_protocol_engine_host_bridge.py` delegates here so Flutter and RN
 * share one implementation.
 */
internal object ProtocolEngineHostBridgeReactNative {

    /**
     * Runs one shared-bridge method for a React Native promise.
     *
     * A string result is resolved as the string: `src/index.ts` parses the
     * ones it expects as JSON, and `JSON.parse` on an object throws.
     * [parseJsonResult] is set only where React Native has always resolved
     * an object and the shared bridge returns its JSON. [mapProtocolErrors]
     * is set only for the methods that always surfaced typed protocol
     * codes. Both come from `tools/rn_engine_bridge_error_manifest.json`.
     */
    private fun run(
        module: OfflineProtocolModule,
        promise: Promise,
        errorCode: String,
        errorMessage: String,
        mapProtocolErrors: Boolean = false,
        parseJsonResult: Boolean = false,
        block: (ProtocolEngineHost, Context) -> Any?,
    ) {
        try {
            val host = module.engineHost
            val context = module.bridgeContext
            val result = block(host, context)
            promise.resolve(
                if (parseJsonResult) BridgeResults.parseJsonResult(result) else BridgeResults.toReactNative(result),
            )
        } catch (e: Exception) {
            module.rejectBridgePromise(promise, e, errorCode, errorMessage, mapProtocolErrors)
        }
    }

fun acceptConnectionRequest(module: OfflineProtocolModule, recipient: String, accepterName: String, keyPackage: ReadableArray?, promise: Promise) {
    run(module, promise, "ERROR_CONNECTION_REQUEST", "Failed to accept connection request", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.acceptConnectionRequest(host, context, mapOf("recipient" to recipient, "accepterName" to accepterName, "keyPackage" to BridgeResults.readableArrayToList(keyPackage)))
    }
}

fun acceptServiceSubscription(module: OfflineProtocolModule, subId: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to accept service subscription", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.acceptServiceSubscription(host, context, mapOf("subId" to subId))
    }
}

fun bleGetDiagnostics(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_BLE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.bleGetDiagnostics(host, context, null)
    }
}

fun bleGetPeerCount(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_BLE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.bleGetPeerCount(host, context, null)
    }
}

fun blockUser(module: OfflineProtocolModule, userId: String, promise: Promise) {
    run(module, promise, "ERROR_BLOCK_USER", "Failed to block user") { host, context ->
        ProtocolEngineHostBridge.blockUser(host, context, mapOf("userId" to userId))
    }
}

fun cancelConnectionRequest(module: OfflineProtocolModule, recipient: String, promise: Promise) {
    run(module, promise, "ERROR_CONNECTION_REQUEST", "Failed to cancel connection request", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.cancelConnectionRequest(host, context, mapOf("recipient" to recipient))
    }
}

fun cancelFileTransfer(module: OfflineProtocolModule, fileId: String, promise: Promise) {
    run(module, promise, "ERROR_FILE_CANCEL", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.cancelFileTransfer(host, context, mapOf("fileId" to fileId))
    }
}

fun cancelOutgoingMessage(module: OfflineProtocolModule, messageId: String, promise: Promise) {
    run(module, promise, "ERROR_CANCEL_MESSAGE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.cancelOutgoingMessage(host, context, mapOf("messageId" to messageId))
    }
}

fun checkInternetPresence(module: OfflineProtocolModule, userId: String, options: ReadableMap, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Failed to query presence: Internet transport not initialized", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.checkInternetPresence(host, context, mapOf("userId" to userId, "options" to BridgeResults.readableMapToArgumentMap(options)))
    }
}

fun clearServiceTopic(module: OfflineProtocolModule, serviceId: String, topic: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to clear service topic", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.clearServiceTopic(host, context, mapOf("serviceId" to serviceId, "topic" to topic))
    }
}

fun closeFastLink(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_FAST_LINK", "Failed to close the fast link") { host, context ->
        ProtocolEngineHostBridge.closeFastLink(host, context, mapOf("peerId" to peerId))
    }
}

fun createDeviceLinkCode(module: OfflineProtocolModule, options: ReadableMap, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to create a device link code", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.createDeviceLinkCode(host, context, mapOf("options" to BridgeResults.readableMapToArgumentMap(options)))
    }
}

fun createInvite(module: OfflineProtocolModule, petname: String?, signed: Boolean, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.createInvite(host, context, mapOf("petname" to petname, "signed" to signed))
    }
}

fun createPersonalSpace(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to create the personal space", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.createPersonalSpace(host, context, null)
    }
}

fun deriveAddress(module: OfflineProtocolModule, publicKey: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_CRYPTO", "Failed to derive address") { host, context ->
        ProtocolEngineHostBridge.deriveAddress(host, context, mapOf("publicKey" to BridgeResults.readableArrayToList(publicKey)))
    }
}

fun deriveUserIdFromPublicKey(module: OfflineProtocolModule, publicKey: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.deriveUserIdFromPublicKey(host, context, mapOf("publicKey" to BridgeResults.readableArrayToList(publicKey)))
    }
}

fun disableTransport(module: OfflineProtocolModule, type: String, promise: Promise) {
    run(module, promise, "ERROR_TRANSPORT_DISABLE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.disableTransport(host, context, mapOf("type" to type))
    }
}

fun discoverServices(module: OfflineProtocolModule, serviceId: String?, promise: Promise) {
    run(module, promise, "ERROR_DISCOVER_SERVICES", "Failed to discover services") { host, context ->
        ProtocolEngineHostBridge.discoverServices(host, context, mapOf("serviceId" to serviceId))
    }
}

fun endServiceSubscription(module: OfflineProtocolModule, subId: String, reason: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to end service subscription", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.endServiceSubscription(host, context, mapOf("subId" to subId, "reason" to reason))
    }
}

fun eraseCustody(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_ERASECUSTODY", "eraseCustody failed", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.eraseCustody(host, context, null)
    }
}

fun establishSecureSession(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.establishSecureSession(host, context, mapOf("peerId" to peerId))
    }
}

fun exportIdentity(module: OfflineProtocolModule, wrappingKeyBase64: String, promise: Promise) {
    run(module, promise, "ERROR_IDENTITY_EXPORT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.exportIdentity(host, context, mapOf("wrappingKeyBase64" to wrappingKeyBase64))
    }
}

fun finalizeFile(module: OfflineProtocolModule, fileId: String, promise: Promise) {
    run(module, promise, "ERROR_FILE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.finalizeFile(host, context, mapOf("fileId" to fileId))
    }
}

fun forceTransport(module: OfflineProtocolModule, transportType: String, promise: Promise) {
    run(module, promise, "ERROR_TRANSPORT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.forceTransport(host, context, mapOf("transportType" to transportType))
    }
}

fun forwardMessage(module: OfflineProtocolModule, originalMessageJson: String, newRecipient: String, priority: Int, promise: Promise) {
    run(module, promise, "ERROR_FORWARD", "Failed to forward message", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.forwardMessage(host, context, mapOf("originalMessageJson" to originalMessageJson, "newRecipient" to newRecipient, "priority" to priority))
    }
}

fun getActiveTransports(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_TRANSPORT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getActiveTransports(host, context, null)
    }
}

fun getBatteryLevel(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_BATTERY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getBatteryLevel(host, context, null)
    }
}

fun getBlockedUsers(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_GET_BLOCKED", "Failed to get blocked users") { host, context ->
        ProtocolEngineHostBridge.getBlockedUsers(host, context, null)
    }
}

fun getCustodyStats(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getCustodyStats(host, context, null)
    }
}

fun getDedupStats(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getDedupStats(host, context, null)
    }
}

fun getDeliverySuccessRate(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_DELIVERY_RATE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getDeliverySuccessRate(host, context, null)
    }
}

fun getDorsConfig(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_CONFIG", "Protocol not initialized", parseJsonResult = true) { host, context ->
        ProtocolEngineHostBridge.getDorsConfig(host, context, null)
    }
}

fun getEstablishmentState(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Failed to get establishment state") { host, context ->
        ProtocolEngineHostBridge.getEstablishmentState(host, context, mapOf("peerId" to peerId))
    }
}

fun getFileProgress(module: OfflineProtocolModule, fileId: String, promise: Promise) {
    run(module, promise, "ERROR_FILE_PROGRESS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getFileProgress(host, context, mapOf("fileId" to fileId))
    }
}

fun getIdentityPublicKey(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getIdentityPublicKey(host, context, null)
    }
}

fun getIsCharging(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_BATTERY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getIsCharging(host, context, null)
    }
}

fun getMedianHops(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MEDIAN_HOPS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getMedianHops(host, context, null)
    }
}

fun getMedianLatency(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MEDIAN_LATENCY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getMedianLatency(host, context, null)
    }
}

fun getMeshRelayStats(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getMeshRelayStats(host, context, null)
    }
}

fun getMeshRelayTunables(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getMeshRelayTunables(host, context, null)
    }
}

fun getMessageStats(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MESSAGE_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getMessageStats(host, context, null)
    }
}

fun getPendingAckCount(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getPendingAckCount(host, context, null)
    }
}

fun getRelayConfig(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_RELAY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getRelayConfig(host, context, null)
    }
}

fun getRelayPriority(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_RELAY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getRelayPriority(host, context, null)
    }
}

fun getRetryQueueSize(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_STATS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getRetryQueueSize(host, context, null)
    }
}

fun getState(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Failed to get protocol state") { host, context ->
        ProtocolEngineHostBridge.getState(host, context, null)
    }
}

fun getTopology(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_TOPOLOGY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getTopology(host, context, null)
    }
}

fun getTransportMetrics(module: OfflineProtocolModule, transportType: String, promise: Promise) {
    run(module, promise, "ERROR_METRICS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.getTransportMetrics(host, context, mapOf("transportType" to transportType))
    }
}

fun hasPendingKeyPackage(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.hasPendingKeyPackage(host, context, mapOf("peerId" to peerId))
    }
}

fun importIdentity(module: OfflineProtocolModule, blobBase64: String, wrappingKeyBase64: String, promise: Promise) {
    run(module, promise, "ERROR_IDENTITY_IMPORT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.importIdentity(host, context, mapOf("blobBase64" to blobBase64, "wrappingKeyBase64" to wrappingKeyBase64))
    }
}

fun internetConfirmSent(module: OfflineProtocolModule, messageId: String, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.internetConfirmSent(host, context, mapOf("messageId" to messageId))
    }
}

fun internetForceReconnect(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Internet transport not initialized") { host, context ->
        ProtocolEngineHostBridge.internetForceReconnect(host, context, null)
    }
}

fun internetGetNextMessage(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.internetGetNextMessage(host, context, null)
    }
}

fun internetIsReady(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Internet transport not initialized") { host, context ->
        ProtocolEngineHostBridge.internetIsReady(host, context, null)
    }
}

fun internetIsSuperseded(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Internet transport not initialized") { host, context ->
        ProtocolEngineHostBridge.internetIsSuperseded(host, context, null)
    }
}

fun internetMessageReceived(module: OfflineProtocolModule, senderId: String, data: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.internetMessageReceived(host, context, mapOf("senderId" to senderId, "data" to BridgeResults.readableArrayToList(data)))
    }
}

fun internetSendFailed(module: OfflineProtocolModule, messageId: String, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.internetSendFailed(host, context, mapOf("messageId" to messageId))
    }
}

fun internetSendRawCommand(module: OfflineProtocolModule, json: String, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Failed to send raw server command: Internet transport not initialized", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.internetSendRawCommand(host, context, mapOf("json" to json))
    }
}

fun internetStatusChanged(module: OfflineProtocolModule, isConnected: Boolean, promise: Promise) {
    run(module, promise, "ERROR_INTERNET", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.internetStatusChanged(host, context, mapOf("isConnected" to isConnected))
    }
}

fun isBluetoothEnabled(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_BLE", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.isBluetoothEnabled(host, context, null)
    }
}

fun isMlsInitialized(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.isMlsInitialized(host, context, null)
    }
}

fun isRelay(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_RELAY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.isRelay(host, context, null)
    }
}

fun isUserBlocked(module: OfflineProtocolModule, userId: String, promise: Promise) {
    run(module, promise, "ERROR_IS_BLOCKED", "Failed to check blocked status") { host, context ->
        ProtocolEngineHostBridge.isUserBlocked(host, context, mapOf("userId" to userId))
    }
}

fun linkDeviceWithCode(module: OfflineProtocolModule, code: String, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to link this device", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.linkDeviceWithCode(host, context, mapOf("code" to code))
    }
}

fun linkedDevices(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to list linked devices", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.linkedDevices(host, context, null)
    }
}

fun listLinkedDevices(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to list linked devices", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.listLinkedDevices(host, context, null)
    }
}

fun mlsCreateSession(module: OfflineProtocolModule, otherUserId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsCreateSession(host, context, mapOf("otherUserId" to otherUserId))
    }
}

fun mlsDecrypt(module: OfflineProtocolModule, encryptedJson: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsDecrypt(host, context, mapOf("encryptedJson" to encryptedJson))
    }
}

fun mlsDecryptFromUser(module: OfflineProtocolModule, encryptedJson: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsDecryptFromUser(host, context, mapOf("encryptedJson" to encryptedJson))
    }
}

fun mlsDeleteSession(module: OfflineProtocolModule, otherUserId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsDeleteSession(host, context, mapOf("otherUserId" to otherUserId))
    }
}

fun mlsEncryptForUser(module: OfflineProtocolModule, otherUserId: String, plaintext: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsEncryptForUser(host, context, mapOf("otherUserId" to otherUserId, "plaintext" to BridgeResults.readableArrayToList(plaintext)))
    }
}

fun mlsGenerateKeyPackage(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsGenerateKeyPackage(host, context, null)
    }
}

fun mlsGetOrCreateKeyPackage(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsGetOrCreateKeyPackage(host, context, null)
    }
}

fun mlsGetPendingKeyPackages(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsGetPendingKeyPackages(host, context, null)
    }
}

fun mlsHasSession(module: OfflineProtocolModule, otherUserId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsHasSession(host, context, mapOf("otherUserId" to otherUserId))
    }
}

fun mlsImportKeyPackage(module: OfflineProtocolModule, userId: String, keyPackageData: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsImportKeyPackage(host, context, mapOf("userId" to userId, "keyPackageData" to BridgeResults.readableArrayToList(keyPackageData)))
    }
}

fun mlsJoinSession(module: OfflineProtocolModule, welcomeJson: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsJoinSession(host, context, mapOf("welcomeJson" to welcomeJson))
    }
}

fun mlsListSessions(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsListSessions(host, context, null)
    }
}

fun mlsMarkKeyPackageSynced(module: OfflineProtocolModule, packageId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsMarkKeyPackageSynced(host, context, mapOf("packageId" to packageId))
    }
}

fun mlsProcessWelcome(module: OfflineProtocolModule, welcomeJson: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.mlsProcessWelcome(host, context, mapOf("welcomeJson" to welcomeJson))
    }
}

fun parseInvite(module: OfflineProtocolModule, blob: String, promise: Promise) {
    run(module, promise, "ERROR_INVALID_INVITE", "Invite did not verify") { host, context ->
        ProtocolEngineHostBridge.parseInvite(host, context, mapOf("blob" to blob))
    }
}

fun personalSpaceId(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to read the personal space") { host, context ->
        ProtocolEngineHostBridge.personalSpaceId(host, context, null)
    }
}

fun processFileChunk(module: OfflineProtocolModule, fileId: String, chunkIndex: Int, totalChunks: Int, fileSize: Double, fileName: String, fileChecksum: String, data: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_FILE", "Failed to process file chunk", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.processFileChunk(host, context, mapOf("fileId" to fileId, "chunkIndex" to chunkIndex, "totalChunks" to totalChunks, "fileSize" to fileSize, "fileName" to fileName, "fileChecksum" to fileChecksum, "data" to BridgeResults.readableArrayToList(data)))
    }
}

fun publishServiceUpdate(module: OfflineProtocolModule, serviceId: String, topic: String, key: String?, body: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to publish service update", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.publishServiceUpdate(host, context, mapOf("serviceId" to serviceId, "topic" to topic, "key" to key, "body" to body))
    }
}

fun registerService(module: OfflineProtocolModule, serviceId: String, version: String, capabilitiesJson: String, promise: Promise) {
    run(module, promise, "ERROR_REGISTER_SERVICE", "Failed to register service") { host, context ->
        ProtocolEngineHostBridge.registerService(host, context, mapOf("serviceId" to serviceId, "version" to version, "capabilitiesJson" to capabilitiesJson))
    }
}

fun rejectConnectionRequest(module: OfflineProtocolModule, recipient: String, promise: Promise) {
    run(module, promise, "ERROR_CONNECTION_REQUEST", "Failed to reject connection request", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.rejectConnectionRequest(host, context, mapOf("recipient" to recipient))
    }
}

fun rejectServiceSubscription(module: OfflineProtocolModule, subId: String, reason: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to reject service subscription", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.rejectServiceSubscription(host, context, mapOf("subId" to subId, "reason" to reason))
    }
}

fun rekeySession(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_MLS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.rekeySession(host, context, mapOf("peerId" to peerId))
    }
}

fun releaseTransportLock(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_TRANSPORT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.releaseTransportLock(host, context, null)
    }
}

fun requestEnableBluetooth(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_BLUETOOTH", "Bluetooth not available on this device") { host, context ->
        ProtocolEngineHostBridge.requestEnableBluetooth(host, context, null)
    }
}

fun requestFastLink(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_FAST_LINK", "Failed to request a fast link", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.requestFastLink(host, context, mapOf("peerId" to peerId))
    }
}

fun resolveUsername(module: OfflineProtocolModule, username: String, promise: Promise) {
    run(module, promise, "ERROR_INVALID_ARGUMENT", "Failed to resolve username", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.resolveUsername(host, context, mapOf("username" to username))
    }
}

fun respondToServiceRequest(module: OfflineProtocolModule, requestId: String, requester: String, serviceId: String, status: String, body: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_RESPONSE", "Failed to respond to service request", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.respondToServiceRequest(host, context, mapOf("requestId" to requestId, "requester" to requester, "serviceId" to serviceId, "status" to status, "body" to body))
    }
}

fun resyncServiceSubscription(module: OfflineProtocolModule, subId: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to resync service subscription", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.resyncServiceSubscription(host, context, mapOf("subId" to subId))
    }
}

fun sendConnectionRequest(module: OfflineProtocolModule, recipient: String, senderName: String, keyPackage: ReadableArray?, initialMessage: String?, metadata: String?, promise: Promise) {
    run(module, promise, "ERROR_CONNECTION_REQUEST", "Failed to send connection request", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendConnectionRequest(host, context, mapOf("recipient" to recipient, "senderName" to senderName, "keyPackage" to BridgeResults.readableArrayToList(keyPackage), "initialMessage" to initialMessage, "metadata" to metadata))
    }
}

fun sendFileFromPath(module: OfflineProtocolModule, recipient: String, filePath: String, fileName: String, promise: Promise) {
    run(module, promise, "ERROR_SEND_FILE", "Failed to send file from path", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendFileFromPath(host, context, mapOf("recipient" to recipient, "filePath" to filePath, "fileName" to fileName))
    }
}

fun sendMedia(module: OfflineProtocolModule, recipient: String, fileData: String, fileName: String, contentType: String, mediaMetadata: ReadableMap?, promise: Promise) {
    run(module, promise, "ERROR_SEND_MEDIA", "Failed to send media", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendMedia(host, context, mapOf("recipient" to recipient, "fileData" to fileData, "fileName" to fileName, "contentType" to contentType, "mediaMetadata" to BridgeResults.readableMapToArgumentMap(mediaMetadata)))
    }
}

fun sendMediaRich(module: OfflineProtocolModule, recipient: String, fileData: String, fileName: String, contentType: String, options: ReadableMap?, promise: Promise) {
    run(module, promise, "ERROR_SEND_MEDIA", "Failed to send media", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendMediaRich(host, context, mapOf("recipient" to recipient, "fileData" to fileData, "fileName" to fileName, "contentType" to contentType, "options" to BridgeResults.readableMapToArgumentMap(options)))
    }
}

fun sendMessageRich(module: OfflineProtocolModule, recipient: String, content: String, priority: Int, replyToMsg: String?, options: ReadableMap?, promise: Promise) {
    run(module, promise, "ERROR_SEND", "Failed to send rich message", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendMessageRich(host, context, mapOf("recipient" to recipient, "content" to content, "priority" to priority, "replyToMsg" to replyToMsg, "options" to BridgeResults.readableMapToArgumentMap(options)))
    }
}

fun sendPresenceUpdate(module: OfflineProtocolModule, recipient: String, status: Int, promise: Promise) {
    run(module, promise, "ERROR_PRESENCE_UPDATE", "Failed to send presence update", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendPresenceUpdate(host, context, mapOf("recipient" to recipient, "status" to status))
    }
}

fun sendReadReceipt(module: OfflineProtocolModule, recipient: String, messageIds: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_READ_RECEIPT", "Failed to send read receipt", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendReadReceipt(host, context, mapOf("recipient" to recipient, "messageIds" to BridgeResults.readableArrayToList(messageIds)))
    }
}

fun sendServiceRequest(module: OfflineProtocolModule, provider: String, serviceId: String, method: String, body: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_REQUEST", "Failed to send service request", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendServiceRequest(host, context, mapOf("provider" to provider, "serviceId" to serviceId, "method" to method, "body" to body))
    }
}

fun sendTypingIndicator(module: OfflineProtocolModule, recipient: String, conversationId: String, isTyping: Boolean, promise: Promise) {
    run(module, promise, "ERROR_TYPING_INDICATOR", "Failed to send typing indicator", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.sendTypingIndicator(host, context, mapOf("recipient" to recipient, "conversationId" to conversationId, "isTyping" to isTyping))
    }
}

fun serviceSubscribers(module: OfflineProtocolModule, serviceId: String?, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to list service subscribers", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.serviceSubscribers(host, context, mapOf("serviceId" to serviceId))
    }
}

fun serviceSubscriptions(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to list service subscriptions", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.serviceSubscriptions(host, context, null)
    }
}

fun setBatteryLevel(module: OfflineProtocolModule, level: Int, promise: Promise) {
    run(module, promise, "ERROR_BATTERY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.setBatteryLevel(host, context, mapOf("level" to level))
    }
}

fun setBleVisibility(module: OfflineProtocolModule, visibility: String, promise: Promise) {
    run(module, promise, "ERROR_BLE_VISIBILITY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.setBleVisibility(host, context, mapOf("visibility" to visibility))
    }
}

fun setBatteryState(module: OfflineProtocolModule, level: Int, isCharging: Boolean, promise: Promise) {
    run(module, promise, "ERROR_BATTERY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.setBatteryState(host, context, mapOf("level" to level, "isCharging" to isCharging))
    }
}

fun setDeviceName(module: OfflineProtocolModule, name: String?, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to set the device name", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.setDeviceName(host, context, mapOf("name" to name))
    }
}

fun setRelayPriority(module: OfflineProtocolModule, priorityString: String, promise: Promise) {
    run(module, promise, "ERROR_RELAY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.setRelayPriority(host, context, mapOf("priorityString" to priorityString))
    }
}

fun setServiceSubscriptionPolicy(module: OfflineProtocolModule, serviceId: String, policyJson: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to set service subscription policy", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.setServiceSubscriptionPolicy(host, context, mapOf("serviceId" to serviceId, "policyJson" to policyJson))
    }
}

fun setServiceTopicCheckpoint(module: OfflineProtocolModule, serviceId: String, topic: String, body: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to set service topic checkpoint", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.setServiceTopicCheckpoint(host, context, mapOf("serviceId" to serviceId, "topic" to topic, "body" to body))
    }
}

fun shouldEscalateToWifi(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_DORS", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.shouldEscalateToWifi(host, context, null)
    }
}

fun signData(module: OfflineProtocolModule, data: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.signData(host, context, mapOf("data" to BridgeResults.readableArrayToList(data)))
    }
}

fun signDataBase64(module: OfflineProtocolModule, dataBase64: String, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.signDataBase64(host, context, mapOf("dataBase64" to dataBase64))
    }
}

fun subscribeService(module: OfflineProtocolModule, provider: String, serviceId: String, topic: String, mode: String, params: String, keysJson: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to subscribe to service", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.subscribeService(host, context, mapOf("provider" to provider, "serviceId" to serviceId, "topic" to topic, "mode" to mode, "params" to params, "keysJson" to keysJson))
    }
}

fun unblockUser(module: OfflineProtocolModule, userId: String, promise: Promise) {
    run(module, promise, "ERROR_UNBLOCK_USER", "Failed to unblock user") { host, context ->
        ProtocolEngineHostBridge.unblockUser(host, context, mapOf("userId" to userId))
    }
}

fun unlinkDevice(module: OfflineProtocolModule, deviceAddress: String, promise: Promise) {
    run(module, promise, "ERROR_DEVICE_LINK", "Failed to unlink the device", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.unlinkDevice(host, context, mapOf("deviceAddress" to deviceAddress))
    }
}

fun unregisterService(module: OfflineProtocolModule, serviceId: String, promise: Promise) {
    run(module, promise, "ERROR_UNREGISTER_SERVICE", "Failed to unregister service") { host, context ->
        ProtocolEngineHostBridge.unregisterService(host, context, mapOf("serviceId" to serviceId))
    }
}

fun unsubscribeService(module: OfflineProtocolModule, subId: String, promise: Promise) {
    run(module, promise, "ERROR_SERVICE_SUBSCRIPTION", "Failed to unsubscribe from service", mapProtocolErrors = true) { host, context ->
        ProtocolEngineHostBridge.unsubscribeService(host, context, mapOf("subId" to subId))
    }
}

fun updateAckConfig(module: OfflineProtocolModule, configJson: String, promise: Promise) {
    run(module, promise, "ERROR_CONFIG", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.updateAckConfig(host, context, configJson)
    }
}

fun updateDedupConfig(module: OfflineProtocolModule, configJson: String, promise: Promise) {
    run(module, promise, "ERROR_CONFIG", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.updateDedupConfig(host, context, configJson)
    }
}

fun updateDorsConfig(module: OfflineProtocolModule, configJson: String, promise: Promise) {
    run(module, promise, "ERROR_CONFIG", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.updateDorsConfig(host, context, configJson)
    }
}

fun updateRelayConfig(module: OfflineProtocolModule, configJson: String, promise: Promise) {
    run(module, promise, "ERROR_RELAY", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.updateRelayConfig(host, context, configJson)
    }
}

fun updateRetryConfig(module: OfflineProtocolModule, configJson: String, promise: Promise) {
    run(module, promise, "ERROR_CONFIG", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.updateRetryConfig(host, context, configJson)
    }
}

fun verifySignature(module: OfflineProtocolModule, publicKey: ReadableArray, data: ReadableArray, signature: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.verifySignature(host, context, mapOf("publicKey" to BridgeResults.readableArrayToList(publicKey), "data" to BridgeResults.readableArrayToList(data), "signature" to BridgeResults.readableArrayToList(signature)))
    }
}

fun verifySignatureBase64(module: OfflineProtocolModule, publicKeyBase64: String, dataBase64: String, signatureBase64: String, promise: Promise) {
    run(module, promise, "ERROR_NOT_INITIALIZED", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.verifySignatureBase64(host, context, mapOf("publicKeyBase64" to publicKeyBase64, "dataBase64" to dataBase64, "signatureBase64" to signatureBase64))
    }
}

fun wifiDirectGetNextMessage(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_WIFI_DIRECT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.wifiDirectGetNextMessage(host, context, null)
    }
}

fun wifiDirectMessageReceived(module: OfflineProtocolModule, senderId: String, data: ReadableArray, promise: Promise) {
    run(module, promise, "ERROR_WIFI_DIRECT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.wifiDirectMessageReceived(host, context, mapOf("senderId" to senderId, "data" to BridgeResults.readableArrayToList(data)))
    }
}

fun wifiDirectPeerConnected(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_WIFI_DIRECT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.wifiDirectPeerConnected(host, context, mapOf("peerId" to peerId))
    }
}

fun wifiDirectPeerDisconnected(module: OfflineProtocolModule, peerId: String, promise: Promise) {
    run(module, promise, "ERROR_WIFI_DIRECT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.wifiDirectPeerDisconnected(host, context, mapOf("peerId" to peerId))
    }
}

fun wifiDirectStatusChanged(module: OfflineProtocolModule, isConnected: Boolean, promise: Promise) {
    run(module, promise, "ERROR_WIFI_DIRECT", "Protocol not initialized") { host, context ->
        ProtocolEngineHostBridge.wifiDirectStatusChanged(host, context, mapOf("isConnected" to isConnected))
    }
}

fun wipeAllPersistedState(module: OfflineProtocolModule, promise: Promise) {
    run(module, promise, "ERROR_WIPE_STATE", "Refusing to wipe storage while an engine is running.") { host, context ->
        ProtocolEngineHostBridge.wipeAllPersistedState(host, context, null)
    }
}

fun wipePersistedState(module: OfflineProtocolModule, appLabel: String, profile: String, promise: Promise) {
    run(module, promise, "ERROR_WIPE_STATE", "Refusing to wipe storage for the account this instance is running.") { host, context ->
        ProtocolEngineHostBridge.wipePersistedState(host, context, mapOf("appLabel" to appLabel, "profile" to profile))
    }
}

}
