package com.offlineprotocol.ble

import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothGattService
import android.bluetooth.BluetoothProfile
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import com.offlineprotocol.BleAppTag
import com.offlineprotocol.mesh.MeshController
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadow.api.Shadow
import org.robolectric.shadows.ShadowBluetoothDevice
import org.robolectric.shadows.ShadowBluetoothGatt
import uniffi.offline_protocol.OfflineProtocol
import java.time.Duration
import java.util.UUID

/**
 * The app behind a live link quits, restarts, or starts over with a new
 * identity. The link survives it, and the handshake that named the peer ran
 * once, so this side kept the old identity until the link happened to drop.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], shadows = [RecordingGatt::class])
class ServiceChangedTest {

    private val serviceUuid = UUID.fromString("6E400001-B5A3-F393-E0A9-E50E24DCCA9E")
    private val messageUuid = UUID.fromString("6E400002-B5A3-F393-E0A9-E50E24DCCA9E")
    private val deviceIdUuid = UUID.fromString("6E400003-B5A3-F393-E0A9-E50E24DCCA9E")
    private val identityUuid = UUID.fromString("6E400004-B5A3-F393-E0A9-E50E24DCCA9E")
    private val appTagUuid = UUID.fromString("6E400005-B5A3-F393-E0A9-E50E24DCCA9E")
    private val address = "AA:BB:CC:DD:EE:01"
    private val elsewhere = "AA:BB:CC:DD:EE:02"
    private val host = FakeHost()

    private val client = CentralGattClient(
        bleHandler = Handler(Looper.getMainLooper()),
        serviceUuid = serviceUuid,
        messageCharUuid = messageUuid,
        deviceIdCharUuid = deviceIdUuid,
        identityCharUuid = identityUuid,
        appTagCharUuid = appTagUuid,
        appTag = BleAppTag.compute("our-app"),
        host = host,
        // The real one is in the native library. An assertion here is the
        // address it proves.
        verifyAssertion = { it.toString(Charsets.UTF_8) },
    )

    private val gatt: BluetoothGatt = ShadowBluetoothGatt.newInstance(ShadowBluetoothDevice.newInstance(address))
    private val shadow: RecordingGatt = Shadow.extract(gatt)

    private fun service(deviceId: String? = null, tag: ByteArray? = null) =
        BluetoothGattService(serviceUuid, BluetoothGattService.SERVICE_TYPE_PRIMARY).apply {
            for (uuid in listOfNotNull(messageUuid, deviceIdUuid, identityUuid, appTagUuid.takeIf { tag != null })) {
                val characteristic = BluetoothGattCharacteristic(
                    uuid,
                    BluetoothGattCharacteristic.PROPERTY_READ,
                    BluetoothGattCharacteristic.PERMISSION_READ,
                )
                @Suppress("DEPRECATION")
                characteristic.value = if (uuid == appTagUuid) tag else deviceId?.toByteArray()
                if (uuid == messageUuid) {
                    characteristic.addDescriptor(
                        BluetoothGattDescriptor(PeripheralGattServer.CCCD_UUID, BluetoothGattDescriptor.PERMISSION_WRITE)
                    )
                }
                addCharacteristic(characteristic)
            }
        }

    private fun answerLastRead() {
        client.callback.onCharacteristicRead(gatt, shadow.reads.last(), BluetoothGatt.GATT_SUCCESS)
        idle()
    }

    private fun setInstanceId(service: BluetoothGattService, id: Int) {
        BluetoothGattService::class.java.getMethod("setInstanceId", Int::class.javaPrimitiveType).invoke(service, id)
    }

    private fun idle() = shadowOf(Looper.getMainLooper()).idle()

    /** Discovery and the MTU exchange, up to the device id read. */
    private fun discovered() {
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_SUCCESS)
        client.callback.onMtuChanged(gatt, 247, BluetoothGatt.GATT_SUCCESS)
        idle()
    }

    private fun subscribed() {
        val cccd = BluetoothGattDescriptor(PeripheralGattServer.CCCD_UUID, BluetoothGattDescriptor.PERMISSION_WRITE)
        client.callback.onDescriptorWrite(gatt, cccd, BluetoothGatt.GATT_SUCCESS)
        idle()
    }

    /** A link that finished its handshake with `off1old`. */
    private fun readyLink() {
        shadow.registered += service()
        host.connections.registerGatt(address, gatt)
        host.connections.markClientEstablished(address)
        discovered()
        host.connections.setDeviceIdentifier(address, "off1old")
        subscribed()
        assertTrue(client.isLinkReady(address))
        shadow.discoveries = 0
        shadow.reads.clear()
        host.drains = 0
    }

    @Test
    fun `a ready link whose peer changed its services runs the handshake again`() {
        readyLink()

        client.callback.onServiceChanged(gatt)
        idle()

        assertEquals("the platform asks for a new discovery", 1, shadow.discoveries)
        assertFalse("nothing is written while nobody knows who is there", client.isLinkReady(address))

        discovered()
        assertEquals("and the identity is read again", listOf(deviceIdUuid), shadow.reads.map { it.uuid })
        subscribed()
        assertTrue(client.isLinkReady(address))
        assertEquals(1, host.drains)
        assertFalse("the link itself was never dropped", shadow.closed)
    }

    @Test
    fun `a change during the handshake is looked at when the handshake ends`() {
        shadow.registered += service()
        host.connections.registerGatt(address, gatt)
        discovered()

        client.callback.onServiceChanged(gatt)
        idle()
        assertEquals("one GATT operation at a time", 0, shadow.discoveries)

        subscribed()
        assertEquals(1, shadow.discoveries)
        assertFalse(client.isLinkReady(address))

        discovered()
        subscribed()
        assertTrue("the second handshake settles it", client.isLinkReady(address))
        assertEquals(1, shadow.discoveries)
    }

    @Test
    fun `a peer whose app is between two runs is redialled, not ignored`() {
        readyLink()
        shadow.registered.clear()

        client.callback.onServiceChanged(gatt)
        idle()
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_SUCCESS)
        idle()

        assertTrue("the link to nobody is dropped", shadow.closed)
        assertEquals("a device to ignore for five minutes is a stranger", emptyList<String>(), host.nonMesh)

        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals("the redial asks for the device again", 1, host.adapterAsked)

        // The redial finds the app still away: still not a stranger.
        host.connections.registerGatt(address, gatt)
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_SUCCESS)
        assertEquals(emptyList<String>(), host.nonMesh)
    }

    @Test
    fun `a stranger without the service is still ignored`() {
        host.connections.registerGatt(address, gatt)
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_SUCCESS)
        assertEquals(listOf(address), host.nonMesh)
    }

    @Test
    fun `a discovery that cannot start drops the link instead`() {
        readyLink()
        shadow.discoverResult = false

        client.callback.onServiceChanged(gatt)
        idle()

        assertTrue(shadow.closed)
    }

    @Test
    fun `a second handshake that fails partway is redialled`() {
        val failures = mapOf<String, () -> Unit>(
            "discovery" to { client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_FAILURE) },
            "the device id read" to {
                discovered()
                client.callback.onCharacteristicRead(gatt, service().getCharacteristic(deviceIdUuid), BluetoothGatt.GATT_FAILURE)
            },
            "the identity read" to {
                discovered()
                client.callback.onCharacteristicRead(gatt, service().getCharacteristic(identityUuid), BluetoothGatt.GATT_FAILURE)
            },
        )
        for ((step, fail) in failures) {
            shadow.registered.clear()
            shadow.closed = false
            readyLink()
            val asked = host.adapterAsked
            client.callback.onServiceChanged(gatt)
            idle()
            fail()
            idle()
            assertTrue("$step: the link is dropped", shadow.closed)
            assertTrue("$step: and still ours, so its end is seen", host.connections.getGatt(address) === gatt)

            client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(61))
            assertEquals("$step: the peer is announced, so it is redialled", asked + 1, host.adapterAsked)
        }
    }

    @Test
    fun `a second handshake nobody answers is redialled`() {
        readyLink()
        client.callback.onServiceChanged(gatt)
        idle()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(19))
        assertFalse(shadow.closed)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(2))
        assertTrue(shadow.closed)
        assertTrue("dropped to be redialled, not for good", host.connections.getGatt(address) === gatt)
    }

    @Test
    fun `a finished second handshake is left alone by its deadline`() {
        readyLink()
        client.callback.onServiceChanged(gatt)
        idle()
        discovered()
        subscribed()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(30))
        assertFalse(shadow.closed)
        assertTrue(client.isLinkReady(address))
    }

    /** [ours] and [known] on one phone, and who the handshake goes on with. */
    private fun chooseBetween(ours: BluetoothGattService?, known: BluetoothGattService, other: BluetoothGattService? = null): BluetoothGattService {
        listOfNotNull(other, known, ours).forEachIndexed { index, it -> setInstanceId(it, index + 1); shadow.registered += it }
        discovered()
        val reads = shadow.registered.size * 2
        while (shadow.reads.size < reads) answerLastRead()
        answerLastRead()
        assertEquals("then the handshake", reads + 1, shadow.reads.size)
        return shadow.reads.last().service
    }

    private val ours get() = service(deviceId = "off1ours", tag = BleAppTag.compute("our-app"))
    private val known get() = service(deviceId = "off1old", tag = BleAppTag.compute("another-app"))
    private val third get() = service(deviceId = "off1third", tag = BleAppTag.compute("a-third-app"))

    /** The link settled on another app while ours restarted. Ours is back, and
     *  its hello was refused. */
    @Test
    fun `a second handshake comes back to our own app`() {
        readyLink()
        client.readIdentityAgain(address)
        shadow.registered.clear()
        val back = ours
        assertTrue(chooseBetween(back, known) === back)
        answerLastRead()
        answerLastRead()
        assertTrue("on a new link", shadow.closed)
        assertTrue(host.connections.isDialHeld(address, SystemClock.elapsedRealtime()))
    }

    @Test
    fun `without our own app a second handshake asks the peer it has`() {
        readyLink()
        client.callback.onServiceChanged(gatt)
        idle()
        shadow.registered.clear()
        val still = known
        assertTrue(chooseBetween(null, still, other = third) === still)
    }

    /** Another app dialled us and said hello, so the link is its peer's. Then
     *  somebody else says hello on it. */
    private fun dialBack() {
        host.connections.trackServerConnection(address)
        host.connections.setDeviceIdentifier(address, "off1old")
        // The dial goes through, so the connection made for it exists.
        host.onAdapterAsked = { host.connections.registerGatt(address, gatt) }
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
    }

    @Test
    fun `a late answer from an instance passed over is not the handshake's`() {
        dialBack()
        val back = ours
        val other = known
        assertTrue(chooseBetween(back, other) === back)
        val reads = shadow.reads.size
        client.callback.onCharacteristicRead(gatt, other.getCharacteristic(deviceIdUuid), BluetoothGatt.GATT_FAILURE)
        idle()
        assertFalse("nor its failure the link's", shadow.closed)
        client.callback.onCharacteristicRead(gatt, other.getCharacteristic(deviceIdUuid), BluetoothGatt.GATT_SUCCESS)
        idle()
        assertEquals("the identity is not read on it either", reads, shadow.reads.size)
    }

    @Test
    fun `a dial back goes to our own app if it is there`() {
        dialBack()
        val back = ours
        assertTrue(chooseBetween(back, known) === back)
    }

    @Test
    fun `a dial back finds the peer it asks after before a third app`() {
        dialBack()
        val still = known
        assertTrue(chooseBetween(null, still, other = third) === still)
    }

    @Test
    fun `an ordinary connection still chooses our own app`() {
        host.connections.setDeviceIdentifier(address, "off1known")
        val known = service(deviceId = "off1known", tag = BleAppTag.compute("another-app"))
        val ours = service(deviceId = "off1ours", tag = BleAppTag.compute("our-app"))
        setInstanceId(known, 7)
        setInstanceId(ours, 9)
        shadow.registered += listOf(known, ours)
        host.connections.registerGatt(address, gatt)
        discovered()
        answerLastRead()
        answerLastRead()
        assertEquals(listOf(appTagUuid, appTagUuid, deviceIdUuid), shadow.reads.map { it.uuid })
        assertEquals(9, client.handshakeService(gatt)?.instanceId)
    }

    /** Once the question is given up, the next connection here is an ordinary
     *  one and chooses our own app. */
    @Test
    fun `asking after a peer ends with the connection made for it`() {
        host.connections.trackServerConnection(address)
        host.connections.setDeviceIdentifier(address, "off1known")
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMinutes(3))

        val known = service(deviceId = "off1known", tag = BleAppTag.compute("another-app"))
        val ours = service(deviceId = "off1ours", tag = BleAppTag.compute("our-app"))
        setInstanceId(known, 7)
        setInstanceId(ours, 9)
        shadow.registered += listOf(known, ours)
        host.connections.registerGatt(address, gatt)
        discovered()
        answerLastRead()
        answerLastRead()
        assertEquals("no device id is read to choose", listOf(appTagUuid, appTagUuid, deviceIdUuid), shadow.reads.map { it.uuid })
        assertEquals(9, client.handshakeService(gatt)?.instanceId)
    }

    /** From discovery to the end, with whatever the peer serves now. */
    private fun handshake(readFrom: Int = shadow.reads.size) {
        discovered()
        var answered = readFrom
        while (shadow.reads.size > answered && !shadow.closed) {
            answered = shadow.reads.size
            answerLastRead()
        }
    }

    /** The app the link is with restarts while another SDK app stays open. */
    @Test
    fun `a second handshake that finds somebody else redials instead of taking over`() {
        readyLink()
        shadow.registered.clear()
        shadow.registered += service(deviceId = "off1other")

        client.callback.onServiceChanged(gatt)
        idle()
        handshake()

        assertTrue("the link is dropped to be redialled", shadow.closed)
        assertTrue(host.connections.getGatt(address) === gatt)
        assertEquals("the peer is not given up", "off1old", host.connections.deviceIdForAddress(address))
        assertEquals(emptyList<String>(), host.displaced)
        assertEquals("off1old", host.connections.knownPeerFor(address))
    }

    @Test
    fun `the redial releases a peer that is gone`() {
        host.connections.setDeviceIdentifier(address, "off1old")
        host.connections.askAfterKnownPeer(address, now = 0, dialFrom = 0, waitUntil = Long.MAX_VALUE)
        shadow.registered += service(deviceId = "off1new")
        host.connections.registerGatt(address, gatt)
        host.connections.markClientEstablished(address)
        handshake()

        assertEquals(listOf("off1old"), host.displaced)
        assertEquals("off1new", host.connections.deviceIdForAddress(address))
        assertNull("the question is answered", host.connections.knownPeerFor(address))
        assertTrue("and stays so, or it is asked again", host.connections.isProvedSince(address, since = 0))
        assertFalse(shadow.closed)
    }

    /** After an iPhone changes address its old one stays mapped, and a redial
     *  of it can be on its way for 20 seconds. */
    @Test
    fun `a second handshake with the same peer keeps its own link`() {
        readyLink()
        shadow.registered.clear()
        shadow.registered += service(deviceId = "off1old")
        host.connections.setDeviceIdentifier(elsewhere, "off1old")
        host.connections.registerGatt(elsewhere, ShadowBluetoothGatt.newInstance(ShadowBluetoothDevice.newInstance(elsewhere)))

        client.callback.onServiceChanged(gatt)
        idle()
        handshake()
        assertFalse("the working link is not the duplicate", shadow.closed)
        subscribed()
        assertTrue(client.isLinkReady(address))
    }

    @Test
    fun `an address is held for the peer a redial asks after`() {
        val connections = host.connections
        connections.askAfterKnownPeer(address, now = 0, dialFrom = 50, waitUntil = 100)
        assertNull("nobody was there", connections.knownPeerFor(address))
        assertFalse(connections.isDialHeld(address, now = 49))

        connections.setDeviceIdentifier(address, "off1old")
        connections.askAfterKnownPeer(address, now = 0, dialFrom = 50, waitUntil = 100)
        assertTrue("its app is given time to come back", connections.isDialHeld(address, now = 49))
        assertFalse(connections.isDialHeld(address, now = 50))
        assertEquals("off1old" to 100L, connections.peerWaitedFor(address, now = 99))
        connections.askAfterKnownPeer(address, now = 60, dialFrom = 60, waitUntil = 160)
        assertEquals("asked again, the first question's time holds", "off1old" to 100L, connections.peerWaitedFor(address, now = 99))
        assertNull("not for good", connections.peerWaitedFor(address, now = 100))
        assertEquals("the next connection still asks after it", "off1old", connections.knownPeerFor(address))
        connections.stopAskingAfter(address)
        assertNull(connections.knownPeerFor(address))

        // Given up and unmapped, nobody is asked after it any more.
        connections.askAfterKnownPeer(address, now = 0, dialFrom = 50, waitUntil = 100)
        connections.removeIdentifiersForAddress(address)
        assertNull(connections.knownPeerFor(address))
        assertFalse(connections.isDialHeld(address, now = 49))
    }

    /** The redial connects, and its handshake fails. The end of the asking is
     *  not an answer, and the hello that was refused is not repeated. */
    @Test
    fun `a redial that fails after connecting leaves the question open`() {
        readyLink()
        host.onAdapterAsked = { host.connections.registerGatt(address, gatt) }
        client.disconnectToRedial(gatt, holdDial = true)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        idle()
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        val asked = host.adapterAsked
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_CONNECTED)
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_FAILURE)
        idle()
        assertNull("closed for good, as a first handshake is", host.connections.getGatt(address))

        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(12))
        assertEquals(asked + 1, host.adapterAsked)
    }

    /** The first handshake's proof does not say the second is past its read. */
    @Test
    fun `a hello refused before a second handshake reads the identity costs no third`() {
        readyLink()
        host.connections.markProved(address, SystemClock.elapsedRealtime())
        // The hello comes later: a proof as new as the hello answers it.
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1))
        client.callback.onServiceChanged(gatt)
        idle()
        discovered()
        client.readIdentityAgain(address)
        idle()
        host.connections.markProved(address, SystemClock.elapsedRealtime())
        subscribed()
        assertTrue(client.isLinkReady(address))
        assertEquals(1, shadow.discoveries)
    }

    /** The read fails because the link dropped, and is handled after it. */
    @Test
    fun `a failure handled after the disconnect does not end the asking`() {
        for (reread in listOf(true, false)) {
            shadow.registered.clear()
            readyLink()
            if (reread) {
                client.callback.onServiceChanged(gatt)
                idle()
                discovered()
                client.disconnectToRedial(gatt, holdDial = true)
            } else {
                client.disconnectToRedial(gatt, holdDial = true)
            }
            client.callback.onCharacteristicRead(gatt, service().getCharacteristic(deviceIdUuid), BluetoothGatt.GATT_FAILURE)
            client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
            idle()
            assertEquals("off1old", host.connections.knownPeerFor(address))
            assertTrue(host.connections.isDialHeld(address, SystemClock.elapsedRealtime()))
            client.forgetLink(address)
            host.connections.removeIdentifiersForAddress(address)
        }
    }

    /** Its hello was refused while our own first handshake was running, and
     *  that handshake fails: nobody was proved, and nobody else will ask. */
    @Test
    fun `a first handshake that fails leaves a refused hello's question open`() {
        host.connections.setDeviceIdentifier(address, "off1old")
        host.connections.trackServerConnection(address)
        host.connections.registerGatt(address, gatt)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_CONNECTED)
        idle()
        client.readIdentityAgain(address)
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_FAILURE)
        idle()
        assertNull(host.connections.getGatt(address))
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(7))
        assertEquals(1, host.adapterAsked)

        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMinutes(5))
        assertEquals("and not for ever", 3, host.adapterAsked)
    }

    /** What answered the first says nothing about one that came after it. */
    @Test
    fun `a newer hello is not answered by an older proof`() {
        host.connections.setDeviceIdentifier(address, "off1old")
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1))
        host.connections.markProved(address, SystemClock.elapsedRealtime())
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1))
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals(1, host.adapterAsked)
    }

    @Test
    fun `an answer ends the question`() {
        host.connections.setDeviceIdentifier(address, "off1old")
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(2))
        host.connections.markProved(address, SystemClock.elapsedRealtime())
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(20))
        assertEquals(0, host.adapterAsked)
    }

    /** Evicted to free a slot, an address is not dialled for an old hello. */
    @Test
    fun `a peer given up is not dialled for a question still waiting`() {
        host.connections.setDeviceIdentifier(address, "off1old")
        client.readIdentityAgain(address)
        client.forgetLink(address)
        host.connections.removeIdentifiersForAddress(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(20))
        assertEquals(0, host.adapterAsked)
    }

    /** The first handshake reads the identity anyway. */
    @Test
    fun `a hello refused during the first handshake costs no second one`() {
        shadow.registered += service(deviceId = "off1old")
        host.connections.setDeviceIdentifier(address, "off1old")
        host.connections.registerGatt(address, gatt)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_CONNECTED)
        idle()
        client.readIdentityAgain(address)
        val before = shadow.discoveries
        handshake()
        subscribed()
        assertTrue(client.isLinkReady(address))
        assertEquals(before, shadow.discoveries)
    }

    /** The link was up when the hello asked, and dropped before its turn. */
    @Test
    fun `a question waiting for its turn does not dial over a redial`() {
        readyLink()
        client.readIdentityAgain(address)
        discovered()
        subscribed()
        client.readIdentityAgain(address)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(4))
        client.disconnectToRedial(gatt, holdDial = true)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        idle()
        val asked = host.adapterAsked
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(3))
        assertEquals(asked, host.adapterAsked)
        assertTrue(host.connections.isDialHeld(address, SystemClock.elapsedRealtime()))
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(3))
        assertEquals("the redial, in its own time", asked + 1, host.adapterAsked)
    }

    /** The redial waits to give the peer time to come back. A hello from
     *  another app must not make this side dial at once. */
    @Test
    fun `a hello does not hurry a pending redial`() {
        readyLink()
        client.disconnectToRedial(gatt)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        idle()
        val asked = host.adapterAsked
        client.readIdentityAgain(address)
        idle()
        assertEquals(asked, host.adapterAsked)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals("the redial, in its own time", asked + 1, host.adapterAsked)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(10))
        assertEquals("which never got an answer, so the hello asks", asked + 2, host.adapterAsked)
    }

    /** The deadline drops the link while an operation is pending, and the
     *  stack fails that operation around the disconnect. */
    @Test
    fun `a late failure does not cancel the redial`() {
        readyLink()
        client.callback.onServiceChanged(gatt)
        idle()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(21))
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_FAILURE)
        idle()
        assertTrue("its disconnect is still awaited", host.connections.getGatt(address) === gatt)

        val asked = host.adapterAsked
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals(asked + 1, host.adapterAsked)
    }

    /** The phones lost each other for a moment. Another app's hello can come
     *  before the redial. */
    @Test
    fun `an ordinary drop holds the address for its peer until the redial`() {
        readyLink()
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        idle()
        val now = SystemClock.elapsedRealtime()
        assertEquals("off1old", host.connections.peerWaitedFor(address, now)?.first)
        assertFalse("and is dialled as soon as it is seen", host.connections.isDialHeld(address, now))
    }

    /** A drop to ask keeps its own time: the disconnect must not cut it. */
    @Test
    fun `the disconnect of a drop to ask keeps the dial held`() {
        readyLink()
        client.disconnectToRedial(gatt, holdDial = true)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        idle()
        assertTrue(host.connections.isDialHeld(address, SystemClock.elapsedRealtime()))
    }

    @Test
    fun `a drop decided after its disconnect leaves the redial alone`() {
        readyLink()
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        client.disconnectToRedial(gatt, holdDial = true)
        idle()
        assertFalse(host.connections.isDialHeld(address, SystemClock.elapsedRealtime()))
        val asked = host.adapterAsked
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals(asked + 1, host.adapterAsked)
    }

    /** The disconnect is handled while the drop is still being decided, so
     *  nothing takes the mark back, and the link after it cannot be closed. */
    @Test
    fun `a redial decided too late does not protect the next link`() {
        readyLink()
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        client.disconnectToRedial(gatt, holdDial = true)
        idle()

        host.connections.registerGatt(address, gatt)
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_CONNECTED)
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_FAILURE)
        idle()
        assertNull("a first handshake that fails frees its slot", host.connections.getGatt(address))
    }

    @Test
    fun `a deadline ends with its link`() {
        readyLink()
        client.callback.onServiceChanged(gatt)
        idle()
        client.callback.onConnectionStateChange(gatt, 0, BluetoothProfile.STATE_DISCONNECTED)
        idle()
        host.connections.registerGatt(address, gatt)
        shadow.closed = false
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(21))
        assertFalse("the next link is not dropped for the last one's handshake", shadow.closed)
    }

    @Test
    fun `hellos that keep naming somebody else cost one handshake per interval`() {
        readyLink()
        client.readIdentityAgain(address)
        discovered()
        subscribed()
        assertEquals(1, shadow.discoveries)

        repeat(10) { client.readIdentityAgain(address) }
        idle()
        assertEquals("the link is left to carry", 1, shadow.discoveries)
        assertTrue(client.isLinkReady(address))

        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals("and the last question is still asked, once", 2, shadow.discoveries)
    }

    @Test
    fun `a first handshake that fails is closed for good`() {
        shadow.registered += service()
        host.connections.registerGatt(address, gatt)
        client.callback.onServicesDiscovered(gatt, BluetoothGatt.GATT_FAILURE)
        idle()
        assertTrue(shadow.closed)
        assertNull(host.connections.getGatt(address))
    }

    @Test
    fun `a hello naming somebody else makes a ready link read the identity again`() {
        readyLink()
        client.readIdentityAgain(address)
        assertEquals(1, shadow.discoveries)
        assertFalse(client.isLinkReady(address))

        discovered()
        subscribed()
        assertTrue(client.isLinkReady(address))
    }

    @Test
    fun `a hello naming somebody else on a link we did not dial is dialled back`() {
        host.connections.setDeviceIdentifier(address, "off1known")
        client.readIdentityAgain(address)
        assertEquals("its app is given time to come back", 0, host.adapterAsked)
        assertEquals("off1known", host.connections.peerWaitedFor(address, SystemClock.elapsedRealtime())?.first)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))
        assertEquals(1, host.adapterAsked)
        assertEquals(0, shadow.discoveries)
    }

    @Test
    fun `a new identity at an address lets the old one go`() {
        host.connections.registerGatt(address, gatt)
        host.connections.markClientEstablished(address)
        host.connections.setDeviceIdentifier(address, "off1old")
        host.outboundQueue.enqueue("off1old", byteArrayOf(1))
        host.pendingInbound.enqueue(address, byteArrayOf(2))

        client.releaseDisplacedPeer(address, "off1old", provedNow = "off1new")
        host.connections.setDeviceIdentifier(address, "off1new")

        assertEquals("the core hears the old peer is lost", 1, host.coreCalls)
        assertEquals(listOf("off1old"), host.displaced)
        assertNull("nothing for the old peer goes to whoever is there now", host.connections.addressForDevice("off1old"))
        assertFalse(host.outboundQueue.hasPending("off1old"))
        assertTrue("what the new peer wrote is still waiting for its name", host.pendingInbound.hasPending(address))
        assertEquals(address, host.connections.addressForDevice("off1new"))
    }

    @Test
    fun `an old identity with a link elsewhere is not lost`() {
        host.connections.setDeviceIdentifier(address, "off1old")
        host.connections.setDeviceIdentifier(elsewhere, "off1old")
        host.connections.trackServerConnection(elsewhere)

        client.releaseDisplacedPeer(address, "off1old", provedNow = "off1new")

        assertEquals(0, host.coreCalls)
        assertEquals(elsewhere, host.connections.addressForDevice("off1old"))
        assertNull(host.connections.deviceIdForAddress(address))
    }

    @Test
    fun `a mapping is live only while the link that proved it is up`() {
        val connections = host.connections
        connections.setDeviceIdentifier(address, "off1old")
        assertFalse("kept from an ended link", connections.isMappingLive(address))

        // A new central connects at the same address. That alone proves
        // nothing: its hello is what says who it is.
        connections.trackServerConnection(address)
        assertFalse(connections.isMappingLive(address))
        connections.markServerLinkProved(address)
        assertTrue("two SDK apps share one link, and the first to say hello keeps it", connections.isMappingLive(address))

        connections.untrackServerConnection(address)
        assertFalse(connections.isMappingLive(address))
        connections.markServerLinkProved(address)
        assertFalse("there is no server link to prove", connections.isMappingLive(address))

        connections.registerGatt(address, gatt)
        connections.markClientEstablished(address)
        assertTrue(connections.isMappingLive(address))
        connections.removeGatt(address)
        assertFalse(connections.isMappingLive(address))
    }

    private class FakeHost : CentralGattClient.Host {
        var drains = 0
        var coreCalls = 0
        var adapterAsked = 0
        var onAdapterAsked: () -> Unit = {}
        val nonMesh = mutableListOf<String>()
        val displaced = mutableListOf<String>()
        override val protocol: OfflineProtocol
            get() {
                coreCalls += 1
                throw IllegalStateException("no core in a JVM test")
            }
        override val connections = MeshConnectionRegistry()
        override val pendingInbound = InboundFragmentBuffer(bleThreadCheck = {})
        override val outboundQueue = OutboundFragmentQueue(bleThreadCheck = {})
        override val meshController = MeshController("self", MeshController.MeshConfig(maxConnections = 4))
        override val bluetoothAdapter: BluetoothAdapter?
            get() {
                adapterAsked += 1
                onAdapterAsked()
                return null
            }
        override val selfDeviceId = "self"
        override fun isShuttingDown() = false
        override fun isRunning() = true
        override fun rssiFor(address: String): Short? = null
        override fun clearRssi(address: String) {}
        override fun markNonMeshDevice(address: String) { nonMesh += address }
        override fun refreshAdvertising(reason: String) {}
        override fun refreshSelfMetrics() {}
        override fun maybeHandleRebalance(trigger: String) {}
        override fun drainAndSendFragments() { drains += 1 }
        override fun onWriteCompleted(address: String) {}
        override fun handleInboundFragment(address: String, data: ByteArray) {}
        override fun onPeerMtuNegotiated(address: String, maxPayload: Int) {}
        override fun onDeviceIdResolved(address: String, deviceId: String) {}
        override fun onPeerGivenUp(address: String, peerId: String) {}
        override fun onPeerDisplaced(peerId: String) { displaced += peerId }
        override fun onStaleAddressDropped(address: String) {}
        override fun connectToDevice(device: BluetoothDevice) {}
    }
}
