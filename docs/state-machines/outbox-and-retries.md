# Outbox and retries

This is the send-side state machine. It governs a message from the moment the
application hands it over until it reaches a terminal state.

## Invariants

**S1. Every message with acknowledgement enabled reaches exactly one terminal
state**: delivered, failed, or cancelled by the application. There is no other
outcome and no indefinite pending state. Settling a message retires it from everything that could send
it again, so no retry, flush or acknowledgement timeout reports it a second
time. See [Giving a message up](#giving-a-message-up). One exception: a direct
message the relay has pushed settles with no event when its redelivery window
closes, because the push may have delivered it. Its last event is the
`MessageSent` the push produced. See [Parking](#parking). A cancel emits no
event either: the call's result is the answer. It is the one state a delivery
can still follow. See [Cancelling a message](#cancelling-a-message).

**S2. Expiry is terminal, including across restarts.** A restart may refresh a
relative delivery window, but an absolute cap bounds the total lifetime, or an
application used briefly once per window would re-grant a fresh window forever.
A relay-pushed entry has a tighter, fixed bound of its own, which nothing
refreshes.

**S3. A resend within a process lifetime is re-sealed, never replayed.** The
ciphertext is regenerated against the recipient's current session; the message
identifier is preserved so deduplication and acknowledgement still match. The
qualifier is load-bearing: re-seal provenance holds plaintext, so it is never
persisted, and an entry restored after a restart replays verbatim. See
[Provenance handling](#provenance-handling).

**S4. Frames that cannot be acknowledged, and questions the next one replaces,
never enter the ladder.** See
[Frames that never enter the ladder](#frames-that-never-enter-the-ladder).

**S5. A sender never has more than sixteen frames awaiting acknowledgement from
one peer over a mesh link.** The next one waits in the outbox and goes out,
oldest first, when an acknowledgement or a give-up frees a slot. See
[The per-peer window](#the-per-peer-window).

**S6. A full outbox refuses the newest message for the recipient with the
largest backlog, and never fails a message awaiting its acknowledgement.** See
[At outbox capacity](#at-outbox-capacity).

**S7. A resend that no carrier reaches waits at least half the rung its
recipient's silence implies, so a restart costs a backlog one attempt per
message rather than a climb up the whole ladder.** See
[A failed resend waits out its age](#a-failed-resend-waits-out-its-age).

## States

```mermaid
stateDiagram-v2
    [*] --> Queued: send()
    Queued --> Pending: transport accepted
    Queued --> Queued: no transport, deferred and retried

    Pending --> Delivered: ACK received
    Pending --> Pending: retry (backoff), re-sealed
    Pending --> Parked: relay reports recipient unreachable
    Pending --> Failed: retry budget exhausted, no live park counter
    Pending --> Parked: probe budget exhausted, park counter live

    Queued --> Failed: lifetime expired
    Parked --> Delivered: ACK arrives, carried back over the mesh
    Parked --> Queued: probe succeeds / peer returns
    Parked --> Failed: lifetime expired

    [*] --> Failed: refused, outbox full
    Queued --> Failed: evicted for a lighter recipient
    Parked --> Failed: evicted for a lighter recipient

    Queued --> Cancelled: application cancels
    Pending --> Cancelled: application cancels
    Parked --> Cancelled: application cancels
    Cancelled --> Delivered: ACK for a copy that had already left

    Delivered --> [*]
    Failed --> [*]
    Cancelled --> [*]
```

**Lifetime expiry cannot settle an entry that has a live pending
acknowledgement.** The sweep skips those, so while a message is genuinely
in flight its bound is the retry ladder, not the 7-day lifetime. Expiry reaches
an entry once it is no longer waiting on an acknowledgement, which is the normal
condition of a `Queued` or `Parked` entry.

The gate is on the acknowledgement, not on the state name, and the two can come
apart: an entry that never asked for an acknowledgement is never skipped, and a
pending acknowledgement can leave the tracker on its own through capacity
eviction or the timed-out-entry prune. So the `Pending --> Failed: lifetime
expired` edge is absent from the diagram because it is not the designed path,
not because it is unreachable in every accounting.

Two edges that are **not** there are worth naming, because both look like they
should be:

- **No transport is not terminal.** A send with nowhere to go persists to the
  outbox, offers the frame to the mesh, schedules a retry, and emits a
  non-terminal deferral event. Terminal failure comes only from retry-budget
  exhaustion or expiry. **A resend asks the same question.** The retry queue
  and both outbox flushes offer the frame to the mesh, under a resend generation
  once it is a timeout on ([Mesh networking](../mesh.md#what-handled-once-costs)),
  when no carrier takes it, and when a carrier takes it for a recipient it cannot reach (the
  internet transport and Reticulum accept any recipient; BLE and Wi-Fi Direct
  refuse one they hold no link to). Without that, a message whose first
  attempt went into a link that was already dead waited out its whole outbox
  lifetime for that link to return, while a neighbour that could reach the
  recipient was never asked.
- **Parking is entered from `Pending`, not from `Queued`.** The unreachable
  verdict is an asynchronous relay report about a message the transport already
  accepted, which is why there is a pending acknowledgement for the park to
  remove.

A message awaiting its acknowledgement is never evicted, so the eviction edges
leave `Queued` and `Parked` only. See [At outbox capacity](#at-outbox-capacity).

### Giving a message up

**A message that fails leaves the retry queue, the acknowledgement tracker and
the outbox together.** Capacity eviction, lifetime expiry, retry exhaustion and
an acknowledgement timeout that finds no outbox entry all go through one
function (`retire_undeliverable_message`) for that reason, and the event each
one owes the application is emitted by the path itself. A session confirmation
probe leaves through the same three-way teardown (`forget_outbound_message`)
when it is superseded by a newer one or withdrawn (its session confirmed or torn
down, or its send failed after it was queued), without the delivery failure a
give-up records against the carrier: it did not fail, it was replaced or is no
longer needed.

**A member removed from a group is sent nothing more of that group.** When a
removal reaches this device's roster (the admin's own `remove_from_group`, or a
member applying the commit), every group message frame of that group still
queued for the removed member takes the same three-way teardown and is reported
with a terminal `message_failed`, reason `"Recipient removed from group"`. No
failure is recorded against the carrier: the link works, and the remaining
members still use it. Without this, a member removed while out of range kept
every group message queued for them on the ladder until expiry, each resend
crowding the neighbour link, and removal was the one thing an application could
do about an absent member that changed nothing. The removal notice to the member
is queued afterwards and survives, as do their direct messages and other groups'
frames to them.

Removing the outbox entry alone is not enough, because the retry and flush paths
re-create a missing entry before they resend, with fresh timestamps. An id left
in the retry queue is therefore never expired by anything: the outbox is the only
thing that expires a message, and each resurrection resets its clocks. Eviction
once removed only the outbox entry. The next retry brought the message back and,
the outbox being full, evicted a different one to make room, whose own retry did
the same. A device holding more than a full outbox of undeliverable messages
reported a terminal failure on every retry, indefinitely, for ids it had already
settled. An id left in the acknowledgement tracker fails differently: its
timeout reports it failed a second time, and an acknowledgement arriving first
reports it delivered after it was reported failed.

### Cancelling a message

**After `cancel_outgoing_message` returns true, nothing on this device sends
the message again.** It takes the same three-way teardown, and two more places
are cleared with it: the queue of messages waiting for a session, whose record
is plaintext, and every transport's own send queue (`Transport::withdraw`). The
transport queue counts because an accepted frame can wait there for minutes on
a busy link, and one left behind was sent after the application had been told
it was taken back. A frame the platform has already taken is past recall.

**A cancelled message that arrives anyway is still reported.** A copy may have
left before the cancel, and the teardown removes both records an
acknowledgement is matched to, so the engine keeps a short one (recipient,
first send time, last carrier, never content) and emits `message_delivered`
from it, once. The acknowledgement must come from the recipient, the same rule
as any other. The record is in memory and holds the last 256 cancels, so a
delivery acknowledged later than that, or after a restart, is not reported.

A connection request or answer and a file chunk are refused: each has state
that this teardown would leave behind, and a call of its own that settles it.

## Timing

| Parameter | Default | Notes |
|-----------|---------|-------|
| Acknowledgement timeout | 10 s | Starts at **local enqueue**; extended up to 60 s while the frame is still queued |
| Maximum retries | 10 | |
| Backoff multiplier | 2.0 | Exponential |
| Maximum backoff delay | 300 s | Caps the exponential |
| Maximum pending acknowledgements | 1000 | At the ceiling a send is held, not failed (see below) |
| Outbox capacity | 500 entries | When full, the newest message to the heaviest recipient is refused (see below) |
| Outbox lifetime | 7 days | Per entry, carrier-relative |
| Absolute lifetime cap | 4 × lifetime (28 days) | Measured from first send, bounds restart refreshes |

### The timer starts at enqueue

The acknowledgement timer starts when the message is enqueued locally, not when
it reaches the wire. Transport send confirmation advances the Welcome lifecycle
but does **not** re-stamp the acknowledgement timer.

This is the mechanism behind the group fan-out scaling cliff. When a rate
limiter defers frames, a frame late in a large fan-out can time out and be
retransmitted before it was ever written. Deduplication absorbs the duplicates,
so the cost is wasted work rather than loss, but the effect is real past roughly
118 members.

**A frame still in a local transport queue gets a bounded extension instead
of a retry.** When an acknowledgement times out, the sender asks its carriers
which frames they have accepted but not started writing (only BLE knows today:
a message counts as queued until the bridge pulls its first fragment, which is
why each native bridge stops pulling once a peer holds 32 fragments, and the
browser at 4; at 576 the extension saw almost nothing). Such a frame gets one
more full timeout, repeatedly, until a minute has passed since the attempt, and
only then falls through to the ladder. The ladder holds a resend behind a
queued copy for one more rung, and only within a minute of the last copy
handed to a carrier: the direct send, whose minute is the timeout's (it hands
the message over exactly when that minute runs out), or a copy handed to a
neighbor, which is the only hand-off a message the mesh carries has. The bound is
what keeps a link that died without telling the transport from pinning a
message to it, never failing it and never offering it to another carrier.

The failure this prevents is a feedback loop on a link carrying less than it
is offered. Each retry appended a second copy behind the first, re-sealed under
a fresh ratchet generation, so the queue grew, the round trip grew past the
timeout, more frames were retried, and the receiver skipped one generation per
copy it dropped as a duplicate. In the 2026-10-19 volume test the sender logged
12,152 retries against 2,434 messages the receiver decrypted, and the receiver
ended up past its forward window (see
[Session lifecycle](session-lifecycle.md)). The extension restarts the deadline
without touching the send time the round-trip estimate reads.

### A failed resend waits out its age

**A resend that fails while no carrier reaches the recipient waits at least
half the rung the message would be on had it climbed the ladder for as long as
its recipient has been silent.** The silence runs from the later of the
message's first send (`first_sent_at`) and the recipient's last
acknowledgement of any of our messages, and the rung is the first one whose
cumulative wait passes it. A message sent a second ago is still at the bottom
of the ladder; one sent two days ago to a recipient who has not answered since
waits the cap. Both failure paths apply it: the retry queue's, and the outbox
flush that a restart and every reconnect run. The last acknowledgement is held
in memory only, so after a restart the silence is the message's age, which is
the case the floor exists for.

The count is not what changes. It still counts the attempts this process
made, which is what `MessageRetrying` reports, and `maxRetries` still does not
bound it (no transport is not terminal). Only the wait follows the silence.

The failure this prevents is a restart replaying the ladder for a whole
backlog at once. The retry count lives only in the retry queue, which a
restart empties, and an outbox entry is persisted at creation with no count,
so every restored message started again at one second and climbed 2, 4, 8 s
and on, together. In a field report a three-person group sent a location
update every 30 seconds while one member was away for two days: after a
relaunch each of the two phones logged over 1,100 resends in four minutes,
about eight rungs for each of 170 messages. Each resend also handed a copy to
the one neighbour over Bluetooth, and a chat message between the two phones
side by side waited behind them for minutes.

The flush itself still sends at once, because a reconnect may be exactly what
lets the backlog through. It is the attempt after a failed flush that waits.

A recipient some carrier reaches keeps the plain ladder: it failed for another
reason (a full queue, a refused write) and should be tried again soon.

The silence is measured from the last acknowledgement, and not from the first
send alone, to keep [the receipt rule](#parking) for a recipient past a
neighbour. An acknowledgement schedules the recipient's other waiting messages
within one timeout and starts their counts over, because the recipient just
answered. No carrier of ours reaches a recipient past a
neighbour, so measured from the first send, each of those messages fell back to
the cap after its one post-receipt attempt, and a copy the mesh lost waited
minutes for a recipient that had answered seconds before. A message in neither
outbox has no age to read and keeps the plain ladder.

**Messages waiting on the floor are spread across the upper half of their
rung, fixed per message id.** A restart fails a backlog within seconds, and at
the cap every message would otherwise be due at the same instant on every
round from then on.

## At the acknowledgement ceiling

**A frame is never transmitted without a slot to track it, and a full table
holds a send back rather than failing it.** Every transmit path asks the
pending-acknowledgement table for a slot before it writes. With none free, the
message goes to the outbox and the retry queue at its first attempt, the
application receives `message_deferred` with reason `ack_capacity`, and the send
returns its id as usual. The retry queue tries it again at the ladder's first
rung, without spending an attempt and without re-sealing it, and sends it as
soon as an acknowledgement frees a slot.

Both halves exist because the other order failed. The check used to come after
the transmit, as a registration error. The direct send path returned that error
to the application for a message already on the wire, so in the volume test one
phone's API accepted 2,748 messages while the other received 4,626. The retry
path propagated the same error out of `process()`, which then returned before
the timeout sweep on every tick: the one step that frees slots never ran again,
and the engine never recovered. `process()` now runs every step on every tick
and reports the first error at the end.

Two more things kept the table from draining, and both are gone. A refused
registration used to mark every timed-out entry and discard the list, and the
sweep skips a marked entry, so those messages were never retried. And the
prune of timed-out entries ran at a fixed five minutes, exactly the ladder's
maximum delay, so the slot of a message on its ninth retry was gone just before
that resend fired. The prune age is now twice the ACK timeout plus the maximum
delay.

`ack_capacity` is the signal to slow down. It appears when the application
offers more than the link carries for long enough to fill the table. With the
per-peer window below, a single mesh peer can no longer fill it.

## At outbox capacity

**A full outbox refuses the newest message for the recipient holding the
largest backlog, and never fails a message awaiting its acknowledgement.**
Three rules, applied when the application sends and the outbox already holds
500 entries:

1. A message awaiting its acknowledgement is never evicted: it is on the wire,
   and failing it leaves an acknowledgement that settles nothing.
2. A message never displaces another to the same recipient. When the new
   message's recipient holds the largest backlog (ties included), the new
   message is refused: it gets no outbox entry, the application receives
   `message_failed` with reason "Outbox capacity exceeded" and no attempts,
   and `send` still returns its id.
3. Otherwise the recipient with the largest backlog pays, with the same
   terminal event. A message the per-peer window holds for a live peer goes
   newest first, so the front of that line, the part about to be sent, stays
   and the conversation stays contiguous; any other entry goes oldest first.
   A week of messages to one unreachable peer, or a long held line to one
   slow peer, cannot block a message to anyone else.

Held messages were once never evicted on a live link. Then one slow peer whose
held line filled the outbox made every send to every other recipient a
refusal: the outbox was full of messages that had never left the device.

When nothing may be evicted (every entry awaits its acknowledgement), the new
message is refused. Internal frames
(key packages, Welcomes, receipts) are never refused: they evict by rules 1
and 3 regardless of their own recipient, and when every entry is being
delivered they are admitted over the cap, which the acknowledgement table
bounds. Media chunks keep their own cap and their oldest-first eviction.

The rule this replaces evicted the least recently sent entry to admit any new
one, whatever either was doing. In run 5 of the 2026-10-19 volume test a
ten-minute Bluetooth outage failed about 2,500 queued messages per phone that
way, each so that a newer message to the same unreachable peer could take its
slot, and the application learned of each failure minutes after it had shown
the message as queued. Under load on a live link the same rule failed frames
already on the wire, whose acknowledgements then settled nothing. Refusing the
newest instead keeps a queued conversation contiguous and tells the
application at the moment of sending.

## The per-peer window

**At most sixteen frames that wait for an acknowledgement are in flight to one
peer over a mesh carrier (Bluetooth LE, Wi-Fi Direct).** A seventeenth is held:
it goes to the outbox, the application receives `message_deferred` with reason
`peer_window`, and the send returns its id as usual. Held messages go out
oldest first as slots free, at most a flush batch per peer per tick. A new
message never overtakes one already held. Holding is not an attempt: nothing is
sealed and no retry is counted.

Session control is never held: a key package, a Welcome, a confirmation probe
or its answer. They heal the session the window's frames are sealed under, and
held behind sixteen frames the peer cannot decrypt they would wait for
acknowledgements that never come.

The count is derived from the outbox, entries to that peer with at least one
attempt whose last carrier was a mesh one, so a settle, give-up, expiry or
eviction frees its slot without a path having to remember to. A resend of a
frame already in flight always passes. When the peer's mesh link goes, the
window stops applying and everything held goes to transport selection.

The failure it prevents is congestion collapse on a link carrying less than it
is offered. Without it the sender handed the carrier every new frame, every
resend and one acknowledgement per received frame, into one unbounded queue,
on a timer that starts at enqueue. In run 4 of the 2026-10-19 volume test the
Android phone's indication path carried 12 to 16 frames a second against 15
offered. The acknowledgement round trip crossed the timeout after about two
minutes, each resend cost the receiver one more acknowledgement on the
saturated path, that path's rate halved, both phones filled their
acknowledgement tables, and every later send evicted a message as "Outbox
capacity exceeded": 70.5% delivered, 50,000 retries. The four earlier fixes on
that branch (the ceiling above, the re-seal budget, the BLE stall teardown,
the bridge pull mark) each removed one amplifier of the same loop. The window
removes the loop: it bounds the queue, and with it the round trip, the
resends and the receiver's ratchet gap, at any link rate.

Sixteen is above what that link carries in one unloaded round trip (about six
messages, counting the receiver's acknowledgement coalescing and a processing
tick on each side), so it costs no throughput, and it keeps the loaded round
trip there near three seconds. A compile-time assertion keeps a full window's
worth of retries inside the re-seal budget.

The relay is not windowed. Its mailbox is store-and-forward, and holding a
message back from it would strand it on a device the user may close.

## Retry re-sealing

A retry does not replay stored bytes, as long as the re-seal provenance staged
at send time is still in memory. Before each retransmission the payload is
re-sealed against the recipient's **current** session state, preserving the
message identifier.

### Why

An MLS session that has forked leaves stored ciphertext sealed to a dead epoch.
Replaying it fails forever. Re-sealing means the resend that follows a
receiver-side heal actually delivers.

This is the sender-side half of the desync recovery documented in
[Session lifecycle](session-lifecycle.md). Together with the receiver-side
withheld acknowledgement, it is what makes a session fork recoverable without
message loss, for entries whose provenance is still in memory.

### The re-seal budget

**A sender never seals more than a quarter of the smallest receiver forward
window past the last frame that receiver acknowledged by re-sealing
resends.** Every
re-seal spends a ratchet generation. The receiver has to fast-forward over it,
and one it drops as a duplicate of a message it already holds is never
decrypted at all. A receiver more than the forward window behind decrypts
nothing from that sender until the pair re-keys. So the sender counts, per
session, the frames it has sealed past the newest one the peer acknowledged
(an acknowledgement proves the peer decrypted that far). Once the count reaches
the budget, a resend goes out verbatim,
which spends nothing and still decrypts unless the receiver has since moved
more than the out-of-order tolerance past it. The next acknowledgement re-opens
the budget. New messages always seal; the budget leaves them the rest of the
window.

The budget is 256: a quarter of 1,024, the window of a leaf node, which runs
mls-rs. mls-rs fixes that window and offers no setting, so it is smaller than
the 8,192 a phone's OpenMLS group is configured with, and a budget derived
from the phone's window (2,048) let a sender walk a leaf past its window by
re-sealing alone. `tools/mls-interop` pins the leaf's 1,024 against mls-rs
itself. With the per-peer window, unacknowledged seals grow only by resends of
at most sixteen frames, so the budget trips only after a whole retry ladder
with no acknowledgement; a compile-time assertion keeps it above that.

**One exception: a resend whose verbatim bytes can no longer decrypt is
re-sealed past the budget, up to half the smallest forward window (512).** A copy sealed more
than the out-of-order tolerance (32) before the newest frame this device sealed
is refused by a receiver that has decrypted anything since, and a mesh link
carries no answer for it, so verbatim it was resent until its ladder ran out.
Run 4 of the volume test lost 525 messages that way, 3,308 decrypt failures on
the receiver. Re-sealing such a resend spends a generation, which is what the
budget rations, so the exception stops at half the window: the receiver going
deaf is the failure the budget exists for, a wasted resend is not.

Without it, a link that stops carrying acknowledgements turns the retry ladder
into a key-burner. In the 2026-10-19 rerun one phone re-sealed 20,919 resends
during a 17-minute stall and left its peer past even the widened window. The
count is in memory and per session incarnation, so a rebuilt session starts
from nothing and an acknowledgement for a frame of the old one vouches for
nothing. Acknowledgements are unauthenticated, so a forged one can give
re-seals back, but never more than a sender had before the budget existed.

### Provenance handling

Re-seal provenance holds **plaintext**, so it is memory-only and never
persisted. Three rules follow:

1. Staging is strictly transient. Taking a staged re-seal always removes it, and
   removing an outbox entry clears any staged re-seal as well, so a
   staged-but-dropped send never strands plaintext.
2. Re-sealing is gated on the session being confirmed. Re-sealing against an
   unconfirmed session would produce ciphertext the peer cannot open either.
3. **An outbox entry restored after a restart has no provenance, so it replays
   verbatim.** This is the deliberate cost of not writing plaintext to disk, and
   it bounds the no-loss claim above: a fork that begins before a restart is not
   recovered by the resends that follow it, and those messages settle as an
   honest failure rather than delivering late. Persisting the plaintext would
   close the gap and is rejected for that reason.

Media has no equivalent. Chunks are re-encoded rather than replayed, and media
recovers through a descriptor-based resend request.

## Parking

When the relay reports a recipient unreachable, a direct message is **parked**
rather than retried into a void.

A relay push is the second trigger. When the recipient has no live socket the
relay hands the ciphertext to a device push and answers
`MessageSent { pushed: true }`; if the push is lost and the relay kept no copy,
nothing re-delivers the frame when the recipient reconnects. The bridges report
that answer to the core as `relay_pushed`, and the message parks exactly as below
with two differences, both because the push may have delivered it: only a plain
direct message parks (a connection request keeps its typed tracking and a
Welcome its lifecycle, both awaiting the answer a delivered push produces), and
**no `MessageUndeliverable` is emitted**, on the push or on any later probe of
that frame. The relay remembers what it has pushed for 7 days (a day on older
relays) and answers a repeat with `DeliveryError` rather than a second
notification, which reaches the core as an ordinary unreachable verdict. The
outbox entry therefore carries a persisted `relay_pushed` mark, and a verdict
for a marked entry re-parks it silently. Without the mark the silence would
last exactly one probe interval.

**A pushed entry lives at most 7 days from its first send**
(`REDELIVERY_WINDOW_MS`), and is then dropped with no event. The window is
fixed: the probe's sends do not slide it, an in-flight acknowledgement does not
hold it open, and a restart does not refresh it. Three windows have to agree
for a re-send to be harmless: the relay's push claim (past it, a re-send is a
second visible notification), the relay's mailbox retention, and the
recipient's deduplicator (past it, a re-send is a replay the recipient no
longer recognises, so it reaches a ratchet whose generation is spent, fails to
decrypt, and is never acknowledged, which brings it back on every reconnect).
All three are 7 days, and so is this one. It is a constant rather than the
configured outbox lifetime because the relay's windows do not move with an
application's configuration. Without it, the sliding lifetime and the restore
refresh kept a pushed entry alive out to the absolute cap, and every lapse of
the relay's push claim inside that span was another notification for an old
message.

A parked message is probed periodically with a backoff that widens from 15
seconds toward 10 minutes. When the peer returns, parked messages re-enter the
queue.

**A frame the relay's mailbox holds is parked without that probe.** A relay
advertising `mailbox_v1` answers `stored: true` beside the `DeliveryError` or
the pushed `MessageSent`, meaning it has kept the frame and will re-send it on
the recipient's next connection. The bridges report those two answers as
`relay_stored` and `relay_pushed_stored`, and the park is otherwise identical:
the pending acknowledgement still goes, the entry still stays, the frame is
still offered to the mesh, and the recipient is still watched. Only the timer is
dropped, because a probe would rewrite a copy the relay already has - once per
rung, per parked message, for as long as the peer stays away.

Recovery is the relay's own redelivery, and the reachability edge behind it. A
returning peer already re-drives every parked frame the outbox holds, so a held
copy the mailbox evicted or expired is covered by the same edge that has always
covered an unheld one. What the token saves is therefore the probe rungs while
the peer is away, not the write on its return. Past the mailbox's own retention
the guarantee is that edge and the outbox lifetime: the trade
`edge_driven_unreachable_dm` opts into for every parked frame, taken here for
held frames alone, where something else is already committed to delivering
them.

`stored` is a statement about one message, so only the id the relay named is
reported that way; everything else this path drains keeps the ordinary
unreachable verdict. A missing key - an older relay, a relay whose mailbox is
off, a store that failed - means no copy is held, and the probe stands.

**Each held frame takes the token from its own verdict, even after the drain.**
The relay answers every submission separately, and the first answer for an
offline recipient resolves that recipient's whole in-flight set. So a client
reports the id its verdict named even when that set is already empty. Without
that, only the first frame of a burst parks probe-free and every other one pays
a probe rung before the relay says `stored` again. A frame reported this way
has usually been reported once already, as unreachable by the drain, and the
second report is safe for each kind of frame:

- A plain direct message is re-parked, and the re-park is what retires the
  probe the first report scheduled.
- A Welcome the first report already failed is left alone, so one send climbs
  one rung of its ladder and the app hears `welcome_send_failed` once.
- A connection request has already had its typed undeliverable event, which
  consumed its tracking. It parks as the plain message it now is, with that
  path's `MessageUndeliverable`, which is where the verdict on its first
  acknowledgement retry would have taken it anyway.
- An id with no outbox entry is ignored.

**Parking removes the pending acknowledgement**, which is what makes it
different from a long retry: nothing is counting down against the message any
more.

Removing it is only half the change. The park also **offers the frame to the
mesh**, because the relay has just supplied a fact no local transport status
can, that this specific peer is not on the relay, and a neighbour may still be
able to carry it. An offered copy can therefore arrive and be acknowledged while
no pending acknowledgement exists to match it against, so a message in the
outbox is **settleable without one**: the recipient's acknowledgement settles it
`Delivered` directly and emits the delivery event.

**An acknowledgement sends a peer's other waiting traffic only if the peer is
parked.** Those messages are on escalated probe timers, so they go at once.
Otherwise nothing is sent at once: each of the peer's other waiting messages,
oldest first, gets a slot one acknowledgement timeout away plus one spacing per
message ahead of it, the spacing being half the rate a neighbor accepts from
this device. Each one moved starts its retry budget over, as a re-drive does:
the receipt proves the peer answers, and a message carrying the count of a long
wait alone would fail for good one timeout later, delivered or not. One already
due sooner keeps its count. The reset cannot tell whether a message failed
before or after the route came back, so while other receipts keep arriving, a
sibling that keeps failing cycles through the rungs below about one timeout,
and only its outbox lifetime ends it, as on the
re-drive this replaced, which sent it on every receipt. The spacing is per
recipient; backlogs for several recipients behind one neighbor still add up
there. A message on a later backoff moves to its slot, and one resting
edge-driven with no retry entry (`edge_driven_unreachable_dm`) is scheduled at
it. A slot only ever moves a message earlier, and a later receipt computes the
same slots from a later moment, so however many receipts arrive, none makes a
message go sooner than one timeout after it. Sending them at once is the
failure this prevents: every message of a mesh burst is waiting for its own
receipt, so each receipt re-sent all the others, and ten messages cost about
forty-five more frames against a next hop that accepts fifteen at once. Its
refusals lost receipts, which are never resent. Leaving them alone entirely is
the opposite failure: a message that backed off while the route was gone has no
neighbor edge to wake it when its recipient is more than one hop away, and could
wait out five minutes after the route came back, and a resting one would never
go. One shared slot instead of spaced ones is the smaller version of the first
failure: forty messages put thirty frames on the next hop in a twentieth of a
second, against a burst of fifteen.

A parked peer's re-drive is not bounded this way. A re-drive that fails
everywhere restores the park counter, and a relay verdict on a re-driven frame
parks it again, so the next acknowledgement can re-drive the same messages.

The park is not the only such offer. A direct send that no carrier takes also
hands the frame to the mesh, and registers no pending acknowledgement, because
nothing accepted the frame. The settle arm covers it too: it requires the id to
be a plain DM still in the outbox and the answer to come from its recipient,
and nothing about a park. It once also required a live park counter, and every
message the mesh carried to a peer two hops away was then delivered, read, and
kept in the sender's outbox until its lifetime failed it.

**The offer and the settle arm are one change; neither is correct alone.** An
offer without the settle arm delivers messages the sender never learns about,
which is worse than leaving the message waiting. Any future path that hands a
message to another carrier without a pending acknowledgement inherits this
obligation.

The probe itself re-enters the acknowledgement machinery but may never earn a
relay verdict, since a mesh carrier cannot produce one. A probe that exhausts
its budget with a live park counter therefore **re-parks** rather than settling
terminally; settlement is reserved for delivery or outbox expiry.

## Frames that never enter the ladder

Relay hint frames (`__GRP_RELAY_REG__`, `__GRP_RELAY_BCAST__`) are self-addressed
and replaced by the local bridge before transmission. No acknowledgement can
ever return for them.

They MUST be sent with acknowledgement disabled: no outbox entry, no pending
acknowledgement, no retry entry. On the ordinary ladder such a frame is
retransmitted 10 times over roughly 800 seconds, each resend costing another
full relay fan-out under a fresh relay-minted identifier that receiver
deduplication does not catch, ending in a delivery failure for an identifier the
application never saw plus a transport-selector penalty for a transport that did
nothing wrong.

They MUST also be pinned to the internet transport rather than routed by the
selector, for the reason given in
[Control messages](../spec/control-messages.md#relay-hint-frames).

Their retry policy lives at the application layer: bounded, explicit trackers
with their own timeouts and their own downgrade paths.

### Discovery queries

**A service discovery query (`__SVC_DISC_Q__`) is sent once, to peers a
carrier reaches now.** No outbox entry, no acknowledgement, no retry, and no
hand-off to neighbours for a peer that is out of reach, by the device that
asks and by each device that passes the query on. The gossip is what reaches
the devices beyond the neighbours. Asking again is the recovery. Linked peers
come first, and a relay's peers fill what is left of the fan-out: an online
relay claims to reach everybody, and drawing from all of them alike left the
phone in the room unasked. A verdict on a query is recorded like one on a
message, through a small map of the ids sent, since there is no outbox entry
to find the recipient by.

On the ladder, each query to a peer that had left stayed in the outbox for its
full lifetime and was offered to every neighbour on every resend. An
application that asked every 8 seconds held 53 and 73 of them on two phones,
and a message between the two waited 3 min 40 s behind them.

**An answer (`__SVC_DISC_R__`) does enter the ladder, for 60 seconds**, the
window its query is remembered in. A provider answers a query id once, so a
lost answer has no other recovery. Then it takes the three-way teardown with
no event, on the tick or on a flush for a returning peer, whichever comes
first. Neither frame is persisted, and one an older release persisted is
dropped at restore.

## Offline push

When the recipient is not reachable and a push channel exists, the ciphertext
travels in the push payload. The message stays in the outbox: a push is a wake
signal plus an opportunistic delivery, not an acknowledgement. The relay tells
the sender it pushed (`MessageSent { pushed: true }`), and the sender parks the
message on that answer; see [Parking](#parking).

## Restart behaviour

On restore:

1. Lifetime drops an entry, with a terminal failure event, only when it is past
   **both** windows: the carrier-relative lifetime *and* the absolute cap.
   Capacity overflow and unreadable records drop entries too, on their own
   rules. A relay-pushed entry past its fixed redelivery window is dropped
   whatever its other windows say, and with no event (see [Parking](#parking)).
2. An entry that survives and is past its carrier-relative window gets that
   window refreshed, because a restart means a fresh delivery opportunity.
   Entries still inside their window keep their original stamp.
3. Restoration of per-peer end-to-end capabilities MUST complete **before** the
   queued sends flush, or the flush emits downgraded envelopes to every
   established peer.
4. Every restored entry is attempted once by the flush on `start()`, and a
   failed attempt waits out the rung its age implies rather than restarting
   the ladder (S7,
   [A failed resend waits out its age](#a-failed-resend-waits-out-its-age)).
   The retry count is not persisted and comes back at zero, and no
   acknowledgement time survives either, so the age is what carries the
   history across.

Rules 1 and 2 read as one rule and are not. The restore drop requires both
windows to have lapsed, while the in-process sweep drops on **either**. The
difference is deliberate and it is visible: an entry past the absolute cap whose
carrier-relative window was refreshed by a park probe survives restore, and is
then dropped by the first in-process sweep instead. An implementation that
harmonizes the two operators loses the refresh in one direction, or the cap in
the other.

Ordering rule 3 is easy to get wrong because both steps happen during startup
and neither obviously depends on the other. It is a real ordering constraint.
