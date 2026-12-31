# Transport lifecycle

Transports come and go. This state machine governs which one a message takes,
when the selection changes, and why the change is deliberately reluctant.

The selection engine is called DORS. For the scoring model and tuning
parameters see [DORS deep dive](../dors.md) and
[DORS configuration](../dors-configuration.md); this document covers the state
machine and the invariants a change must not break.

## Invariants

**T1. Flapping is worse than a suboptimal choice.** A transport switch costs a
reconnection and often loses in-flight frames. Hysteresis, cooldown, and a
stability window all exist to make switching reluctant.

**T2. A demoted fallback must never pin out an available real transport.** This
is the one case where reluctance is wrong, and it is an explicit bypass.

**T3. Transport availability is observed, not assumed.** A transport that
accepts a frame and returns success has not delivered it.

**T4. Escalation signals are held, not sampled.** A signal that fires on one bad
sample and clears on the next produces exactly the flapping T1 forbids.

## Transport states

Two vocabularies overlap here and are worth separating before the diagram.

A transport reports its own **status**, one of five values: `Available`,
`Unavailable`, `Connecting`, `Disconnected`, `Error`. Stopping a transport
leaves it `Disconnected`, not `Unavailable`.

**Current** is not one of them. It is a selection-level overlay owned by DORS,
and the diagram below is drawn at that level: it collapses every non-available
status into one node to show when selection changes.

```mermaid
stateDiagram-v2
    [*] --> NotAvailable
    NotAvailable --> Available: transport reports up
    Available --> Current: selected by DORS
    Current --> Available: another transport selected
    Available --> NotAvailable: reports down, stopped, or errored
    Current --> NotAvailable: reports down, stopped, or errored
    NotAvailable --> [*]

    note right of Current
        One transport is Current per
        device, not per peer.
    end note
```

**Current is device-global, not per-peer.** The selector holds a single current
transport for the whole device. Nothing keyed by peer exists, so a change to
make selection peer-specific is a new data structure, not a tweak.

## Selection

```mermaid
flowchart TD
    E[Send, or a metric changed] --> A{Is the current<br/>transport still available?}
    A -->|no| P[Pick the best available. No gating.]
    A -->|yes| D{Current score < 0<br/>AND best score >= 0?}
    D -->|yes| B[Demoted-fallback bypass:<br/>switch immediately, ignore<br/>cooldown/hysteresis/stability]
    D -->|no| H{Passes hysteresis<br/>AND cooldown<br/>AND stability window?}
    H -->|yes| S[Switch]
    H -->|no| K[Keep current]
```

### The demoted-fallback bypass

The internet transport is scored with a deliberate demotion so the mesh is
preferred, when `prefer_online` is off and the message does not ask for the
internet. That demotion interacts badly with the ordinary gating, and the
bypass is the fix.

The sequence that makes it necessary:

1. A send finds the mesh peer unreachable and escalates to the internet
   transport.
2. That escalation makes the internet transport current **and re-arms the switch
   cooldown**.
3. The mesh peer comes back.

Without the bypass, the next send rides the relay for the entire cooldown and a
nearby off-relay peer is silently skipped. The bypass fires the instant a real
transport's non-negative score outranks the demoted sentinel.

## Escalation

Escalation is separate from scoring. It answers "this transport is failing, try
a stronger one" rather than "this transport scores lower".

| Trigger | Threshold | Hold |
|---------|-----------|------|
| Consecutive retry failures | 2 | n/a |
| Low success rate | below 0.30 | requires at least 5 samples first |
| Poor signal | RSSI below threshold | must persist 10 s |
| Queue congestion | queue depth over threshold | must persist a configured duration; recovery uses a ratio of the threshold, not the threshold itself |
| TTL near exhaustion | 2 hops remaining | signal held for a configured duration after detection |

Three details in that table are load-bearing and easy to lose in a refactor:

- **The success-rate trigger requires a minimum sample count.** Without it a
  single early failure on a fresh link reads as a 0% success rate and escalates
  immediately.
- **Congestion recovery uses a ratio of the threshold, not the threshold.**
  Recovering at the same value that triggered guarantees oscillation around it.
- **Signals are held after detection.** A TTL signal that cleared on the next
  message would escalate and de-escalate alternately.
- **A mesh transport's delivery evidence is the engine's acknowledgements.**
  BLE and Wi-Fi Direct have no send confirmation loop, so they never write
  their own success or failure counts, and the transport manager always fills
  them from acknowledged and abandoned deliveries. Internet, Reticulum and Nostr
  have a confirmation loop and keep their own counts. A receive-side event,
  such as a partial message dropped from the reassembly cache, is not a
  delivery sample. BLE once counted one as a send failure with no success ever
  recorded to balance it, which read as a 0% delivery ratio for the life of
  the process, hid every later acknowledgement, and tripped the low-success-rate
  emergency switch
  ([#557](https://github.com/Offline-Protocol/offline-protocol-sdk/issues/557)).
  The sample floor did not stop it, because DORS sampled the counts once per
  selection, so one stale ratio filled the window in a few sends
  ([#559](https://github.com/Offline-Protocol/offline-protocol-sdk/issues/559)).

## Default gating parameters

| Parameter | Default |
|-----------|---------|
| Switch hysteresis | 15.0 score points |
| Switch cooldown | 20 s |
| Stability window | 8 s |
| Poor-signal duration | 10 s |
| Retry failures before escalation | 2 |
| Minimum success rate before escalation | 0.30 |
| Minimum samples before that check | 5 |
| TTL escalation threshold | 2 hops |
| Prefer online | false |

## Metrics feeding the score

Scoring is multi-factor, over seven factors: signal strength, proximity,
bandwidth, congestion, energy, reliability, and load.

Two observations about the feed that are worth writing down because they were
learned the hard way:

1. **A metrics map with no production writer scores nothing.** A metric that
   only tests populate silently contributes a constant. Any factor added to the
   score needs a live producer, and the absence of one is invisible in unit
   tests.
2. **Configuration read once at construction does not respond to updates.** If
   the selector snapshots its configuration when it is built, a runtime
   configuration update changes a struct nobody reads. A configuration getter
   that round-trips through the same snapshot will confirm the update happened
   and prove nothing.

## Relay role

Relay promotion is derived from **observed forwarding behaviour**, not from a
declared role or a battery feed. That matters because it means the role
resolves on devices that report no battery telemetry at all.

Where a handicap is applied to discourage a role, it must be a **fixed
constant**, not a multiple of a measured span. A multiple of a span shrinks as
the span shrinks, so the handicap disappears exactly when the measurements
converge and it is needed most.

## Per-transport constraints

| Transport class | Chunk size | In-flight window |
|-----------------|-----------|------------------|
| Bluetooth LE | 4 KiB | 2 |
| Default | 32 KiB | 4 |
| Internet | 256 KiB | 8 |

Concurrent media transfers are capped per peer (2), so one large transfer cannot
starve the link.

**A Bluetooth LE peer with no link left is reported lost within a bound.** On
Android, once no link to a peer is up (a central connected to our server, or a
client link of ours whose connect completed, at any address the peer used), it
is reported lost 15 seconds later unless a link comes back first. Reconnect
attempts carry on during the grace; once the peer is reported lost, it returns
through discovery like any other lost peer. A dial still in flight is not a link,
because a dial to a phone whose Bluetooth is off lasts the stack's whole
connect timeout. Without the bound, links that closed cleanly kept the peer a
neighbour until the reconnect backoff gave up, about two minutes, and a peer
reached only through our server indefinitely.

**A Bluetooth LE peer with a live link is never reported lost.** On iOS a link
or a dial that drops while the peer is connected and verified on another
identifier, or subscribed to our server from one and heard from in the last
minute, retires the identifier that
dropped instead of reporting the peer lost or redialling it, and an identifier
of a peer linked elsewhere is not dialled. CoreBluetooth reports a cancelled
connect, including the one the connect timeout cancels, as a disconnect, so
without this a redial of a dead address reported a linked peer lost, and the
core refused every send to it until a new link was verified: ten minutes in
run 5 of the 2026-10-19 volume test. Android keeps one link per peer pair, and
its periodic refresh restarts the advertisement only while no link is up,
because each restart gives the advertisement a new random address
([ADR 0030](../adr/0030-one-bluetooth-le-link-per-peer-pair.md)).

**A Bluetooth LE link that only takes writes is redialled within a bound.** A
write without response reports success whether or not the peer can use it, and
a link outlives the app on the other end while what it meant does not: an
iPhone whose app restarts keeps its links through state restoration, but the
new process never heard the hello that named the central, so it cannot
attribute what that central writes. On Android, a client link is disconnected
and redialled at the same address, which writes its hello again, once nothing
from the peer has arrived on any link since the link came up, and a burst of
writes starting at least 10 seconds after its first one (the acknowledgement
timeout, so the core's resend or another message) has gone 10 seconds
unanswered since it ended. Writes less than 2 seconds apart are one burst,
because the peer can answer a message only once its last fragment has arrived:
counted one by one, a message that took longer than 10 seconds to send read as
an unanswered resend, and a healthy link was torn down mid-transfer. For a
short exchange that is 20 to 25 seconds after the first write (the check runs
every 5 seconds), and the redial follows within the 5 second reconnect
backoff, whether or not the peer holds another link; on two phones the first
message crossed 26 seconds after the dead link came up. One unanswered write
never counts, because the last frame of an exchange is often an
acknowledgement. Only a fragment counts as hearing the peer: a hello or a
subscription shows the peer is up, not that it can use what this side writes.

A peer is redialled for silence once until it is heard from again. Not every
frame asks for an acknowledgement (ephemeral frames and relay hints do not),
so a peer that only receives those, and sends nothing of its own, never
answers a link that works. Judged per link alone, each redial would start
unjudged and be torn down 25 to 30 seconds later for as long as the stream
lasted. So a peer whose first redial stays silent is left on that link, and
the failure this rule exists for comes back for it until it speaks.

A link the peer has answered once is never judged again. A peer that stops
answering after that can attribute what it receives, and is holding its
acknowledgements back for a reason of its own (a session it lacks): on two
phones, judging such a link again tore it down every 30 to 40 seconds while
the session healed. So a link that dies after its first answer is not caught
by this rule, and that includes a link the peer's restart kills: Android sees
no disconnect, so a link the old process answered keeps its answer, and the
new process writing to our server would count as an answer anyway. The rule
covers a link that came up and was never answered, the shape of the 2026-10-29
log. A link answered before the restart recovers through the egress fallback
and the duplicate-dial binding where they apply
([K9](../bridges/kotlin.md#k9-a-bluetooth-le-link-outlives-the-app-on-the-other-end)),
and on Android 12 and later through the next rule;
past those, it needs the peripheral to handshake its restored links again, or
delivery evidence from the core, which the transport does not see. A peer
whose replies come back over another carrier while Android sends over this one
looks silent here, because the transport cannot see them. And a link that is
dead in one direction only is not caught: a fragment the peer writes to our
server counts as an answer on every client link to it, whether or not the peer
can use what Android writes on that link. Narrowing an answer to a fragment on
the link itself would tear down healthy links, because an iPhone that holds
its own link to our server replies over it and notifies on Android's link only
when it holds none.

Without the bound, on 2026-10-29, an Android phone wrote to a restarted iPhone
for more than 90 seconds, and the pair carried nothing until the Android app
was restarted.

**A central asks again who a peer is when the peer's service changes.** The
handshake runs once per connection, so an app that quits, restarts or starts
over with a new identity leaves the other side holding a link named after
someone who is gone. The platform reports the change. iOS drops the link and
redials; Android 12 and later runs the handshake again on the link, and drops
it to redial when the service is not there or somebody else answers. The redial
comes about 5 seconds later. If it proves a different identity, the old peer is
reported lost and the new one discovered.

With several SDK apps on that phone the redial takes our own app's service
first, then the old peer's. An app that is not back within those 5 seconds loses
the link to another one. When it does come back its hello is refused, which makes
this side look again, find it, and move to it on a new link: about 9 seconds in
the device run of 2027-01-01.

A hello on a new link settles who is there too: an address remembered from a
link that has ended gives way to it. A mapping a live link proved refuses it,
and so does an address held for the redial above.
A refused hello makes this side read the peer's identity again, dialling back
if it has to, because a link can outlive the app that proved it with no sign to
the other end.
Until this rule, seen on two phones on 2026-12-28, a phone whose app wiped its
identity stayed a neighbour under the old address, and one whose app restarted
could no longer be written to.

## What "sent" means at each layer

This is a recurring source of confusion for application teams:

| Layer | "Success" means |
|-------|-----------------|
| Transport `send` returns Ok | The frame was accepted for transmission. Some transports enqueue unconditionally |
| Transport send confirmation | The frame reached the wire |
| Relay write acknowledgement | The relay accepted the frame |
| Delivery acknowledgement | The **recipient** processed it |

Only the last one is delivery. Unconditional-enqueue transports are the reason
relay hint frames must be pinned rather than routed: such a transport swallows a
self-addressed frame and reports success. Reticulum behaves this way. Bluetooth
LE and Wi-Fi Direct fail closed, because self is never a peer they hold a link
to, but that only helps on a device with no other carrier: the transport manager
treats a synchronous refusal as a fallback trigger and hands the frame to one of
the others anyway.

The same asymmetry decides where a frame for a mesh neighbor goes. DORS ranks
carriers without looking at the recipient, so on a device with a relay up it
can rank Nostr or the internet first for a recipient whose only path is a
direct Bluetooth or Wi-Fi Direct link. Those carriers accept the frame and
report success, the mesh fallback above never runs, and every retry takes the
same route. A Web Bluetooth central is always such a recipient: it holds no
relay presence at all. So `TransportManager::send` sends a frame for a
recipient with a live direct mesh link on that link first, on every path:
retries, acknowledgements and session control frames as well as the
application dispatch, which applies the same rule itself. A refusal falls
through to selection (`TransportManager::send_selected`) exactly as before, so
a marginal radio never strands a frame another carrier could take.
