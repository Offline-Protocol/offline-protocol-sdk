# Kotlin bridge contract

Covers the generated Kotlin bindings, the native Android surface, and the React
Native Android bridge.

Read [the shared contract](README.md) first. This document covers what is
specific to Kotlin.

## The generated layer

UniFFI produces Kotlin from the interface definition. It is one third of the
artifact set described in [C1](README.md#c1-regenerate-every-binding-together)
and is never regenerated alone.

**The release workflow regenerates the Kotlin and downloads it over the committed
file in the publish job and in the job that builds the Android library.** The
generated artifact, not the committed one, is what ships. Any generation step in CI must therefore go through the same script, or
the released Kotlin and the released Swift were built by different bindgens.

## K1. Platform callbacks arrive on binder threads

Bluetooth GATT callbacks and most Android system callbacks are delivered on
binder threads, not on the main looper and not on your own executor.

Anything they touch is concurrent. Fields read across such a boundary need
explicit visibility guarantees; a `@Volatile` on a status field is load-bearing,
not decorative.

## K2. Nothing blocking on the main looper

FFI calls and socket work must not run on the main looper. A blocking call there
is an application-not-responding report, and the SDK gets the blame for the
freeze regardless of which layer blocked.

A scheduled executor with a fixed-rate schedule runs **gapless on overrun**: if
one tick takes longer than the period, the next fires immediately. For work whose
duration varies, prefer a fixed delay.

## K3. Foreground service lifecycle

A sticky foreground service restart is exempt from the API 31 and later
restriction on starting a foreground service from the background. That exemption
is what makes mesh wake work.

The wake service is referenced by fully-qualified class name string, so a rename
or a package move is not caught by the compiler. Grep for the string.

Invalidation of the service handle is deliberately unsynchronized; the design
tolerates a lost race rather than holding a lock across a platform call.

## K4. Secure storage

The same split as Swift applies, with the same two rules. `MlsSecureStorage.kt`
implements secure storage against Keystore, where adoption of an existing store
is read-through plus claim, never a copy. `ProtocolStateStorage.kt` is the
file-backed protocol-state provider, and its `MAX_VALUE_BYTES` must spell
`8 * 1024 * 1024` exactly, matching
`MAX_PROTOCOL_STATE_RECORD_TRANSFER_BYTES` rather than merely exceeding
anything. See [S6](swift.md#s6-secure-storage) for why that distinction matters
and which Rust guard reads this file.

A logout wipe must clear every namespace the SDK wrote, which is a
bindings-level concern because only the binding knows the platform store layout.

## K5. Config parsing

The React Native Android bridge parses the config object handed down from
JavaScript. It must:

- distinguish an absent field from a field set to the default value, or every
  partial update silently resets what it did not mention (see
  [C6](README.md#c6-config-parsers-must-not-default-to-literals)),
- accept both a nested section and flat keys, with **nested winning**,
- accept both camelCase and snake_case spellings where the surface historically
  did.

The last two are pinned in `ProtocolConfigParserTest.kt`. Add a case there for
every new field rather than trusting the parser's shape.

The first is pinned elsewhere, and the split is not arbitrary. Preserving an
absent field is a property of the **update** path, which reads the live config
and merges, so it cannot be exercised against the parser alone: the module that
performs the merge cannot be instantiated in a plain unit test (see
[Running them locally](#running-them-locally)). The Rust guard
`react_native_bridges_merge_dors_updates_from_the_live_config` pins it instead,
by reading the bridge source. Note the consequence: `ProtocolConfigParserTest.kt`
pins literal defaults at **initial** parse, which is the opposite mechanism, so a
green run there says nothing about partial updates.

## K6. Sticky and one-shot events

Events that fire before JavaScript subscribes are lost. The Android bridge
carries a sticky buffer and a dispatcher for this, covered by
`StickyEventBufferTest.kt` and `StickyEventDispatcherTest.kt`.

Which mechanism applies depends on where the event fires relative to
subscription, not on what it means. See
[C10](README.md#c10-lifecycle-rules-for-event-emission).

## K7. Pinned constant lists

`RelayAnswerPrefixes.kt` holds one of the four copies of the relay-answer
exemption list, pinned in `RelayAnswerPrefixesTest.kt`.

See [C5](README.md#c5-hand-mirrored-constants-must-be-pinned-in-every-language).

## K8. A peer stream's verdict is its preamble, not its connect

`WifiDirectManager` fills the peer-stream slot with Wi-Fi Direct group
sockets and, through `LanPeerDiscovery`, with TCP sockets on the Wi-Fi
network the device is on, framed as [the chapter](../spec/stream-framing.md)
specifies. A
socket's peer is announced to the core only under the address
`verifyIdentityAssertion` derived from its first frame: never on connect, and
never under the socket endpoint or `"go:<ip>"`, which is what this manager
once passed and which put strings into the core's bounded `known_peers`.

Everything between the socket and the core lives in `PeerStreamSockets`,
behind a small host interface, so it runs in CI on loopback sockets. It owes
the shapes P9 describes for Python, with the reasons given there: one
deadline over the whole preamble frame, a per-stream ordered writer (a shared
pool could write two frames to one socket at once and splice them), a write
deadline on progress rather than per frame, and a queue bound that drops only
while the writer is stalled on the peer. It also owes one thing Python gets
from asyncio's single thread: a stream's announcement, deliveries and loss
report run under that stream's lock, so no body reaches the core after its
loss report.

A peer that vanishes without a FIN stays announced until keepalive notices:
15 seconds idle, 5 between probes, 3 probes, and a 30-second
`TCP_USER_TIMEOUT` for a stream holding unacknowledged data, where keepalive
sends no probe. These are the iOS and Python timers, set through
`Os.setsockoptInt` because `java.net.Socket` cannot set them, and only on
Android 10 and later: before API 29 `ParcelFileDescriptor.fromSocket` takes
the socket's own descriptor, so closing it closed the socket. Older versions
keep the OS defaults (two hours idle). The core's acknowledgements are still the real signal that a peer
is gone, as P9 says for the same reason.

A redial ladder starts over only after a stream that carried its peer: a
body after the preamble, or the address held for the keepalive window (30
seconds). A proof alone is not enough, because a stream refused for the one
already held proves its peer too, and a ladder that reset on it redialed every
second while that stream lived. A body alone is too narrow: two peers with a
session may reconnect and send nothing, and every ordinary drop of such a
stream climbed the ladder for good. A group client whose dial is
refused because another stream (a LAN one) holds its owner's address does not
redial at all; it dials the owner again when that stream is lost.

`NsdManager`'s `DiscoveryListener` reports a record found and lost, never
changed. A peer that restarts and publishes the same instance name on a new
port, with no goodbye in between, is an update the listener never delivers,
where iOS hears a changed record and dials. So the LAN carrier dials back any
peer whose announced stream ends while its record is still advertised, on the
usual policy, and a dial that nothing answers resolves the record again
before the redial, which returns the cache's current port. Without both, an
Android phone left the restarted peer to dial it, and dialed the dead port
itself (seen on devices against an advertise-only Python host).

Of two streams for one address, the manager keeps the one the lower address
opened, and the newer of two such: P9's rule, compared by UTF-8 bytes, and
`every_peer_stream_manager_keeps_the_same_stream` pins it to the iOS and
Python copies. Inside a group only the client dials, so the rule reduces to
"newer wins" there, except that a client that is the higher address cannot
supersede its own half-open stream: its reconnect is refused until keepalive
ends the stale one, about thirty seconds (two hours on Android 7 to 9). That is the price of the rule being
one rule; a pair that shares a group and a LAN has two dialers on one link
table (ADR 0028). A client whose stream ends while the group is up reconnects on a doubling
delay, always to the owner the group has at that moment: on a group switch
the new owner's first dial can lose to the old stream still closing, and the
redial is then the only one left. The manager joins a group the system formed, including one that
formed before it started: since Android 10 the connection broadcast is not sticky, so the manager asks
for the group once it is running. With `formGroups` (`wifiDirect.autoAccept`, Android 10 and later)
it also forms one: `WifiDirectGroupFormation` holds the rules (who creates, who joins, the network
name and passphrase, both derived from the application id) and `WifiDirectGroupFormationTest` pins
them. Three behaviours of the radio shaped them and are worth knowing before changing them. A DNS-SD
query by service type alone returns only the PTR record, so the TXT record that carries the address
arrives only for a query that names the instance. A device that owns a group, or is in the middle of
joining one, answers no service discovery query, so two phones often hear each other minutes apart or
not at all; that is why the group is named after the application and not its owner (a joiner needs
nothing from the owner), why a join attempt is cancelled after fifteen seconds (the joiner is
discoverable again; eight seconds cut off the supplicant's retry of a rejected association), why a
device that hears a lower peer creates the group itself after three joins found none (a join the
framework refuses outright counts), and why a device that heard no record still probes a group
owner it sees, at most once a minute. And two groups can form at once, so an owner whose group
stays empty for a randomised 30 to 60 seconds dissolves it and joins before creating again.

A device whose peer-stream listener did not get the group port 8988, because another SDK
application on the phone holds it, never creates a group: a group's clients know only the owner's
address and dial 8988, so they would reach that other application. It listens on a port of its
own, advertises that port in its LAN record, and where the rules say create it joins a nearby owner
or waits. The cost is formation time when it is the lowest address its peers hear: they form the
group only through their takeover, three joins on the backoff, so three to four minutes.

The listener is bound first in `start()`, before the channel, the receiver and discovery, and a
start that throws after the bind unwinds: it stops what it brought up and closes the listener. A
socket stranded by a failed start would hold 8988 for the life of the process, so every later start
would land on a port of its own and this device would never own a group again. The same holds one
level up: an enable stops a manager that is STARTING, not only one that is RUNNING, because a start
over a STARTING manager registers a second receiver and binds a second listener
(`WifiDirectManagerStartUnwindTest`, `stopsBeforeEnable`).

A device alone keeps looking, but less often: service discovery backs off from 15 to 60 seconds
while it hears no record, and the owner probe from one to four minutes while probes find no group
(a Wi-Fi Direct printer or television is an owner no probe joins). Both start over when a record,
a new owner or a new device appears. A device that is a client of any group, the application's or
another (Wi-Fi Direct printing, a screen cast), forms nothing while it lasts.

The group can outlive the process: the framework removes it only when no application on the phone
still holds Wi-Fi P2P. An owner whose application died leaves a group with no listener that
answers no discovery query, and every device that probes it joins a group that carries nothing, then
never runs formation again because it is in a group. Two rules close that: a group under the
application's name that this device owns is removed by `stop()` even when it was adopted at start
rather than created by the run, and a client of such a group leaves it after three dials at the top of
the redial ladder prove nothing (`GroupOwnerRedial.shouldLeave`). Leaving is not enough on its own:
every group of the application has one name, so a join by name lands on whichever owner of it the
supplicant picks (by signal), and the one in sight is the owner just left. The first version rejoined
it ten seconds later, every time. A join cannot be steered away from it: `setDeviceAddress` on a join
by credentials becomes the supplicant's `go_bssid`, which must equal the owner's P2P interface address,
and an application only ever sees device addresses, so a join named that way matches no network. So
the owner left is remembered for five minutes by device address (longer than an owner whose application
comes back takes to dissolve its empty group): it no longer counts as an owner nearby, a join that
lands in its group leaves at once and counts as one that found no group
(`WifiDirectGroupFormation.joinedLeftOwner`, `failedJoinsAfterGroupJoined`; the counters are settled
once the owner is known, never on `CONNECTION_CHANGED`, or each capture would zero them), so a device
that heard a peer creates after three, and its record heard again forgives it. Beside a dead owner the
merge is bounded by that takeover, not guaranteed. The redial goes on after a leave is asked for, so a leave the framework refuses is asked again. A
group paired in the system settings is never removed or left.

`formGroups` is set while stopped; `stop()` undoes what the run did (the service request, the
record, an application group it created or adopted) whatever the flag says by then. `enableTransport('wifiDirect')` with no
configuration keeps the current setting rather than turning formation off.

`PeerStreamSocketsTest` and `PeerStreamFramingTest` pin it, the latter
replaying the chapter's vectors. The group handling itself is not covered in
CI (C9).

## K9. A Bluetooth LE link outlives the app on the other end

Both platforms keep a link up across an app restart: Android because the link
belongs to the Bluetooth process, an iPhone through CoreBluetooth state
restoration. What the link meant does not survive. The new process never
received the hello that named the central, and a subscription the old one
held is gone. Three things in the Android central follow, all found by
restarting the iPhone app beside a linked Android phone
([device runs](kotlin-devices.md)). Each one missing left the pair carrying
nothing, in at least one direction, until the Android app restarted. The
ones after them came from a game that wiped its identity while linked.

- **A send goes over any ready client link to the peer.** A hello maps the
  peer at the address it connected to our server from, where this side holds
  no client link. Sends used to go to that address, and once its central
  stopped being subscribed every one was deferred as "not yet ready" for good,
  beside a ready client link to the same peer. `resolveClientEgressAddress`
  falls back to that link (`ClientEgressAddressTest`).
- **A dial refused as a duplicate still names the server link it proved.**
  The restarted iPhone writes to our server over its restored link with no
  hello. The dial that resolves such writes verifies it, and is then refused
  under ADR 0030 because another link to the iPhone is held. It used to throw
  the proof away with the link, so the writes queued unattributed and the
  dial repeated every 60 seconds. `bindUnmappedServerLink` maps that server
  link first, never rebinding one already mapped, and only while fragments
  written from it wait for a sender: Android reports our own dial to the
  server too, so a server connection alone proves nothing. Like a hello's
  mapping, it then flushes the per-peer MTU, leaving out the payload the
  refused dial staged (`DuplicateClientLinkTest`,
  `StaleAddressDisconnectTest`). Such a server link is never subscribed
  again, so it cannot carry our sends: a client link that drops while it is
  the peer's only other link is redialled, not dropped as stale.
- **A client link that only takes writes is redialled.** `SilentLinkPolicy`
  (`SilentLinkPolicyTest`) and the connection monitor disconnect it and redial
  the same address, so the handshake runs again, hello included. The redial
  is explicit (`disconnectToRedial`): the peer usually also holds a link to
  our server, and the ordinary disconnect path drops the address of a peer
  linked elsewhere instead of redialling it, which left the redial to a fresh
  advertisement. A link is judged only until the peer first answers on it,
  and a peer is redialled once until it is heard from again. A link dead in
  one direction only, while the peer still writes to our server, is not
  caught, and neither is a link the peer answered before it restarted; the
  next rule catches the second on Android 12 and later. The rule, its bounds and those gaps are in
  [the transport lifecycle](../state-machines/transport-lifecycle.md#per-transport-constraints).

- **A peer that changes its services is asked who it is again.**
  `onServiceChanged` (API 31 and later) says that an app on the peer's phone
  quit, came back, or changed its own service, and not which. The link then
  runs the whole handshake again in place: discovery, identity, subscription,
  hello. A peer that is still the same one is announced again, so the
  application may see another `neighbor_discovered` for it, and nothing else
  changes. If somebody else answers, the link is redialled rather than taken
  over: the peer may be an app between two runs with another SDK app open beside
  it. A handshake that never finishes is redialled after 20 seconds. A change
  during a handshake is acted on when it ends, because the chain is one GATT
  operation at a time. When the service is not there, the app is between two
  runs, so the link is dropped and redialled, and the address is not put on the
  five-minute list of devices that are not ours (`ServiceChangedTest`).
- **A connection that asks after a peer gives it time, and prefers our own
  app.** A redial or a dial-back made to learn whether a peer is still there
  (`askAfterKnownPeer`) comes after 5 seconds, and until then nothing dials the
  address (`isDialHeld` in `connectToDevice`): a scan result or a waiting
  fragment would arrive before the peer's app is back and find only another one.
  A hello naming anyone else is refused until it has asked, for at most 15
  seconds, and so it is after an ordinary drop until the redial, which has no
  5 seconds to wait. With several instances there, it and the second handshake take our
  own app's first, then the known peer's (`BleServiceInstanceSelection`). The
  known peer used to come first, and a link that had settled on another app
  while ours restarted stayed with it through every later restart, because the
  other app was the known peer by then (device run of 2027-01-01).
- **A refused hello asks the same question** (`readIdentityAgain`). A hello
  naming another peer than its live link proved is either a second SDK app on
  that phone or the same app under a new identity, and the hello cannot say
  which. So it rebinds nothing, and this side reads the Identity characteristic
  again, dialling back if the link was not its own. The hello is the only sign
  below API 31, where `onServiceChanged` does not exist, and on Android 17 that
  callback did not fire in five identity changes on 2026-12-28 either. The hello
  is not repeated, so the question stays open until a handshake or a hello has
  proved somebody there, for at most three tries in two minutes: a dial can time
  out and a handshake can fail. A link carries nothing while its handshake runs,
  so an address is asked at most once every 5 seconds. A second handshake that
  fails partway redials its link: the peer is announced already, and closing
  for good would leave it to a fresh advertisement, which a backgrounded iPhone
  may never send.
- **An address belongs to the peer last proved on it.** When the handshake, or
  a hello on a new link, proves a different peer at an address,
  `releaseDisplacedPeer` unmaps the old one and reports it lost unless it is
  linked elsewhere. A clean disconnect keeps the mapping for the redial, and a
  hello used to be refused against it, so a peer that started over with a new
  identity stayed bound to an address that no longer existed.
  `isMappingLive` is what tells a kept mapping from one a live link proved,
  which a hello still never rebinds: two SDK apps on one phone share its link,
  and each writes its own.

## K10. A stream a page dialled is a row in the one stream table

**Invariants:** a stream a page dialled to this device's WebRTC Direct
listener ([ADR 0039](../adr/0039-a-browser-dials-a-native-device-from-a-code.md),
[stream framing](../spec/stream-framing.md#dialling-a-listener-from-a-browser))
is held in the same table as the TCP streams of K8, under the same caps and
the same one-announced-stream-per-address rule, so the core hears one
announcement and, later, one loss per address whichever kind carries it. Of
two dialled streams proving one address the newer is kept; against a TCP
stream the existing one stays, in both directions. A dialled stream counts
as inbound, from the address its page's first check came from. A stream
proving this device's own address is refused. The dial code is returned to
the application and never logged. The listener's socket is bound to one
private IPv4 address, never a wildcard and never the default network: the
Wi-Fi network's, with the socket bound to that network too, when this device
is a client of one; otherwise that of the hotspot this device shares, so a
laptop or phone that joined it can dial with no other network at all. A
hotspot (a tethering interface) is told apart from cellular, a VPN or the
Wi-Fi client with no privileged `TetheringManager`: each of those is a
`Network` that is not a local network, and a tethering interface is either
no `Network` at all (before Android 15) or a local one
(`NET_CAPABILITY_LOCAL_NETWORK`, as Android 16 on a Samsung reports its
hotspot), so an interface of a `Network` that is not local is never chosen.
Binding a VPN's or the cellular
interface's private address would show a code no page nearby can reach. A
Wi-Fi Direct group interface is never chosen: a dialled stream counts as a
LAN stream, so a listener there would let anyone on a fast link's group past
its host's admission of the invitee alone (ADR 0038).

`WifiDirectManager.openWebrtcDirect()` (React Native `openWebrtcDirect()`)
opens the listener while the transport runs and returns the code;
`closeWebrtcDirect()` closes it, and so do `stop()` and the network it is
bound to going away or losing the bound address, since its code then names an
address no page can reach. For the Wi-Fi network the LAN carrier's network
callback says so. For a hotspot a check on the transport thread every two
seconds, while such a listener is open, reads its interface: no public
broadcast says a tethering interface went (`WIFI_AP_STATE_CHANGED` is hidden,
covers the Wi-Fi hotspot alone and is silent when a restart picks a new
subnet), and a socket bound to an address that went does not fail its
receive, so without the check the listener would stay open on a dead code
until each stream's consent ran out. A dialled stream ends with its
listener, never with the LAN carrier: a hotspot listener outlives the Wi-Fi
network going. Opening again replaces the previous listener once the new
one is open, its streams reported lost: the socket, certificate and
credentials are fresh on every open. The socket is bound before the open
listener is touched and the engine swaps only on success, so an open that
throws leaves the old code working. The replaced listener stops entering
the engine in the same hold of its lock that the open ran under: a
datagram, timer or send parked on that lock would otherwise run once it was
let go and enter the new listener from a second thread, draining its
datagrams out of the old socket. An open returns a code only for a listener
still open once it is published. One that finds the Wi-Fi network gone
closes it and throws, because the loss reached the bridge while the
replaced listener was still in place, and one that a stop or a loss closed
in between throws too: that close has already told the application, which
would otherwise get the code after the event.

The application hears every close it did not ask for, once, as the React
Native `webrtc_direct_closed` event with a reason: `network` (the Wi-Fi
network went or lost the bound address), `hotspot` (the hotspot's interface
went or lost it), `socket` (the socket failed) or `stopped`. A close of its
own (`closeWebrtcDirect()`) or by the next open reports nothing. Before the
event a diagnostic was the only signal, so an application kept showing a code
whose listener was gone and every page that dialled it timed out with nothing
to say why. The report is the listener's own (`openWebrtcDirect`'s
`onClosed`, which `WebrtcDirectListener` calls once, after its first close
that names a reason), so a listener closed twice, or one an open replaced,
cannot report twice or late. The listener itself (admission by authenticated check only,
DTLS, the channel, the preamble and the framing) is the engine's
`webrtc_direct_*`, and `WebrtcDirectListener` moves only what the UDL
contract gives it: every datagram the socket receives, unfiltered; every
datagram and event the engine queued, after every call; and a tick on a
timer re-armed from the tick's own return. Every call into the engine is
made under that class's one lock, so the engine's listener is never entered
from two threads at once, and a handler that calls back in (a refusal, a
supersede) only marks the pump to go round again, so events are handled in
order and never inside one another. Only the listener's own threads take
that lock: the receive thread, and one thread that runs the timer and every
send and stream close handed to it, in the order they were handed. The
pump after a call hands every queued event to the table, and a body reaches
the core, which can mean an MLS decrypt under the core's lock; a send that
ran it on the transport thread, which Wi-Fi P2P's broadcasts share, or
waited there on the receive thread's deliveries, would stall both, where a
TCP stream's send only queues a frame for its writer. So a send returns
once handed. A send the engine then refuses (the stream ended, or past its
8 MiB bound, which leaves the stream open) is dropped and the core retries;
more than that bound waiting to be handed is refused at once. Closing the
listener is the exception: it runs on the caller's thread and reports every
dialled loss before it returns.

- **One table.** `PeerStreamSockets.dialProved` puts the stream in the same
  `PeerStreamLinks` and the same admission count as the sockets, and
  `dialBody` and `dialClosed` go through the same `deliver` and `endStream`.
  A table per kind would let a page and a TCP peer each announce the same
  address, and the first close would tell the core a reachable peer is gone,
  which a copied preamble
  ([R16](../security/threat-model.md#r16-the-identity-assertion-is-static-and-replayable-on-every-carrier))
  is enough to cause.
- **The newer dialled stream wins.** `PeerStreamLinks.announce` decides it
  ahead of the lower-address rule of K8. Only the page dials, so that rule
  has no race to settle here, and under it a device whose address is the
  lower would keep the older dialled stream: a page that reloaded, or came
  back after a Wi-Fi drop, would be refused until the dead stream's consent
  ran out, up to 15 s, while the page, which closed its old link before
  dialling again (W3, W16), waits on a stream this device will not hold. The
  superseded stream is closed with `webrtc_direct_close_stream`, out of the
  table first, so its `Closed` reports nothing. Against a TCP stream the
  existing one stays, so neither kind can take an address from the other.
  `every_peer_stream_manager_keeps_the_newer_dialled_stream` pins the lines,
  beside Python's (P18).
- **The caps cover both kinds**: 16 streams, 12 inbound and 4 from one
  remote address, the chapter's mobile values. A dial past a cap is closed
  and never announced. A dialled stream it would supersede is not counted,
  so a page at the cap can still reload. Counted as outbound, dialled
  streams would let one machine hold the per-address bound twice over.
- **The socket is bound to the Wi-Fi network** with `Network.bindSocket`,
  as LAN dials are ([ADR 0028](../adr/0028-android-peer-streams-join-the-lan.md)),
  and to the address `WebrtcDirectListener.listenAddress` picks from that
  network's `LinkProperties` (private IPv4 only: the engine refuses an IPv4
  link-local host candidate, so 169.254 is never chosen). Unbound,
  its answers would follow the default network, which on a Wi-Fi with no
  internet is cellular, and a wildcard address cannot go in a code and
  would admit checks from networks the code was never shown on.
- **An open listener holds the stream layer up.** The core holds a link
  usable only while the layer is up
  ([stream framing](../spec/stream-framing.md#position-among-the-transports)),
  and a phone sharing its hotspot, on no Wi-Fi network and
  with Wi-Fi P2P off, has neither carrier up. Reported for P2P and the LAN
  alone, a page dialled such a phone, proved its address and was counted
  nearby, and no key package ever went out, so no MLS session formed; on a
  Wi-Fi network the LAN carrier held the layer up and hid it.
  `PeerStreamLayer` reports the layer up while P2P, the LAN or a listener
  is, once per edge, on the transport thread: before an open returns its
  code, and after a close (by the application, the hotspot check, the
  socket dying) has ended its streams, so each dialled peer is reported
  lost while the core still holds it, as the LAN going does. `stop()`
  reports the layer down itself, once, after every stream.
- **The code never reaches a log.** It carries the listener's ICE password
  and admits whoever holds it while the listener is open
  ([R35](../security/threat-model.md#r35-a-dial-code-admits-whoever-holds-it-to-an-open-listener)).
  Diagnostics carry the host, port and address only, and
  `WebrtcDirectListener.Code.toString` leaves the fragment out, so a stray
  string template cannot leak it either. This is the fast link's passphrase
  rule (ADR 0038) applied to a code.

The listener lives while the application keeps it open, in the background
too; iOS will close it when the application leaves the foreground (ADR 0039
decision 8). `WebrtcDirectDialledStreamsTest` pins the table's rules and
`WebrtcDirectListenerTest` the pump, the clock, the close and the code, both
on a fake engine; `PeerStreamLayerTest` pins the layer rule and its order,
and `android_webrtc_direct_listener_holds_the_stream_layer_up` the manager
lines that feed it. A page dialling a phone is covered only by a device run
(C9).

## Testing

Unit tests live in
`bindings/react-native/android/src/test/java/com/offlineprotocol/`.

Robolectric is used where a platform type is unavoidable. Each suite that needs
it carries its own `@Config(sdk = [...])` annotation; there is no
`robolectric.properties` and no Robolectric block in `build.gradle`. Without the
annotation Robolectric picks a level the project does not target and fails for
unrelated reasons.

### Running them locally

CI runs them through the standalone harness in
`bindings/react-native/android-ci-harness`, and following that harness's README
on a development machine works with the currently pinned React Native.

It is worth knowing why, because the mechanism is one dependency bump away from
biting again. `android/build.gradle` chooses how to depend on React Native by
testing for `node_modules/react-native/**android**`, a legacy local Maven
repository:

| `node_modules/react-native/android` | Dependency | Result |
|-------------------------------------|-----------|--------|
| Absent (CI, and local dev on the currently pinned React Native) | `compileOnly` on a pinned version from Maven Central | Resolves |
| Present (React Native versions that still shipped that directory) | `implementation` with **no version**, from that local Maven directory | Resolves to an empty version and fails |

The directory test is deliberately on `android`, not on the package directory.
Newer React Native keeps its sources under `ReactAndroid/` and publishes no
`android/` Maven repo, so testing only for the package would produce an
unversioned `react-android` dependency and fail in the harness for a reason that
looks unrelated to whatever you changed.

If a future bump reintroduces that layout, or you need to reproduce CI exactly,
copy the module somewhere with no sibling `node_modules` and point a copy of the
harness at it:

```bash
rsync -a --exclude build/ --exclude .gradle/ bindings/react-native/android /tmp/rn-android-ci/
rsync -a bindings/react-native/android-ci-harness/ /tmp/rn-android-ci/harness/
cd /tmp/rn-android-ci/harness
ANDROID_HOME=~/Library/Android/sdk gradle :offlineprotocol:testDebugUnitTest
```

Needs JDK 17 and the Android SDK. The console prints only `BUILD SUCCESSFUL`;
for counts, read the `tests=` and `failures=` attributes in
`android/build/test-results/testDebugUnitTest/*.xml`.

Two consequences of the `compileOnly` path that shape what you can test:

- Anything React Native pulls in **transitively** is absent at test runtime.
  Production code compiles, then the test dies with `NoClassDefFoundError`. Add
  the specific androidx artifact as a test dependency when a new test reaches
  one.
- `OfflineProtocolModule` extends a React base class, so it cannot be
  instantiated at unit-test runtime **at all**. That is a design constraint, not
  only a testing one: put an invariant that needs coverage in a collaborator,
  not in the module.

## The Android library

The Android library is these sources, built without React Native. It is not a
second copy of the bridge. The Gradle build in `bindings/kotlin` points its
source sets at `bindings/react-native/android` and leaves out the three files
that need React
([C13](README.md#c13-a-shared-bridge-source-compiles-without-react),
[ADR 0025](../adr/0025-native-packages-are-assembled-in-place.md)).

What it takes from the module it reads from the module: the SDK levels and
the version of every dependency from `build.gradle`, the compiler and the
Android plugin from the test harness, the rules for an application's R8 from
`consumer-rules.pro`, and the manifest, which a task rewrites at build time
without the headless wake service and the `WAKE_LOCK` permission that only
React Native's headless task needs. That task fails when either entry is
missing, because a renamed entry would otherwise ship under its new name.

Six things about it are easy to get wrong:

- **It is built by the toolchain the module's tests run on, not by the
  newest.** Kotlin refuses metadata more than one version ahead of the
  compiler reading it. Built by Kotlin 2.2, the library could not be used by
  an application on Kotlin 1.9 or 2.0, which fails on every symbol in it.
- **JNA is an `api` dependency.** The generated types extend JNA's. An
  application never calls them, and can reach them, and with JNA published
  at runtime scope the compiler cannot see their supertypes.
- **`androidx.core` is declared by the library and not by the module.** The
  foreground service and both permission checks need it, and in a React
  Native application it arrives through React Native. The module declares it
  for its tests, which is the version the library reads.
- **A source set cannot leave a file out, so the tasks that read one are
  told.** The compiler is, and so is whatever packs sources. Left alone, the
  sources jar published the React module as the source of a library that
  does not contain it. Which task packs it is the plugin's to change, so
  `scripts/check_android_aar.py` looks inside the jar that is published.
- **The mesh wake is inert in the library.** `MeshForegroundService` starts
  the wake service by its class name, only when the application sets
  `MESH_WAKE_ENABLED`, and that class is not in the library. `startService`
  does not throw for a service that is not declared, it returns null, so the
  service resolves the name first. Set in a native application, the opt-in
  finds no such service and the keep-alive stops at once, as it does with the
  opt-in off. Before that check it held "Mesh Active" over no mesh until the
  watchdog fired.
- **Nothing calls `java.time`.** It needs API 26 and `minSdk` is 24, and on
  API 24 or 25 the call throws an `Error` that a `catch (e: Exception)` does
  not catch. The unit suite runs on a JVM that has it, so
  `android_bridge_sources_never_call_java_time` in the uniffi crate is what
  refuses one. `RelayTimestamps` parses ISO-8601 by hand.

The `Android Library` job runs the unit suite, and checks that it ran:
Gradle succeeds on a test task that found no test. It writes the library out
as a Maven repository, checks what is inside the AAR and the sources jar,
and builds `bindings/kotlin/consumer-check` against it. That last build is
an application that declares one dependency and nothing else, and minifies.
It fails when what it calls needs something the library's metadata does not
bring, and when R8 needs a rule the library does not ship. The second is how
it was found that no application could minify against the library: Tink,
which `security-crypto` brings, refers to annotation classes it does not
ship, and R8 treats a class it cannot find as an error.
