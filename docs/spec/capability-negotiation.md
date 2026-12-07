# Capability negotiation

## Where capabilities are advertised

Peers advertise what they can parse in the key package payload, the body of a
`__MLS_KEY_PKG__` control frame.

| Field | Layer | Gates | Absent means |
|-------|-------|-------|--------------|
| `wire_versions` | Hop-local | Which frame encodings we may emit to this peer | JSON only |
| `env_versions` | End to end | Which `__MLS_ENC__` payload forms we may emit | Legacy JSON envelope only |
| `rich_versions` | End to end | Whether we may seal a `__RICH_V1__` body, and the v2 media envelope | Plain text only, extras dropped |
| `data_versions` | End to end | Whether we may send `__DATA_V1__` document sync frames, and which document encoding they carry. Entry 1 is 1:1 replication; entry 2 additionally means the peer intercepts these frames inside a *group* ciphertext; entry 3 additionally means the peer speaks the blob-fetch frames and routes a data-purposed media transfer into its document layer; entry 4 additionally means the peer reads the removals a version offer carries; entry 5 additionally means it answers inside the interest an offer declares; entry 6 additionally means it carries attachment bytes inside a group; entry 7 additionally means it parses the custody receipt, so a custodian may answer its deposits | No replication with that peer |
| `ctrl_versions` | End to end | Which control-frame signing payload we build for this peer. Entry 2 means the peer verifies `offline-ctrl-v2`, which binds the frame's timestamp | Build `offline-ctrl-v1`, which states no freshness |
| `svc_versions` | End to end | Whether a service request or response may travel sealed inside `__MLS_ENC__` toward this peer. Entry 1 means the peer routes a decrypted `__SVC_REQ__` or `__SVC_RESP__` into its service layer, with the MLS-authenticated sender as the requester. Entry 2 means it routes the four subscription frames from a session slot | Signed plaintext service frames. Without entry 2 from a signed package that has been seen, a subscription is refused at the call; with no package seen, it is tried and ends at its pending timeout |
| `ack_versions` | End to end | Which delivery-ACK statuses we may send this peer. Entry 1 means the peer reads `ack_status: "undecryptable"` as "this frame can never decrypt" (it resends the message once, re-sealed when it can) rather than as a delivery. Entry 2 means the peer reads `ack_more`, so one delivery ACK may answer up to five of its frames | Never answer an undecryptable frame; leave it unacknowledged. Acknowledge each frame in its own ACK |
| `link_versions` | End to end | Whether we may send this peer a `__FAST_LINK__` frame. Entry 1 means the peer routes a decrypted `request`, `offer` or `close` into its fast-link layer ([ADR 0038](../adr/0038-a-fast-link-is-offered-inside-the-session.md)). It says what the peer parses, never whether its radio can host or join a network, which the frames themselves answer. Entry 2 means the peer runs [real-time links](realtime-link.md) and accepts a `__REALTIME__` frame; a library built without WebRTC does not advertise it. Omitted from the payload when empty | No fast link with that peer |
| `nostr_pubkey` | End to end | Which key metadata is sealed to on the Nostr path | Seal to the publicly computable key |

The key package payload also carries `user_id`, the MLS key package itself, a
**relative** remaining lifetime in milliseconds, a `session_reset` flag, and a
`no_session` flag, omitted when false, saying the sender holds no session with
the receiver (see [Control messages](control-messages.md#a-peer-that-holds-no-session)).

The lifetime is relative rather than absolute so the receiver applies it to
their own clock and clock skew does not expire a valid package.

## The universal rules

Three rules apply to every capability in this protocol. They are what make
mixed-fleet deployments safe.

### 1. Parsing is unconditional; emission is gated

A receiver accepts every historical form of everything, regardless of what it
advertised. Capability governs only what a sender **emits**.

An implementation that gates parsing on its own advertisement drops messages
from peers that legitimately believed it capable, for instance after a partial
upgrade, or after a capability was restored from persistence on one side and not
the other.

### 2. Absence means the floor, never an error

An absent capability list decodes to empty, and empty selects the permanent
floor. A legacy peer that has never heard of a field is served the floor form
automatically.

`ctrl_versions` departs from this **on a leaf node only**, and only after first
contact, which is stated where that profile is described. A leaf accepts the
floor form on `__MLS_KEY_PKG__`, because that is the frame which carries
`ctrl_versions` and therefore the one a peer must be able to send before it
knows anything; it refuses the floor form on every other control frame. On an
install running the engine the rule holds unchanged: an absent `ctrl_versions`
selects `offline-ctrl-v1`, which every engine verifies.

### 3. Downgrade loses the feature, never the confidentiality

Where a capability gates a security-relevant payload, the non-capable path
**drops** the payload rather than sending it in a weaker form. Rich extras
toward a non-capable recipient are dropped, never sent in cleartext.

`svc_versions` is the one stated exception. Service request and response
bodies were signed plaintext before the capability existed, so that form is
the floor every peer depends on, and dropping a request toward a peer that
cannot parse the sealed form would break interoperability rather than protect
anything. A sender therefore falls back to the signed plaintext form toward a
peer that has not advertised entry 1, and toward a capable peer before their
session is confirmed. See [the exception](#the-exception-svc_versions) for
what that leaves exposed.

## Persistence

`env_versions`, `rich_versions`, `data_versions` and `svc_versions` are **end to end**: they
describe what a recipient parses after an arbitrary number of relay hops. They
MUST persist across restarts and be restored before any queued send flushes.
Otherwise a restart silently downgrades every established peer until the next
key package exchange, and the queued sends that flush at startup take the
downgrade.

For `data_versions` the consequence is quieter than a downgrade and worse: both
sides keep accepting edits to a document neither is replicating, so the symptom
is not a dropped feature but two replicas that disagree, with nothing anywhere
reporting a problem.

`data_versions` entries are read independently and the list is append-only. A
peer advertising `[1]` is not a peer advertising `[1, 2]` with something
missing: it is an implementation that replicates 1:1 and would render a group
replication frame as literal text. Treating the two as one flag either sends
that peer a frame it cannot read or stops replicating with it altogether.

Entry 3 is the same argument with a louder failure. A peer without it
replicates perfectly well and has no idea what a data-purposed media transfer
is, so it hands the bytes to its user as a downloaded file. For an attachment
that is a file nobody asked for; for a document too large to fit a frame it is
a CRDT encoding presented as a document. Entry 3 gates both the `need_blob` and
`blob_gone` frames and every transfer marked for the data layer. It has no
attested sibling, because what it gates is a transfer to a confirmed pairwise
session and a group inviter has nothing to say about one. Entry 6 carries
bytes inside a group and has a sibling for exactly that reason.

Entry 4 is the quietest of them, and the only one whose gate is about
traffic rather than about what a peer would do wrong. A peer without it
ignores the `gone` field of an offer it otherwise understands, keeps its copy
of a removed document, and offers it back on every exchange; the removing
side refuses that offer and the blob behind it against its own record, so the
removal holds there either way. Sending the field to such a peer would be
harmless and useless, so a sender MAY omit it. In a group it is not gated at
all: one ciphertext reaches the whole roster, so there is no per-member
choice to make, and the roster-wide gate on entry 2 already decides whether
the frame may be sent.

Entry 5 is the fourth's sibling in every respect. A peer without it ignores
the `want` field and answers with everything it holds; the asking side
refuses what it did not ask for on arrival, so a narrowed space is narrow
either way, and what the entry buys is the bytes never leaving the peer. A
sender MAY therefore omit the field toward such a peer, and in a group MUST
NOT make it conditional on any member.

Entry 6 is the second entry with an attested sibling, and for the reason
entry 3 has none: it is about a group, so a group inviter has something to
say about it. What it gates is a better answer rather than safety. A member
without it receives a `need_blob` whose shape it knows and refuses, and
receives `chunk` frames whose kind it does not know and drops, so nothing is
shown to anybody wrongly. What the entry buys is refusing a fetch at the call
instead of leaving an application waiting out the silence timeout for an
answer that was never coming. A requester MUST refuse only on knowledge: a
member this device has never exchanged key packages with is the ordinary
case, and reading its absence as incapacity would refuse every such fetch.

Entry 7 gates one frame in one direction. A peer that advertises it parses
the `__CUSTODY_RECEIPT__` control frame ([Custody](custody.md)), so a
custodian that accepted one of its replication frames may answer with a
receipt. A custodian MUST NOT send a receipt to a peer without it: the peer
does not know the prefix as a control frame, so with encryption on it refuses
the receipt as inbound plaintext and records a security refusal, and on a
plaintext-only deployment it shows the receipt to its user as a message. The
gate exists to keep a helpful neighbour from ever causing either. It gates
nothing else. A deposit request is a metadata key an unaware receiver ignores, so a
depositor MAY write it toward any neighbour, and acceptance of a deposit is
decided by the custodian's quotas, never by this entry. It lives in the
replication family rather than in a list of its own because custody carries
replication frames only: a device that does not replicate has nothing to
deposit and nothing to hold, and a separate list would add a key package
field, which is a codec change with vectors, to state what the family
already scopes. It has no attested sibling, because the receipt is a 1:1
control frame between neighbours and a group inviter has nothing to say
about one.

Entry 2 has a second source, because members of a group never exchange key
packages with each other: a group inviter MAY attest it for a member on the
Add commit and in the Welcome, exactly as it attests `rich_versions`. An
attestation carries every group-relevant entry the inviter knows about that
member, which today is entries 2 and 6, read independently. It opens the
*group* gate only, never 1:1 replication, and any directly received key
package from that peer overrides it in both directions. Absence of an attestation means "no information" and MUST NOT be
read as a downgrade.

A device asking to join a personal space attests entries 2 and 6 for itself
in its link request, because the issuer has usually never heard from it and
would otherwise have nothing to attest in the Add commit. The issuer records
that claim only from a request whose proof matched a live code, with the same
standing as an inviter's attestation
([Device linking](device-linking.md#the-request)).

`link_versions` persists with the rest, for the plainer reason: a peer met
before a restart could otherwise not be offered a fast link until its next key
package. It gates no security decision. What protects an offer is the session
it is sealed in, and a forged entry only makes this device send that peer
sealed frames it consumes and drops.

`ack_versions` persists with the rest. A peer that has not advertised entry 1,
or whose advertisement this device has not yet received, is sent no
`undecryptable` answer at all: an older sender reads any ACK as a delivery, so
answering it would mark as delivered a message its recipient could not read.
The cost of not knowing is the older behaviour, an unanswered frame that a relay
mailbox keeps redelivering until the sender's next key package arrives. Entry 2
follows the same rule: a peer not known to read `ack_more` gets one ACK per
frame, since an older SDK would settle only the first id of a coalesced one.

`wire_versions` is **hop-local** and deliberately in-memory only. It describes
what the next hop decodes, and it is re-exchanged on connect.

Per-peer capability state is stored separately from the key package cache. The
key package cache is deleted when a session is created; the capabilities must
outlive it.

## Trust boundary

**The capability lists are not cryptographically bound to the sender.**

They ride in the plaintext key package envelope *alongside* the signed MLS key
package data, not *inside* the signature. A network attacker positioned on the
pre-session bootstrap can:

- **strip** a list, which downgrades to the floor and is harmless,
- **forge** a list onto a legacy peer, which makes us emit frames that peer
  cannot parse, which is a targeted delivery denial of service.

Neither grants a new capability. Such an attacker already controls key package
delivery and could deny service outright by dropping the packet.

**These are performance and feature negotiations. They are never security
controls.** An implementation MUST NOT derive a security decision from them.

### The exception: `ctrl_versions`

This field selects which payload a *signature* is built over, so unlike the
lists above it sits next to a security decision rather than a rendering one.
Stripping it makes us sign `offline-ctrl-v1` at a peer that would have verified
`offline-ctrl-v2`, and a frame signed that way states no freshness.

What keeps it from being a security control is the rule that does not consult
it. A verifier records the first v2 signature it verifies from a peer and
refuses that peer's v1 frames from then on
([Control messages](control-messages.md#2-negotiation-and-the-downgrade-ratchet)),
so a stripped advertisement works until the first genuine v2 frame arrives and
never again. The field makes the first one possible; the durable record is what
makes it stick. An implementation MUST NOT decide what it *accepts* from this
field, only what it *emits*.

### The exception: `nostr_pubkey`

This field rides in the same plaintext envelope but is consumed as a
**destination key**, not as a feature hint. The distinction matters: a wrong
capability costs a fallback, whereas a wrong key here means envelope metadata is
sealed **to whoever supplied it** and is then readable off a public relay,
passively, for as long as the value stands.

It is therefore honoured **only from a signed key package**. The canonical
signing payload covers the whole key package body, and the gate verifies it
against the key the sender's address derives from, so on this prefix an unsigned
frame does not reach dispatch at all.

Stripping it remains possible and downgrades to the bootstrap key. That is a
privacy downgrade, not a disclosure to the attacker, and one they could equally
achieve by dropping the packet.

### The exception: `svc_versions`

This field decides whether a service body is readable by every hop, so like
`nostr_pubkey` it sits next to a confidentiality decision and is honoured
**only from a signed key package**. It is signed today whenever it reaches
dispatch, for the same reason `nostr_pubkey` is; the receiver checks anyway, so
the posture does not depend on the gate staying that way.

Three things remain exposed, and an application that cannot accept them sends
its bodies as ordinary sealed messages instead:

- **Stripping** the field downgrades that peer's service bodies to signed
  plaintext until a genuine package arrives.
- **Replaying** an older signed package from before the peer upgraded does the
  same. No freshness window bounds it: a key package signed under
  `offline-ctrl-v1` is admitted at any age, so that the key package can always
  re-teach capabilities.
- **The first request** to a provider this device has no confirmed session with
  leaves in signed plaintext, because there is nothing yet to seal it with.

The first two reach only a peer that has never sent us a sealed service frame.
A peer that sends one has proved it routes them, which no replay can fake, so a
receiver SHOULD record that as a **ratchet**: durable, kept apart from the
advertised record every key package overwrites, and never cleared by a key
package. It then seals toward that peer whatever later key packages say. The
reference implementation stores it in the peer's encryption-capability record,
beside the control-freshness ratchet.

A sender that cannot seal on a session it has confirmed MUST NOT fall back to
plaintext. The fallback is for a peer it cannot seal to yet.

**Entry 2 is not part of the exception.** Subscription frames have no
plaintext form for a downgrade to fall back to, so stripping or replaying
entry 2 costs the subscription, never its confidentiality: the consumer is
refused at `subscribe_service`, or its subscription ends unanswered. A peer
that has sent a sealed subscription frame is recorded as routing them, so a
replayed older package does not refuse it again; that record is held in
memory, since a lost record costs only a refused call.

## Relay capabilities

The relay advertises its own capability set, which is separate from peer
capabilities and arrives in the relay's authentication answer.

Two ordering requirements:

1. The capability set MUST be injected **before** the internet-available
   transition, so the flush that transition triggers already sees it.
2. It MUST be cleared when internet drops.

The set is bounded (64 entries of 128 bytes in the reference implementation).

Relay capability tokens are opaque strings. The one this protocol defines is
`group_delivery_v3`; see [Group protocol](group-protocol.md) for why the version
in the token is load-bearing.

## Group capability attestation

Rich payload capability in a group is established directly, or by inviter
attestation when a member was added by someone else. See
[Encryption envelopes](encryption-envelopes.md#group-sealing-gate).

Attestation feeds **only** the group sealing gate. It MUST NOT feed 1:1 sealing
and MUST NOT feed envelope selection. It is a second-hand claim, adequate for
deciding whether to include optional context in a group message, not adequate
for anything else.

## The leaf profile

A constrained device negotiates through the same key package as any other peer.
This is the reason a leaf node runs MLS at all: capability advertisement rides
in a key package and nowhere else, so a device with no key package to mint has
no channel to advertise anything, and every frame sent to it falls to the floor
forever. See [ADR 0021](../adr/0021-a-leaf-node-speaks-mls.md) for the decision
and [Leaf node provisioning](leaf-provisioning.md) for what a device owes at
pairing.

A minimal leaf advertises little and works fully:

| Field | A minimal leaf | Effect |
|-------|----------------|--------|
| `wire_versions` | `[1]` if it decodes the binary hop encoding, else empty | Empty means peers send it JSON, which every conforming receiver parses anyway |
| `env_versions` | `[1]` if it decodes the compact envelope, else empty | Empty means peers send the JSON envelope, which is the permanent floor |
| `rich_versions` | Empty | Peers send plain text and drop extras rather than sending them in a weaker form |
| `data_versions` | Empty | No document replication with this peer |
| `ctrl_versions` | `[2]`, always | Not optional, unlike every other row: a leaf verifies the freshness-bound payload on every control frame except `__MLS_KEY_PKG__`, so a peer that never learned this and kept sending the older one would have its Welcome refused and never complete a pairing |
| `svc_versions` | Empty | A leaf has no service registry; peers send it signed plaintext service frames, which it never receives in practice |
| `ack_versions` | Empty | Peers leave a frame the leaf can never decrypt unanswered rather than answering `undecryptable` |
| `link_versions` | Absent | Peers never offer it a fast link; a leaf has no Wi-Fi network to host or join through the leaf crate |
| `nostr_pubkey` | Absent unless the device is reachable over that carrier | Peers seal to the publicly computable key |

Two consequences follow from the universal rules above, and both are easy to
get backwards on a device where every kilobyte is argued over.

**A device that advertises nothing else still interoperates.** Empty lists
select the floor, and the floor is a complete conversation: a JSON-encoded
`Message` carrying a JSON `__MLS_ENC__` envelope. Advertising one of those
capabilities buys smaller frames, never a feature the peer would otherwise
withhold.

**`ctrl_versions` is the one exception, and a leaf MUST advertise `[2]`.** It is
the only row whose floor a leaf cannot accept: a leaf verifies only
`offline-ctrl-v2`, so a peer that fell back to the older payload would have
every control frame it sent refused, and the device would be unreachable rather
than merely chattier. That is a deliberate departure from
[rule 2](#2-absence-means-the-floor-never-an-error), and it is affordable for
exactly one reason: a leaf has no legacy peer. The release that introduced the
leaf profile is the release that introduced the device, so every phone that has
ever paired with one already builds the newer payload. An implementer porting
this profile MUST NOT treat the field as optional on the grounds that the others
are.

**Parsing is unconditional on a device too.** A leaf MUST accept every
historical form of everything it receives regardless of what it advertised,
which for the envelope means all three inbound forms described in
[Encryption envelopes](encryption-envelopes.md). A device that decodes only the
form it advertises drops frames from a peer that legitimately believed it
capable, and the shipping order in [Adding a capability](#adding-a-capability)
exists precisely to keep that from happening in a fleet where firmware updates
slowly.

## Adding a capability

1. Decide the layer. Hop-local capabilities are in-memory and re-exchanged;
   end-to-end capabilities persist.
2. Add the field with a default of empty, so legacy peers decode cleanly.
3. Make the receiving path accept the new form **unconditionally**, and ship
   that release first.
4. Only in a later release, start emitting the new form to peers that advertise
   it.

Step 3 before step 4 is not optional. Reversing them means the first peer to
upgrade emits a form no deployed receiver understands.
