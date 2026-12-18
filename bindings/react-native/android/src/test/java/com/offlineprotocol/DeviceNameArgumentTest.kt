package com.offlineprotocol

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/**
 * [ProtocolEngineHostBridge.deviceNameArgument]: a name is a string, and an
 * absent or null one clears it. Anything else is refused by name, never read
 * as a clear, which would erase the name the user gave (ADR 0043).
 */
class DeviceNameArgumentTest {
    private fun name(map: Map<String, Any?>) = ProtocolEngineHostBridge.deviceNameArgument(map)

    @Test
    fun `a string is the name`() {
        assertEquals("Laptop", name(mapOf("name" to "Laptop")))
    }

    @Test
    fun `absent or null clears it`() {
        assertNull(name(emptyMap()))
        assertNull(name(mapOf("name" to null)))
    }

    @Test
    fun `anything else is refused`() {
        for (bad in listOf<Any>(42, 42.0, listOf("Laptop"), mapOf("x" to "y"))) {
            assertThrows(IllegalArgumentException::class.java) { name(mapOf("name" to bad)) }
        }
    }
}
