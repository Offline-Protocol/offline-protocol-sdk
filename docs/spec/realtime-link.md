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

Once open, each side checks the pair every 500 ms. A side that receives no
frame from its peer for 3 seconds ends the link as lost. Until the peer's first
frame it waits 10 seconds instead, because the peer may open later.

**Only a frame on the channel counts as hearing the peer.** A packet's source
address does not, because another link from the same port has the same one.
Neither does a signed connection check, because it can be replayed.

There are four data channels, negotiated with stream ids 0 to 3, unordered,
with packet lifetimes of 150, 250, 400 and 650 ms. They differ in nothing
else: a receiver MUST take any frame from any of them, and the link opens when
all four have.

**A sender SHOULD write each frame on the shortest channel whose lifetime is
at least twice the round trip it expects** (below), or on the longest when none
is or nothing has been measured. A frame that expires before its
acknowledgement returns makes a sender that answers every later
acknowledgement with a FORWARD TSN, as sctp-proto 0.10.8 does, feed a loop with
its peer of thousands of packets a second. An SCTP stack SHOULD repeat a
FORWARD TSN for an unchanged point only after a pause; with one that does, the
loop ends.

A sender writes nothing more while the frames its channels hold come to its
budget, counting 100 bytes for each frame on top of its own. The budget starts
at two of the largest frames, which is also the least. Once a round trip it
grows by one while writes wait and no queue forms, and halves when one does. A
round trip within 10 ms of the shortest of the last 5 to 10 seconds shows no
queue, and one 30 ms above it shows one. The frames' own bytes also never pass
four of the largest, because SCTP keeps a window of that size after a loss and
what is past the window waits where a newer value cannot replace it.

## Frames

Each channel message is one frame, of at most 1,049 bytes. Integers are big
endian.

```
flags(1) ‖ stamp(2) ‖ [echo(2)] ‖ [expected(4) ‖ bitmap(8)] ‖ part*
```

| Flag | Meaning |
|---|---|
| `0x01` | `echo` is present |
| `0x02` | `expected` and `bitmap` are present |

A receiver MUST drop a frame with any other flag set, because it cannot know
where the parts begin.

**Stamp and echo.** `stamp` is the sender's clock in units of 100 µs, wrapping,
from any start. `echo` is the newest stamp received from the peer plus the time
since it arrived, in the same units. It is absent until a frame has arrived.
The receiver of an echo subtracts it from its own clock, and what is left is
the round trip. Every frame gives one, so a side that only receives still
tells the other its round trip, with its heartbeats.

**A receiver MUST NOT measure the round trip from a frame whose stamp is not
newer than the newest it has received**, where newer means a wrapping
difference of 1 to 2¹⁵ − 1, and MUST NOT take such a frame's arrival as the
time it heard that stamp. Such a frame was overtaken, usually because SCTP
sent it again, and its echo, written with it, then counts the time the resend
took as well. Frames written together share a stamp, so an equal one is not
newer. A resent frame that nothing newer overtook cannot be told apart, and
still measures.

**A side that has written no frame for 250 ms MUST write one**, with no parts
if it has nothing to say.

**Parts** fill the rest of the frame. What waits together SHOULD share one.

```
type(1) ‖ length(2) ‖ body(length)
```

| Type | Body |
|---|---|
| Latest, `0x00` | `key(1) ‖ counter(4) ‖ value(1..1024)` |
| Reliable, `0x01` | `sequence(4) ‖ message(1..1024)` |

A receiver MUST pass over a part of another type, and one whose payload is
empty or larger than its type allows. It MUST ignore a part that runs past the
end of the frame.

**Latest.** `counter` starts at 0 for each key and rises by one per value
written, wrapping. A receiver MUST drop a value whose counter is not ahead of
the newest it delivered for that key, where ahead means a wrapping difference
of 1 to 2³¹ − 1. A sender holds at most one unsent value per key.

**Reliable.** `sequence` starts at 0 and rises by one per message, wrapping. A
sender has at most 64 unacknowledged messages on the network, counting the
oldest, so none is more than 63 past it. When reliable messages and latest
values both wait, a sender writes them in turn. A receiver delivers in order
and holds messages up to 63 past the next expected one. It MUST send an
acknowledgement after a reliable message arrives, a repeated one included: the
repeat means the last acknowledgement was lost. One acknowledgement may answer
several.

**Acknowledgement.** `expected` is the next sequence the receiver has not
received. Bit *n* of `bitmap`, from the least significant, says that
`expected + 1 + n` has arrived.

**Resending.** The expected round trip is the smoothed one plus four times its
variation (RFC 6298), and at least 10 ms more than the smoothed one. A sender
writes an unacknowledged message again after it, between 20 and 500 ms, and
doubles the wait with each further write of the message, up to 500 ms.
