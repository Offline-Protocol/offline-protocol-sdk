# Device linking

One person, several devices. Every install has its own identity and address
([Identity](identity.md)), and nothing else in the protocol says that two
addresses belong to one person. This chapter specifies the one place that
does: a **personal space**, an MLS group that only one user's devices join,
and the **link ceremony** that admits a device to it. The decision record is
[ADR 0042](../adr/0042-a-personal-space-links-one-users-devices.md).

The ceremony adds no prefix. It rides an optional field on the connection
request and an optional field on the group Welcome, and every other step is
the [group protocol](group-protocol.md)'s own.

## Invariants

1. **A device joins a personal space only by proving a live link code.** The
   proof is checked by a device already in the space, against a code that
   device issued. No other request admits a device, and the ordinary invite
   path refuses the personal space outright.
2. **A code admits at most one device.** It is spent the moment a proof
   matches it, before anything that can fail, so a request that matched and
   then failed does not leave the code open for a second one.
3. **A code stops working when it expires, and when its issuer's process
   ends.** Codes are never persisted. A restart revokes every code the device
   issued.
4. **The secret never travels after the code is shown.** The joining device
   sends a MAC keyed by it, bound to both addresses, inside a frame its own
   identity key signs.
5. **A device joins a personal-space Welcome only when it asked for that
   Welcome.** The Welcome names the attempt it answers, and a device that is
   not waiting on exactly that attempt from exactly that sender declines it
   before joining.
6. **A refusal admits nobody and says nothing about the code to the asker.**
   The issuer reports its reason locally; the joining device hears only that
   it was refused.
7. **A device holds at most one personal space.** A device that has one
   refuses to consume a code, because two spaces cannot be merged and one of
   them would lose its documents.
8. **Who is one of the user's devices is read from the MLS roster, never
   from a document** ([below](#what-the-space-carries-for-the-engine)). Any
   linked device can write a document; only an admitted device can be on
   the roster.

## The personal space

A personal space is an ordinary MLS group created by `create_personal_space`
or, lazily, by the first `create_device_link_code`. Its group id is a
`DataStore` space id like any group's, and its documents replicate over the
[group sync path](data-sync.md).

What makes a group a device's personal space is the device's own persisted
record (and, when that is lost, its own marker on the group, below), never
the group's name or anything a peer says. The record is one
protocol-state entry under the key type `personal_space`, id `current`,
sealed by the state record key. It holds:

- `space_id`: the group, when the device is in one;
- `pending_links`: the link attempts the device is waiting on, each an
  issuer address, a link id, a refusal tag, the id of the key package
  minted for it, a wall-clock deadline, and, once a Welcome answering it is
  being joined, that Welcome's group;
- `unlinked`: devices removed from the space that may not have heard, at most
  32, each with the removal's epoch and time and how often it was told again.
- `admitted`: devices this device admitted that are still in the space, each
  with the `timestamp_ms` of the request that admitted it (see
  [Linking again](#linking-again)). An entry is written before the
  admission's invite, not after it (see [Judging a request](#judging-a-request)).

The device also marks the group itself, in its own MLS metadata for the
group (custom key `offline-protocol.personal-space`), when it creates or
joins the space. It unmarks it when the space ends, from the metadata
itself, since leaving deletes the MLS group but not its metadata, and it
unmarks any group it joins by an ordinary Welcome: a mark left by an earlier
membership must not ride in on an invite from whoever knows the group's id.
The marker is local: no frame carries it and nothing a peer sends sets it. It exists because a
reinstall can keep the MLS store (on iOS, the Keychain) while losing the
protocol state the record lives in. The device then keeps its address and
its membership, and without the marker it would be a working member of a
space it no longer calls its own: a code from another device in the space
is refused as `already_linked`, and creating a space would split the user's
documents across two.

A record whose group MLS reports it no longer holds is dropped at start-up
and reads as no personal space at any time. Only that report drops it: a
group MLS could not be read is kept, because dropping the record on a
transient storage error would leave the device a working member of a space it
no longer calls its own, and the next code it issued would create a second
space and file the user's documents there.

A record that cannot be read at all (a storage error, which may pass) reads
as no personal space for that run, and nothing is written over it:
`create_personal_space`, `create_device_link_code` and `link_device_with_code`
fail until a later start reads it. A record that reads but does not decode
is corrupt, not unavailable, and is treated like a missing one: the next
start recovers the space from the group's marker (see [Start-up](#start-up)),
and failing that reads as no personal space, which the application sees and
links again.

Every change of `space_id` clears `unlinked` and `admitted`, which describe
the space it named. A space is created only when its record is written:
`create_personal_space` (and so `create_device_link_code`) fails, and removes
the group it just made, when the write fails, since a space used for one run
and forgotten at the next start would be replaced by a second one.

**Who may add and remove devices:** every member of a personal space is one
of the user's own devices, and each is admitted as an admin of the group. Any
linked device may therefore issue a code, and any linked device may unlink
any other. No device in the space is more trusted than another, so there is
no owner to lose. The roles are fixed: a role change in the personal space is
refused when asked for and ignored when received, because a demotion would
let one device (a stolen one) leave itself the only admin, and then the
user's other devices could not unlink it.

At most 16 devices share one personal space.

## The link code

```
oplink1.<issuer address>.<expiry>.<secret>
```

| Part | Content |
|------|---------|
| `oplink1` | The format tag. The `1` is the version: a later format is refused by name, never misread |
| issuer address | The issuing device's `off1` address in canonical form |
| expiry | Unix seconds at which the code stops working, decimal, at most 12 digits |
| secret | 16 random bytes, base64url without padding (22 characters) |

The code is about 86 characters, short enough for a QR code and possible to
type. A reader trims surrounding whitespace and refuses anything else that
is not exactly four parts in this form, including a non-canonical address.

The lifetime is chosen by the issuer: 600 seconds by default, from 30 to 3600
seconds. Shorter than 30 and a code shown as a QR code expires while it is
being scanned; longer than an hour and a photographed code stays a key for
too long. A device holds at most 8 live codes, and remembers spent and
expired ones for an hour past their expiry so that a replay is reported as
`already_used` or `expired` rather than `wrong_secret`.

## The request

The joining device:

1. Refuses locally, sending nothing, a code that is malformed, its own, or
   expired by its own clock, and any code while it has a personal space. It
   also refuses a code whose expiry lies more than two hours ahead of its own
   clock (the longest code lifetime plus the hour of clock skew the attempt
   deadline allows). No issuer makes such a code, and taking one at its word
   would hold an attempt open for as long as it claims: blocking this
   device's own codes, pinning a key package, and letting whoever crafted it
   pull this device into their space whenever they next come into range.
2. Sends the request again when it is already waiting on this code, and
   returns. The first request may never have reached the issuer (it is held
   only in the retry queue, which gives up), and a repeat is harmless
   whatever became of it: an issuer that admitted this device on it stays
   silent (step 4 of judging), one that refused it refuses the repeat by the
   same tag, and one it never reached judges it afresh. The repeat carries
   the attempt's own key package, which an admission already on its way is
   sealed to, and changes nothing in the attempt. Nothing is sent within 2
   seconds of the last request (a QR scanner that fires twice hands one code
   over twice), once the Welcome is being joined, or once the key package
   is spent. Fails, sending nothing, when the issuer has refused this code before:
   every refusal is final for its code (it was spent, wrong, expired, or
   forgotten by the issuer's restart), and the same proof would draw the
   same answer, or none if the issuer answered it moments ago. The device
   remembers the last 8 refused codes, in memory.
3. Mints a key package for this request alone. The package is withheld from
   both automatic hand-out paths, because one also pushed to the issuer would
   be consumed by whichever Welcome came first and the other would never
   open. Being withheld, nothing else ever deletes it, so every path that
   ends the attempt without a join (a refusal, a newer code from the same
   issuer, abandonment, the deadline, the cap, a failed send) deletes the
   package and its private init key.
4. Records the attempt (issuer, link id, refusal tag, key package, deadline)
   durably, before the request leaves, so the Welcome it earns is recognised
   even if the process dies in between. A record that cannot be written
   fails the call and nothing is sent. The deadline is the code's expiry
   plus one hour, because the issuer admits a request that reached it before
   expiry and the Welcome can take longer than that to come back over a
   mesh. At most 4 attempts are kept, and a newer code from the same issuer
   replaces the older attempt.

   While an attempt is pending the device refuses to issue a code, since
   that would create a space and abandon the attempt as a side effect.
   `create_personal_space` is the deliberate way out: it abandons every
   pending attempt, so an issuer that never answers does not hold the device
   out of a space of its own until the deadline. A Welcome that answers an
   abandoned attempt is declined like any other unrequested one, and the
   issuer, which admitted the request, lists a device that never joined
   until the user unlinks it or the device links again with a newer code
   (see [Linking again](#linking-again)).
5. Sends a `__CONN_REQ__` to the issuer whose JSON payload carries the key
   package and the new field. Its `timestamp_ms` is strictly later than
   that of any link request the device made before in this process, so two
   requests are ordered even when scanned within one millisecond:

```json
"device_link": { "proof": "<base64url, no padding>", "data_versions": [2, 6] }
```

`data_versions` is the joiner's own group replication entries
([Capability negotiation](capability-negotiation.md)), omitted when it has
none. The issuer has usually never heard from the joiner, so without it the
issuer would have nothing to attest for the new device in the Add commit, and
a device already in the space that has not met the newcomer would hold the
space's replication closed on its account until the two happened to meet.

The proof and the link id are:

```
proof   = HMAC-SHA256(secret,
            "offline-protocol/device-link/proof/v1"
            || u32be(len(issuer)) || issuer
            || u32be(len(joiner)) || joiner)
link_id = lowercase hex of SHA-256("offline-protocol/device-link/id/v1" || secret)[0..16]
```

Addresses are their canonical UTF-8 strings. The proof is bound to both
addresses, so a proof seen on the wire admits nobody but the device that made
it, at the device it was made for. The request is a control frame, signed by
the joiner's identity key under the [control-plane signature](control-messages.md),
which is what makes the joiner half of the binding mean something.

A request with `device_link` is never surfaced as an ordinary connection
request: the application asked to link a device, not to be asked about a
contact.

## Judging a request

The issuing device answers in this order, and every exit before step 10 is a
refusal that admits nobody:

| Step | Check | Refusal reason |
|------|-------|----------------|
| 1 | The proof decodes | `invalid_request`, reported but not answered |
| 2 | The frame is signed by the sender's address | `invalid_request` |
| 3 | The proof matches a code this device holds (constant-time) | `wrong_secret` |
| 4 | That code is unspent, or was spent by this same sender | `already_used`, unless the sender spent it and was admitted, which gets no answer at all |
| 5 | That code had not expired when the request arrived | `expired` |
| 6 | The code is spent here, whatever follows | |
| 7 | This device still holds its personal space | `unavailable` |
| 8 | The sender is not already in it, unless this device admitted it on an earlier request; the space (not counting the sender) holds fewer than 16 devices; and the request carries a key package | `already_linked`, `space_full`, `invalid_request` |
| 9 | The admission is recorded, durably | `unavailable` |
| 10 | The device is added through the group invite path | `invite_failed` |

Step 2 is defence in depth: the [control-plane gate](control-messages.md)
drops an unsigned `__CONN_REQ__` before it reaches this table, so in practice
such a request is neither reported nor answered.

Step 4's exception is the device that spent the code asking again after it
was admitted. The proof binds the sender's address, so a matching proof from
that device can only be the same device repeating itself, never a replay by
somebody else, and an answer would contradict the first one: a refusal naming
the attempt would clear it on the joining side while its Welcome is on the
way. When the spend ended in a refusal instead, no Welcome is coming, and the
repeat is refused as `already_used` like any other.

A refusal emits `device_link_refused` with the asker and the reason, and is
answered with a `__CONN_REJ__` naming the request it refuses:

```
__CONN_REJ__{"device_link":"<refusal tag>"}
refusal tag = lowercase hex of SHA-256("offline-protocol/device-link/refusal/v1" || proof)[0..16]
```

`proof` is the decoded proof bytes the request carried, so the issuer can
name any request whose proof decodes, matched or not, and the tag tells the
asker nothing it did not send. A request whose proof does not decode is
reported but not answered: the asker has no attempt the answer could name.
The event is reported at most once per asking device per 5 seconds. Within
that window each distinct request is still answered once, by its tag, and a
repeat of the request last answered is not: otherwise a second code tried
within the window would leave its attempt waiting on nothing until its
deadline. A peer that sends link requests in a loop costs one event per
window and at most one answer per signed request it sends. At most 64 asking
devices are tracked at once, and a flood of distinct senders past that is
refused silently rather than growing a table.

Just before step 10 the issuer records the request's `data_versions` as an
attestation for the joiner, so the Add commit carries it to the other devices.
A request refused before step 10 teaches the issuer nothing.

On success the device is added as an admin, the Welcome carries the link id
(below), and the issuer emits `device_linked`. Every other device in the
space emits `device_linked` when it applies the add commit.

Step 9 records the device in `admitted`, before the invite and durably, and an
issuer that cannot write the entry admits nobody. The invite adds the member
in MLS before it builds and sends the Welcome, and either of those can still
fail. A device refused as `invite_failed` after that point is on the roster as
a member it cannot use, and it deleted the key package that member was built
on when it heard the refusal. Without the entry every later code from it would
be refused as `already_linked`; with it, the device's next request on a newer
code replaces that member, across a restart of the issuer as well (see
[Linking again](#linking-again)). The entry is
dropped when the roster shows the add never happened, and when another
device's commit adds the device, since that device admitted it.

### Linking again

A sender already in the space is linking again when this device admitted it
and the request is later, by its `timestamp_ms`, than the request that
admitted it. The issuer replaces its member: it removes the sender, then
admits it as in steps 9 and 10 on the key package the request carries. Both changes
are reported as for any other removal and admission.

Such a sender holds no working member, which is why replacing it is safe and
why it is needed. A device that believes it is linked refuses to send a
request, and keeps at most one attempt per issuer, the latest; so a later
request from it means it never opened the Welcome the earlier one earned (the
Welcome was lost, or answered an attempt it replaced and whose key package it
deleted). The member it left behind decrypts nothing, yet it counts toward
the cap, is sent every commit, and would otherwise make every later code
fail as `already_linked`: a joiner that scans a second code while its first
request is still queued would be locked out with no way to tell why. The
proof binds the sender's address under its signature, and the timestamp is
inside that signed frame, so only that device can ask to be replaced, and
what it replaces is its own member.

Every other sender in the roster is refused as `already_linked`:

- **Admitted by another device.** Only the admitting device knows which
  request its member answers. A request queued toward this device while the
  joiner was linked by another one arrives with a live code, and replacing
  the member would remove a device that works and readmit it on a key
  package it has already deleted. A dead member admitted elsewhere is
  replaced by a newer code from the device that admitted it, or removed with
  `unlink_device` from any device. The device that created the space was
  admitted by nobody, so its member is only ever replaced by that removal,
  which is what a creator whose identity moved to another install needs
  ([ADR 0044](../adr/0044-an-identity-moves-it-is-never-copied.md)).
- **Admitted here on a request no earlier than this one.** That is a request
  delivered late, after a later one linked the device, with the same
  consequence.

The `admitted` entries are persisted, so a restart does not widen the rule,
and an entry is dropped when its device leaves the space, so a device that
comes back through another device is that device's to replace.

## The Welcome

The `__GRP_MLS_WELCOME__` payload gains one optional field:

| Field | Content |
|-------|---------|
| `device_link` | The link id of the attempt this Welcome answers |

The joining device joins such a Welcome only when it has no personal space
and is waiting on an attempt with exactly this link id from exactly this
sender, before its deadline. Otherwise it drops the Welcome before joining:
joining a stranger's space would make this device count as one of that
stranger's own and file the user's documents with them.

A Welcome that was noted and then not joined (its bytes do not decode, MLS
is unavailable, or the join fails) ends the note, and the attempt waits on
as before: otherwise it would claim a join that never happened, a scan of
the code again would send nothing, and the next start would find no group
to finish it with.

Having joined, it records the group as its personal space, clears its link
attempts, emits `device_linked` naming itself and the issuer, and asks the
issuer for the space's documents with the group path's join offer.

A `__CONN_REJ__` carrying a refusal tag clears only the attempt toward that
issuer whose own proof gives that tag, and emits `device_link_refused` with
reason `refused_by_device`. A refusal that arrives late, after the user tried
a newer code from the same device, therefore leaves the newer attempt
waiting, and one naming no attempt the device still waits on is dropped. The
issuer's own reason is not sent, so a code cannot be probed from the asking
side. A tagged rejection never settles an ordinary connection request and is
never reported as `connection_rejected`; an untagged one is an ordinary
rejection and touches no link attempt.

## Unlinking

`unlink_device(address)` removes another device with the group path's removal
(a remove commit to the remaining devices, and the `__GROUP_MEMBER_REMOVED__`
notice to the removed one). Naming the device itself leaves the space with
the group path's leave.

When this device is removed, by either the commit or the notice, or leaves,
it deletes its personal space record and every code it holds, and emits
`device_unlinked` naming itself. The commit and the notice for one removal
report it once. The device's group state goes with it, so documents edited
afterwards never reach it: MLS moves the remaining devices to keys it never
held. Documents it already holds stay on it.

The removal notice carries the group's MLS epoch once the removal was
merged, and a removed device that joined the space at a later epoch ignores
it: it has been linked again since, by a Welcome at a later epoch
([Group protocol](group-protocol.md)). A device that was removed and kept
committing on its stale view is past the removal's epoch too, but joined
before it, so it still hears it. Without that check, a
device that applied the removal and missed the re-link would evict the
re-linked device the next time it saw it, leaving it out of a space every
other device still lists it in.

The remaining devices emit `device_unlinked` for the removed device and add
it to their record's `unlinked` list, with the epoch it was removed at. The removal notice rides the outbox and
its retry budget, so a device away for longer than that would otherwise keep
a record of a space it is no longer in. Whenever a device in that list is
discovered again, it is sent the notice again, at most once per 10 minutes
per device. An entry retires after the third such notice, or 7 days after the
removal, whichever comes first: each notice rides the outbox with its own
retry budget on a separate sighting, so a device that is around has every
chance to hear, and without a bound a device that already acted on the
notice would be sent it every 10 minutes for as long as it stayed in range.
A device linked again leaves the list.

## Start-up

At start the device drops a record whose group MLS reports it no longer holds
and link attempts past their deadline. Before those go, a device with no
space whose attempt names a group MLS holds adopts that group, as the Welcome
would have, whether or not the attempt's deadline has since passed (the
deadline was judged when the Welcome was admitted): MLS persists a join before the record can say the group is the
personal space, so the attempt notes the group durably just before the join
(a Welcome the record cannot note is not joined), and a process that dies in
between finishes here. A device whose store held no readable record (missing
or corrupt, not unreadable) and that holds exactly one group marked as its
personal space takes that group as its space again, and writes the record.
Several marked groups are never made by one device, which forgets a space
before it holds another, so it then recovers none rather than guess. It then offers the personal space's documents
to every other device in it, with cause `start`. It is the one group space
swept at start-up ([the replication state machine](../state-machines/data-replication.md)):
a personal space has a handful of members, all of them the user's, so the
sweep costs a few offers; without it a device that returns after the outbox
gave up on its frames stays stale until somebody edits.

## What the space carries for the engine

[ADR 0043](../adr/0043-a-personal-space-shares-what-the-engine-knows.md).
The invariant: **who is one of the user's devices is read from the MLS
roster, never from a document.** The documents below describe devices the
roster names. An entry for an address the roster lacks is not reported, and
no peer is trusted because a document mentions it.

### Engine documents

Two documents in the personal space belong to the engine. Their names start
with `_op.`, which no application document in the personal space may use:
`with_doc`, `data_delete_doc` and `data_remove_doc` on one return
`InvalidArgument`, reads are allowed, and `data_remove_space` leaves them.
Each device wants them whatever its application's interest.

| Document | Collection | Key | Value | Written by |
|----------|-----------|-----|-------|-----------|
| `_op.devices` | `names` (map) | device address | text, the device's name | that device, at start, on creating or joining the space, on `set_device_name`, and whenever a change from another device leaves its entry wrong; removed by the device that unlinks it |
| `_op.devices` | `active` (map) | device address | integer, wall-clock ms by that device's clock | that device, with its name |
| `_op.blocks` | `blocked` (map) | blocked address | `true` | any device that has caught up with the list (below), on a block; an unblock deletes the key |
| `_op.blocks` | `meta` (map) | `version` | integer `1` | the device that creates the list, once, so the list exists for a joining device to catch up with |

`linked_devices()` returns each roster member with its `names` and `active`
entries (`None` until they arrive, or while the data layer is off) and
whether it is this device; this device's name comes from its own record, so
it is right before the first write lands. `set_device_name(name)` trims the
name, refuses one over 64 UTF-8 bytes or holding a control character or a
bidirectional formatting character (U+061C, U+200E, U+200F, U+202A to
U+202E, U+2066 to U+2069), keeps it in the sealed personal-space record (so
it survives a restart, and a device names itself before it is linked), and
writes it to the space when there is one. A name another device wrote is
judged by the same rule, and one that fails it is reported as `None`.
`linked_devices_changed` fires when another device's change to
`_op.devices` is applied here.

**A device keeps its own entry right.** When a change from another device to
`_op.devices` applies and leaves this device's name different from its
record, or its `active` entry missing, it writes its entry again. A write
made before a device caught up with the space is ordered before the space's
older changes, so the removal left by the device that once unlinked it wins
over the entry it writes on joining again; and writing a value its copy
already holds adds nothing, so its next start would not repair it either.
The same rule undoes another linked device renaming it.

### The block list

A block or an unblock on any device is merged into `_op.blocks` and flushed.
Each device keeps, in its sealed record, `synced_blocks`: the addresses this
device and the list last agreed were blocked. On a block or unblock here,
when a change to `_op.blocks` applies, and at start, creation and joining,
the device merges three ways, for every address the list and this device
disagree on:

| In the list | Blocked here | In `synced_blocks` | Meaning | Action |
|---|---|---|---|---|
| yes | no | no | another device blocked | block here |
| yes | no | yes | unblocked here, not yet shared | delete from the list |
| no | yes | yes | another device unblocked | unblock here |
| no | yes | no | blocked here, not yet shared | add to the list |

A block or unblock that came from the list is applied without being written
back to it. Afterwards `synced_blocks` holds every address both sides agree
is blocked; an address they still disagree on, because a write or a block
failed, keeps its old entry, so the next merge takes the same row again
rather than undoing what it could not share. A block on one of the user's own
devices is never added to the list, an entry naming one, or this device, is
never applied, and a key that is not a valid user id is ignored.

**A device merges only once its copy holds the space's history.** The list
settles a block and an unblock by last writer wins, ordered by the history
each copy has seen, so a write made before a device caught up is ordered
before every change the space already made: a block a device shares on
joining would lose to an unblock another device made long ago, and the merge
would then read the block's absence as an unblock.

A copy **is the list** only when it holds the `meta` entry. Holding the
document is not enough: a version offer naming a document a device lacks
creates it empty before its contents arrive, and so does a device that lost
its documents and hears the offer again. Every write to the list follows the
marker in its history, so a copy without it holds nothing of the space's,
and an empty copy also includes another empty copy.

A device has caught up when its copy is the list and either a change to
`_op.blocks` from another member applies, or a member's version offer names a
copy of `_op.blocks` its own already includes. Until then it neither reads the
list nor writes to it, and a device that had caught up waits again while its
copy is not the list. A copy that is missing or not the list says nothing:
read as empty, it would unblock every address in `synced_blocks`. The only
member of a space has caught up by definition, and when its copy is not the
list it writes the `meta` entry and clears `synced_blocks`. That is how the
creator makes the list a joiner catches up with. The record keeps whether the
device has caught up (`blocks_merged`); leaving the personal space clears it
and `synced_blocks`.

**A limit.** A space whose only member had not made the list by the time
another device joined (its data layer was off, or the write failed) has no
list for anyone to catch up with, so no device merges and blocks are not shared.
Each device keeps its own blocks; nothing is lost or undone. Making a list
then would need a device to know that no other member holds one, which no
device can know while any member is out of range.

### Own devices

For a peer that is a member of this device's personal space:

- **Key packages** are exchanged as if `auto_key_exchange` were on: pushed on
  discovery, answered when asked for, and a session is set up from one that
  arrives. Linked devices can then open the 1:1 session a fast link and a
  real-time link need.
- **A fast link** it starts (a `request`, or an `offer` this device did not
  ask for) is taken without `accept_unrequested`
  ([fast link](../state-machines/fast-link.md)). The roles still apply.
- **`realtime_link_offered`** carries `linked_device: true`.

## Events

| Event | Fields | Emitted by |
|-------|--------|-----------|
| `device_linked` | `space_id`, `device_address`, `linked_by` | The issuer and every other member, naming the new device; the new device, naming itself |
| `device_unlinked` | `space_id`, `device_address`, `unlinked_by` | Every remaining member, naming the removed device; the removed device, naming itself |
| `device_link_refused` | `peer_id`, `reason` | The issuer, with its reason; the joining device, with `refused_by_device` |

| `linked_devices_changed` | `space_id` | Any device, when another device's name or activity arrives |

No event carries a code, a secret, a proof or a link id.

## Compatibility

Every new field is optional and skipped when empty. A build that predates
them reads a link request as an ordinary connection request and admits
nobody, which the application on that side sees as a contact request from an
unknown device. It reads a Welcome with `device_link` as an ordinary group
invite, which is also what such a build would have asked for. It reads only
the prefix of a `__CONN_REJ__`, so a tagged refusal is an ordinary rejection
to it, and it ignores the `epoch` of a removal notice. No field changes the
meaning of any frame that lacks it.

## Known limits

- **Large documents.** A group space has no media path: a document whose
  snapshot is over 32 KiB is reported `data_doc_unsyncable` with
  `group_space_has_no_media_path`, in a personal space as in any group.
- **Large attachments.** A group attachment is capped at 1 MiB.
- **Message history.** Linking shares documents, not conversations. Each
  device keeps its own 1:1 sessions and messages, and a linked device does
  not receive messages sent to the others' addresses.
- **The relay learns the space.** When relay grouping is on, the personal
  space is registered with the relay like any group, and its membership tells
  the relay which addresses are one person's devices.
- **One space per device.** Two existing personal spaces cannot be merged. A
  device that already has one must unlink itself before it joins another, and
  the documents in its old space stay where they are.
- **A restart revokes codes.** An issuer that restarts while a code is out
  refuses it as `wrong_secret`; the user issues a new one.
- **The bindings.** Every binding exposes device linking: the UniFFI
  bindings (Swift, Kotlin, Python, Ruby, Java), the C API, C#, React Native,
  the browser, and Flutter through its method channel (`MeshSdk`, untyped).
  In a browser the issuer's process is its worker, so a reload or a closed
  tab revokes its codes ([web bridge W18](../bridges/web.md#w18-a-personal-space-is-the-engines-and-its-codes-end-with-the-worker)).
