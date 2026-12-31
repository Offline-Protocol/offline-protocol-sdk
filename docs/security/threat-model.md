# Threat model and trust boundaries

This document states what the Offline Protocol defends, against whom, and what
it does not defend. It is the reference for judging whether a proposed change
weakens a security property.

For vulnerability reporting and safe harbor, see [SECURITY.md](../../SECURITY.md).

## Assets

Ranked by what an attacker gains from compromising them.

| Asset | Where it lives | Loss means |
|-------|----------------|------------|
| Identity private key | Platform secure storage | Total impersonation of the identity, retroactive and prospective |
| MLS group secrets | Platform secure storage, via the MLS provider | Reading all traffic in that group for as long as the epoch stands |
| Message plaintext | In memory, and in the outbox until acknowledged | Disclosure of conversation content |
| Cloud media keys | Inside the sealed rich payload | Decryption of media stored on a third-party host |
| Social graph | Inferable from mesh frames and relay routing | Who talks to whom, when, and from where |
| Delivery metadata | Acknowledgements, presence, receipts | Liveness and behaviour patterns of a target |

The social graph is deliberately listed as an asset. In an offline-first mesh
the traffic pattern is visible to every device in radio range, and the protocol
reduces but does not eliminate what that reveals.

## Adversary classes

| Class | Position | Capabilities assumed |
|-------|----------|---------------------|
| **A1. Passive radio observer** | In range of a mesh transport | Reads every frame sent nearby |
| **A2. Active network attacker** | On any path, including the pre-session bootstrap | Injects, drops, reorders, replays, and re-addresses frames |
| **A3. Hostile relay** | Operates or has compromised the internet relay | Everything A2 has, plus chooses delivery order, plus originates relay answers |
| **A4. Group insider** | Holds a legitimate leaf in a group | Everything a member can do, plus can craft frames as a member |
| **A5. Malicious application** | Runs above the SDK on the same device | Full access to the SDK's public API |
| **A6. Device compromise** | Root or equivalent on the device | Everything |
| **A7. Hostile gateway** | Operates or has compromised a gateway a device attached to | Everything A3 has, at a zone's bridge to the wider network: originates verdicts and presence answers, and observes attach sessions |
| **A8. Provisioning-time adversary** | Handles a leaf node, or its labelling, before its owner does | Chooses which key the device's pairing artifact names, and what the device pairs with first |

A6 is out of scope. The protocol assumes platform secure storage holds. A5 is
partly in scope: the SDK refuses control-frame injection through public send
surfaces and refuses to hand back attacker-chosen identifiers, but it does not
defend an application against itself.

A8 arrives with leaf nodes and has no cryptographic answer, because every
cryptographic check passes: the key on the swapped label does derive to the
address on that label. Its anchor is the one an invite already relies on, the
out-of-band human context in which the artifact was obtained, and what the
protocol adds is that the substitution is detectable afterwards, because an
address is stable and self-certifying. See
[Leaf node provisioning](../spec/leaf-provisioning.md#the-provisioning-time-adversary).

## Trust boundaries

```
┌─────────────────────────────────────────────────────────────┐
│ Application process                                         │
│                                                             │
│  ┌───────────────────────────────────────────────────────┐  │
│  │ Application code            (A5)                      │  │
│  └───────────────────────────────────────────────────────┘  │
│      │ boundary 1: public API + reserved prefix refusal     │
│  ┌───────────────────────────────────────────────────────┐  │
│  │ Language binding / bridge                             │  │
│  └───────────────────────────────────────────────────────┘  │
│      │ boundary 2: FFI contract, event JSON, entry points   │
│  ┌───────────────────────────────────────────────────────┐  │
│  │ Protocol core (Rust)                                  │  │
│  │   ┌─────────────────────────────────────────────────┐ │  │
│  │   │ MLS state, identity key                         │ │  │
│  │   └─────────────────────────────────────────────────┘ │  │
│  │      │ boundary 3: platform secure storage           │  │
│  └───────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────┘
       │ boundary 4: control-plane signature gate
┌──────┴──────────────────┐   ┌──────────────────────────────┐
│ Mesh peer         (A1,A2)│   │ Internet relay        (A3)   │
└─────────────────────────┘   └──────────────────────────────┘
       │ boundary 5: MLS AEAD (end to end, survives both)
```

### Boundary 1: application to SDK

**Enforced by:** reserved prefix refusal on every public send surface; size
caps at the API boundary rather than deeper; refusal to accept a transport peer
identity from the caller.

**Assumption:** the application is not the adversary, but is not trusted to be
careful.

### Boundary 2: bridge to core

**Enforced by:** a fixed FFI surface, opaque event payloads, and, for anything
security-relevant, a **dedicated entry point** rather than message-plane
injection.

The group delivery report is the worked example. It arrives through its own
entry point, which makes it unforgeable by anything that can reach the generic
notification injector. Anything with equivalent authority MUST follow it.

See [Bridge contracts](../bridges/README.md).

### Boundary 3: process to secure storage

**Enforced by:** the platform (Keychain, Keystore, equivalent), reached through
a storage interface the application implements. On a host with no platform
keystore, the second shape is the built-in sealed file store: every record is
sealed under a key derived from a store key the operator supplies, file names
are a keyed digest, and a wrong key is refused before any record is read
([MLS integration](../mls-integration.md#built-in-file-stores)). The store
moves the secret, it does not remove it: see
[R18](#r18-a-host-without-a-platform-keystore-holds-the-store-key-in-the-clear-unless-the-operator-supplies-one).

**Assumption:** the platform store is confidential and integral. Sealing is not
integrity: an implementation that seals records but permits deletion of a state
key must consider what deleting that key reopens.

### Boundary 4: this device to any peer or relay

**Enforced by:** the control-plane signature gate. See
[Control messages](../spec/control-messages.md#the-control-plane-signature-gate).

The essential property is that verification derives an address from the
presented public key and compares it to the claimed sender. Without that step,
signature verification proves nothing about identity, and the protocol would
need a trust-on-first-use store, which is what this replaced.

Two exemption classes cross this boundary and are documented in full in the spec.
Both are stated here because they are the largest deliberate holes in the
design:

| Exemption | What it means |
|-----------|---------------|
| Data plane (`__MLS_ENC__`, `__GROUP_MSG__`) | Authenticated **later**, by MLS decryption plus the credential comparison |
| Relay answers (six prefixes) | **Not authenticated by this protocol at all** |

No peer-stream carrier encrypts its hop: the Android and iOS managers and the
Python host all speak plain TCP, which the
[stream chapter](../spec/stream-framing.md) allows because the hop forms no
part of the trust argument. A device on the path is A1 for those frames. It
reads what an envelope leaves in clear, such as the application id
([R17](#r17-the-application-id-on-every-frame-is-cleartext-and-unsigned)),
and never a payload. On a shared Wi-Fi network the path is every device on
it, for Android since it joined the LAN
([ADR 0028](../adr/0028-android-peer-streams-join-the-lan.md)) as for iOS and
hosts before; a listener open to that network takes at most twelve inbound
streams of its sixteen, and four from one remote address, so strangers'
sockets cannot stop it dialing. The iOS manager's hop was encrypted while it
used MultipeerConnectivity
([ADR 0027](../adr/0027-ios-peer-streams-ride-network-framework.md)).

### Boundary 5: end to end

**Enforced by:** MLS (RFC 9420), plus the application-side leaf identity binding
that RFC 9420 assigns to the application and that MLS implementations do not
perform.

This is the only boundary that survives a hostile relay.

## Controls, and the attack each answers

| Control | Answers |
|---------|---------|
| Self-certifying addresses | Impersonation by name claim (A2, A3) |
| Canonical signing payload with domain separation and length prefixes | Signature replay across purposes, delimiter-shift forgery (A2) |
| Freshness inside the signed payload, with a bounded window | A captured control frame verifying forever (A2) |
| Refusing the older signing payload from a peer that has proved the newer | Side-stepping freshness with a capture made before that peer upgraded (A2) |
| A session reset admitted only above a per-peer high-water mark | Repeatable teardown of a live session from one recording (A2) |
| Address derivation from the presented key | Signature-by-any-key forgery (A2, A3) |
| Envelope slot binding | One derivable session identifier aimed at arbitrary peers (A2) |
| Leaf identity binding, three seams | A member speaking as another member (A4) |
| Wire-sender to credential comparison | Relay re-attribution of group messages (A3) |
| Plaintext-naming-an-MLS-group drop | Downgrade of a secured group to plaintext (A2, A3) |
| Sealed rich payload | Relay-visible reply previews, media keys, forward attribution (A3) |
| Withholding acknowledgements on refusal | Liveness confirmation to an injector (A2) |
| Report rate limits | Report flooding by an insider (A4) |
| Bounded tracking maps | Memory growth driven by attacker-chosen keys (A2) |
| Telemetry classification to fixed vocabularies | Third-party identifier disclosure through unscrubbed event text (A2, A3) |

## The acknowledgement channel is a side channel

An acknowledgement confirms to whoever sent a frame that the target is live and
processing. That makes the acknowledgement decision a security decision, not
only a reliability one.

The rule the protocol settled on:

- A frame refused on **security** grounds gets **no acknowledgement**, and its
  identifier is unmarked. That covers the signature gate, inbound plaintext
  refused by encryption policy, and all four identity bindings (sender identity,
  session slot, leaf address, unsupported sender), which are intercepted
  *before* classification precisely so they cannot inherit the policy
  disposition below. The session slot binding runs before any AEAD, since every
  failure the MLS library raises below it happens before it authenticates
  anything; the credential comparisons run once decryption has succeeded.
  Acknowledging would confirm to an attacker that this device is online and
  processing, and unmarking is what stops an exact replay from reaching the
  duplicate re-acknowledgement path and leaking the same fact anyway.
- A frame refused on **policy** grounds keeps its acknowledgement **when the
  refusal happens on the arrival path**. A membership commit refused by opt-in
  enforcement is the case in point: the refusal is permanent, so a resend could
  only waste work. A frame already deferred into the group buffer that later
  resolves as a policy refusal is never acknowledged, because the arrival path
  withheld the acknowledgement already.
- A frame that failed for a **recoverable** reason gets no acknowledgement, so
  the sender's resend is the recovery path. One exception: a frame that can
  never decrypt (a dead epoch, a spent ratchet generation, or one the
  pending-decryption queue gave up on) is answered `ack_status:
  "undecryptable"` when it arrived over the **internet relay** and its sender
  advertised that it reads the status. These failures happen before anything
  is authenticated, so the answer is withheld on every other carrier, where an
  injector in radio range would read it. See
  [R25](#r25-the-relay-learns-which-of-its-frames-a-device-could-not-decrypt).

Both refusals are permanent, so what separates them is neither authentication
nor recoverability: a **policy** refusal is a statement about a *frame*, while a
**security** refusal is a statement about an *attacker*, and answering the second
at all is the leak. Being authenticated does not move a frame into the policy
row. A group message is signature-gated, so its wire sender is proven, and a
leaf credential that fails to bind still refuses it silently.

Consequences for application teams are in
[Delivery and ACKs](../state-machines/delivery-and-acks.md). The headline: **a
missing acknowledgement is not proof of non-delivery.**

A frame delivered out of [custody](../spec/custody.md) hours after it was
sent is answered by exactly these rules and no others: the custodian's
receipt is not an acknowledgement, the recipient's acknowledgement travels
the ordinary ladder to the sender and never to the custodian, and a copy
sealed to an epoch the recipient has left is withheld like any other desync.
Custody widens nobody's view of the acknowledgement channel in this version,
because acknowledgements are not carried.

A coalesced acknowledgement (`ack_more`, see
[Delivery and acknowledgements](../state-machines/delivery-and-acks.md#acknowledgements-on-a-mesh-link))
does not widen this. Each id it names is settled as a single acknowledgement,
including the check that it comes from the frame's recipient, and a receiver
settles at most five, so a forged one does what five forged single
acknowledgements could already do. Acknowledgements are unauthenticated either
way; binding one to its sender needs signed acknowledgements.

## Known residual risks

Stated plainly, because a threat model that lists only what it defeats is
marketing.

### R1. Relay answer forgery

Anything able to inject on the relay ingest path can forge the six relay-answer
prefixes: group registration, membership add and remove, group info, the user's
group list, and error reports.

**Impact:** a forged registration flips the sync gate that group broadcast rides
on, but only inside an armed window: the flag is set only for a frame that
arrives on the internet transport, names a group this device already tracks, and
correlates with a registration this device has outstanding. Forged membership
answers corrupt the members cache, which is **not** the MLS roster and is never
read by roster-derived logic, but is read verbatim as the group fan-out send
cache: an accepted forgery therefore makes this device address every subsequent
group ciphertext to an attacker-chosen identifier, or stop addressing a real
member. The same list feeds the sealed rich payload gate, which requires every
non-self member to be known rich-capable, so an unknown spliced identifier
closes it: reply context and forward attribution move from inside the MLS AEAD
to hop-visible cleartext and media secrets are dropped, until the next commit
refreshes the cache. That defeats a control this document lists by name, reached
by the adversary that control names. Adds are gated on internet arrival and
removes on an administrator check, which is what bounds all of this.

**Why it stands:** these frames have no signer. Closing it means moving relay
answers onto dedicated entry points.

**Mitigations in place:** the bridge restricts these prefixes to the relay
channel, and the exemption applies only to internet-transport frames carrying no
carrier identity.

### R2. Unauthenticated session desync trigger

Anyone who can inject a frame can drive a 1:1 session to a desync
classification, with no key material, no captured ciphertext, no session, and no
replay.

**Why it stands, and why it cannot be fixed at this layer:** the encrypted
prefix is data-plane and deliberately signature-exempt; MLS validates the
framing header (group identifier, then epoch) **before** any AEAD, sender-data,
or signature check; and a 1:1 slot identifier is a public function of two public
addresses. The MLS credential that would authenticate the sender exists only
once decryption **succeeds**.

The desync class has one member this does not apply to: a frame more than the
forward window ahead of the receiver's ratchet. MLS decrypts the sender data
under AEAD before it reads the generation from it, so reaching that check takes
the epoch's sender-data secret, which only a group member holds. It was added
so a receiver that fell that far behind re-keys instead of failing every later
frame, and it leaves the unauthenticated surface exactly as described.

**Why it is tolerable:** the mitigation is that acting on the trigger is
**harmless**, not that the trigger is trusted.

- Slot binding means one derivable identifier cannot be aimed at arbitrary
  peers, and the tracking map cannot be grown with attacker-chosen keys.
- A per-peer rate limit bounds the churn.
- The heal destroys nothing: the **desync re-key** reset keeps the outbound
  pending queue, which holds plaintext and is sealed against the rebuilt session
  at flush time. (The post-unblock reset is the other kind and deliberately
  drops that queue, failing each entry terminally. See
  [Session lifecycle](../state-machines/session-lifecycle.md).)
- Every re-key emits a security warning, so a sustained rate is visible.
- Each resend of an encrypted direct message is re-sealed against a live
  generation, **for entries whose re-seal provenance survives in memory**. That
  provenance is deliberately not persisted, so a restart drops it.

**Residual:** bounded re-key churn on a pair. Delivery delayed, never *silently*
lost: a fork that spans a sender restart settles as an honest failure rather
than a false delivery.

**What would close it:** a signed epoch-corroboration exchange before teardown.
A liveness-only probe does **not** work, because a healthy peer answers and the
teardown happens anyway. The exchange now exists: a confirmation probe and its
acknowledgement carry an MLS exporter tag under the sender's identity signature
([ADR 0033](../adr/0033-a-session-is-confirmed-only-by-proof-of-the-same-group.md)).
It heals the split sessions this trigger cannot see. The epoch-desync re-key
does not yet wait on it, because that would slow the heal of a genuine fork by
a probe round trip; gating it is the remaining step.

### R3. Address collision margin

The 160-bit address hash gives ~2^80 collision resistance. An attacker who finds
a collision holds two signing keys indistinguishable at the address layer, which
is enough to equivocate and enough to defeat the one-identity-one-leaf property
the group binding otherwise inherits from MLS signature-key uniqueness.

Second-preimage resistance, which is what impersonation of an existing peer
requires, remains ~2^160.

**Why it stands:** every mesh frame carries two addresses and the Bluetooth LE
budget is the binding constraint. Widening is a version bump and a migration.

### R4. Divergent administrative views

Opt-in commit enforcement acts only on a **present** administrative set that
positively excludes a principal; absent knowledge of that set fails open. It
cannot detect a **divergent** view: two honest members with different role
snapshots each hold a non-empty set, so they reject each other's commits and
partition.

**Why it stands:** the administrative overlay replicates best-effort by design,
and rejecting a commit forks you permanently from everyone who accepted it.

**Mitigation:** enforcement is opt-in, and is documented as suitable only for a
closed deployment that controls role distribution, never for part of a fleet:
a member with it off applies the commit a member with it on refuses.

### R5. Unauthenticated plaintext in MLS-free groups

A group with no MLS state accepts unauthenticated plaintext on the relay group
fan-out prefix.

**Why it stands:** identical to pre-gate behaviour, and unreachable in
deployments where every group is MLS-secured.

### R6. Broadcast tracker is memory-only

A process kill inside the delivery-report window loses the re-issue backstop for
that broadcast.

**Impact:** members the relay missed are not re-issued to. The sender's outbox
does not cover it, because the broadcast was one frame.

### R7. Capability negotiation is unsigned

The capability lists are not bound to the sender's signature. Forging one onto a
legacy peer is a targeted delivery denial of service. It grants nothing else,
and an attacker in that position can already drop packets.

`nostr_pubkey` is one exception and is honoured only from a signed key package,
because it is consumed as a destination key rather than a feature hint.

`ctrl_versions` is the other, and it is answered by a different mechanism rather
than by a signature. Stripping it makes this node sign the payload that states
no freshness. What bounds that is the rule that never reads the field: a
verifier that has once verified a freshness-bound signature from a peer refuses
that peer's older-payload frames from then on, durably. So the strip works until
the first genuine such frame arrives and never afterwards, and the residual is
the window before a peer's first one.

### R7a. Control-frame replay is bounded, not closed, outside session reset

A frame signed under the freshness-bound payload can still be replayed inside
the window its verifier allows: 30 days on an install running the engine, two
days on a leaf. Only `session_reset` is closed outright, by the per-peer
high-water mark, because it is the directive that destroys state.

**Why the rest are left bounded:** a mark per directive is a durable per-peer
record per directive class, and the frames in question re-state something that
is already true: a replayed presence update, typing indicator or capability
advertisement asserts what the peer asserted when it sent the original. The cost
of closing them is paid on every peer forever; the harm is a stale restatement
inside a bounded window.

**What stands in front of it:** the receive deduplicator refuses an exact repeat
for the redelivery window (seven days by default, while the id is among the
5000 most recent it tracks), so a replay must wait out that window to land at
all.

**Two exposures that are not in the window at all.** A peer that has never
presented a freshness-bound signature is where it always was, since holding it
to a payload it has not shown it can produce would stop its resets working and
with them its ability to heal a forked session. And a **published Nostr key
package** is signed under the older payload deliberately, because a record left
on a relay for strangers has no known verifier and signing it the other way
makes cold contact unverifiable to anyone who has not upgraded. That record
carries no reset, and its replay is bounded instead by the key package's own
validity window, which the importer now caps at 90 days
(`MAX_ACCEPTED_KEY_PACKAGE_LIFETIME`, applied on import and on every read of
the contact cache). Before
[issue 396](https://github.com/Offline-Protocol/offline-protocol-sdk/issues/396)
that window had no bound at all: OpenMLS validates only that *now* falls inside
it, so a package claiming a century was admitted and stayed usable for one.

### R7b. Freshness is only as good as the verifier's clock

Both the window and the high-water mark are judged against the verifying
device's own clock, which no peer can attest to. A device whose clock is wrong
does not fail quietly in one direction: set far enough back, it admits frames it
should have refused; set forward or unset, it refuses every honest peer and
takes its own control plane down, key package exchange included.

**Mitigation:** the refusal is reported under its own `STALE_CONTROL_FRAME` code
so that a run of them across many peers reads as a local fault rather than an
attack, and `security.control_freshness_enforced` turns enforcement off without
a new binary. A key package's validity window is judged the same way and fails
the same way: it runs from an hour before minting to 30 days after, so a device
more than an hour behind its peer cannot start a session (the peer still can),
and past 30 days neither side can and no session forms. The refusal is
reported under `KEY_PACKAGE_OUTSIDE_VALIDITY_WINDOW`, once per peer, on every
route that admits a pending package, and the window itself is not relaxed. A
window that has already closed is not always a clock (a relay may have held the
package for days), so that package is discarded and the peer's next one
replaces it. A leaf node is required to have a time source at pairing for this
among other reasons; see
[leaf provisioning](../spec/leaf-provisioning.md).

### R8. Fan-out timing at large group sizes

Past roughly 118 members, per-member fan-out's tail exceeds the acknowledgement
timeout and frames are retransmitted before they were ever written. Duplicates
are absorbed by deduplication, so this is wasted work rather than loss, but it
is a real scaling cliff.

### R9. Service bodies are sealed only toward capable peers; discovery is signed, not encrypted

The service prefix family (`__SVC_DISC_Q__`, `__SVC_DISC_R__`, `__SVC_REQ__`,
`__SVC_RESP__`, and the generic service message) is control-plane: every
plaintext frame is signature-gated, so its sender is proven, and the family is
**exempt from the encryption requirement**.

**Discovery** gossip always travels in cleartext. It is a broadcast to peers
with whom no session necessarily exists, and every hop must read `service_id`
to match and forward it, so there is no group to encrypt it to.

**Request and response bodies** are sealed inside the recipient's 1:1 MLS
session when all of these hold: the sender's `encrypt_service_messages` is on
(the default), the recipient advertised `svc_versions` entry 1 in a signed key
package or proved it by sending a sealed service frame, and the session with
the recipient is confirmed. The provider then sees the MLS-authenticated
requester. A body still travels as signed plaintext:

- toward a peer on a release from before this capability, or with the switch
  off,
- toward a capable peer before the session confirms, which includes **the
  first request to a provider this device has never met**: the attempt to
  seal it is what starts the session, and the request goes out signed rather
  than being held or dropped,
- toward a peer that has **never sent us a sealed service frame**, after an
  attacker strips `svc_versions` from its key package in transit or replays
  an older signed package from before it upgraded, until a genuine package or
  a sealed frame from that peer arrives. No freshness window bounds the
  replay: a key package signed under `offline-ctrl-v1` is admitted at any age
  (the key-package escape in the control-frame gate).

A peer that has sent us a sealed service frame is past the first and the
third. The frame proves it routes the sealed form, which no replay can fake,
and the receiver records that in a durable ratchet beside the control-freshness
one, which no key package can clear. From then on its bodies are sealed
whatever its key packages say, except while the session is not confirmed: a
request sent while a desync re-key rebuilds the session takes the second
fallback, toward a proved peer too.

The advertised capability cannot be flushed by a flood either. The set that
holds it is a subset of the capped encryption-capable set and refuses new
peers at the cap rather than evicting old ones, so a stream of fresh
identities costs only the later identities the capability.

A failure to seal on a **confirmed** session (an MLS or storage fault) is
returned to the caller as an error, never sent in plaintext instead. The
fallback covers a peer this device cannot seal to yet, not a fault on one it
can.

The plaintext fallback is a stated exception to the capability rule that a
downgrade loses the feature rather than the confidentiality
([capability negotiation](../spec/capability-negotiation.md#the-exception-svc_versions)):
the signed plaintext form is the floor every older peer depends on.

**Impact:** A1 and A3 read the full discovery pattern, and any service body that
took the fallback. Between two peers running this release with a confirmed
session, they read neither body. The receiving application can tell which form
arrived: `service_request_received` and `service_response_received` carry
`encrypted`.

**What application teams must do today:** treat the first request to a provider
as readable by the hops that carry it, or make sure a session exists first (any
exchanged direct message does it). A body that must never travel in plaintext
goes in an ordinary direct message instead, as the HTTP front does.

**Follow-up:** a strict mode under `require_encryption` that refuses the
fallback toward a peer that advertised or proved the sealed form.

### R10. Gateways are unauthenticated for delivery, and see who is in the zone

A [gateway](../spec/gateway-contract.md) bridges a zone to the internet or to a
wide-area backbone. Attaching to one binds the session to the device's address
with a domain-separated proof under `offline-gateway-addr-v1`, which stops a
gateway from attaching a session under an address the device does not control,
and stops a proof harvested by one gateway being replayed against the relay. It
does **not** make the gateway trusted for delivery, and nothing about the design
tries to.

**Impact:** an A7 gateway can do four things.

*Blackhole.* Accept frames and forward none. Costs latency and battery.

*Lie "unreachable".* Trigger parking for a recipient who is reachable. Retries
quiet down and the sender's probes stretch out, so delivery is delayed. Mesh
offers and probes continue, and the outbox still holds the message, so it
remains deliverable by every other path.

*Lie "reachable".* Attract traffic to a path that goes nowhere, bounded exactly
as the blackhole is.

*Observe.* Attach sessions and presence queries reveal which addresses are in
the zone, and when they are active, to the gateway operator. This is the same
exposure relay attach already gives the relay operator, at zone granularity.

**Why it stands:** verdicts are not authenticated and cannot be. They are claims
about a third party's connectivity, and no signature makes a claim true. The
design answers this at the policy layer instead: a verdict MAY open a path and
economise retries, and MUST NOT close one; a "reachable" claim never suppresses
the acknowledgement ladder. Delivery settles only on the recipient's end-to-end
acknowledgement or terminal outbox expiry, so no gateway answer settles
anything.

**Mitigations in place today**: the settlement invariant,
verdicts-never-close-a-path, MLS end to end so a gateway sees ciphertext plus
routing metadata, and the recipient-aware decay that reverts every gateway
claim to "no opinion" on a TTL (ten minutes for a verdict, five for a presence
answer) rather than letting it stand indefinitely. These hold against a hostile
relay right now, which is why an A7 gateway inherits a bounded blast radius
rather than a new one.

Address-bound attach is now among them. A device attaching over the daemon
contract signs
[`offline-gateway-addr-v1`](../spec/username-discovery.md#signing-domains) over
its own address and the gateway's per-connection challenge, and checks the
address the gateway echoes back against its own. That is what stops a gateway
attaching a session under an address the device does not control, and the
domain separation is what stops a proof harvested here being replayed against
the relay. It does **not** make any verdict trustworthy, which is the
enumeration above and is unchanged.

**Mitigations specified but not enforceable from here**: the per-device and
per-peer token-bucket budgets against backbone exhaustion are the gateway's own
to apply, so a device cannot verify that its gateway applies them. They are
sized per [rate class](../spec/gateway-contract.md#what-a-backbone-owes-a-gateway):
a scarce-class backbone (a few bps up to LoRa-class kbps) carries direct
messages, acknowledgements and control frames and excludes media, and a
broad one carries what the daemon link accepts under the same budgets. The
class follows from the kind the gateway advertises, a token the device
stores and never acts on, so a gateway that applies the wrong class delays
every device behind it (the latency-and-battery cost above) and changes no
decision on any of them.
This is listed apart from the others on purpose: a threat model that reads
as protection when the protection is somebody else's to implement is the
failure this document exists to prevent.

**What would close it:** nothing closes the lying-gateway case, because the lie
is about someone else's state. Provisioning is the real control: gateways are
installed by a person ([ADR 0016](../adr/0016-gateways-are-provisioned-not-emergent.md)),
so "which gateways can my device attach to" is an operational decision rather
than an emergent one. Multiple gateways per zone reduce the blast radius of any
single hostile or broken one. Zone-membership exposure would need a design that
does not name recipients to the bridge at all, which no addressing scheme here
provides; it is the same open problem as relay-side metadata.

### R11. A space member can abort the process with a crafted document blob

Replicated documents merge changes that arrive from peers, and merging means
handing bytes to a CRDT engine. The engine has open defects where a malformed
or causally impossible change panics rather than returning an error, and one of
them poisons the document's lock so the retry panics too. The shipped
libraries unwind, and what a panic does depends on where it happens. The
engine decodes a peer's blob before applying it, to judge it, and that
decode runs outside any catch: a panic there unwinds out of the frame's
handling, the document is untouched, and the in-flight marker left behind
quarantines the blob, so the next frame for the space or the next launch
refuses it. A panic in the apply step is caught by the import's
`catch_unwind`, which turns it into an error and marks the document unusable
for the process. A host built with `panic = "abort"` loses the process in
either case.

MLS does not help here, and the reason is worth being precise about:
authentication establishes who sent the bytes, and the question the engine is
about to ask is what shape they are. A peer can be exactly who they claim and
still send a blob that ends the process.

**Impact:** a member of a space can, on a device it replicates with, make a
shared document unusable for the rest of the process, or raise a panic out
of the handling of its frame, once per unique blob; and abort the
application where the host is built with `panic = "abort"`. Not silent, not
remote-code-execution, and not available to anyone outside the space: it
requires someone the user has already accepted into a shared document, and
it is attributable to them.

**Group spaces widen who this is, not what it does.** A 1:1 space has exactly
one other member; a group space has as many as the roster, and every one of
them can reach this path. The population is still people the user accepted
into the group, and a frame is still attributable to the member whose leaf
signed it, so the class does not change. What changes is that "someone the
user accepted" now includes members somebody *else* added, which is a
membership decision the group's admins make and the containment below does
not depend on.

The quarantine that bounds this is per space, so one crafted blob is refused
for the whole group rather than per sender. A second member sending the same
blob is refused by the same record.

**Why it stands:** the defects are upstream and the engine is not ours to fix
on our own schedule. Re-implementing its decoder to predict what it will accept
would mean maintaining a second parser that has to agree with the first one
forever.

**Mitigations in place today:** blobs are judged before the engine sees them,
which refuses every shape we have been able to reproduce, whether it arrives as
a run of changes or as a whole document; frames are bounded at 32 KiB before
decoding; a space accepts at most 1024 documents on a peer's say-so, so an
offer cannot spend unbounded storage; and the digest of a blob about to be
imported is written to disk first, so a blob that does end the process is
refused when the sender retries it. That last one is what bounds the damage to a single abort
rather than a crash loop driven by the delivery ladder faithfully doing its
job. See
[ADR 0019](../adr/0019-remote-document-imports-are-contained-not-trusted.md).

**A member can also remove a document from the space.** A removal travels, so
any member can make one and every replica applies it. Same trust class as
above rather than a new one: it takes somebody the user accepted into a shared
document, it is attributable to the member whose leaf signed the frame, and it
does not destroy content a replica still has a claim on, because a replica
holding an edit the removal did not cover keeps the document and hands it back
to everyone.

What it does cost is a record per removed name, and that record is the one
piece of state a peer can put in this device's store that outlives the peer.
A removal floor never expires, because a floor a replica can outlive is a
removal that replica undoes when it returns, so there is no eviction for one:
`deleteDoc` on a removed name leaves the record, and only `wipeAll()` drops
it, device-wide. A member can therefore spend a space's peer-name budget for
good, by removing a thousand names nobody ever held, and leave the space
before anyone notices. Documents a departed member leaves behind are evicted
one by one with `deleteDoc`; the floors they leave are not. The bound is the
same per-space ceiling every other name a peer introduces counts against, and
it has to be that ceiling: a removal of a held name moves it from held to
removed and leaves the total unchanged, which is what keeps churn from
growing the store, and a separate budget for floors would either grow without
bound under that churn or refuse to record the removal of a document this
device holds. The bytes are bounded too, at 1024 floors of at most 64 KiB
each, a sixteenth of what the same member can leave behind as documents.
Accepted as a residual: it is attributable, it costs new peer-named
documents in one space and nothing else, and the remedy is the one the layer
already has for state an accepted member left behind, which is to wipe this
device's documents.

**Narrowing a space does not reduce that cost.** A device that declared an
interest still records a floor for a removed name it neither holds nor wants,
because a floor refused on interest is one a later widening has to re-acquire,
and until the next offer carries it again a third replica offering the removed
content would have it created here. So the budget above is spent the same way
whether or not the space is narrowed. What interest reduces is the documents,
not the floors.

**The judgement of a blob against a removal floor is an engine decode**, and
it runs inside the same on-disk in-flight marker an import does. A crafted
blob that ends the process there leaves its digest behind and is refused
when the sender retries it, exactly as one that ends the process inside the
import is. Without the marker this would be the one engine decode of a
peer's bytes outside the quarantine, on a path a peer can steer a blob onto
by sending the floor first; see
[ADR 0019](../adr/0019-remote-document-imports-are-contained-not-trusted.md).

**A member can hold a megabyte of this device's memory per blob**, and only
for blobs this device asked that member for. A chunk is admitted against an
outstanding question and from nobody but the member it was put to, so what a
member can spend is bounded by the fetches the application started: at most
64 outstanding, each assembling at most 32 pieces of 32 KiB. A member that
sends one piece and stops holds its share until the question times out.
Bytes nobody asked for are assembled nowhere, which is what stops a member
spending this memory unprompted.

**A smaller cost at the same boundary:** every version offer a peer sends
makes this device read the version of each document in that space, and a peer
may send offers as fast as the link carries them. The work is bounded by the
space's document ceiling and attributable to a member the user has already
accepted, which is why it is recorded here rather than raised as a residual of
its own.

This shrinks when the engine's import hardening reaches its Rust release.

### R12. A leaf node's identity key is only as protected as the part

Boundary 3 assumes platform secure storage. A phone has an OS-backed keystore
behind that assumption; a microcontroller has whatever the part provides, and
an attacker holding the device has physical access rather than the remote
access A6 describes.

**Why it stands:** it is an integration property, not a protocol one. A leaf
SHOULD hold its identity key in the part's secure key storage, reachable
through the same storage seam the SDK already uses for key material, and a
device that keeps the key in general flash yields it to anyone who holds the
device.

**What bounds it:** one device, one key. A fleet provisioned with a shared
identity key turns one extraction into every unit's identity, and the address
that names one device names all of them. See
[Leaf node provisioning](../spec/leaf-provisioning.md#identity-and-key-storage).

### R13. A telemetry key can be extracted and abused

The telemetry pipe authenticates with a bearer key that lives in the app
binary. Anyone who extracts it can post accepted events against it, and the
application is billed for them.

**Why it stands:** the key is the only credential a device can hold, and a
device is not a trusted party (A6). Signing each batch with the identity key
would name the device to the ingest, which the telemetry design deliberately
avoids.

**What bounds it:** the ingest rate-limits per key and a key can be revoked
from the portal, which is the response to a leaked one. Rotation is a portal
feature; the SDK carries whatever key the application passes.

### R14. The pinned root set ages with the SDK

The pipe trusts only the roots that can issue the ingest's certificate,
compiled into the SDK release: the server roots of the four authorities the
ingest's edge (Cloudflare) issues from, never the device's trust store and
never the rest of the Mozilla set. If the ingest's certificate chain ever
moves to a root absent from a shipped SDK, that SDK's telemetry stops: a
network error, backoff, and `last_error` in the stats.

**Why it stands:** consulting the device store would make an interception
certificate installed on the device a trusted one, and redirection by a
compromised device is exactly what the fixed endpoint and pinned roots exist
to close. Trusting the whole Mozilla set instead would let any of its roots
vouch for the ingest, so a compromise of one authority the ingest never uses
(the eMudhra intermediates in October 2026) would reach every shipped SDK
until it was rebuilt ([ADR 0031](../adr/0031-telemetry-trusts-only-the-ingests-issuers.md)).

**What bounds it:** the set covers every authority the edge issues from,
including the one its backup certificate uses, and each authority's current
roots rather than only those in root programs (Let's Encrypt's Generation Y
roots are pinned although no store carries them yet), so a rotation the edge
or an authority makes on its own stays inside it; a move outside the set is
treated as an SDK release event, and the failure is loud in the stats rather
than silent.

### R15. The Bluetooth LE app tag is unsigned and readable

A phone running several applications on this protocol serves one instance of
the GATT service per application, and a central picks its own application's
instance by an eight-byte App tag
([BLE framing](../spec/ble-framing.md#several-instances-behind-one-link)).
The tag is unsigned. An application co-installed on a peer's phone can serve
another application's tag and so be chosen by that application's centrals, and
any device in radio range (A1) can read which tags a phone serves.

**Why it stands:** a signature would prove only that the instance holds some
identity key, which the Identity characteristic already proves; any key can
sign any tag. Spoofing needs code on the peer's own phone, which is A5, and the
SDK does not defend an application against the device it runs on.

**What bounds it:** the choice decides only which instance a link binds to, and
the chosen instance still proves its own address. A spoofing application is
therefore bound under its own identity, never the one it displaced; what it
costs is that phone's link to the displaced application, and every frame is
still authenticated above this layer. The tag is a digest of the application
id, so an observer learns which applications a phone runs only for ids it
already knows. It is stable and linkable, like the address beside it. The id
itself also rides every frame in the clear ([R17](#r17-the-application-id-on-every-frame-is-cleartext-and-unsigned)).

### R16. The identity assertion is static and replayable on every carrier

A peer proves its address with one fixed value: the Bluetooth LE Identity
characteristic, the Bluetooth LE Hello a central writes on the link it opens,
and the preamble that opens every peer stream
([BLE framing](../spec/ble-framing.md#the-identity-assertion),
[peer-stream framing](../spec/stream-framing.md#the-preamble)). Nothing in it
is challenged or timestamped. Anyone who has read a peer's assertion once can
present it again and have their own link or stream labelled with that peer's
address. On Bluetooth LE that takes radio range: A1's position with A2's
capability, since reading the characteristic and presenting it again are both
active. A replayed Hello needs no advertising at all, only a connection to the
victim's server, and because the latest link to resolve becomes the peer's
address there, it also steers the victim's outbound frames for that peer onto
the replayer's link until the real peer's next link resolves. On a peer stream it
takes only the ability to open a connection to the receiver, which on a LAN
or a routed mesh is A2.

**Why it stands:** a challenge would need a round trip before the first frame
on a carrier where both sides speak first by design, and it would still prove
only possession of the key, which every frame the address sends proves anyway.

A Hello naming another peer than its live link proved also makes the receiver
read the sender's identity again, over the link or by dialling back. A sender
that repeats one costs the receiver a handshake each time, and an Android
receiver's own link carries nothing while it runs. Both platforms ask one
address at most once every 5 seconds.

**What bounds it:** the replayer holds a link it cannot use. It cannot produce
a frame the address must sign, so every message it sends under the borrowed
label is refused above this layer, and what it gains is at most a slot in the
receiver's neighbour table and the frames addressed to that peer over that
link, which are sealed to the real holder. On a receiver that does not hold
the stream chapter's one-stream-per-address rule it gains one more thing: its
close is reported as the peer's loss, which evicts the real peer's link until
it reconnects. That is why the rule is normative rather than policy. Which
stream the rule keeps is policy, and each choice leaves the replayer something.
Every manager keeps the stream opened by the lower address, and the newer of
two such. Against a receiver whose address is higher than the peer it copies,
a replayer chooses when a real stream ends: its copy supersedes the real one,
the real peer reconnects past it, and each round costs both sides a signature
check, while the core sees no loss because the address never stopped being
held. A lower receiver refuses the copy. The price
is that a stale stream can block the higher address's reconnect until
keepalive notices. A receiver MUST NOT read a verified
assertion as evidence that the peer is live, recent, or the only holder of the
address. Two things that look like they would close the gap do not, and the
stream chapter says so normatively: link encryption (TLS, a framework's
session encryption, a mesh's mutual TLS) authenticates the hop and never the
address, and a DNS-SD `addr` entry is a hint the preamble proves, never an
identity. An advertisement on a LAN exposes the address to every device on it,
which is the same exposure as a Bluetooth LE advertisement.

### R17. The application id on every frame is cleartext and unsigned

Every frame names the application it belongs to in its `app_id` field
([wire format](../spec/wire-format.md#the-abstract-message)). One instance can
serve several local applications behind one identity by stamping a per-send id
on an application's own messages and reporting the stamped id on
`message_received` and `file_received`. The field sits outside the sealed body
and outside every signature: the control-frame canonical payload covers the
sender, id, recipient, content and timestamp, and nothing else. Every carrier
and every hop (A1, A3) reads it, and any of them can rewrite it without
breaking decryption or verification.

**Why it stands:** a carrier has to see some envelope to forward a frame, and
the application id was designed as envelope metadata, never as an access
control. Moving it inside the sealed body would hide it from relays that have
no use for it, but every hop still learns which application a frame is for
from its size and timing, and the id names an application, which is the same
for every device running it.

**What bounds it:** the receive path never filters on the id; sessions and
groups are keyed on addresses, so a rewritten id cannot make a frame decrypt,
verify or reach a peer it would not otherwise reach. What a rewrite can do is
route a delivered message to the wrong application on an instance serving
several. So an instance MUST treat the id as routing metadata and MUST NOT use
it to authorize anything. Acknowledgements and control frames always carry
the instance's configured id, never a per-send one, so the id on a control
frame says nothing about which application caused it.

**What would close it:** a sealed copy that is authoritative on receive, as
the rendering hint `content_type` already has
([encryption envelopes](../spec/encryption-envelopes.md#restore-rules)). That protects the id
end to end for peers that advertise the sealed rich payload, and is left for
the local API work that first depends on it.

### R18. A host without a platform keystore holds the store key in the clear unless the operator supplies one

The built-in sealed file store protects identity keys, group state and the
protocol-state record key against a reader of the directory who does not have
the store key: a copied disk, a backup, another local user. The store key
itself comes from a `StoreKeyProvider`. The providers the SDK ships take it
from bytes the host already holds or from an environment variable, and on a
host with no keystore either one means the key sits in the clear somewhere the
process can read it: a unit file, an environment, a mounted secret.

**Why it stands:** there is no portable keystore on a general-purpose host,
and a store key the SDK generated and wrote next to the records would protect
nothing. Where the host has one (a TPM, a secrets manager, a service manager's
encrypted credentials), the provider trait is the seam to reach it, and the
SDK never persists the key.

**What bounds it:** the store asks for the key once, at open, derives its
working keys per account namespace and keeps nothing else, so a record copied
into another account's directory does not open under the same store key. An
attacker who has the key and the directory has the device's identity, exactly
as one who has a phone's unlocked keystore does (A6). The protocol-state store
beside it carries only ciphertext for every sensitive category, but its file
names are an unsalted digest of peer and message ids, shared with the
bindings' format, so a reader of that directory can confirm a guessed id.

**What the operator still owns:** the key must be random. HKDF does not
stretch a weak key, so a store key derived from a password or a host name is
open to a guessing attack by anyone holding the directory. Owner-only
directory modes are a Unix property; on Windows the directories inherit the
parent's access list. And a restored backup of the key directory rolls MLS
state back: it cannot leak a message, but it reinstates spent ratchet secrets
on disk and breaks the sessions until they are re-established.

### R19. Custody-borne re-key pressure

A [custodian](../spec/custody.md) holds ciphertext it cannot re-seal, for
hours, and delivers it when a path appears. If the pair re-keyed in the
meantime, the copy classifies at the recipient as a session desync **when
crypto recovery is enabled, which is the default**: the acknowledgement is
withheld and the identifier unmarked, so nothing settles falsely, and the same
branch schedules a rate-limited re-key and emits the `SESSION_REKEY_TRIGGERED`
security warning. Benign late delivery therefore raises the rate of a signal
this document, and the configuration documentation, tell integrators to read
as injection.

With crypto recovery disabled, the same copy is a terminal decrypt failure
instead: dropped and acknowledged, and the acknowledgement settles the
depositor's outbox entry for a frame the recipient never read. Custody is what
makes that path reachable, because a direct resend is re-sealed to the live
epoch and never arrives stale. For the one class carried, the recipient's
version vector still lacks the change and the next version-offer exchange
re-offers it, so the loss is a delay rather than a divergence; that is one of
the reasons only replication frames are carried, and a deployment that
disables crypto recovery anywhere should leave custody off.

**Why it stands:** the recipient cannot tell a stale custody copy from an
injected wrong-epoch frame, for the reason R2 gives: every pre-authentication
verdict is structurally outside the reach of the credential check. The
re-key floor bounds the work, not the signal.

**What bounds it:** this version carries only replication frames, and a
replication frame that dies with an epoch is re-derivable from state, so
the copy that fails is one the depositor's own re-sealing resend replaces.
The floor (`REKEY_INTERVAL_SECS`) holds one re-key per peer per window
whatever the cause. The hold is strictly shorter than the outbox lifetime,
so a copy never outlives the sender's own ladder.

**What integrators should read:** in a deployment with custody enabled, a
re-key warning that follows a `peer_rediscovered` event for the same pair by
seconds is the expected shape of a late custody copy, and a sustained rate
with no rediscovery is still the injection signature. The implementation
does not distinguish the two on the warning itself; doing so would need the
custodian to be trusted about provenance, which it is not.

### R20. A custodian retains routing metadata about third parties

A sealed payload is opaque at every hop, but the outer frame is not: sender,
recipient, identifier, application id, priority, hop fields, timestamp and
size are readable by whoever holds it, and so is the expiry of a message its
sender gave one (`__expires`). A forwarder learns them for five
seconds in memory. A custodian keeps them for hours, on disk, for traffic
between two other parties, and an A1 or A2 adversary who volunteers as a
custodian collects them by design.

**Why it stands:** routing needs the recipient, and a custodian needs the
identifier to deduplicate and the sender to key its quotas. Sealing the
held record protects the directory, not the custodian, which is the party
the exposure is to.

**What bounds it:** custody is off by default; the stranger tier defaults to
zero, so a device that has met nobody holds nothing and a device holds only
for peers it has a session with; the hold is bounded and validated; every
record is erased on the data-layer wipe and at start when custody is
disabled. Quotas bound volume, not observation: an attacker who wants to
observe a pair needs only to be their neighbour with custody on, which is
the same position A1 already has for five seconds per frame. What custody
adds is retention, and the opt-in documentation MUST say so in those words.

### R21. Deposit spam

A deposit is a metadata key on the depositor's own frame, authenticated by
nothing beyond the transport identity of the peer that handed it over, and
the class it asserts cannot be checked by the custodian. An A2 adversary can
therefore offer frames for custody as fast as the mesh admits them, assert
`data` on any sealed body, and spend the custodian's durable writes and
storage.

**Why it stands:** a custodian cannot see inside a sealed frame, so the
assertion cannot be verified, and a deposit cannot be signed by anything
the custodian could check that the transport identity does not already
prove.

**What bounds it:** acceptance requires the frame's `sender` to be the
address the transport proved for the peer that handed it over, so a deposit
cannot be made on another device's behalf, and the quotas, the receipt and
the capability lookup all key on one address the transport proved. Every
forwarder strips the deposit key from a third-party frame before transmitting
it, so an attacker cannot recruit honest forwarders to deposit its frames at
custodians it never touched. The stranger tier is zero by default, so the
attacker must first complete a session, which costs a key package exchange
and gives the operator a name. Per-depositor entry and byte budgets cap what
one address can hold, the global budgets cap the store, the forwarding
governor's per-neighbour rate limit is applied before a frame ever reaches
the custody decision, and a duplicate identifier is never stored twice. A
false class assertion costs the depositor's own recipient exactly what a
direct resend would, because the recipient's deduplication and its terminal
data-layer outcomes apply unchanged, so it buys the attacker nothing a
direct send does not. Refusals are silent and counted, so the quotas are not
an oracle.

### R22. An Android Wi-Fi Direct group admits anyone who knows the application id

With `wifiDirect.autoAccept`, Android devices of one application form one
Wi-Fi Direct group whose network name and passphrase are derived from the
application id alone, so that a device can join without having heard the
owner (`WifiDirectGroupFormation`). The application id ships inside every
copy of the application, so it is not a secret, and neither is the
passphrase. A device in radio range (A1) that knows the id can join the
group, or run a group under its name so that nearby devices join it instead
and it carries their link. It can also publish a forged discovery record
with a low `addr` to steer which device creates the group. The record also
carries `addr` and an `app` tag over the air to every device in range: the
same exposure as a Bluetooth LE advertisement, and like the BLE app tag
([R15](#r15-the-bluetooth-le-app-tag-is-unsigned-and-readable)) the `app`
tag names the application only to an observer who already knows its id.

**Why it stands:** a secret passphrase would need a secret every device of
the application shares and no copy of it reveals, which an application
distributed to the public does not have. A passphrase exchanged per pair
would need the two devices to hear each other first, which is the
dependency the derived name exists to remove: on real phones discovery is
one-sided, and the first design that named the group after its owner failed
to form on two clean starts of nine.

**What bounds it:** the group is only a link. Every stream over it proves
its peer with the identity preamble before it carries anything, and every
message is end to end encrypted above that, so a device in the group
learns which addresses are present and can carry, delay or drop their
frames, which any relay on any carrier can already do. What it costs is
availability on this carrier: a squatting owner can hold an application's
devices in a group that delivers nothing. A client leaves a group under the
application's name after three dials at the top of its redial ladder prove
no peer (about three minutes), and remembers that owner's device address
for five minutes, leaving at once each time a join lands on it again (a
join cannot be steered away from an owner: Android pins a named join to an
interface address no application sees). After three such captures a device
that heard a peer creates the group itself, so the squatter costs each
device a few minutes per capture rather than the session; Bluetooth carries
the traffic meanwhile. The bound is per device address: a squatter that
changes its address captures the device again, a few minutes per change,
and a squatter whose signal is stronger than the honest owner's keeps
winning the join until the takeover. The same rule covers an owner whose
application died, since the group can outlive the process. Formation is opt-in and Android-only.

### R23. The HTTP front trusts every process that can reach it

The [HTTP front](../spec/http-front.md) lets any process that can open its
port register a service, unregister one, or send a request as this device.
Bound to loopback, that is every process on the host; bound elsewhere, every
process that holds the launch token. It cannot tell one local application
from another, so the local API's per-application rules (space scoping,
method denials, service ownership) separate the front, as one application,
from the others, and do nothing between the applications behind it. A
registered callback is called as given, so a process that can register
chooses which local URL remote devices reach.

On the remote side, any device whose message this engine decrypts can call
any registered service: MLS proves who sent a request, and nothing decides
whether that sender may make it. With `auto_key_exchange` on, which the
service image's configuration sets, that is any device running this SDK
that reaches the host. MLS proves a consistent key, not a known device: an
address is a key its device generated.

The sender a provider is told, `X-Offline-Protocol-Sender`, is an unsigned
HTTP header on the callback request. The front strips any copy a peer sent
and sets it from the MLS-authenticated sender, so it cannot be forged
through the front, but any process that can reach the callback directly can
send it with any value. In a container deployment a callback on a bridge
network the provider shares with other containers is reachable by all of
them.

A request whose requester saw `deadline_exceeded` is not withdrawn. The
engine keeps carrying the message, and the provider serves it if it arrives
within the clock slack past its deadline, so a request reported as timed out
can still act, and a retry after it can act twice.

**What bounds it:** bodies never leave the host in the clear (invariant 1 of
the chapter), the sender a provider is told is the MLS-authenticated one,
off loopback the token is required, and a request from a browser page
(one carrying `Origin`, or reaching a tokenless front under a name other
than loopback or the domain) is refused. That does not cover a `GET` a page
makes by loading a resource, which carries no `Origin`: with a wildcard
route to the domain on a host where a browser runs, any page can make a
blind `GET` to a service as this device. A token closes it, since such a
load cannot set a header. A peer cannot steer a callback outside the path
its provider registered (dot segments are refused), cannot choose the source
address a proxy in front of the callback reports (the forwarding headers are
dropped), and cannot hold more than 32 callback connections at once.
That limit bounds the callback's load, not fairness: one peer with a
session can hold all 32 for the maximum deadline, and every other peer is
refused with `callback_failed` until it lets go.
**What application teams must do:**
run the front where only the operator's applications can reach it, with a
token on any host where a browser runs, and
authorize in the provider by comparing `X-Offline-Protocol-Sender` with an
allowlist of addresses obtained out of band. Bind the callback where only
the front can reach it (loopback in a network namespace shared with the
front alone), or do not authorize on the header. Make any callback with a
side effect idempotent on a key the application chooses, since a 504 does
not mean it did not run. A host
that can identify the calling container should pass that identity to the
front; until then, one front is one application to every rule.

### R24. A session can be started from anywhere the mesh reaches

A key package that arrives across the mesh is admitted, and answered with a
session and a Welcome that the receiving device hands to its neighbours to
carry back, followed by the fresh key package every new session sends for
group invites. So anyone a mesh path connects to this device can make it build
an MLS group, store a key package, and put two frames on its links, by signing
a key package under an address of their own. Addresses cost nothing to mint,
so an A2 adversary several hops away can do it once per address. Until the
handshake crossed the mesh, the answer had no route back unless the sender was
a neighbour or reached by the relay, so a distant sender cost the device the
group and the stored package but nothing on the air.

**Why it stands:** a device two hops away is indistinguishable from an
adversary two hops away until the handshake completes, and the handshake is
what the mesh exists to carry for a pair that has never met. Refusing a
package from a sender this device cannot see would refuse exactly that pair.

**What bounds it:** the package's signature must verify against the key its
claimed address derives from, so it cannot be made on another device's
behalf, and the session it opens is with the attacker's own address only.
Every device in between applies its per-neighbour forwarding allowance to the
attacker's link before the package goes further, and its per-second budget
after, so the rate at which packages reach this device is the forwarding
rate, not the attacker's. Marking its packages as acknowledgements (frames
carrying `ack_for` have half an allowance more of their own, which nothing
authenticates) buys the attacker nothing here: a marked frame is consumed as
an acknowledgement at its recipient, never as a key package. The receiving
device sends its two frames from the share of its own budget that its own
traffic uses, so a flood delays this device's own frames rather than putting
more on the air than the budget allows. Stored packages are capped at 1000,
evicting the soonest to expire,
the push pool stops minting at 64 and shares a package past that, and a
Welcome's lifecycle expires after 300 seconds of retries. A device does not
answer a package from a sender only the mesh reaches with one of its own
first, so a package buys one Welcome, not a second group. A later package from
the same mesh-only address re-arms that Welcome only while it has stalled or
expired, so a replayed package buys at most one more Welcome per stall, from
the same budget share; the receive deduplicator absorbs a replay of the same
frame for the redelivery window (seven days by default, while the id is among
the 5000 most recent it tracks). A device that declines to carry
(`allowRelay` off) carries none of this for others. The
same flood from a direct neighbour or over the relay was possible before and
is unchanged.

### R25. The relay learns which of its frames a device could not decrypt

A frame that can never decrypt is answered with an `undecryptable` ACK when it
arrived over the internet relay, so the relay drops its mailbox copy instead
of redelivering it on every connect. Every such failure happens before
authentication, so anyone able to inject on the relay ingest path, under a
claimed sender that advertised the status, gets an answer for a garbage frame
in that sender's derivable session slot.

**Why it stands:** silence left a relay redelivering dead ciphertext forever,
and each redelivery failed again on the recipient. The relay is the only
carrier with a mailbox that does that.

**What bounds it:** the answer is addressed to the claimed sender and routed
by the relay, which already knows the device is connected (A3), so it adds the
fact that one named frame was processed and failed, not liveness. It is never
sent on a mesh or peer-stream link, where an A1 or A2 neighbour would read it.
It goes only to a sender whose key package advertised `ack_versions` entry 1,
and the sender reacts with one resend of a message it already holds, never a
delivery.

### R26. A browser node's store key is reachable from its origin

A browser node keeps its identity keys, group state and delivery state in
origin-private files, sealed under a store key that is itself sealed by a
non-extractable WebCrypto key in the origin's IndexedDB
([web bridge W8](../bridges/web.md#w8-storage-is-a-sealed-log-one-node-per-account)).
Any script that runs on the origin can ask the browser to unseal that key, or
simply drive the node's worker: a cross-site scripting flaw, a compromised
dependency the page loads, or an extension granted access to the site.

**Why it stands:** a page has no keystore it can reach without the origin. The
engine's storage traits are synchronous and the WebCrypto calls are not, so
the key must be in the worker's memory while the engine runs, and an
authenticator prompt per launch would turn a game lobby into a login.

**What bounds it:** the sealing keeps the records from anything that reads the
files alone: a copied browser profile, a backup, another origin. The key never
leaves the browser in the clear, and the sealed copy beside the logs does not
open without the wrapping key, which the browser will not export. An origin
that runs third-party script it does not control should not host a node whose
identity matters. Clearing the site's data destroys the identity, and so can
eviction under storage pressure, which the binding asks the browser not to do
(`navigator.storage.persist()`) but cannot forbid. A node that finds its logs
without its key, or its key without its wrapping key, refuses to start and
changes nothing rather than minting a new identity over the old one.

### R27. A WebRTC connection code is unauthenticated and names local addresses

The two codes that set up a WebRTC link carry each side's session description,
which lists its local network addresses as candidates. Whoever sees a code
learns those addresses, and whoever can replace one in transit (a shared
screen, a chat the codes cross) can put themselves on the other end of the
connection.

**Why it stands:** the codes exist so that two devices can connect with no
server and no network beyond the one they share, and there is nothing to
authenticate them against until a connection exists.

**What bounds it:** a connection only carries bytes, and the engine's identity
preamble decides who is on the other end
([web bridge W3](../bridges/web.md#w3-the-page-moves-bytes-the-engine-decides-what-they-mean)).
An attacker who swaps a code gets a link announced under the attacker's own
address, never the intended peer's, and MLS keeps every session and group
message from them. An application that admits members to a group should show
the joining address to the people involved, as the lobby example does: it
lists every address it admits, and a player sees the host's. By default no
ICE server is configured, so the codes never reach a third party unless
people send them through one, and a connection is made on the local network
or not at all. An application that names STUN or TURN servers adds its
public addresses to the codes and tells those servers who is connecting; one
that signals through a Nostr room is R28.

### R28. A signalling room code admits whoever holds it

`NostrSignaller` derives a room's topic and sealing key from its code
([web bridge W11](../bridges/web.md#w11-signalling-can-ride-a-nostr-room)).
Anyone who holds the code reads the connection codes published in the room,
and with them the addresses R27 describes, and can join: the host answers
every session that offers. The relays the application names see the topic,
the times and sizes of the events, and the network address of every client
that publishes or subscribes.

**Why it stands:** a room code is the thing a person reads out across a
table, so it must be short enough to say, and anything that can be said can
be overheard.

**What bounds it:** the code admits a carrier, not an identity. A joiner is
announced under the address its preamble proves, and MLS admits it to
nothing until the host invites it (R27). The topic is public, so the code
must not be findable from it: generated codes carry eighty bits, and the
binding refuses one under ten characters. Ten characters is fifty bits only
for a generated code; a code a person chose is as strong as its entropy, so
an application should show the generated one rather than ask for a name. Content is sealed with
the topic and the role bound in, and each event is signed by a key used once,
so a relay cannot read the codes or link a room's events by author, and an
event more than two minutes from the reader's clock is refused, so a relay
that holds one back cannot replay it later. A leaked code costs the host at
most sixteen answered sessions every two minutes, which equals the engine's
link ceiling: a leaked code can occupy every link the host has, though MLS
admits none of those joiners to anything until the host invites them.

### R29. The Bluetooth LE scan response names the device, and RSSI is unauthenticated

An Android device whose application sets `transports.ble.advertiseNodeHash`
(off by default) advertises the first eight bytes of SHA-256 over its own
address, as service data under the mesh UUID in its scan response. It is
how a scanner attributes a signal reading to a linked peer whose
advertisement no longer matches the link: on iOS a link runs under a
CoreBluetooth identifier, and Android re-advertises from a new address on
every link change, so the advertisement soon shares no identifier with any
link the iPhone holds. The digest is stable across
restarts and unsalted, so any device in radio range that sends a scan
request (A1) can follow the phone across Bluetooth address rotation, and
anyone who knows the address can recognise it: every contact and group
member, and every relay operator that has carried its traffic. Signal strength itself carries no proof of who transmitted
it: a device that advertises another peer's digest, or answers on a link's
address, has its readings attributed to that peer, which moves the peer's
`peer_rssi` and, while that application takes live readings, the link
quality the relay ranks neighbours by.

**Why it stands:** the address is already served to anyone who connects,
in the `DEVICE_ID` characteristic, and is stable and linkable like the app
tag beside it ([R15](#r15-the-bluetooth-le-app-tag-is-unsigned-and-readable)).
The digest makes that passive, which is the cost, and why an application
opts in: one that builds no proximity feature never pays it. Two
alternatives were weighed. A digest rotating on a schedule would close
tracking by strangers but not recognition by anyone who knows the address,
and means re-advertising on a schedule every scanner shares, against an
advertising duty cycle tuned for discovery. A random token per transport
start, handed to each linked peer over the link, would close recognition
and tracking across restarts, leaving only tracking within one run. It is
the better design and the upgrade path, and it was deferred, not rejected,
because it changes what every bridge says on a link: the only signed field
the link carries today is the identity assertion's `signed_data`, whose
content the bridges define and the verifier does not return, so a token
needs a new field there (and in the browser engine and the leaf, which
share the codec) or a new control frame. A token would be advertised at 9
to 18 bytes, which current scanners ignore: 8 is read as this digest and
19 or more as mesh metadata
([BLE framing](../spec/ble-framing.md#the-node-hash-in-the-scan-response)).

**What bounds it:** a reading is attributed only to a peer that already
proved its address on a link, so a forged digest never introduces anyone.
What it can do is move that peer's place in relay ranking, which chooses
the neighbours a frame fans out to when there are more neighbours than
slots: a sustained forged signal can push the peer out of the fan-out or
into it. Readings are smoothed and taken at most four a second per peer,
however many advertisers carry its hash, so moving the ranking takes
seconds of forged signal, not a burst. Ranking
never decides whether a frame is sent at all, the frame still goes to the
other neighbours, and every frame is still authenticated above this
layer. An application must not treat `peer_rssi`
as evidence of who is physically near.

### R30. A nearby room is readable by anyone who can guess the network's address

A browser's nearby room is a Nostr topic and key derived from the
application id and the network's public address
([web bridge W13](../bridges/web.md#w13-a-nearby-room-is-derived-from-the-networks-address),
[ADR 0034](../adr/0034-browsers-find-each-other-through-their-network-address.md)).
An address is not a secret: anyone can derive every room for an application
and read who is present in each, by key and label, and can offer a
connection to any of them. Everyone behind the same address is in the same
room, which on a carrier-grade NAT, a hotel or a campus is many strangers.
The relays the application names see the topic, the times and sizes of the
events, and the network address of every client.

**Why it stands:** the address is the one thing two browsers on a network
share without a person carrying something between them, and no browser
exposes local discovery.

**What bounds it:** a presence carries a key used for this room only and the
label its sender chose, and nothing that identifies the device; it is signed
by the key it names, so nobody lists a key they do not hold or relabels one
that is there. Every connection code, and the joiner's label with it, is
sealed with NIP-44 to one presence key, so a holder of the room key reads no
code, learns no local address (R27), and cannot put another label on a real
joiner's offer. A host answers only offers its application admits, and the
binding refuses a room without an `admit` decision; an application should
show the label and ask. A link that forms proves nothing by itself: the
engine's preamble names the device, and MLS admits it to nothing until it is
invited.

**What it does not bound:** how often strangers ask. Anyone can mint presence
keys and sessions, so the binding bounds what it holds and not who asks: at
most sixteen offers wait on the application at once, a seventeenth is
dropped and reported as `full`, each session is asked about once, and a
refused one never takes a waiting one's place. Sixteen questions a stranger
keeps coming can still crowd out a real joiner until the person answers
them, and a list of sixty-four keys a stranger keeps announcing can push a
real device off the list between its announcements. The application's own
policy (who it asks about, how fast it lets questions come) is the limit
here, not a count in the SDK.

### R31. A Bluetooth chooser names nearby devices, and a granted device stays granted

A page that opens the Web Bluetooth chooser shows its person the name every
nearby SDK peripheral advertises. The device the person picks is granted to
the origin, and Chromium remembers the grant: the origin can reconnect to
that device later without asking (`getDevices`), for as long as the grant
stands
([web bridge W14](../bridges/web.md#w14-bluetooth-is-a-central-the-person-points-at-a-device)).

**Why it stands:** the chooser is the browser's, and it is the only way a
page reaches Bluetooth at all; the grant is what lets a page reconnect
without a click every time.

**What bounds it:** the chooser is filtered to the SDK's service, and a page
learns nothing about a device until its person picks it. A link carries
bytes only: the engine announces a peer under the address its identity
proves, never the advertised name, and MLS admits it to nothing until it is
invited. The person can revoke a grant in the browser's site settings.

### R32. A subscription tells its provider who is watching, and carriers when

A subscription ([ADR 0035](../adr/0035-a-service-can-be-subscribed-to.md))
is sealed end to end: every frame travels inside the 1:1 MLS session and has
no plaintext form, so R9's fallback does not reach it. What remains:

- **The provider learns who subscribed to what, and how often they renew.**
  It must, to send to them. Subscribers do not learn about each other: each is
  sent its own sealed copy.
- **A carrier learns that two devices exchange frames on a rhythm.** An
  update's frame is opaque, but one every 50 milliseconds from B to A says A
  watches something live on B. Nothing pads or shapes the traffic.
- **Revocation is a promise.** `end_service_subscription` stops the updates;
  the subscriber keeps its session with the provider. A change of policy
  (dropping a peer from `allow_peers`, or removing it from a group in
  `allow_groups`) reaches a subscription already held at its next renewal, at
  most half a lease later, because every renewal goes through the policy.
  Were renewals exempt, a refused peer that keeps renewing would be streamed
  to forever. Either way the peer is cut off by the provider's word, not by
  cryptography: it still holds its session. Blocking a peer is immediate,
  not at a renewal: every subscription with it ends on both sides, and no
  subscription frame is sent to a blocked peer.
- **A `latest` value that left before it was superseded can still arrive**,
  from a relay mailbox or a custodian. The consumer drops anything not newer
  than what it holds for the key, so a late value is never surfaced as
  current; it still costs the frame.
- **`renewal: true` is asserted by the subscriber.** After a restart the
  provider holds nothing to check a renewal against, so the flag on
  `service_subscribe_received` means only that the frame carried `resume`,
  which any peer with a session can include. An application that admits on
  it admits anyone who claims to be returning. It is for wording a prompt;
  a subscriber to be admitted without asking belongs in `allow_peers`.
- **Under `accept_all`, the first to arrive fill the caps.** Refusing rather
  than evicting protects the subscribers a provider already holds. It does
  not protect the ones that come after a flood: 256 fresh identities that
  subscribe first hold every slot until their leases lapse, and they renew.
  A provider that must stay reachable to particular peers uses `rules`.

**What bounds it:** a provider holds at most 256 subscriptions and 16 from
one peer, counting those awaiting the application, and refuses rather than
evicts at either cap, so a flood of fresh identities cannot push out the
subscribers it already has. The default admission policy asks the
application about every subscriber.

### R33. A resend stamp can replay a captured frame across the mesh

Forwarders suppress a frame per message id and resend generation, and the
generation (`__resend`, [reserved metadata keys](../spec/wire-format.md#reserved-metadata-keys))
is unsigned, like the hop fields. Anyone who has captured a frame can send it
again with a new stamp, and forwarders that carried it carry it again.

**Impact:** a frame of the attacker's own gains nothing a fresh id would not
give it. A captured real frame does: it reaches its recipient, which delivers
nothing (the id is a duplicate) but answers the new generation, and the answer
is a flood of its own back to the frame's sender. The replayer learns from
anywhere in the mesh that the recipient is live, and spends airtime on both
floods. Before generations, forwarders suppressed such a replay for the
retention window.

**Bound:** a forwarder reads any stamp above 3 as 3 and ignores a malformed one,
so one captured id costs at most three more request floods per ten-minute window,
and about as many answer floods (an answer is withheld for five seconds, not for
the whole generation, so copies of one generation spread further apart than that
each earn one), and all of them spend the same per-neighbor and
per-device budgets as any other frame (an answer is a receipt, so its
per-neighbor share is the receipts' allowance and then the ordinary one). A
sender blocked by the recipient gets no answer. A forged copy earns its
claimed sender an answer but cannot use up the
answer another sender is owed, because answers are tracked per sender. The bound is on what crosses the mesh: a device beside the recipient can
send it hop-zero copies, which are answered every time, as they were before
generations.

**The reverse:** a stamp on a copy with a low hop budget is recorded by the
forwarders near it, so an attacker can spend a sender's real generations there
and defeat its recovery around them. That is no worse than poisoning the plain
id, which has always been possible.

**Why it stands:** signing the stamp would need every forwarder to verify a
signature it cannot otherwise check, on a field whose only effect is bounded
this way. Without generations a frame or receipt lost past the first forwarder
stayed lost for the whole window, which is the larger cost.

### R34. A fast-link network is visible in range, and its offer trusts the session

While a fast link is up ([ADR 0038](../adr/0038-a-fast-link-is-offered-inside-the-session.md)),
its host broadcasts a Wi-Fi Direct group. Anyone in radio range (A1) sees that a
group exists, its name, its channel, and when it comes and goes, and can
correlate it with the Bluetooth LE advertisement of the device beside it. The
name is random and derives from nothing, so it says no more than that a
Wi-Fi Direct group is up.

**Who can join:** unlike the formation group of
[R22](#r22-an-android-wi-fi-direct-group-admits-anyone-who-knows-the-application-id),
the passphrase is 128 random bits, fresh for each link, and leaves the host
only sealed in its confirmed session with the invitee. A device in range cannot
compute it, and a WPA2 handshake it captures does not give it up to an offline
guess at that length. Wi-Fi Direct also lets a nearby device ask the owner to
admit it by push button or PIN, which Android puts to the owner's user as a
system invitation; a user who accepts one admits that device to the network,
and nothing more.

**What being on the network gives:** a stream, opened like any other, that must
prove an address with the preamble. The host refuses any proved address but
the invitee's on that network, and a replayed preamble
([R16](#r16-the-identity-assertion-is-static-and-replayable-on-every-carrier))
labels a stream with the invitee's address that its holder cannot use.

**What the offer trusts:** the session. The invitee learns the passphrase and
the host's address and can hand them on, and a peer that shares a session can
already send anything. A hostile session peer can offer a network it controls
and so take the joiner off its own Wi-Fi, after the system prompt on iOS. The
offered address must be a private or link-local IP literal, the joiner's dial
stays on the group (an iPhone dials only once its Wi-Fi path's gateway is
the offered address, the group's owner, since a join can finish with no error
while the phone stays on its own Wi-Fi; an offer whose address is already
the gateway of the network the iPhone is on, the user's own router, ends
`invalid` before the prompt and is never dialled;
the offered name must be a Wi-Fi Direct group's, and an
offer naming the network the iPhone is already on, which iOS reports as
already joined, ends `invalid` and is never dialled; an Android, which keeps its own Wi-Fi, dials the group
owner's address and not the offer's), and the
stream must prove the offerer's own
address, so a link that proves nothing ends when its offer expires, at most
300 s later. It can also put the iOS join prompt in front of a user who did
not ask: an offer needs no request, unless the application set
`wifiDirect.fastLink` to `requestedOnly`, which answers every offer it did not
ask for `declined` and never shows it. Under the default, once the user declines, that peer's
offers are refused for ten minutes, and so they are once two offers in a row
it made unasked ended having carried nothing (a prompt ignored until the
offer expired, a host that never proved a stream, or a link that came up and
idled out). A second offer while one
is on screen is refused too, so the most it gets is two prompts per ten
minutes per session. An
Android joiner shows no prompt at all: Wi-Fi Direct joins a group by name and
passphrase silently, so a session peer can move an Android device onto its
group whenever it is in range, bounded by the same lifetime and by the
stream's proof. While a joiner is on the host's network the host is its access
point, and sees whatever else the joiner's device sends there, as any access
point does: name lookups and connection attempts of other applications, with
no route onward.

**Availability:** anyone who can drop Bluetooth frames between the two can stop
a link from forming, which is no more than they could already do to the
messages themselves. The traffic stays on Bluetooth. A session peer can make
an Android host bring up a group by asking, and holds the device's one group
(and so its own group formation) while it lasts: at most two links that carry
nothing, each an offer lifetime and, if joined, the idle limit after it
(about six minutes in all), before the host stops answering that peer's
requests for ten minutes. A link that came up counts toward this unless it
carried a body of 16 KiB or a transfer, so joining and idling does not reset
it. A peer that does use each link, sending that much over it every time,
can ask again and again: the device then serves links a session peer is
really using, each ended by the idle limit a minute after the last of it, and
the user's own way out is to block that peer or set `wifiDirect.fastLink` to
`requestedOnly`.

**Why it stands:** a network that does not broadcast its existence cannot be
joined by an iPhone that was handed its name, and the session is the only
channel the two devices share. Both sides of the residual are the price of a
link the user asked for and can see.

### R35. A dial code admits whoever holds it to an open listener

While a WebRTC Direct listener is open
([ADR 0039](../adr/0039-a-browser-dials-a-native-device-from-a-code.md)),
the device shows a code that names its private network address, a UDP port,
its certificate's hash, its ICE username and password, and its address.
Whoever sees the code (over a shoulder, in a photo, on a shared screen, in a
browser's history) learns that address, and from the same network can dial
the listener for as long as it stays open.

**What a dial gets:** a stream that must prove an address with the preamble,
which is what any device on the network already gets from the TCP
peer-stream listener, open to the whole LAN since ADR 0027 and 0028. A
replayed preamble
([R16](#r16-the-identity-assertion-is-static-and-replayable-on-every-carrier))
labels a stream with an address its holder cannot use. The ICE password is
not an admission control for people. It decides which datagrams make the
listener keep state: without it, a datagram costs one integrity check, gets
no reply, and allocates nothing, so the listener is neither a memory sink nor
a reflector for the rest of the network. A device on the path that saw one
of a page's checks, without the code, can only send it again, since the
transaction id is under its integrity. From another source the listener
drops it, so a replay cannot add a candidate to the page's dial or move its
send path to an address of the sender's choosing; from the page's own source
it is answered as a retransmit but never counts as consent, so replays
cannot keep a gone page's stream alive.

**A swapped code:** someone who can replace the code a person scans or
opens can send the page to a listener of their own. The claim is in the
same code, so they replace it too. The page is then linked to the
attacker's address, never the device's, and MLS admits that address to
nothing it was not invited to. As with the WebRTC codes
([R27](#r27-a-webrtc-connection-code-is-unauthenticated-and-names-local-addresses)),
an application should show the address the page linked to. A code cannot
send a page off its network: the page refuses a host that is not a
private or link-local IP literal.

**The link itself:** the page checks the listener's certificate against the
code, so a device on the path that does not hold the code cannot read or
change the channel. Nothing relies on that, since link encryption forms no
part of the trust argument
([stream framing](../spec/stream-framing.md#invariants)). The listener does
not check the page's certificate. It has nothing to compare it with, and
the page's identity is what its preamble proves.

**Availability:** a holder of the code can occupy the listener's four pending
dials, each for at most 10 s, and its proved streams count against the
slot's caps (sixteen streams, twelve inbound, four from one remote address).
Because a listener keeps the newer of two dialled streams for one address,
a holder of the code who also holds a copy of a page's preamble can replace
that page's live stream with one it cannot use, again and again. The page
redials, and the cost is the link, never its content.

**Why it stands:** the code is the only channel a page and a device that
have never met share, and anything a person can scan can be photographed.
The bound is time: the certificate, password and port are fresh each time
the application opens the listener, and closing it ends every stream and
every use of the code. An application should open the listener when a
person asks to link a page and close it once that page is linked. A page
should remove the code from its address bar once it has read it.

### R36. A real-time link trusts the session, and its timing is visible

A real-time link ([ADR 0040](../adr/0040-a-real-time-link-keeps-nothing.md))
accepts exactly the certificate the peer described inside the confirmed 1:1
session, so it opens to nobody the session does not already reach.

**What an observer on the network sees:** that two addresses have a link, and
the size and time of each packet. Content is encrypted. Timing is not hidden,
and for key presses sent as they happen, timing is known to leak something
about what is typed. An application that forwards typing should say so.

**What a session peer can do:** make this device send connection checks to a
private address and port of its choosing, for at most 10 seconds and only if
the application accepts the link. The address cannot be public. It can also
offer links nobody asked for. A device holds one waiting offer for each peer,
for 30 seconds, and opens no socket until the application accepts. Link ids are
chosen by peers, so every frame is matched to its authenticated sender as well
as its id. A frame over its size limit is dropped, so a peer cannot make this
device hold more than 63 messages of 1,024 bytes ahead of a gap.

**What a device on the same network can do:** end a link that is still
opening, by sending one DTLS alert from the peer's address. Nothing is
authenticated before the handshake ends, and str0m takes any DTLS record
from a candidate address. It cannot open a link or read one, and an open
link ignores it. The application can offer the link again. Blocking traffic
for 3 seconds ends an open link too, as it would end any connection. One
that can delay packets, as a router under its control can, makes both ends
send a thousand or more small packets a second for as long as it lasts: past
about 300 ms each way with nothing lost, and past about 50 ms each way when
it also drops one packet in twenty. Frames expire before their
acknowledgement returns, and the SCTP crate answers each late acknowledgement
with another FORWARD TSN (ADR 0040). That costs battery and airtime, not secrecy, and ends
with the link. It cannot keep a link open once the peer has gone: only an encrypted frame
counts as hearing from the peer, and DTLS refuses one that is forged or
replayed.

**Forward secrecy:** each link has its own certificate and key exchange, and
nothing about it is stored. Removing or blocking a peer does not reach into a
link that is already open, so whoever holds the link must close it then.

**Why it stands:** hiding the timing means delaying or padding traffic whose
whole purpose is to be on time.

### R37. A device link code admits whoever presents it first

A device link code
([ADR 0042](../adr/0042-a-personal-space-links-one-users-devices.md),
[Device linking](../spec/device-linking.md)) names the issuing device's
address, when the code expires, and a 16-byte secret. Whoever sees it (over a
shoulder, in a photo of a QR code, in a clipboard history or a screen share)
and can reach the issuer before the intended device does is admitted to the
user's personal space as one of the user's own devices, with every document
in it and the power to link and unlink devices.

**What the code does not give away:** the secret never travels after the
code is shown. The joining device sends a MAC keyed by it and bound to both
addresses, inside a connection request signed by its own identity key. A
device on the path that sees the request learns a proof that admits only the
device that made it, only at the issuer it was made for, and only while the
code is unspent, which the request it saw spends. 128 bits of secret are past
any online guess, since each guess is one signed frame the issuer has to
receive and refuse, and past any offline search of a captured proof. The
Welcome names the attempt by a hash of the secret, which says nothing about
it.

**What bounds it:** a code works once, until its expiry (600 seconds by
default, at most an hour), and only while the issuing process runs: codes are
never persisted, so a restart revokes them all. A device holds at most 8 live
codes. Nobody is admitted on a wrong, expired or spent code, and a refusal
tells the asker only that it was refused, so a code cannot be probed from
the asking side. A joining device refuses a code claiming to live more than
two hours, so a crafted code cannot hold it waiting for a Welcome from the
crafter's device indefinitely. A device the issuer admitted that proves a live
code on a later signed request has its member replaced, which touches no
other device: the proof and the timestamp are bound to its own signed
address. A device admitted by another device is never replaced, since a
request queued before it was linked would otherwise evict it. A joining device joins a personal-space Welcome only when it
is waiting on exactly that attempt from exactly that device, so a stranger
cannot pull a device into the stranger's space by inviting it.

**What a linked device can do to the others**
([ADR 0043](../adr/0043-a-personal-space-shares-what-the-engine-knows.md)):
besides reading and writing every document, it can unblock a person on
every device of the user (the block list is shared), block up to the block
limit (10,000 addresses) on every device, name itself like another device,
and rename another device until that device hears of it and writes its own
name back. Names it writes are held to the rule a device's own name is (64
bytes, no control or bidirectional formatting characters) before any device
shows them. It cannot make a stranger one of the user's devices: who is
linked is read from the MLS roster, never from a document, and a block on a
linked device is never shared. Own devices exchange key packages with
automatic exchange off, and a fast link one starts is taken without
`accept_unrequested`, so a stolen device that is still linked can open a
session and bring up Wi-Fi with the others. Unlinking it ends all of this.

**Seeing it happen:** every device in the space emits `device_linked` for each
device added, and `list_linked_devices` names them all. An application
should show the user both, and should show the issuing device's address
beside a code it is about to consume, since a swapped code names the
swapper's device and links the user's new device into the swapper's space.

**Availability:** a peer that sends link requests costs the issuer one HMAC
per remembered code per request (at most 32, spent and expired codes
included), at most one refusal event per 5 seconds, and at most one answer
per signed request it sends, so answering costs it what it costs the issuer;
beyond 64 asking devices at once, refusals are silent. Any linked
device can remove any other, so a stolen, unlocked device can remove the
user's other devices from the space. They keep the documents they already
hold, and the user starts a new space from one of them. It cannot demote
them instead: a role change in the personal space is refused and ignored on
receipt, so while they remain in the space any of them can unlink it.

**Why it stands:** the code is the only channel two of a user's devices that
have never exchanged anything share, and anything a person can scan can be
photographed. An application should issue a code only when the user asks to
add a device, with the shortest lifetime the user can work with, and never
log it.

### R38. An identity export is the identity

`export_identity`
([ADR 0044](../adr/0044-an-identity-moves-it-is-never-copied.md)) seals a
device's identity key under a 32-byte wrapping key the application supplies,
so a person can keep their address on a new phone. Whoever holds the blob and
its wrapping key is that user: they can import the identity on a device of
their own, answer as the address, and be re-keyed into each 1:1 session by
contacts who believe they are talking to a restored phone. An address cannot
be rotated, so this does not expire and cannot be revoked.

**What the blob does not give away:** nothing without the wrapping key. It is
XChaCha20-Poly1305 with a random nonce and an authenticated header, the
sealing key is derived from the wrapping key under a label of its own, and
two exports of one identity share no bytes past the header. It holds no
session, group or message state, so it decrypts no past traffic: a thief
with blob and key reads only what is sent after they take the address over.

**What bounds it:** the strength of the wrapping key, entirely. The SDK does
not stretch it, so a key made from a short passphrase without a password KDF
falls to an offline search of the blob. Where the blob is kept decides who
can try: a blob in a cloud backup is available to the backup provider and to
anyone who compromises the account. An import never replaces an identity
that a store already holds, so a blob cannot be used to swap the key under a
running install. The engine scrubs the copy of the wrapping key it works
from. It cannot scrub the caller's copy, nor the base64 string that carries
the key across the React Native and Flutter bridges, so a reader of the
application's memory during a move may find it there.

**Seeing it happen:** not yet. A second device answering as an address tears
down sessions the first builds, which a user experiences as unreliable
delivery, not as an alert. A signal for "this address is active on another
device" is not built.

**Why it stands:** the alternative was that a replaced phone is a new person
to every contact, which pushes applications to keep the key somewhere
themselves, in the clear, with a scheme of their own. Sealing it in the SDK
under a caller-held key is the narrower risk. An application should prefer a
random wrapping key carried over a channel it already trusts (a
device-to-device transfer, a platform keychain that syncs) to anything a
person types, keep the blob no longer than the move takes, and erase the old
device once the new one has started.

### R39. A carrier can strip a message's expiry

The expiry a sender gives a message (`__expires`,
[reserved metadata keys](../spec/wire-format.md#reserved-metadata-keys)) is
cleartext and unsigned, like the hop fields. Any device that carries the frame
can read it, lower it, raise it or remove it.

**Impact:** lowering it makes the recipient drop the message, which the
carrier could do by dropping the frame. Raising or removing it, and holding
the frame, makes the recipient show and acknowledge a message after the time
its sender chose, while the sender has reported it as expired. The content is
still the sender's, sealed and unaltered: what is lost is the promise that it
is not shown late.

**What bounds it:** the sender's half does not depend on the stamp's journey.
Its own device stops sending at the time, whatever a carrier does. The
recipient shows a message at most once, because its identifier is remembered
when it is shown. A recipient on a build without the key behaves the same way
with no attacker present.

**Why it stands:** a stamp only the recipient could read would hide the time
and resist a rewrite, but no carrier could then drop an expired frame. An
application whose safety depends on a message not being acted on late MUST put
the time in the content, which is sealed, and check it there.

### R40. A hidden device stops advertising; it is not anonymous

**Invariant.** While an application has set Bluetooth visibility to `hidden`,
the device does not advertise. Every path that starts advertising on either
mobile platform passes one check, so a link change, an adapter recovery or a
rebuilt Bluetooth manager cannot put a hidden device back on air.

What that buys: a device in radio range that has never linked to this one
cannot discover it and cannot open a link to it, and the scan-response
exposure of R29 does not arise.

What it does not buy, and an application must not promise its user:

- **The peers it dials learn its address.** A hidden device still scans and
  dials every mesh device it finds, and the handshake names it. Hidden means
  "cannot be found", not "cannot be identified by those it contacts".
  Limiting the handshake to a chosen list of peers is not built.
- **Its GATT service stays published.** A device that already holds this
  device's current Bluetooth address (an existing link, or a scan taken
  before it hid) can still connect to it until the platform rotates the
  address. Existing links are not dropped.
- **Its radio is still observable.** Scan requests and outgoing connections
  are visible to a sniffer in range, under an address the platform rotates.
- **Relayed frames still name it.** R20 is unchanged: the outer frame of a
  message this device sends carries its address to every device that
  forwards or holds it, however it was discovered.
- **Other transports are unaffected.** Presence on a relay, Wi-Fi discovery
  and a Nostr subscription each reveal what they revealed before.

Two hidden devices never find each other over Bluetooth, because neither
advertises. The mode is process state on the bridge, not a protocol rule:
a host other than the two mobile bridges advertises as its own code decides.
It outlives a reload of the application's JavaScript, and does not outlive
the process: an application that must come back hidden sets it in the
configuration.

A hidden device cannot be dialled back, so its hello
([BLE framing](../spec/ble-framing.md)) is the only thing that names a link
it opened. A bridge therefore keeps publishing its GATT service and its
signed identity while hidden, and a peer that serves no Hello characteristic
cannot attribute what a hidden device writes to it.

## Network egress

Until 0.26 the Rust crates opened no socket: every byte that left a device
went through a platform bridge the application could see. The telemetry pipe
is the one exception, and its egress is bounded as follows.

- **One endpoint, fixed at build time.** There is no runtime endpoint setting,
  no host callback that could repoint the stream, and no redirect the uploader
  follows. A build for a different ingest says so in its environment, and only
  `https://` is accepted.
- **TLS 1.2 or 1.3 through rustls**, trusting only the ingest's issuers'
  roots, compiled in. Neither the device's trust store nor the rest of the
  Mozilla set is consulted (R14).
- **An HTTP CONNECT proxy, when the environment names one.** The telemetry
  uploader can use an HTTP CONNECT proxy selected through the HTTP client's
  supported environment configuration, read when telemetry is enabled. TLS
  remains between the SDK and the destination server and is validated against
  the pinned ingest roots. Installing an interception
  certificate only in the device trust store does not make that certificate
  trusted by the SDK. Such an interception attempt fails certificate
  validation; queued telemetry remains subject to retry, capacity, and expiry
  limits.
- **What crosses** is the inventory in [docs/telemetry.md](../telemetry.md#what-leaves-the-device):
  typed projections with no identifier field, the engine's own fixed reason
  tokens, and two aggregates computed on the device. Message content,
  addresses, group ids, usernames and message ids have no field to land in;
  the golden fixture pins the bytes.
- **When it crosses** is a bounded set of wakes on one background thread,
  never the caller's, and never while the engine holds a lock.
- **Explicit enablement and shutdown semantics.** The hosted telemetry client
  performs no collection, buffering, persistence, or uploads before explicit
  enablement. `set_telemetry_enabled(false)` stops new collection while
  previously queued records continue to drain. `disable_telemetry()` stops new
  collection and initiates a final flush, waiting up to three seconds for
  shutdown. An in-flight request may complete afterward. Remaining persisted
  batches are retained for a later enablement, subject to queue limits and
  expiry, except after the ingest answers `telemetry_disabled` (the
  application's toggle is off in the developer portal). That discards the
  queue and whatever is collected until the next enablement, so a toggled-off
  stretch is never uploaded later.

The key that authenticates the stream is R13.

Enabling the pipe also installs the only writer the Rust core has to the
platform log. That is a local disclosure rather than an egress one, and it is
bounded the same way: only records under the pipe's own `tracing` target are
passed through, so the engine's internal logging, which names groups, senders
and peers, never reaches logcat or the unified log whatever its level. A
device log is readable by anything on the device that can run `logcat`, which
is why the filter is on the target and not on a level. See
[the debug tap](../telemetry.md#the-debug-tap).

The browser binding, worker and page together, opens connections only where
the application says: WebSockets to the Nostr relays it names for the Nostr
transport (`nostr: { relays }`, W12), for `NostrSignaller` (R28) and for
`NearbyRoom` (R30); a query to the STUN server it names for `NearbyRoom`,
which learns the network's public address; and ICE traffic to the STUN or
TURN servers it names for `WebRtcCarrier` (R27), and UDP traffic to the one
listener a dial code names, on the local network (R35). Web Bluetooth (R31)
opens no network connection. With none of these, a browser node opens nothing
beyond its own origin and the devices it links to.

The bound is on the core, not on the whole SDK. The React Native bridge
sources log through `android.util.Log` and `print` on their own account, and
some of those lines name a profile or a peer address. That is pre-existing
behaviour outside this filter, and it is the reason a device log is not
treated as a trust boundary anywhere in this model.

## The telemetry producer rule

Telemetry ships some string fields verbatim by design. The scrubber hashes
identifiers it knows about, but it cannot know that a free-text field contains
one.

The burden therefore sits entirely on producers, and the rule is absolute:

> **An event field never carries text chosen by a remote party, nor a rendered
> error that interpolates one.**

Not shortened, not sanitized in place. **Classified**, to a fixed local
vocabulary, with the remote wording kept bounded in a device log if it is worth
keeping at all.

Two habits follow, and both are structural rather than advisory:

1. **Return a static string type from the classifier**, so interpolating wire
   input is unrepresentable rather than merely discouraged. Push that type all
   the way into the event constructor, so a producer cannot hand it a rendering.
2. **Make the classifier's match exhaustive in the crate that defines the error
   type.** A newly added variant then fails to compile *there*, forcing the
   privacy decision to be made where variants are written.

**Never add a catch-all arm to a classifier that matches on an enum.** A
catch-all restores the per-site opt-in that the exhaustive match replaced, and
the leaks this rule exists to stop were all per-site omissions.

A classifier over an open wire **string** is the one exception, because the
input set is unbounded and a final arm is unavoidable. It conforms on one
condition: **the fallback returns a fixed token and never the input.** A
fallback that echoes what it did not recognize is this leak wearing a default's
clothing. See
[ADR 0013](../adr/0013-exhaustive-privacy-classifier.md).

When the dropped prose carried real structure, add it back as a **typed field**
the scrubber can hash, not as prose.

### Why this became a rule rather than a set of fixes

The first fix scoped the substitution to the identity refusals, on the premise
that every other join failure was a fault rather than an accusation and named
nobody. That premise was false. Sibling arms at the same sites rendered a
session slot, which is two addresses, one of them possibly a third party's, plus
a sender-chosen string bounded by neither charset validation nor a length cap.

A wider audit then found the same class in relay-answer-fed error reasons, in
control-gate warnings, and in transport send-failure text. The rule generalized
because the exceptions kept turning out not to be exceptions.

## Non-goals

- **Anonymity.** Sender and recipient addresses are visible on every mesh frame.
  The protocol protects content, not the fact of communication.
- **Traffic analysis resistance.** No padding, no cover traffic, no timing
  defence.
- **Defending an application against itself.** See A5.
- **Surviving device compromise.** See A6.
- **Byzantine group consensus.** Membership is MLS's, applied by every member.
  The protocol reports unauthorized changes; it does not achieve agreement on
  who may make them.
