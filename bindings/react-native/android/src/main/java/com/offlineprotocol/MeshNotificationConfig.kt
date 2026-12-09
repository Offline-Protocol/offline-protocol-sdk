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
 * [smallIcon] names a drawable resource in the application, such as
 * `ic_stat_mesh`. A name that resolves to nothing keeps the default icon
 * rather than failing the start, because a notification with no valid icon is
 * refused by the system and the keep-alive would go with it.
 *
 * A plain class with an internal constructor, not a `data class`, because it
 * ships in the native Android library. A data class's constructor, `copy` and
 * `componentN` all change signature when a field is added, which breaks every
 * compiled Kotlin caller. A native host builds one with [Builder], where a new
 * field is a new setter and nothing existing moves.
 */
class MeshNotificationConfig internal constructor(
    val title: String? = null,
    val text: String? = null,
    val channelName: String? = null,
    val channelDescription: String? = null,
    val smallIcon: String? = null,
    val stopActionLabel: String? = null,
) {
    /** Whether any field is set, so an all-blank section behaves as absent. */
    val isEmpty: Boolean
        get() = fields().all { it == null }

    val resolvedTitle: String get() = title ?: DEFAULT_TITLE
    val resolvedText: String get() = text ?: DEFAULT_TEXT
    val resolvedChannelName: String get() = channelName ?: DEFAULT_CHANNEL_NAME
    val resolvedChannelDescription: String
        get() = channelDescription ?: DEFAULT_CHANNEL_DESCRIPTION
    val resolvedStopActionLabel: String get() = stopActionLabel ?: DEFAULT_STOP_ACTION_LABEL

    private fun fields(): List<String?> =
        listOf(title, text, channelName, channelDescription, smallIcon, stopActionLabel)

    override fun equals(other: Any?): Boolean =
        other is MeshNotificationConfig && fields() == other.fields()

    override fun hashCode(): Int = fields().hashCode()

    override fun toString(): String =
        "MeshNotificationConfig(title=$title, text=$text, channelName=$channelName, " +
            "channelDescription=$channelDescription, smallIcon=$smallIcon, " +
            "stopActionLabel=$stopActionLabel)"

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

    /**
     * Builds a config for a native host that has no config JSON to read. Each
     * setter takes the same values as the JSON field of the same name, and a
     * blank value counts as not set, exactly as it does there.
     */
    class Builder {
        private var title: String? = null
        private var text: String? = null
        private var channelName: String? = null
        private var channelDescription: String? = null
        private var smallIcon: String? = null
        private var stopActionLabel: String? = null

        fun setTitle(value: String?): Builder = apply { title = value }
        fun setText(value: String?): Builder = apply { text = value }
        fun setChannelName(value: String?): Builder = apply { channelName = value }
        fun setChannelDescription(value: String?): Builder = apply { channelDescription = value }
        fun setSmallIcon(value: String?): Builder = apply { smallIcon = value }
        fun setStopActionLabel(value: String?): Builder = apply { stopActionLabel = value }

        fun build(): MeshNotificationConfig = MeshNotificationConfig(
            title = clean(title),
            text = clean(text),
            channelName = clean(channelName),
            channelDescription = clean(channelDescription),
            smallIcon = clean(smallIcon),
            stopActionLabel = clean(stopActionLabel),
        )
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

        /** A blank value is the same as an absent one, wherever it came from. */
        private fun clean(value: String?): String? = value?.trim()?.takeIf { it.isNotEmpty() }

        /**
         * Reads the `androidNotification` section of a whole config, or null
         * when it is absent or sets nothing.
         */
        @JvmStatic
        fun fromConfig(config: JSONObject): MeshNotificationConfig? =
            fromJson(config.optJSONObject(CONFIG_KEY))

        /** Reads one `androidNotification` object, or null when it sets nothing. */
        @JvmStatic
        fun fromJson(json: JSONObject?): MeshNotificationConfig? {
            if (json == null) return null
            fun read(key: String): String? = clean(json.opt(key) as? String)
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
