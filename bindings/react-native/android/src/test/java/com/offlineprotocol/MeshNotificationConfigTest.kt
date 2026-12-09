package com.offlineprotocol

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/**
 * Pins how the `androidNotification` config section is read. The service
 * falls back to its own wording field by field, so a field misread here
 * silently reverts to "Mesh Active" with no error anywhere.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class MeshNotificationConfigTest {

    @Test
    fun `every field is read from the section`() {
        val config = MeshNotificationConfig.fromConfig(
            JSONObject(
                """
                {"appLabel": "a", "androidNotification": {
                  "title": "Chat is on", "text": "Running", "channelName": "Nearby",
                  "channelDescription": "While it runs", "smallIcon": "ic_stat_mesh",
                  "stopActionLabel": "Turn off"
                }}
                """.trimIndent(),
            ),
        )

        assertEquals(
            MeshNotificationConfig(
                title = "Chat is on",
                text = "Running",
                channelName = "Nearby",
                channelDescription = "While it runs",
                smallIcon = "ic_stat_mesh",
                stopActionLabel = "Turn off",
            ),
            config,
        )
    }

    @Test
    fun `an absent section reads as no wording`() {
        assertNull(MeshNotificationConfig.fromConfig(JSONObject("""{"appLabel": "a"}""")))
    }

    @Test
    fun `blank and non-string fields fall back to the defaults`() {
        val config = MeshNotificationConfig.fromJson(
            JSONObject("""{"title": "  ", "text": 7, "stopActionLabel": " Turn off "}"""),
        )!!

        assertEquals(MeshNotificationConfig.DEFAULT_TITLE, config.resolvedTitle)
        assertEquals(MeshNotificationConfig.DEFAULT_TEXT, config.resolvedText)
        assertEquals("Turn off", config.resolvedStopActionLabel)
    }

    @Test
    fun `the builder reads blank values as unset, like the json`() {
        val built = MeshNotificationConfig.Builder()
            .setTitle(" Chat is on ")
            .setText("   ")
            .setSmallIcon("ic_stat_mesh")
            .build()

        assertEquals(
            MeshNotificationConfig.fromJson(
                JSONObject("""{"title": "Chat is on", "smallIcon": "ic_stat_mesh"}"""),
            ),
            built,
        )
        assertEquals(MeshNotificationConfig.DEFAULT_TEXT, built.resolvedText)
    }

    @Test
    fun `a section that sets nothing reads as no wording`() {
        assertNull(MeshNotificationConfig.fromJson(JSONObject("""{"title": "", "text": null}""")))
    }
}
