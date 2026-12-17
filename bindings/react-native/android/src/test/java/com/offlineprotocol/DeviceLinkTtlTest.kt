package com.offlineprotocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/**
 * [ProtocolEngineHostBridge.deviceLinkTtl]: the link-code lifetime arrives
 * beside the other arguments from Flutter and nested in `options` from React
 * Native, as a Double from either. A value that is not a whole 32-bit
 * unsigned number is refused by name, never narrowed into a lifetime the
 * application did not ask for (ADR 0041).
 */
class DeviceLinkTtlTest {
    private fun ttl(map: Map<String, Any?>) = ProtocolEngineHostBridge.deviceLinkTtl(map)

    @Test
    fun `absent means the core's default`() {
        assertNull(ttl(emptyMap()))
        assertNull(ttl(mapOf("options" to emptyMap<String, Any?>())))
        assertNull(ttl(mapOf("ttlSecs" to null)))
    }

    @Test
    fun `flutter sends it at the top level`() {
        assertEquals(120u, ttl(mapOf("ttlSecs" to 120)))
    }

    @Test
    fun `react native nests it in options as a double`() {
        assertEquals(600u, ttl(mapOf("options" to mapOf("ttlSecs" to 600.0))))
    }

    @Test
    fun `the range is the core's to judge`() {
        assertEquals(5u, ttl(mapOf("ttlSecs" to 5.0)))
    }

    @Test
    fun `a value no lifetime can be is refused`() {
        for (bad in listOf(600.5, -1.0, Double.NaN, Double.POSITIVE_INFINITY, 4_294_967_296.0)) {
            assertThrows(IllegalArgumentException::class.java) { ttl(mapOf("ttlSecs" to bad)) }
        }
        assertThrows(IllegalArgumentException::class.java) { ttl(mapOf("ttlSecs" to "600")) }
    }
}
