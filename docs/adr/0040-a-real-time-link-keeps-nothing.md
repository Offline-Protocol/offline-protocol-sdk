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
7. **A frame lives 150 ms.** See below. When reliable messages and latest
   values both wait, they take turns, so neither kind can stop the other.
8. **A link has two ends, and a device holds one per peer.** A group is a set
   of links, and sending to all of them belongs to the layer above. The trust,
   the resends and "the newest wins" are all per receiver, so one member on a
   bad network never delays another.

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
| 5% | this crate | 2 ms | 22 ms | 46 ms |

Over real UDP sockets on one Mac, with no radio, 125 latest values and 10
reliable messages a second arrived in 0.4 ms at the median in two runs, and
in 3.0 ms and 3.4 ms at worst. The figures are from
`measure_reliable_delay_under_loss` and the `realtime_delay` example. Wi-Fi
adds its own delay, which is not measured here.

## Why a frame has a lifetime

Writes wait while the channel holds two frames of the largest size, so a slow
network makes values fewer rather than late. What the channel holds counts a
lost frame until SCTP drops it. The first version allowed no resend, and SCTP
drops such a frame only when it would have resent it: when later traffic
shows the gap, or when its own timer fires, after at least a second. Two lost frames of 1,024 bytes
stopped every write, nothing then showed the gap, and the whole link waited
for the timer, reliable messages included. The table above used 4-byte
values and did not show it.

A lifetime drops a lost frame on time with no traffic behind it. With 1,024-byte
values, 125 a second, a reliable message every twelfth value and 2 ms each way:

| Loss | Frames dropped | Longest gap in values | Worst reliable message |
|---|---|---|---|
| 1% | at its first resend | 2,988 ms | 1,938 ms |
| 1% | after 150 ms | 167 ms | 153 ms |
| 5% | at its first resend | 2,192 ms | 1,178 ms |
| 5% | after 150 ms | 303 ms | 305 ms |

A gap past 150 ms is a second loss straight after the first.

Two lost frames of the largest size still fill the channel until they expire,
so large values also become fewer. At the same rate, the share that arrives is:

| Loss | 64 bytes | 400 bytes | 1,024 bytes |
|---|---|---|---|
| 1% | 99% | 99% | 85% |
| 5% | 95% | 95% | 51% |

An application should keep latest values to a few hundred bytes.

The lifetime also bounds how late a frame can arrive, so it must exceed the
**round trip** of the network, not only the one-way delay. A frame that
expires before its acknowledgement can come back sets off a loop in the SCTP
crate that str0m uses (sctp-proto 0.10.8). The sender sends a FORWARD TSN for
every acknowledgement that arrives behind the point it abandoned, and the
receiver answers each stale one with an immediate acknowledgement, as RFC
3758 asks. Each answer brings another FORWARD TSN. With values of 8 bytes, 60
a second both ways and no loss, one side sent this many packets a second over
the last 5 of 20 seconds:

| Each way | Packets a second |
|---|---|
| 2 ms | 94 |
| 60 ms | 94 |
| 76 ms | 267 |
| 80 ms | 368 |
| 84 ms | 6,812 |
| 100 ms | 10,548 |

The round trip that counts includes the queue the link builds on the way.
On a slow network that loses packets, that queue alone is enough, with a
base delay of 10 ms each way (see "Why a frame is counted with its
overhead").

On a slow network a short rise in delay is enough: at 60 kB/s, three seconds
at 100 ms each way left values 2.5 seconds late long after the delay fell
back. Nothing above str0m can see these packets, which travel encrypted, so
the fix belongs in sctp-proto: repeat a FORWARD TSN for the same point only
after a pause. Patched that way, every case above stays under 500 packets
a second. Until that ships, the link is for networks whose round trip,
queue included, stays well under 150 ms. One Wi-Fi network is a few
milliseconds.

150 ms is far more than a frame usually takes across one network, and short
enough that a lost value is soon replaced. A longer lifetime was tried: 400
ms ended every case above, but the loop came back at a round trip of 400 ms,
and a lost value held the link back longer.

## Why a frame is counted with its overhead

The channel's count holds only a frame's own bytes. A frame of a few bytes
costs about 100 more on the network, in DTLS, SCTP, UDP and IP headers.
Counted by its own bytes, the budget of two full frames admitted about 150
small ones, and on a slow network they took longer than their 150 ms
lifetime to cross. The lifetime then dropped them from the count while they
were still queued on the way, so the budget let in more, and the queue grew.
With a router that queues without limit and 2 ms each way, the values of
the last 5 seconds of a 30-second run arrived this late at the median:

| Values | Network | Counted alone | Counted with overhead |
|---|---|---|---|
| 8 bytes, 250 a second | 20 kB/s | 9.1 s | 70 ms |
| 8 bytes, 1,000 a second | 20 kB/s | 15.4 s | 71 ms |
| 8 bytes, 1,000 a second | 60 kB/s | 3.2 s | 21 ms |
| 64 bytes, 1,000 a second | 20 kB/s | 5.4 s | 83 ms |

The same rule sets the slowest network the link keeps on time: the budget
must cross it within the lifetime. Two full frames with their overhead are
about 2,300 bytes, so for values flowing one way with no loss that is about
15 kB/s each way (120 kbit/s). Over 20 seconds of 1,024-byte values, the
worst delay was 133 ms at 15 kB/s and 2.2 s at 12.5 kB/s.

When both sides send and packets are lost, the floor is higher, and it
rises with the delay. Many small frames, their acknowledgements and the
frames SCTP abandons build a queue on a slow network, and that queue adds
to the round trip until frames expire before their acknowledgement returns.
The loop above then starts with no long delay at all. With values of 8
bytes, 250 a second, both sides sending for 30 seconds and 5% loss, the
values of the last 5 seconds arrived this late at worst:

| Each way | 45 kB/s | 90 kB/s | 150 kB/s |
|---|---|---|---|
| 2 ms | 9 ms | 3 ms | 2 ms |
| 10 ms | 3,252 ms | 11 ms | 10 ms |
| 20 ms | 4,673 ms | 21 ms | 20 ms |
| 40 ms | 4,305 ms | 191 ms | 45 ms |

The late cells sent about 800 packets a second, the loop of the previous
section. With 1% loss, 45 kB/s stayed on time up to 40 ms each way, and at
30 kB/s even 2 ms each way left values seconds late. Values of 400 and 1,024
bytes, 125 a second, stayed under 180 ms in every cell, because they make
far fewer frames.

So the link keeps values on time on **about 90 kB/s each way** (720 kbit/s)
for a delay up to 20 ms each way, and about 150 kB/s up to 40 ms. Below it,
values are as late as the network's own queue is deep. A working Wi-Fi
network is far faster than either.

## Why a long round trip carries fewer values

The channel counts a frame until it is acknowledged, not only until it
leaves. The budget of two full frames therefore lets about 2,300 bytes
through per round trip, however fast the network is, and values past that
are replaced. With no loss, no limit on the network and both sides sending,
the share of values that arrived was:

| Each way | 8 bytes, 250 a second | 400 bytes, 125 a second | 1,024 bytes, 125 a second |
|---|---|---|---|
| 2 ms | 100% | 100% | 100% |
| 20 ms | 100% | 80% | 33% |
| 40 ms | 90% | 40% | 18% |
| 60 ms | 60% | 29% | 12% |

What arrives is still on time. A longer round trip makes values fewer, as a
slower network does, which is one more reason to keep them small.

## Consequences

- Both devices need a path to each other's private address: one Wi-Fi
  network, or a fast link ([ADR 0038](0038-a-fast-link-is-offered-inside-the-session.md)).
  There is no relay and no Bluetooth fallback.
- The round trip, with the queue the link builds included, must stay well
  under 150 ms, or the SCTP crate floods the network (see "Why a frame has
  a lifetime"). On a slow network that loses packets the queue alone gets
  there. This holds until sctp-proto stops answering every late
  acknowledgement with a FORWARD TSN.
- The platform owns the UDP socket and the clock, as for ADR 0039.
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
  second table is what comes back.
- **Counting only a frame's own bytes against the budget.** The table under
  "Why a frame is counted with its overhead" is what comes back: small values on a slow network arrive seconds late,
  and later the longer they flow.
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
