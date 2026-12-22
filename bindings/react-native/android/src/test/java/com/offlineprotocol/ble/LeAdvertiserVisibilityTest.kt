package com.offlineprotocol.ble

import android.bluetooth.BluetoothManager
import android.bluetooth.le.AdvertiseData
import android.content.Context
import android.os.Handler
import android.os.Looper
import com.offlineprotocol.ProtocolEngineHost
import com.offlineprotocol.bleVisibilityIsHidden
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.time.Duration

/**
 * A hidden device is never on air.
 *
 * The property is about every path that revives advertising, not about the
 * call that hides: a refresh on a link change, the deferred start after the
 * GATT service registers and a start from the facade's adapter recovery all
 * end in [LeAdvertiser.start], and each would put a hidden phone back on air
 * if the mode were checked anywhere but there.
 *
 * The probe is the one `LeAdvertiserTest` uses: `buildAdvertiseData` is called
 * inside `start`, past every gate, so it counts the starts that reached the
 * platform call.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class LeAdvertiserVisibilityTest {

    private class FakeHost(var gattReady: Boolean) : LeAdvertiser.Host {
        var advertiseDataBuilds = 0

        override fun isGattServerReady(): Boolean = gattReady
        override fun buildAdvertiseData(): AdvertiseData {
            advertiseDataBuilds++
            return AdvertiseData.Builder().build()
        }
        override fun buildScanResponse(): AdvertiseData = AdvertiseData.Builder().build()
        override fun refreshPublishedIdentity() {}
        override fun shouldLog(key: String, intervalMs: Long): Boolean = true
    }

    private val host = FakeHost(gattReady = true)
    private val advertiser = LeAdvertiser(
        bleHandler = Handler(Looper.getMainLooper()),
        host = host,
        diagnosticEmitter = { _, _, _ -> },
    ).also {
        it.attachAdvertiser(
            ((RuntimeEnvironment.getApplication() as Context)
                .getSystemService(Context.BLUETOOTH_SERVICE) as BluetoothManager)
                .adapter!!
                .bluetoothLeAdvertiser,
        )
    }

    /** Runs every delayed restart the advertiser has scheduled. */
    private fun runScheduledRestarts() {
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMinutes(2))
    }

    @Test
    fun `a hidden device does not start advertising`() {
        advertiser.setHidden(true)

        advertiser.start("start")

        assertEquals(0, host.advertiseDataBuilds)
        assertTrue(advertiser.hidden)
    }

    @Test
    fun `a refresh does not put a hidden device back on air`() {
        advertiser.setHidden(true)

        advertiser.refresh("link_change")
        runScheduledRestarts()

        assertEquals(0, host.advertiseDataBuilds)
    }

    @Test
    fun `a restart scheduled before hiding does not run after it`() {
        advertiser.start("start")
        assertEquals(1, host.advertiseDataBuilds)
        advertiser.refresh("link_change")

        advertiser.setHidden(true)
        runScheduledRestarts()

        assertEquals(1, host.advertiseDataBuilds)
    }

    @Test
    fun `a start deferred for the GATT service does not run once hidden`() {
        host.gattReady = false
        advertiser.start("start")
        assertEquals(0, host.advertiseDataBuilds)

        advertiser.setHidden(true)
        host.gattReady = true
        advertiser.onGattServerReady()

        assertEquals(0, host.advertiseDataBuilds)
    }

    @Test
    fun `showing the device again starts advertising`() {
        advertiser.setHidden(true)
        advertiser.start("start")
        assertEquals(0, host.advertiseDataBuilds)

        advertiser.setHidden(false)

        assertEquals(1, host.advertiseDataBuilds)
        assertFalse(advertiser.hidden)
    }

    @Test
    fun `hiding a live advertisement lets it start again when shown`() {
        advertiser.start("start")
        assertEquals(1, host.advertiseDataBuilds)

        // Hiding must lower the in-flight gate with the advertisement, or the
        // start that follows showing the device would return at it and the
        // phone would stay invisible after the user asked to be seen.
        advertiser.setHidden(true)
        advertiser.setHidden(false)

        assertEquals(2, host.advertiseDataBuilds)
    }

    @Test
    fun `a new host in the same process keeps the device hidden`() {
        // A React Native reload builds a new module, and with it a new host.
        try {
            ProtocolEngineHost("before-reload") { _, _, _ -> }.setBleVisibility("hidden")
            assertTrue(ProtocolEngineHost.bleHidden)

            val reloaded = ProtocolEngineHost("after-reload") { _, _, _ -> }
            assertTrue(ProtocolEngineHost.bleHidden)

            // A refused value changes nothing.
            assertThrows(IllegalArgumentException::class.java) { reloaded.setBleVisibility("Everyone") }
            assertTrue(ProtocolEngineHost.bleHidden)

            reloaded.setBleVisibility("everyone")
            assertFalse(ProtocolEngineHost.bleHidden)
        } finally {
            ProtocolEngineHost.bleHidden = false
        }
    }

    @Test
    fun `only the two known visibility values are accepted`() {
        assertFalse(bleVisibilityIsHidden("everyone"))
        assertTrue(bleVisibilityIsHidden("hidden"))
        // A typo must be an error, never a phone left visible.
        for (bad in listOf("", "Hidden", "none", "contacts")) {
            assertThrows(IllegalArgumentException::class.java) { bleVisibilityIsHidden(bad) }
        }
    }
}
