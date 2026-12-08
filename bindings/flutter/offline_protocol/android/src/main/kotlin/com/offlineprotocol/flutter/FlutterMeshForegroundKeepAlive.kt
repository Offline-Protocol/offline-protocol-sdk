package com.offlineprotocol.flutter

import android.content.Context
import android.util.Log
import com.offlineprotocol.MeshForegroundService
import com.offlineprotocol.MeshNotificationConfig

/**
 * Keeps the shared [MeshForegroundService] in sync with Flutter engine start/stop
 * (same role as [com.offlineprotocol.OfflineProtocolModule] on React Native).
 */
internal object FlutterMeshForegroundKeepAlive {
    private const val TAG = "FlutterMeshForeground"

    @Volatile
    private var stopCallback: (() -> Unit)? = null

    fun start(
        context: Context,
        notification: MeshNotificationConfig?,
        onUserStopRequested: () -> Unit,
    ) {
        try {
            val callback: () -> Unit = {
                try {
                    onUserStopRequested()
                } catch (e: Exception) {
                    Log.e(TAG, "User-requested mesh stop failed", e)
                }
            }
            stopCallback = callback
            MeshForegroundService.registerStopRequestCallback(callback)
            MeshForegroundService.start(context.applicationContext, notification)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to start mesh foreground service: ${e.message}", e)
        }
    }

    fun stop(context: Context) {
        try {
            val ours = stopCallback
            stopCallback = null
            MeshForegroundService.stop(context.applicationContext, ours)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to stop mesh foreground service: ${e.message}", e)
        }
    }
}
