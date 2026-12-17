# 0040. A personal space links one user's devices, and a one-time code admits each

**Status:** Proposed

## Context

Every install of the SDK has its own Ed25519 identity and its own `off1`
address ([Identity](../spec/identity.md)). A person with a phone and a laptop
is two addresses that nothing connects. An application that wants the
person's notes, settings or drafts on both has no way to say so: a 1:1
document space is keyed by the *other* device's address, so the phone and the
laptop could share one only by treating each other as contacts, and a third
device would need a second space and a merge.

The pieces for something better already exist. A group is a `DataStore`
space, and group replication works over MLS without any pairwise session
([data sync](../spec/data-sync.md)). The invite path adds a member with its
key package, a Welcome and a commit to the rest. The connection request is a
signed control frame that already carries a key package. What is missing is
(a) a way for a device to know which group is *its user's own*, and (b) a way
to admit a new device to that group that a stranger cannot use.

Two shapes were rejected:

- **One identity copied to every device.** MLS forbids two leaves with one
  signature key in a group, every 1:1 session would fork, and a lost device
  could not be removed without rotating everyone's view of the user.
- **Inviting the new device by address.** It needs the new device's key
  package first, which means a session or a contact exchange, and it gives
  the new device no way to tell the user's own space from any other group it
  is invited to. Anyone who can invite it can make it file documents in their
  group.

## Decision

1. **A personal space is an MLS group that only one user's devices join.** It
   is created on demand. A device recognises it by its own persisted, sealed
   record, never by a name or anything a peer says, and holds at most one.

2. **A device joins it only through a one-time link code that a device
   already in it issues.** The code is `oplink1.<issuer address>.<expiry>.<secret>`
   with a 16-byte secret. It is short-lived (600 s by default, at most an
   hour), spent by the first proof that matches it, and held in memory only,
   so a restart revokes it. The ordinary invite path refuses the personal
   space.

3. **The secret is proved, not sent.** The joining device sends an
   HMAC-SHA256 keyed by the secret over both addresses, in an optional
   `device_link` field of the connection request it signs. The issuer checks
   it in constant time against the codes it holds. A proof seen on the wire
   cannot be used from any other address or at any other issuer.

4. **Admission is the invite path's.** A matching proof makes the issuer add
   the requester with the key package from the request, as an admin, and the
   Welcome carries a `device_link` field naming the attempt (a hash of the
   secret). The joining device joins only a Welcome it is waiting on, from
   the device it asked, and records that group as its personal space. A
   device the issuer admitted that asks again on a later request is linking
   again, and its member is replaced: it can only be a member that never
   joined, and refusing it would lock the device out behind a member it
   cannot use. Only the admitting device replaces a member, because only it
   knows which request the member answers; any other would evict a device
   that works on the strength of a request queued before it was linked.

5. **Every linked device is an admin, so any of them may link or unlink
   another.** There is no owner device to lose. No device can be demoted:
   otherwise a stolen device could make itself the only admin and become
   impossible to unlink.

6. **No new prefix.** The request is `__CONN_REQ__`, the refusal
   `__CONN_REJ__`, the admission `__GRP_MLS_WELCOME__` and
   `__GRP_MLS_COMMIT__`, the removal `__GROUP_MEMBER_REMOVED__`. Every new
   field (the request's proof, the refusal's tag, the Welcome's link id, the
   removal notice's epoch) is optional, so an older build degrades to
   behaviour it already had and admits nobody.

7. **An unlinked device is told again when it is seen again**, because the
   removal notice is bounded by the outbox's retry budget and a device away
   longer would keep offering documents to devices that can no longer read
   them. The remedy has its own bound, three notices or seven days, or a
   device that already heard would be told every ten minutes for good.

8. **The personal space is swept at start-up.** It is the one group space
   that is: it has a handful of members, all the user's.

The wire details, the order of the issuer's checks and the refusal reasons
are in [Device linking](../spec/device-linking.md).

## Consequences

- A user's devices share documents through one space that survives restarts,
  and adding a device costs one code shown on a device the user already has.
- A code is a bearer secret for its lifetime: whoever holds it first gets in
  ([R36](../security/threat-model.md#r36-a-device-link-code-admits-whoever-presents-it-first)).
  The bounds are its lifetime, its single use, and the issuer's process.
- Every device in the space can remove every other. A stolen, unlocked device
  can remove the user's other devices from the space; the user recovers by
  creating a new space from a device they still hold.
- When relay grouping is on, the relay learns which addresses are one
  person's devices, from the space's membership.
- Message history is not shared. Each device keeps its own sessions and
  conversations, and linking says nothing to the user's contacts.
- Two spaces cannot be merged: a device holding one must leave it before it
  joins another.
- Snapshots over 32 KiB and attachments over 1 MiB do not replicate in a
  group space, and so not in this one either.
- Every binding exposes it, the browser and React Native included. In a
  browser the worker is the issuer's process, so a reload revokes its codes.

## What would undo this

Pairing devices by sharing an identity (decision 1) would remove the need
for a personal space, at the cost of every per-device property MLS gives:
removing one device, telling devices apart in a roster, and sessions that do
not fork. A relay-assisted ceremony (a code redeemed at a server) would make
linking work between devices that are never in reach of each other, but would
put the relay in the admission path, which this design keeps it out of.
