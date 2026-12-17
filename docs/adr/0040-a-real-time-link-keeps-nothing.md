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
7. **A link has two ends, and a device holds one per peer.** A group is a set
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
| 1% | this crate | 2 ms | 2 ms | 62 ms |
| 5% | WebRTC | 2 ms | 1,334 ms | 2,966 ms |
| 5% | this crate | 2 ms | 22 ms | 62 ms |

Over real UDP sockets on one Mac, with no radio, 125 latest values and 10
reliable messages a second arrived in 0.1 ms at the median and 0.4 ms at
worst in one run, and 0.4 ms and 2.3 ms in another. The figures are from `measure_reliable_delay_under_loss` and the
`realtime_delay` example. Wi-Fi adds its own delay, which is not measured
here.

## Consequences

- Both devices need a path to each other's private address: one Wi-Fi
  network, or a fast link ([ADR 0038](0038-a-fast-link-is-offered-inside-the-session.md)).
  There is no relay and no Bluetooth fallback.
- The platform owns the UDP socket and the clock, as for ADR 0039.
- The cost grows with the group. When every member links to every other, *n*
  members hold *n(n - 1)/2* links, and each sends a copy of every value to
  each peer. One member that links to all and passes values on needs only
  *n - 1*, for one more hop and a group that depends on it. The application
  chooses.
- A device's links may share one UDP socket. The platform gives each datagram
  to every link on it, and a link ignores what is not its own.
- The application decides what to do when a link ends. One that forwards keys
  must release every key it was holding down.
- The link is compiled with the `webrtc-direct` feature and adds no
  dependency.

## What would undo this

- **Moving reliable messages to a reliable WebRTC channel**, unless the
  one-second timer can be changed first. The table is what comes back.
- **Queueing latest values.** A network slower than the sender then builds a
  delay that never drains.
- **One set of keys or one resend queue for a whole group.** The slowest
  member then sets the pace for all of them.
- **Turning certificate verification off**, as ADR 0039's listener must. There
  it is safe because a preamble follows. Here nothing follows.
