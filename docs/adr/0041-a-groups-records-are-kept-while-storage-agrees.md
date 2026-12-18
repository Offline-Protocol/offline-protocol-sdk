# 0041. A group's records are kept in memory while storage agrees

**Status:** Accepted

## Context

Every message loads its MLS group from the application's storage, which is
what makes a failed write harmless: the next message starts from what storage
holds. It cost thirteen reads a message. Each crosses into the application's
language and, on a phone, its key store. Twelve of those records change only
when the group's members or keys do.

Keeping the live OpenMLS group instead would save little more. All of Rust's
own work on a message, decoding included, is about a tenth of a millisecond.
And after a failure partway through a message, that group no longer matches
storage.

The store can also have a second holder. The iOS store takes a Keychain access
group, so an application and its extension can share one.

## Decision

The records are kept as the bytes storage returned, for as long as storage
agrees with them.

- **The ratchet is read from storage for every message and never kept.** Two
  holders that each sealed from a remembered ratchet would use one message key
  twice.
- **The marker and the ratchet are read first**, and if either is not what was
  last seen, everything kept for that group is dropped. Every message and
  commit moves the ratchet. A commit writes its records first and the marker
  last, so a load that fell in the middle of one is corrected once it ends.
- **A write drops the old copy before it reaches storage** and keeps the new
  one only once storage has accepted it.
- **What is kept is bounded by bytes**, 4 MiB for all groups, and the group
  used longest ago goes first. It is wiped when it is dropped, and goes when
  the group does.

## Consequences

- A message reads two records, not thirteen. What is saved, and when, does not
  change.
- Two holders are still not a supported arrangement: they can both seal at the
  same moment, as they always could. This only avoids making it worse.
- An epoch's secrets stay in memory between messages, as the identity key
  already does. The ratchet, which opens messages to come, does not.
- A new record that OpenMLS reads when it loads a group is read from storage
  until it is added to the list in `group_cache.rs`. One that can change
  without the ratchet or the marker moving must not be added.
