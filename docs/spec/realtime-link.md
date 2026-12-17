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
would otherwise send connection checks wherever a peer named.

## Connection

| | Offerer | Answerer |
|---|---|---|
| ICE | controlling | controlled |
| DTLS | client | server |
| SCTP | client | server |

Both sides are full ICE agents with one host candidate each. **Each MUST refuse
a certificate whose hash is not the described one.** A link that has not opened
10 seconds after both descriptions are known ends.

There is one data channel, negotiated with stream id 0, unordered, with zero
retransmissions.

## Frames

Each channel message is one frame. Integers are big endian.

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
network. A receiver delivers in order, holds messages up to 63 past the next
expected one, and MUST answer every reliable frame with an acknowledgement,
including a repeated one: the repeat means the last acknowledgement was lost.

**Acknowledgement.** `expected` is the next sequence the receiver has not
received. Bit *n* of `bitmap`, from the least significant, says that
`expected + 1 + n` has arrived.

A sender writes an unacknowledged message again after twice the smoothed round
trip, between 20 and 500 ms, doubling with each further write up to 500 ms.
Only a message written once gives a round trip.
