# 0043. A personal space shares the device list and the block list, and own devices are not strangers

**Status:** Proposed

## Context

Device linking ([ADR 0042](0042-a-personal-space-links-one-users-devices.md))
proves which addresses are one user's devices and gives them a group space.
It stops there. Three gaps follow from that:

- **The device list is a list of addresses.** `list_linked_devices()` returns
  `off1...` strings. Every application has to invent its own way for a device
  to say what it is, and each one invents a different one.
- **The user's choices stay on one device.** A user who blocks someone on
  their phone is still reachable from that person on their laptop. A block is
  a decision about a person, not about a device.
- **Linked devices treat each other as strangers.** An application that turns
  `auto_key_exchange` off, so it can decide who it talks to, gets linked
  devices that share documents through the space but never open a 1:1
  session. Without a session no fast link
  ([ADR 0038](0038-a-fast-link-is-offered-inside-the-session.md)) and no
  real-time link
  ([ADR 0040](0040-a-real-time-link-keeps-nothing.md)) can run between them.
  A fast link also needs `accept_unrequested` on the hosting side, which an
  application leaves off so that strangers cannot have it bring up Wi-Fi.

An application could build the first two itself with documents in the
personal space. It would get them subtly wrong: a two-way block merge either
undoes every block made before linking or never lets an unblock made
elsewhere take effect, and a document is something any linked device can
write, so trusting it for membership would let one write decide who is the
user's.

## Decision

**Membership is read from MLS, never from a document.** The roster of the
personal space is the one source for "is this one of my devices". Every
document below describes devices the roster already names; an entry for an
address the roster lacks is never shown and never trusted.

**The engine keeps two documents in the personal space**, named with a
reserved `_op.` prefix:

- `_op.devices` has two maps keyed by device address: `names` (what each
  device calls itself) and `active` (when it last started with the space, by
  its own clock). Each device writes only its own entry, at start, on
  creating or joining a space, when the user renames it, and whenever a
  change from another device leaves it wrong. The device that removes
  another removes its entry.
- `_op.blocks` has one map, `blocked`, keyed by blocked address. The key's
  presence is the block, so an unblock deletes the key and the map's
  last-writer-wins rule settles a block and an unblock made apart.

Both are **read-only to the application** in the personal space: an edit
that bypassed the engine would be acted on by every other device without
this one ever having done it. Both are always replicated, whatever the
application's interest, and `data_remove_space` keeps them.

**A block list merge is three-way.** Each device remembers, in its sealed
personal-space record, what it and the shared list last agreed on. Absent
from the list, present here, agreed before: another device unblocked it.
Absent from the list, present here, not agreed before: a block not shared
yet. The mirror pair settles a block made elsewhere against an unblock made
here. A two-way merge cannot tell either pair apart.

**A device merges only once its copy of the list holds the space's
history.** The list's last-writer-wins rule orders writes by the history
each copy has seen. A device that shared its blocks on joining, before the
space's copy reached it, would have them ordered before an unblock made in
the space long ago, and lose them on every device. So a joiner writes
nothing to the list until a change from it applies or a member's offer
names a copy its own already covers, and the device that creates the space
writes a marker so there is always a copy to catch up with. A copy a device
does not hold is never read as empty, which would unblock everything it last
agreed on.

**A linked device is never blocked through the list, and a block on a linked
device is never shared.** Sharing it would have every device refuse the one
that is theirs.

**Own devices are not strangers:**

- They exchange key packages even with `auto_key_exchange = false`. The
  application already decided about them, by linking them.
- A fast link one of them starts is taken without `accept_unrequested`. The
  role checks (can this device host, can it join) still apply.
- `realtime_link_offered` gains `linked_device`, so an application can accept
  an offer from the user's own device without asking.

**The API** adds `linked_devices()`, returning address, name, last activity
and whether it is this device, and `set_device_name(name)` (at most 64 UTF-8
bytes once trimmed, no control or bidirectional formatting characters, kept
across restarts and spaces). A name another device wrote is held to the same
rule before it is shown.
The event `linked_devices_changed { space_id }` fires when another device's
entry arrives.

## Consequences

- An application shows "Sam's iPhone, active yesterday" with one call, and
  a block holds on every device the user has.
- A stolen device that is still linked can unblock someone on every device,
  block up to the block limit on every device, and rename itself to look
  like another. It can rename another device too, until that device hears
  of it and writes its own name back. Unlinking it is the remedy, as it
  already was for its access to every document
  ([R37](../security/threat-model.md#r37-a-device-link-code-admits-whoever-presents-it-first)).
- `last_active_ms` is the other device's clock. It is a hint for a person to
  read, never an input to a decision.
- Two engine documents cost a few hundred bytes per device in a space of a
  handful of members.
- The application can no longer use doc names starting with `_op.` in the
  personal space. Before this change no name was reserved there.

## Not done

- **Contacts and a profile.** The engine has neither, so there is nothing to
  sync. When it gains them they belong in this space under the same rules.
- **Platform and version fields.** The name carries what a person needs; a
  field nobody reads is a field to keep compatible.
- **Messages to every device.** A message sent to one address still reaches
  one device. That is a separate decision.

## What would undo this

Reading membership from `_op.devices` would let any linked device add an
address to the user's devices with one write. Sharing a block on a linked
device would let one device cut the user off from another. Making the merge
two-way loses either every pre-link block or every remote unblock. Letting a
joiner write to the list before it has caught up, or reading a missing copy,
or one an offer created empty, as the list, loses blocks the user made. Each of
those is a one-line simplification; the tests in
`protocol/tests/device_link.rs` that name them fail.
