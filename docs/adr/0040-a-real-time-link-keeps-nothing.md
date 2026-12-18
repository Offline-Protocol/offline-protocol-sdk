# 0040. A real-time link keeps nothing, and its certificate is vouched for by the session

**Status:** Proposed

## Context

Some traffic is worthless late: a pointer, a game pad, a live position, a
slider two people drag. An ordinary message is the wrong carrier for it. Each
one is sealed in MLS, and the ratchet is saved to the device, on both sides,
before the frame leaves or the text is delivered. That save is what stops a
generation being used twice after a crash
([ADR 0032](0032-ephemeral-sends-go-once-over-a-live-link.md)), and it costs
milliseconds each time. A pointer moves 125 times a second.

Removing the save is not an option, and neither is a queue. Over a stream,
one lost packet holds back everything behind it, and a slow network turns
into a growing delay.

## Decision

1. **A real-time link is a separate connection that stores nothing.** It has
   its own keys, made for it and gone with it, so there is no ratchet to save
   and no message to recover. What has not arrived when it ends is lost. A
   message that must survive that is an ordinary message.
2. **It is WebRTC, from the crate that already ships it.** The SDK carries
   str0m for [ADR 0039](0039-a-browser-dials-a-native-device-from-a-code.md).
   QUIC would be a second encrypted transport to size, audit and update, and
   a browser could not speak to it.
3. **The confirmed 1:1 session vouches for each certificate.** Each side makes
   a certificate and ICE credentials for this link only, and seals their
   description to the other. Each accepts exactly the certificate it was sent.
   The link therefore reaches whoever the session reaches, and needs no
   preamble.
4. **There are two ways to send.** A *latest* value has a key, may be lost,
   and is replaced by a newer one while it waits. A *reliable* message arrives
   once and in order. An application sends running totals and current state as
   latest values, and things that happen once, such as a key press, as
   reliable messages.
5. **This crate resends reliable messages, not WebRTC.** See below.
6. **Every payload fits one datagram** (1,024 bytes). Losing one packet then
   loses one value, and nothing is reassembled.
7. **A frame outlives the round trip, and not by much.** See below. When
   reliable messages and latest values both wait, they take turns, so neither
   kind can stop the other.
8. **A link has two ends, and a device holds one per peer.** A group is a set
   of links, and sending to all of them belongs to the layer above. The trust,
   the resends and "the newest wins" are all per receiver, so one member on a
   bad network never delays another.
9. **Every frame measures the round trip.** It carries a stamp and returns the
   peer's. The resend wait, the lifetime and the budget all follow from it.

## Why WebRTC's own reliable channel is not used

It was tried first. SCTP resends quickly only when later traffic shows a gap,
and otherwise waits for a timer whose minimum is one second. str0m has no
setting for it. Key presses are sparse, so a lost one often waits for the
timer, and in-order delivery holds the keys behind it too.

In a simulated network with 2 ms each way, 10 reliable messages a second and
the pointer moving:

| Loss | Resent by | Median | 99% | Worst |
|---|---|---|---|---|
| 1% | WebRTC | 2 ms | 30 ms | 1,014 ms |
| 1% | this crate | 2 ms | 2 ms | 22 ms |
| 5% | WebRTC | 2 ms | 1,334 ms | 2,966 ms |
| 5% | this crate | 2 ms | 22 ms | 62 ms |

Over real UDP sockets on one Mac, with no radio, 125 latest values and 10
reliable messages a second arrived in 0.4 ms at the median in two runs, and
in 3.0 ms and 3.4 ms at worst. The figures are from
`measure_reliable_delay_under_loss` and the `realtime_delay` example. Wi-Fi
adds its own delay, which is not measured here.

## Why a frame has a lifetime, and why it follows the round trip

Writes wait while the channels hold a budget of frames, so a slow network
makes values fewer rather than late. What a channel holds counts a lost frame
until SCTP drops it. The first version allowed no resend, and SCTP drops such a
frame only when later traffic shows the gap, or when its own timer fires after
at least a second. Two lost frames of 1,024 bytes stopped every write, nothing
then showed the gap, and the whole link waited for the timer: 2,988 ms at 1%
loss. A lifetime drops a lost frame on time with no traffic behind it.

**The lifetime must exceed the round trip.** A frame that expires before its
acknowledgement can come back sets off a loop in the SCTP crate that str0m uses
(sctp-proto 0.10.8; 0.11.0 has it too). The sender sends a FORWARD TSN for
every acknowledgement that arrives behind the point it abandoned, and the
receiver answers each stale one with an immediate acknowledgement, as RFC 3758
asks. Each answer brings another FORWARD TSN. Nothing above str0m can see these
packets, which travel encrypted.

The second version gave every frame 150 ms, and the loop started on any network
with a longer round trip, or on a slow one whose own queue made it longer. str0m
fixes a channel's lifetime when the channel is made, so the link now has four
channels and writes each frame on the shortest that lives two expected round
trips. Packets a second from each side, with values of 8 bytes both ways and no
loss:

| Values | Each way | 150 ms alone | Follows the round trip |
|---|---|---|---|
| 60 a second | 40 ms | 93 | 93 |
| 60 a second | 100 ms | 12,617 | 94 |
| 60 a second | 200 ms | 6,694 | 93 |
| 125 a second | 100 ms | 21,584 | under 280 |

**A frame overtaken by a newer stamp does not measure.** A frame SCTP sent
again arrives with the echo it was written with, so it measures the resend as
well as the round trip. At 60 ms each way and 5% loss, one sample in 25 was up
to five times the round trip, and each halved the budget as if a queue had
formed. A resent frame that nothing newer overtook cannot be told apart, so
sparse traffic still gives a long sample now and then.

**Two round trips, not one.** SCTP's own quick resend repairs most losses
within them, so fewer frames are abandoned at all. At just over one, 250 values
a second both ways made 4,900 packets a second at 100 ms each way and 5% loss.

**Never as long as a second.** That is SCTP's own timer. When it fires, SCTP
shrinks its window to one packet, and heartbeats wait behind what it holds.
With lifetimes up to 2 seconds, 10 of 40 links at 20% loss ended as lost with
both ends there. With 650 ms as the longest, none did.

## Why a frame is counted with its overhead

A channel's count holds only a frame's own bytes. A frame of a few bytes costs
about 100 more on the network, in DTLS, SCTP, UDP and IP headers. Counted by
its own bytes, the budget admitted about 150 small ones, and the queue on a
slow network grew without end: values of 8 bytes, 250 a second, on 20 kB/s were
9.1 seconds late after half a minute.

The same cost is why what waits together shares a frame. SCTP puts small
frames in one packet anyway, but each still spent its 100 bytes of the budget.
With 20 keys that change 60 times a second, both ways, the share that arrived
was:

| Network | One value a frame | Shared frames |
|---|---|---|
| 20 ms each way, 1% loss | 60% | 93% |
| 45 kB/s, 5 ms each way, 1% loss | 14% | 77% |

## Why the budget follows the network

A fixed budget of two full frames let about 2,300 bytes through per round trip,
however fast the network was, and two lost frames stopped every write until
they expired. The budget now grows while writes wait and the round trip shows
no queue, and halves when it shows one. The share of values that arrived, one
way, with no limit on the network:

| Values | Each way | Loss | Fixed | Follows the network |
|---|---|---|---|---|
| 8 bytes, 250 a second | 100 ms | 0% | 42% | 100% |
| 400 bytes, 125 a second | 20 ms | 0% | 80% | 100% |
| 400 bytes, 125 a second | 40 ms | 0% | 40% | 90% |
| 1,024 bytes, 125 a second | 2 ms | 5% | 47% | 90% |
| 1,024 bytes, 125 a second | 20 ms | 0% | 33% | 66% |
| 1,024 bytes, 125 a second | 40 ms | 0% | 18% | 36% |

**It stops at four full frames of payload.** SCTP keeps a window of at least
four packets after it repairs a loss, and what is written past the window waits
inside SCTP, where a newer value cannot replace it. Allowed 32 kB, the link
delivered every 1,024-byte value at 40 ms each way with no loss, and values up
to 112 ms late at 2 ms each way with 5%. On time matters more than all of them,
so an application should still keep latest values to a few hundred bytes.

## The slowest network

With values of 8 bytes, 250 a second, both sides sending for 30 seconds, the
values of the last 10 seconds arrived this late at worst. Where losses fall
decides the worst value, so the link as it is now ran 20 times with
different losses, and the table gives the median run and the worst of the 20.
The earlier figures are one run each, and seconds apart from the rest:

| Network | Each way | Loss | 150 ms, fixed budget | Now, median | Now, worst run |
|---|---|---|---|---|---|
| 45 kB/s | 2 ms | 5% | 9 ms | 24 ms | 56 ms |
| 45 kB/s | 20 ms | 5% | 4,844 ms | 131 ms | 231 ms |
| 45 kB/s | 40 ms | 5% | 4,455 ms | 154 ms | 313 ms |
| 20 kB/s | 2 ms | 1% | 9,614 ms | 151 ms | 185 ms |
| 20 kB/s | 40 ms | 1% | 9,769 ms | 138 ms | 183 ms |
| 20 kB/s | 2 ms | 5% | 10,533 ms | 262 ms | 2,305 ms |

So the link keeps small values within about 300 ms on **about 45 kB/s each
way** (360 kbit/s) up to 5% loss, and on 20 kB/s up to 1%. Values of 1,024 bytes on a slow
network that loses packets are worse than before at the edge: on 20 kB/s with
5% loss and 2 ms each way, the 99th percentile over 40 runs went from 143 to 222 ms and the
worst from 229 to 522. A working Wi-Fi network is far faster than either.

Every figure here is simulated, with `measure_latest_values_across_networks`.
None is from a radio.

## Consequences

- Both devices need a path to each other's private address: one Wi-Fi
  network, or a fast link ([ADR 0038](0038-a-fast-link-is-offered-inside-the-session.md)).
  There is no relay and no Bluetooth fallback.
- The round trip must stay under about 600 ms, or the SCTP crate floods the
  network. Loss lowers that limit, because a lost acknowledgement lets a frame
  expire though it arrived: with values both ways up to 250 a second, it is
  about 300 ms at 1% loss and 100 ms at 5%. Within those limits a lossy
  network costs up to about four times the packets of a clean one, over 20
  runs with different losses. Past them the cost grows fast and unevenly: at
  5% loss, 75 ms each way made up to 2,273 packets a second and 125 ms up to
  3,456. Fewer values go further: at 125 a second and 5% loss, a 200 ms round
  trip stayed under 420. One Wi-Fi network is a few milliseconds.
- The platform owns the UDP socket and the clock, as for ADR 0039. Python has
  a driver. The other bindings have the calls and no driver yet.
- The descriptions travel as `__REALTIME__` frames, under the fast link's
  rules: sealed, sent once over a live direct link, never queued. Opening a
  link therefore needs the peer to be in direct reach already.
- A link's traffic never takes the engine's lock, which may be held while a
  message is saved. The engine passes setup frames out through a queue with
  its own lock. Routing traffic through the engine would put the save back in
  the pointer's way.
- The capability is entry 2 of `link_versions`, and a library built without
  WebRTC does not advertise it.
- The cost grows with the group. When every member links to every other, *n*
  members hold *n(n - 1)/2* links, and each sends a copy of every value to
  each peer. One member that links to all and passes values on needs only
  *n - 1*, for one more hop and a group that depends on it. The application
  chooses.
- A device's links may share one UDP socket. The platform gives each datagram
  to every link on it, and a link ignores what is not its own.
- A link that receives no frame from its peer for 3 seconds ends. ICE alone took
  22 seconds to notice a peer that had gone, and keeps a pair for 15 seconds
  after the peer's last check whatever it is told. An idle side therefore
  sends a frame every 250 ms, which with ICE's own checks is about 12 small
  packets a second. A network that drops
  everything for longer than 3 seconds ends the link too, and the application
  offers a new one.
- A link opens in about 20 ms, but slowly when the handshake loses a packet,
  because WebRTC waits a second or more to resend one. On the same simulated
  network, one link in a hundred took over 3 seconds at 1% loss and over 9 at
  5%. Of 1,000 links, 5 missed the 10-second deadline at 5% loss and 30 at
  10%. An application should show that it is connecting, and offer the link
  again when it fails.
- The application decides what to do when a link ends. One that forwards keys
  must release every key it was holding down.
- The link is compiled with the `webrtc-direct` feature and adds no
  dependency.

## What would undo this

- **Moving reliable messages to a reliable WebRTC channel**, unless the
  one-second timer can be changed first. The table is what comes back.
- **Queueing latest values.** A network slower than the sender then builds a
  delay that never drains.
- **Dropping frames after a number of resends rather than a lifetime.** The
  link then waits for SCTP's one-second timer.
- **One lifetime for every network.** Short, it floods any network with a
  longer round trip. Past a second, it ends links that only lose packets.
- **Counting only a frame's own bytes against the budget.** Small values on a
  slow network arrive seconds late, and later the longer they flow.
- **A larger budget than SCTP's smallest window.** Values then wait inside
  SCTP after a loss.
- **Counting anything but an encrypted frame as a sign of the peer.** With any
  packet from its address, a peer that restarted and linked again from the
  same port held its old link open for 15 seconds. With ICE's signed checks,
  one that is recorded and replayed holds a dead link open without end.
- **Acting on a deadline only when the host's timer fires.** The timer is
  always a little late, and a datagram that arrives first moves the clock past
  the deadline. With the heartbeat written only by the timer, values flowing
  one way ended a link that had lost nothing, within seconds on real sockets.
  Every call that moves the clock does what is due.
- **Writing every waiting reliable message before any latest value.** A
  backlog of them then stops the values for as long as it takes to drain.
- **One set of keys or one resend queue for a whole group.** The slowest
  member then sets the pace for all of them.
- **Turning certificate verification off**, as ADR 0039's listener must. There
  it is safe because a preamble follows. Here nothing follows.
