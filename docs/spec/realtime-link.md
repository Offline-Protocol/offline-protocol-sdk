# Real-time link

One connection between two devices with a confirmed 1:1 session, for traffic
that is worthless late. The decisions are
[ADR 0040](../adr/0040-a-real-time-link-keeps-nothing.md).

## Description

Each side makes, for this link only, a DTLS certificate, an ICE username of 16
characters and an ICE password of 32, both from `A-Z a-z 0-9` and a CSPRNG. It
describes itself to the other with its address, its UDP port, the SHA-256 hash
of its certificate, and those two credentials.

**A description MUST travel only inside a confirmed 1:1 session.** It carries a
password, and the hash is the link's whole authentication.

A receiver MUST refuse a description whose address is not private or
link-local, whose port is 0, or whose credentials are not of that shape. It
would otherwise send connection checks wherever a peer named. For the same
reason it MUST ignore a datagram whose source address is not private or
link-local: WebRTC answers a check from any address it comes from.

A description carries no IPv6 scope, because the peer's interface numbers
mean nothing to the receiver. A receiver reaches a link-local IPv6 peer
through the interface of its own socket.

## Connection

| | Offerer | Answerer |
|---|---|---|
| ICE | controlling | controlled |
| DTLS | client | server |
| SCTP | client | server |

Both sides are full ICE agents with one host candidate each. **Each MUST refuse
a certificate whose hash is not the described one.** A link that has not opened
10 seconds after both descriptions are known ends.

Once open, each side checks the pair every 500 ms, and a side that has written
no frame for 250 ms MUST write an acknowledgement. A side that receives no
frame from its peer for 3 seconds ends the link as lost. Until the peer's first
frame it waits 10 seconds instead, because the peer may open later.

**Only a frame on the channel counts as hearing the peer.** A packet's source
address does not, because another link from the same port has the same one.
Neither does a signed connection check, because it can be replayed.

There is one data channel, negotiated with stream id 0, unordered, with a
packet lifetime of 150 ms. A sender drops a frame it has held that long, and
writes nothing more while the frames it holds come to two of the largest,
counting 100 bytes for each frame on top of its own. Without that count,
about 150 small frames fit, outlast their lifetime on a slow network, and
build a delay that never drains. Because frames count until acknowledged,
about 2,300 bytes cross per round trip however fast the network is.

A link is only for networks whose round trip, including the queue the link
builds, stays well under the 150 ms lifetime. A frame that expires before
its acknowledgement returns makes a sender that answers every later
acknowledgement with a FORWARD TSN, as sctp-proto 0.10.8 does, feed a loop
with its peer: about 6,800 packets a second per side at 84 ms each way. On a
slow network that loses packets, the link's own queue reaches that round
trip with a small base delay, so with both sides sending a link needs about
90 kB/s each way up to 20 ms each way, and about 15 kB/s for values that flow
one way with no loss. An SCTP stack SHOULD repeat a FORWARD TSN for an
unchanged point only after a pause; with one that does, the loop ends.

## Frames

Each channel message is one frame. Integers are big endian. A receiver MUST
drop a frame whose payload is larger than its type allows.

| Type | Layout |
|---|---|
| Latest | `0x00 ‖ key(1) ‖ counter(4) ‖ value(1..1024)` |
| Reliable | `0x01 ‖ sequence(4) ‖ message(1..1024)` |
| Acknowledgement | `0x02 ‖ expected(4) ‖ bitmap(8)` |

A frame of another type is dropped.

**Latest.** `counter` starts at 0 for each key and rises by one per value
written, wrapping. A receiver MUST drop a value whose counter is not ahead of
the newest it delivered for that key, where ahead means a wrapping difference
of 1 to 2³¹ − 1. A sender holds at most one unsent value per key.

**Reliable.** `sequence` starts at 0 and rises by one per message, wrapping. A
sender has at most 64 messages past the oldest unacknowledged one on the
network. When reliable messages and latest values both wait, a sender writes
them in turn. A receiver delivers in order, holds messages up to 63 past the next
expected one, and MUST answer every reliable frame with an acknowledgement,
including a repeated one: the repeat means the last acknowledgement was lost.

**Acknowledgement.** `expected` is the next sequence the receiver has not
received. Bit *n* of `bitmap`, from the least significant, says that
`expected + 1 + n` has arrived.

A sender writes an unacknowledged message again after the smoothed round trip
and four times its variation (RFC 6298), between 20 and 500 ms. The wait
doubles with each further write of the message, up to 500 ms. Each round of
resends also doubles the wait for every message, new ones included, until a
message written once is acknowledged. Only such a message gives a round trip.
Without the shared doubling, a round trip that grew past the wait had every
message written twice, and none could measure it.
