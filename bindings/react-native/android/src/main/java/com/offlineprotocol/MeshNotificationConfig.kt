package com.offlineprotocol

import android.content.SharedPreferences
import org.json.JSONObject

/**
 * The app's wording and icon for the keep-alive notification that
 * [MeshForegroundService] posts while the mesh runs, read from the
 * `androidNotification` section of the config JSON.
 *
 * Every field is optional and falls back to the SDK's own wording on its own,
 * so an app can change only the title. A blank string counts as not set: an
 * empty title would post a notification that says nothing about why the app
 * is running, which is the one thing Android requires it to say.
 *
 * [smallIcon] names a drawable (or mipmap) resource in the application, such
 * as `ic_stat_mesh`. A name that resolves to nothing keeps the default icon
 * rather than failing the start, because a notification with no valid icon is
 * refused by the system and the keep-alive would go with it.
 */
data class MeshNotificationConfig(
    val title: String? = null,
    val text: String? = null,
    val channelName: String? = null,
    val channelDescription: String? = null,
    val smallIcon: String? = null,
    val stopActionLabel: String? = null,
) {
    /** Whether any field is set, so an all-blank section behaves as absent. */
    val isEmpty: Boolean
        get() = listOf(title, text, channelName, channelDescription, smallIcon, stopActionLabel)
            .all { it == null }

    val resolvedTitle: String get() = title ?: DEFAULT_TITLE
    val resolvedText: String get() = text ?: DEFAULT_TEXT
    val resolvedChannelName: String get() = channelName ?: DEFAULT_CHANNEL_NAME
    val resolvedChannelDescription: String
        get() = channelDescription ?: DEFAULT_CHANNEL_DESCRIPTION
    val resolvedStopActionLabel: String get() = stopActionLabel ?: DEFAULT_STOP_ACTION_LABEL

    /**
     * Writes every field, removing the ones that are not set, so a later
     * start with fewer fields does not inherit the earlier start's wording.
     */
    internal fun writeTo(editor: SharedPreferences.Editor) {
        fun put(key: String, value: String?) {
            if (value == null) editor.remove(key) else editor.putString(key, value)
        }
        put(KEY_TITLE, title)
        put(KEY_TEXT, text)
        put(KEY_CHANNEL_NAME, channelName)
        put(KEY_CHANNEL_DESCRIPTION, channelDescription)
        put(KEY_SMALL_ICON, smallIcon)
        put(KEY_STOP_ACTION_LABEL, stopActionLabel)
    }

    companion object {
        const val DEFAULT_TITLE = "Mesh Active"
        const val DEFAULT_TEXT = "Offline mesh networking is running"
        const val DEFAULT_CHANNEL_NAME = "Mesh Networking"
        const val DEFAULT_CHANNEL_DESCRIPTION = "Keeps mesh networking active in the background"
        const val DEFAULT_STOP_ACTION_LABEL = "Stop"

        /** The key of this section in the config JSON. */
        const val CONFIG_KEY = "androidNotification"

        internal const val PREFS_NAME = "com.offlineprotocol.mesh_notification"
        private const val KEY_TITLE = "title"
        private const val KEY_TEXT = "text"
        private const val KEY_CHANNEL_NAME = "channelName"
        private const val KEY_CHANNEL_DESCRIPTION = "channelDescription"
        private const val KEY_SMALL_ICON = "smallIcon"
        private const val KEY_STOP_ACTION_LABEL = "stopActionLabel"

        /**
         * Reads the `androidNotification` section of a whole config, or null
         * when it is absent or sets nothing.
         */
        fun fromConfig(config: JSONObject): MeshNotificationConfig? =
            fromJson(config.optJSONObject(CONFIG_KEY))

        /** Reads one `androidNotification` object, or null when it sets nothing. */
        fun fromJson(json: JSONObject?): MeshNotificationConfig? {
            if (json == null) return null
            fun read(key: String): String? =
                (json.opt(key) as? String)?.trim()?.takeIf { it.isNotEmpty() }
            return MeshNotificationConfig(
                title = read(KEY_TITLE),
                text = read(KEY_TEXT),
                channelName = read(KEY_CHANNEL_NAME),
                channelDescription = read(KEY_CHANNEL_DESCRIPTION),
                smallIcon = read(KEY_SMALL_ICON),
                stopActionLabel = read(KEY_STOP_ACTION_LABEL),
            ).takeUnless { it.isEmpty }
        }

        /** Reads what [writeTo] stored, or null when nothing was stored. */
        internal fun readFrom(prefs: SharedPreferences): MeshNotificationConfig? {
            fun read(key: String): String? = prefs.getString(key, null)
            return MeshNotificationConfig(
                title = read(KEY_TITLE),
                text = read(KEY_TEXT),
                channelName = read(KEY_CHANNEL_NAME),
                channelDescription = read(KEY_CHANNEL_DESCRIPTION),
                smallIcon = read(KEY_SMALL_ICON),
                stopActionLabel = read(KEY_STOP_ACTION_LABEL),
            ).takeUnless { it.isEmpty }
        }
    }
}
