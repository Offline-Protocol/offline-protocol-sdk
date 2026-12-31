# Control messages

## The prefix convention

Protocol-internal messages are ordinary messages whose `content` begins with a
reserved prefix. The prefix names the frame type; the rest of `content` is the
frame body, usually JSON.

**Where base64 appears in a frame body.** It carries MLS bytes, and within the
body only in these places (message metadata is separate; see the reserved keys
in [Message model and wire format](wire-format.md#reserved-metadata-keys)):

| Carrier | Shape |
|---------|-------|
| `__MLS_ENC__` body | base64 of the compact binary envelope, **only** when the compact envelope is negotiated for that recipient; the JSON floor carries `ciphertext` as a JSON byte array instead |
| `__GRP_MLS_MSG__` body | JSON payload whose `ciphertext` field is base64 |
| `__GRP_MLS_COMMIT__` body | JSON payload whose `ciphertext` field is base64 |
| `__GRP_RELAY_BCAST__` body | JSON payload whose `ciphertext` field is base64 |
| `__GRP_MLS_WELCOME__` body | JSON payload whose `welcome_data` field is base64 |
| `__GROUP_MSG__` body | base64 of the MLS ciphertext directly, with no JSON wrapper; a decode failure is treated as legacy plaintext, which is then refused for any group the receiver secures with MLS |
| `__DATA_V1__` body | JSON payload whose `blob` field is base64, on the frame kinds that carry document bytes |

Two consequences are worth stating, because both have been read the wrong way:

- The 1:1 `__MLS_WELCOME__` body is **not** base64. It is a JSON
  `WelcomeMessage` whose MLS bytes are a JSON byte array.
- `__MLS_ENC__` is the only prefix whose body shape depends on negotiation.
  Receivers sniff the byte after the prefix (`{` means the JSON floor), so no
  per-message signalling is needed.

A frame body outside this table is not base64.

This is a deliberately low-tech multiplexing scheme. It costs prefix bytes on
every control frame, and it buys the ability to carry control traffic over any
transport that can carry a message, with no separate channel, no separate
framing, and no separate delivery machinery.

## Reserved prefix registry

Every prefix in this table is reserved. An implementation MUST reject an
application `send` whose content begins with any of them, on every public send
surface. Without that check, application text is a control-frame injection
vector.

### Session establishment

| Prefix | Direction | Body |
|--------|-----------|------|
| `__MLS_KEY_PKG__` | peer to peer | Key package payload, JSON |
| `__MLS_WELCOME__` | peer to peer | JSON `WelcomeMessage`; the MLS Welcome bytes are a JSON byte array inside it, not base64 |
| `__MLS_ENC__` | peer to peer | Encrypted envelope, see [Encryption envelopes](encryption-envelopes.md) |
| `__MLS_CONFIRM_PROBE__` | peer to peer | Session confirmation probe: a [session corroboration](#session-corroboration), or empty from an older peer |
| `__MLS_CONFIRM_ACK__` | peer to peer | Session confirmation acknowledgement, with the same body |

### Session corroboration

**A plaintext probe or acknowledgement confirms a session only if it shows
the sender holds the same group.** A peer holding a group of its own for the
same slot sits at the same epoch, because a 1:1 session never commits after it
is created, so its frames pass MLS framing and fail as an ordinary decryption
failure, which nothing re-keys on. A probe that said only "I hold a session"
confirmed such a pair, and that is how a split session formed.

The body is JSON, `{"epoch": E, "nonce": [...], "tag": [...]}`:

| Field | Meaning |
|-------|---------|
| `epoch` | The sender's MLS epoch for the session |
| `nonce` | 16 bytes, as a JSON byte array. In a probe, the prober's challenge: one per peer and session, repeated by every probe until it is answered; in an acknowledgement, the nonce of the probe it answers |
| `tag` | 16 bytes: `MLS-Exporter("offline-protocol session corroboration v1", nonce, 16)` over the session's current epoch |

A receiver holding a session computes the exporter over the same nonce and:

- **MUST** treat a matching epoch and tag as group-aware proof, as it would a
  successful decrypt. That includes the both-create owner, which no plaintext
  frame could confirm before.
- **MUST NOT** confirm on a matching epoch with a different tag. That is a
  split, but only an acknowledgement answering a challenge the receiver
  issued under the session it holds now is evidence of a split *now*. A
  probe, or an answer to an older challenge, may be sealed before a heal and
  delivered late, retried from an outbox, or replayed.
  - On such an acknowledgement, the side whose address is greater (the side
    that adopts in the both-create tiebreak) **MUST** end the split by giving
    up its own group: a key package with `no_session` set, then dropping the
    group. The peer answers it as below, usually by resending the Welcome it
    built, which the greater side joins. A `session_reset` there would make
    the peer rebuild on the same unconsumed package, and a Welcome of the
    peer's that was only delayed would then split the pair again.
  - On a probe or any other acknowledgement it **MUST NOT** tear anything
    down. The greater side **SHOULD** issue a challenge of its own instead.
  - The lesser side does nothing; its answer to the greater side's challenge
    is how the greater side learns.
- **MUST NOT** act on a different epoch, which the epoch-desync path owns, or
  on a tag it cannot compute.
- **MUST** read an empty or unparseable body as an older peer and apply the
  plaintext rules it always had.

Every probe is answered with the receiver's tag over the probe's nonce. A leaf
answers with an empty body and is held to the plaintext rules. An
implementation that holds a session but cannot compute its tag (a store read or
export that failed) **MUST NOT** send an empty body in its place, neither in a
probe nor in an answer to a probe that carried one: the peer would read it as
an older device and confirm on the plaintext rules. It sends nothing, and the
next probe asks again. The frames are signed, so a mismatch is the peer's own
statement, and a challenge is spent by its first answer, so neither a late
frame nor a recording can drive a teardown. A challenge is repeated rather than
replaced by each probe, because an unconfirmed session is probed every few
seconds and an answer over the mesh or a relay can take longer.

### Prefixes that never appear on the wire

Four prefixes are reserved but travel only **inside** an encrypted envelope. They
are listed in the registry so application content can never impersonate them.

| Prefix | Where it lives | Purpose |
|--------|----------------|---------|
| `__MLS_ENC_CONFIRM__` | Inside an `__MLS_ENC__` envelope | A group-aware decrypt that lets the both-create session owner converge. Consumed on receipt, never surfaced to the application |
| `__RICH_V1__` | Inside the decrypted MLS plaintext | The sealed rich payload body |
| `__DATA_V1__` | Inside the decrypted MLS plaintext | Replicated-document sync frames, negotiated as `data_versions`. See [Document sync frames](#document-sync-frames) |
| `__FAST_LINK__` | Inside the decrypted plaintext of a 1:1 session only | A request for, offer of, or close of a Wi-Fi network for the pair, negotiated as `link_versions`. See [Fast link frames](#fast-link-frames) |
| `__REALTIME__` | Inside the decrypted plaintext of a 1:1 session only | An offer, an answer or the close of a real-time link, negotiated as `link_versions`. See [Real-time link frames](#real-time-link-frames) |

### Connection lifecycle

| Prefix | Meaning |
|--------|---------|
| `__CONN_REQ__` | Connection request. With the optional `device_link` field it is a request to join the recipient's personal space ([Device linking](device-linking.md#the-request)), and is never surfaced as a connection request. The optional `metadata` field (a string of at most 1024 UTF-8 bytes) is the sending application's and is handed to the receiving application untouched: an implementation MUST NOT interpret it, and one that predates it ignores the key and surfaces the request without it |
| `__CONN_ACC__` | Connection accepted |
| `__CONN_REJ__` | Connection rejected. With an optional JSON payload `{"device_link": "<refusal tag>"}` it refuses one device link request and is never surfaced as `connection_rejected` ([Device linking](device-linking.md#judging-a-request)) |
| `__CONN_CAN__` | Connection cancelled |

### Group frames originated by peers

| Prefix | Meaning |
|--------|---------|
| `__GRP_MLS_MSG__` | MLS-encrypted group application message |
| `__GRP_MLS_WELCOME__` | Group invite carrying an MLS Welcome |
| `__GRP_MLS_COMMIT__` | Membership change commit |
| `__GRP_MLS_LEAVE__` | Leave notification |
| `__GRP_ROLE_CHG__` | Role change notification |
| `__GRP_RENAME__` | Group rename notification |

### Group frames originated by the relay

| Prefix | Meaning |
|--------|---------|
| `__GROUP_CREATED__` | Group registration confirmed |
| `__GROUP_MSG__` | Relay group fan-out |
| `__GROUP_MEMBER_ADDED__` | Relay-side membership add |
| `__GROUP_MEMBER_REMOVED__` | Relay-side membership remove |
| `__GROUP_INFO__` | Group metadata answer |
| `__USER_GROUPS__` | The user's group list |
| `__GROUP_ERROR__` | Relay-side error report |

### Relay hint frames

| Prefix | Meaning |
|--------|---------|
| `__GRP_RELAY_REG__` | Register the group roster with the relay |
| `__GRP_RELAY_BCAST__` | Ask the relay to fan a group message out |

These two are **self-addressed** frames that the local bridge intercepts and
replaces with relay-native frames. They never reach a peer. Their handling has
two mandatory properties, and both are load-bearing:

1. They MUST be sent with acknowledgement disabled. Because the frame is
   replaced rather than transmitted, no acknowledgement can ever come back. On
   the ordinary acknowledgement ladder an unacknowledgeable frame is
   retransmitted for the full retry budget, each resend costing another full
   relay fan-out, ending in a delivery failure for an identifier the
   application never saw plus a transport-selector penalty for a transport that
   did nothing wrong.
2. They MUST be pinned to the internet transport rather than routed by the
   transport selector. The selector demotes the internet transport by design,
   and some mesh transports swallow a self-addressed frame: Reticulum enqueues
   it unconditionally and reports success. Bluetooth LE and Wi-Fi Direct (the
   peer stream) fail closed, because self is never a connected or proved
   peer, but a synchronous refusal is a fallback trigger, so the frame
   reaches another carrier anyway. The caller then believes the broadcast
   succeeded and skips its per-member fallback, delivering to nobody. One such
   transport is enough to lose the frame, which is why the rule is a pin rather
   than a preference.

Retry policy for these frames lives at the application layer instead, with
explicit trackers and bounded attempts.

### Presence and indicators

| Prefix | Meaning |
|--------|---------|
| `__PRESENCE__` | Presence update |
| `__TYPING__` | Typing indicator |
| `__READ_RECEIPT__` | Read receipt |

### Service discovery

Service messages use their own prefix family: `__SVC_DISC_Q__`,
`__SVC_DISC_R__`, `__SVC_REQ__`, `__SVC_RESP__`, the four subscription frames
`__SVC_SUB__`, `__SVC_SUB_R__`, `__SVC_UPD__` and `__SVC_UNSUB__` (below),
plus the generic service message prefix `__SVC_`. They are reserved on the
same terms.

`__SVC_` is a prefix of the other four rather than a sibling of them, which is
deliberate and is the one entry in this registry that MUST NOT be read as a
frame type. It reserves the whole family, so a service frame added later is
refused as application content before it is specified. A conformance check that
treats the registry as a set of mutually non-prefixing frame tags fails on this
entry alone; the correct reading is that `__SVC_` bounds a namespace and the
eight spellings above name the frames currently in it. None of the eight is a
prefix of another, so a `starts_with` test names exactly one frame.

They are signature-gated like any control frame, and they are **exempt from the
encryption requirement**. Discovery gossip is always sent in cleartext.

A `__SVC_DISC_Q__` SHOULD be sent with `requires_ack` false and never resent:
it is a question the next one replaces, and an acknowledged query to a peer
that has left is resent for as long as the outbox keeps it. One sent over
anything but a direct link SHOULD carry `__expires` 2 minutes ahead
([wire format](wire-format.md)): a relay may keep what it cannot deliver. For
the same reason an asker SHOULD ignore a `__SVC_DISC_R__` whose `query_id` it
did not issue in the last 60 seconds.

A device that passes a query on sends a frame of its own, whose `hop_count`
starts at zero, so the distance travels in the body: the originator sets `remaining_hops` to 10,
and each forwarder MUST lower it by at least one and SHOULD lower it by one
plus the `hop_count` of the frame it received. A provider SHOULD answer with
`hop_count` set to `10 - remaining_hops` plus the `hop_count` of the frame it
received. Releases through 0.36.0 lower it by one and answer with the frame's
own `hop_count` alone, so an answer from one understates the distance.

`__SVC_REQ__` and `__SVC_RESP__` MAY instead travel inside `__MLS_ENC__`
toward a peer that advertised `svc_versions` entry 1
([capability negotiation](capability-negotiation.md)), once the 1:1 session
with that peer is confirmed. The sealed form is unsigned, as every 1:1
envelope is: MLS authenticates its sender. A receiver that decrypts a plaintext
beginning `__SVC_REQ__` or `__SVC_RESP__` from a 1:1 session slot MUST hand
it to its service layer with the MLS-authenticated sender. It MUST NOT surface
any decrypted `__SVC_` plaintext as a message, and, the four subscription
frames excepted ([below](#subscription-frames)), it drops any other service
frame found there: discovery is never sealed, and a receiver that routed a
sealed query would forward it onward as plaintext gossip. It
routes the frame whatever its own configuration says, because parsing is never
gated. The signed plaintext form remains the floor. Neither form changes the
exemption classes in this chapter, since the sealed form is `__MLS_ENC__`. See
[residual risk R9](../security/threat-model.md#r9-service-bodies-are-sealed-only-toward-capable-peers-discovery-is-signed-not-encrypted) for what the
fallback leaves exposed.

#### Subscription frames

The four subscription frames ([ADR 0035](../adr/0035-a-service-can-be-subscribed-to.md))
have **no plaintext form**. Each travels only inside `__MLS_ENC__`, in the 1:1
session between the consumer and the provider, toward a peer that advertised
`svc_versions` entry 2 or has not yet said otherwise.

| Prefix | Direction | Body (JSON) |
|--------|-----------|-------------|
| `__SVC_SUB__` | consumer to provider | `{v, sub_id, service_id, topic, mode, params, keys?, lease_ms, resume?: {stream, seq, digest, topics?}, resync}`. Subscribe, renew (with `resume`) or resync |
| `__SVC_SUB_R__` | provider to consumer | `{v, sub_id, status, reason?, lease_ms, stream, seq, history_lost, topics?, pattern_full?, notice?}`. `status` is `accepted`, `rejected`, `not_found`, `mode_mismatch` or `full` |
| `__SVC_UPD__` | provider to consumer | `{v, sub_id, topic?, stream, seq, key?, body, snapshot}` |
| `__SVC_UNSUB__` | either | `{v, sub_id, reason}` |

A sender MUST NOT send a subscription frame in plaintext, and a sender that
cannot seal one (no confirmed session yet, or a fault) does not send it. Nor
does it send one to a peer its user blocked. A reply with `notice: true` is
one the provider sends on its own (a topic started over, or a pattern at its
cap): its positions and `pattern_full` apply, but it answers nothing the
consumer asked, so a renewal or resync still waiting stays waiting. A
receiver that decrypts one from a 1:1 session slot MUST hand it to its
subscription layer with the MLS-authenticated sender, and MUST drop one that
arrives as plaintext whatever its signature says. It MUST accept an
`__SVC_UPD__` or `__SVC_SUB_R__` only from the provider the subscription
names, and an `__SVC_UNSUB__` only from the other side of it.

`v` is 2. A `topic` that ends in `*` is a pattern: the provider follows
every topic in the subscription's mode that starts with what precedes the
`*`, up to 64, and positions each separately. For a pattern,
`resume.topics` is a list of `{topic, stream, seq, digest}`, the reply's
`topics` a list of `{topic, stream, seq, history_lost}`, and every update
carries `topic`; a topic absent from a renewal's `resume.topics` is caught up
from position zero. A subscription MUST NOT create a topic: only a publish (or
a checkpoint) on the provider does. An exact subscription to a topic not yet
published is accepted with an empty `stream`, which the consumer reads as
nothing held; its renewals carry `resume` with an empty `stream`, which the
provider catches up from position zero on the topic's stream once there is
one. When the topic is created in the other mode, the provider answers
`mode_mismatch` and ends the subscription. `keys`, on a `latest` subscription only, lists the keys
to send, each exact or a prefix ending in `*` (at most 32); the provider
sends no other key and computes the renewal digest over these keys only, and
the consumer drops an update for any other key. A provider MUST answer
`rejected` with reason `invalid_subscription` to `keys` on a `log`
subscription, or a `*` anywhere but the end of `topic`. A consumer that used
either and is accepted by a reply with `v` below 2 MUST end the subscription
with `__SVC_UNSUB__` and reason `unsupported`: that provider applied neither.

A `latest` update to a subscriber with no live link is queued so that it
supersedes the one queued before it for the same subscription and key; one
that has already left can still arrive late, so the receiver drops an update
whose `seq` is not above the one it holds for that key.

### Custody

| Prefix | Direction | Body |
|--------|-----------|------|
| `__CUSTODY_RECEIPT__` | custodian to depositor | JSON `{"v":1,"id":<held frame id>,"hold_ms":<u64>}`. Signature-gated like every control frame; introduces no signing domain of its own |

The receipt is the one frame [Custody](custody.md) adds. It was reserved
ahead of the implementation on the same terms `__DATA_V1__` was: the name was
registered before any frame used it, so no application message sent in the
meantime could occupy it. A receipt settles nothing and is never routed as an
acknowledgement; a receiver that reserves the prefix but does not implement
custody MUST NOT advertise `data_versions` entry 7, and then never receives
one.

The deposit itself is not a frame and has no prefix. It is the depositor's own
`__MLS_ENC__` frame carrying the reserved metadata key `__custody`
([reserved metadata keys](wire-format.md#reserved-metadata-keys)), which every
forwarder strips from a third-party frame before transmitting it, so a deposit
travels exactly one hop.

### Application membership

| Prefix | Direction | Body |
|--------|-----------|------|
| `__MEMBER__` | neighbour to neighbour, hop 0, never relayed | One step of the membership exchange, base64 (standard, padded) of a fixed-size binary body. Signature-gated like every control frame |

The frame belongs to the visibility rule of
[ADR 0037](../adr/0037-an-applications-users-are-visible-only-to-that-application.md):
an application that configures a publisher key makes its users visible only to
each other while every node still carries every application's traffic. The
prefix is reserved before the exchange is implemented, on the terms
`__DATA_V1__` was, because a build that does not reserve it delivers the frame
to its application as text; the release that reserves it is the floor for
sharing a radio neighbourhood cleanly. A receiver that reserves the prefix and
does not run the exchange MUST consume the frame and MUST NOT answer it.

No engine sends this frame today: the decision is parked (see the ADR's
status). An implementation that does send it MUST first know that the
neighbour reserves the prefix, from a capability the neighbour advertised in
its key package, and MUST NOT send it to any other neighbour. A build that
does not reserve `__MEMBER__` rejects the frame as plaintext and raises a
security warning to its application under the default encryption policy, and
shows it to its user as a text message when `require_encryption` is off.

The layouts are owned by `offline-protocol-sealed` (`membership`), and the
vectors in `crates/offline-protocol-sealed/tests/data/app-membership-v1.vectors.json`
pin them. Every field has a fixed size and an address is always its 21-byte
`version || hash` payload, never its text rendering, so no layout needs a length
prefix: a concatenation of fixed-size fields has one parse.

**Primitives.** HKDF-SHA256, HMAC-SHA256 truncated to 16 bytes, Ed25519, and
ChaCha20-Poly1305 with a 12-byte zero nonce and no associated data, under a key
used exactly once. The associated data is empty in every seal and open below,
and the vectors cannot show it (they do not pin the AEAD output), so an
implementation that binds anything there fails every exchange as "not a
member" rather than with an error.

**The application key.**

```
K_app = HKDF(ikm = publisher_public_key, salt = none,
             info = "offline-protocol-app-v1" || app_id_utf8)          32 bytes
```

**The certificate**, 93 bytes:

| Field | Size | Value |
|-------|------|-------|
| `address` | 21 | The member's address payload |
| `not_after` | 8 | Unix seconds, big-endian; current while `now <= not_after` |
| `signature` | 64 | The publisher's Ed25519 signature over `"offline-app-member-v1" \|\| address \|\| not_after` |

**The frame body** is `version(1) || step(1) || payload`, version 1:

| Step | Payload | Size |
|------|---------|------|
| 1, hello | `nonce(16) \|\| tag(16)` | 32 |
| 2, response | A sealed credential | 173 |

Any other version, step, or payload size is refused before anything else runs.

**Carriage.** Both frames go straight onto the neighbour's link over a mesh
carrier (BLE or Wi-Fi Direct), never through an outbox, the internet relay, a
gateway or a forwarder, with a TTL of one and `requires_ack = false`. A
receiver MUST ignore one that arrived over any other carrier, after a hop
(`hop_count > 0`), unsigned, or addressed to another node, and MUST NOT
acknowledge any `__MEMBER__` frame: an acknowledgement is an answer whose
presence would depend on the receiver, and a relay mailbox would hold a hello
for days and deliver it to a node that is no longer a neighbour.

**When it runs.** A node starts the exchange when it discovers a neighbour it
holds no current exchange with, and starts it again no sooner than five
minutes later. That interval is the only condition: a node MUST NOT skip the
exchange because it already sees the neighbour as a member, since whether a
hello goes out would then depend on membership, and anyone who presents a
recorded address on a link of its own would learn from one connection whether
this node holds that address as a member. A node that receives its own
certificate after meeting its neighbours starts a fresh exchange with each of
them at once. A hello that names a nonce
the node already answered is a duplicate or a replay and is not answered
again, since a second answer under the same two nonces would seal a second
plaintext under a key already used. A hello with a new nonce after an answer
means the peer restarted: the node sends its own hello again, with the same
nonce, then answers. The same nonce, because a fresh one would read to the peer
as this node restarting, and two nodes answering that with fresh nonces would
never settle. The one exception is a bound: after answering eight nonces of
one peer under one nonce of its own, a node starts over with a fresh nonce, so
the set of answered nonces stays bounded. Both sides then answer once more and
settle, since a fresh nonce on either side makes every key new.

**Step 1.** Each side sends a fresh nonce and

```
tag = HMAC(K_app, "offline-app-member-hello-v1" || nonce_self || addr_self || addr_peer)[0..16]
```

A node with no publisher key, or with another application's, sends 32 random
bytes. A receiver recomputes the tag with its own address as `addr_peer`, so a
hello recorded on one link proves nothing on another.

**Step 2.** Every receiver of a hello sends a response, whatever the result,
always 173 bytes. On a match it is the credential `cert(93) || sig(64)`, sealed:

```
salt = nonce of the side whose address payload sorts lower || the other nonce
k    = HKDF(ikm = K_app, salt, info = "offline-app-member-exchange-v1" || addr_sender)
sig  = Ed25519_identity("offline-app-member-transcript-v1" ||
         addr_signer || addr_peer || nonce_signer || nonce_peer)
response = ChaCha20-Poly1305(k, nonce = 0, aad = empty, cert || sig)
```

On a mismatch it is 173 random bytes, produced after the same signature and
seal over dummy input, so neither size nor cost separates the two. **The
sender's address is in the key's `info` because both sides send a response from
the same two nonces**: one key for both directions would seal two plaintexts
under one key and one nonce, which under ChaCha20-Poly1305 reveals their XOR and
the one-time authentication key. A node never runs the exchange with its own
address; the salt is undefined for equal addresses and an implementation MUST
refuse it.

A receiver opens the response with the key derived for the *sender's* address,
then verifies the certificate under the publisher key, its address against the
frame's sender, `not_after`, and the transcript signature under the sender's
identity key. A pass makes the sender visible until `not_after`.

**The end-to-end proof**, 189 bytes, carried as an optional `member_proof`
field in the frame that opens a session across the mesh:

```
salt  = random(16)
k     = HKDF(ikm = K_app, salt, info = "offline-app-member-e2e-key-v1")
sig   = Ed25519_identity("offline-app-member-e2e-v1" || recipient(21) || kind(1)
          || SHA-256(frame_body))
proof = salt || ChaCha20-Poly1305(k, nonce = 0, aad = empty, cert || sig)
```

The key label and the signing domain differ, so no byte string is both an HKDF
`info` and a signature domain.

| `kind` | Frame | `recipient` |
|--------|-------|-------------|
| 1 | Key package payload | The recipient's address payload |
| 2 | 1:1 Welcome | The recipient's address payload |
| 3 | Group Welcome (`__GRP_MLS_WELCOME__`) | The invitee's address payload |
| 4 | Service discovery query | 21 zero bytes: gossip names no single recipient, and the query is bound through its body, which carries `query_id` and `originator`. No address payload is all zero, since the version byte is never zero |
| 5 | Service discovery response | The query originator's address payload |

`frame_body` is the frame's payload with the `member_proof` field absent. The
salt is fresh per proof because `K_app` is shared by every install of the
application, and a fixed key with a fixed nonce would repeat across installs.

A verifier opens the proof, then checks the certificate under the publisher
key, `not_after`, and the identity signature, and **checks the certificate's
address against the party the frame speaks for**: the frame's sender for kinds
1, 2, 3 and 5, and the body's `originator` for kind 4, since a discovery query
reaches a provider through gossip and its direct sender is any relay. Without
that check a member's proof, recorded once, would carry any other node's frame
of the same kind and body hash.

## Document sync frames

`__DATA_V1__` frames replicate documents. They are specified in their own
chapter, [Document replication](data-sync.md), which covers the frame family,
the exchange and its termination rules, attachment references and the blob
fetch, and what travels over the media path.

The prefix itself is registered above, and is subject to every rule in this
document: it is an internal prefix, it never appears as an outer wire prefix,
and a message body a caller supplies may not begin with it.

## Real-time link frames

`__REALTIME__` carries one step of opening a
[real-time link](realtime-link.md). The body is JSON:

```json
{ "v": 1, "link": "<32 lowercase hex>", "kind": "offer",
  "host": "192.168.1.4", "port": 40000, "certhash": "<64 lowercase hex>",
  "ufrag": "<16 characters>", "password": "<32 characters>" }
```

`kind` is `offer`, `answer` (the same fields) or `close` (no further fields).
The offerer chooses `link`, and the answer and the close repeat it.

- A frame is sealed in the confirmed 1:1 session, sent once over a live direct
  link, and never queued, acknowledged or resent.
- A receiver MUST drop one that arrives bare, inside a group, or after waiting
  for the session. A bare description names a certificate nobody vouched for.
- A receiver MUST match `link` together with the authenticated sender. Peers
  choose link ids, so an id alone proves nothing.
- An offer lasts 30 seconds. A receiver SHOULD hold one offer for each peer,
  the newest.

## Fast link frames

`__FAST_LINK__` carries one step of a fast link
([ADR 0038](../adr/0038-a-fast-link-is-offered-inside-the-session.md), and the
runtime behaviour in [its state machine](../state-machines/fast-link.md)). The
body after the prefix is a JSON object with `"v": 1`, a `kind`, and `link`, a
link id of 32 lowercase hex digits that the device starting the link draws at
random:

| `kind` | Further fields | Meaning |
|--------|----------------|---------|
| `request` | none | The sender can join a network and asks the recipient to host one |
| `offer` | `ssid`, `passphrase`, `host`, `port`, `issued_at_ms`, `ttl_ms`, and `re` when it is sent again for a request under another id | The sender is hosting a network for the recipient: join `ssid` with `passphrase` and dial `host:port`, within `ttl_ms` of arrival. `host` is the sender's own address on that network, which is the network's gateway (the group's owner): an iPhone confirms it has joined by its Wi-Fi gateway being `host`, since iOS names no network the application joined for one session, and ends the join `failed` after about 20 s otherwise. `re` names the request it answers; left out otherwise |
| `close` | `reason` | The link with this id is over |

Four rules hold for every frame of the family:

- **Inside a 1:1 session, or not at all.** A sender seals it with the strict
  encryptor, which needs a confirmed session and never starts one, and a
  receiver routes it only from a decrypted plaintext of a `session:` group.
  Found anywhere else (a bare frame on the wire, a group plaintext) it is
  consumed and never surfaced. The body carries a passphrase, and that is the
  only way it reaches nobody else.
- **Ephemeral.** It is sent once, over a live direct link (Bluetooth LE
  whenever the peer is linked there, since the frame may be ending the peer
  stream itself), with `requires_ack` false ([ADR 0032](../adr/0032-ephemeral-sends-go-once-over-a-live-link.md)).
  A frame that cannot leave now is not sent. Nothing in the family is ever
  answered by an acknowledgement, queued, relayed or deposited with a
  custodian.
- **Gated by `link_versions` entry 1.** No frame of the family is sent to a
  peer that has not advertised it ([Capability negotiation](capability-negotiation.md)).
- **Bounded.** A receiver refuses an offer whose `ssid` is not 9 to 32 bytes
  starting `DIRECT-` (a Wi-Fi Direct group's name, as every host's is; any
  name let a peer offer the network the joiner was already on, and an iPhone
  took that join as done and dialled the offer's address there),
  whose `passphrase` is not 8 to 63 printable ASCII characters, whose `host` is
  not an IP literal in a private or link-local range, whose `port` is 0, whose
  `ttl_ms` is over 300,000, or whose `issued_at_ms` lies more than 300 s ahead
  of its clock or more than `ttl_ms` plus 300 s behind it, and answers it with
  a `close` whose `reason` is `invalid`, as it does one whose `re` is present
  and not a link id. A `host` is never resolved as a name.

`reason` is one of `declined`, `failed`, `host_failed`, `cannot_host`,
`cannot_join`, `busy`, `invalid`, `expired`, `no_offer`, `lost`, `idle`,
`background`, `closed` or `superseded` (another peer stream reached the peer
before the link came up, and carries its traffic instead). A receiver treats
an unknown reason as `failed`.

## The control-plane signature gate

Control frames are authenticated with an Ed25519 signature over a canonical
payload, verified against the key the claimed sender's address derives from.

### Canonical payload

Two payloads are defined. Both are in use, and which one a sender builds is
negotiated (see [Freshness](#freshness) below).

`offline-ctrl-v2`, the current payload:

```
"offline-ctrl-v2" ||
  u32be(len(sender))    || sender    ||
  u32be(len(id))        || id        ||
  u32be(len(recipient)) || recipient ||
  u32be(len(content))   || content    ||
  u32be(8)              || i64be(timestamp_ms)
```

`offline-ctrl-v1`, which is the same without the final field:

```
"offline-ctrl-v1" ||
  u32be(len(sender))    || sender    ||
  u32be(len(id))        || id        ||
  u32be(len(recipient)) || recipient ||
  u32be(len(content))   || content
```

Four properties matter:

- **Domain separation.** The payload opens with a fixed domain constant, so a
  signature produced for this purpose cannot be replayed as a signature for any
  other purpose that shares the identity key. The two domains here are mutually
  non-prefixing, and every implementation MUST keep them so.
- **Length prefixing.** Every field is length-prefixed, so no two distinct field
  tuples produce the same byte string. Concatenation without length prefixes is
  forgeable by shifting a delimiter.
- **Big-endian lengths.** Fixed so implementations agree.
- **The timestamp is fixed-width.** Eight big-endian bytes of milliseconds
  since the Unix epoch, signed, so an instant has exactly one encoding. A
  decimal rendering would let several spellings of one instant carry different
  signatures.

The two are **separate domains rather than one payload with an optional
field**, and an implementation MUST NOT append the timestamp under the v1
domain. A signature does not say which byte string it was made over, so a
verifier handed a payload it did not expect reports a signature failure, which
is indistinguishable from a forgery. Separating the domains states the version
difference instead of leaving it to be inferred from a failure.

The signature and the signer's public key ride in the message metadata, outside
both payloads, because relays and forwarders rewrite metadata in flight. The
frame's timestamp is **not** rewritten in flight, which is what makes it
signable.

### Verification

A verifier MUST:

1. Recompute the canonical payload from the received frame.
2. Verify the signature against the public key carried in the metadata.
3. **Derive an address from that public key and check it equals the claimed
   `sender`.**
4. If the signature was over the v2 payload, **check the timestamp against its
   own clock** and refuse the frame outside the window
   ([Freshness](#freshness)).

Step 3 is the step that makes the gate meaningful. Steps 1 and 2 alone prove
only that whoever supplied the public key also supplied a matching signature,
which any party can do for any name. Deriving the address from the presented key
is what binds the signature to the claimed identity, and it is why this protocol
needs no trust-on-first-use store.

Step 4 is what stops the result being permanent. Without it steps 1 to 3 accept
a recording as readily as a live frame.

A verifier that accepts both payloads MUST try v2 first and fall back to v1,
and MUST NOT infer the version from anything but which signature verifies.

### Freshness

A signature that states no time is a bearer capability that never expires: a
frame captured off the air verifies as well on its tenth delivery as on its
first. Three rules close that, and each is load-bearing on its own.

#### 1. The window

A verifier MUST refuse a v2-signed frame whose timestamp lies outside the window
it allows:

| Verifier | Past | Future |
|---|--:|--:|
| An install running the engine | 30 days | 48 hours |
| A leaf node | 48 hours | 48 hours |

The past window MUST cover every path on which that verifier receives a
legitimately old frame. For an engine those are the outbox, which retransmits
frozen signed bytes up to four times `outbox_max_lifetime_ms` (about 28 days at
the default), and a published key package, which is left on a relay for up to
its own validity of 30 days. **An install configured with an
`outbox_max_lifetime_ms` above a quarter of the past window pushes its own
retransmissions outside it**, and either the window or the lifetime has to move.

A leaf node's is shorter because none of those paths reach a device: it is
paired with one phone over a direct radio link, is not addressed through a
relay, and has no retransmission ladder measured in weeks.

The future window is for clock disagreement between honest devices, not for
delivery. A verifier MUST NOT require `timestamp <= now`, which refuses real
peers over a second of drift.

#### 2. Negotiation, and the downgrade ratchet

A peer advertises that it verifies the v2 payload in `ctrl_versions` of its key
package payload (see
[Capability negotiation](capability-negotiation.md)). A sender SHOULD build the
v2 payload for a recipient that advertises it, and MUST build v1 for one that
does not: a signature a peer cannot verify makes every control frame it receives
look like an attack.

`ctrl_versions` is plaintext and strippable, so negotiation alone is not enough.
A verifier that has **once** verified a v2 signature from a peer MUST record
that durably and MUST refuse that peer's v1 control frames from then on. Without
this rule, an attacker replays a capture made before the peer upgraded and the
whole check is side-stepped.

The record MUST NOT be cleared by anything a peer sends, including a key package
that stops advertising `ctrl_versions`. A ratchet an ordinary frame can clear is
not a ratchet.

One exception, and it is required rather than permitted: a verifier MUST still
accept a `__MLS_KEY_PKG__` frame under the v1 payload, and MUST ignore that
frame's `session_reset`. This covers two cases with one rule. The first is
first contact, where the sender has never seen this verifier's `ctrl_versions`
and so signs v1 however new it is. The second is a held peer whose record of
this verifier was lost. Without it a peer whose record of this node
was lost signs v1, because it no longer knows what this verifier accepts, and is
refused on the one frame that would have told it, and a key package is the only
frame that re-teaches capabilities, so the state is permanent. A verifier that
applies the ratchet to first contact as well never pairs with anyone who
addressed it first.

The case is capability-record loss, not a reinstall: an address is the hash of an
identity key, so a peer that reinstalls arrives under a different address and is
a different peer to every gate here. What produces a known address whose record
is gone is eviction under a bounded cache, a restore that lost the capability
category, or a storage failure on it.

#### 3. Directives that destroy state

The window bounds replay; it does not end it. A verifier MUST additionally
refuse a `session_reset` whose signed timestamp is not **strictly newer** than
the most recent reset it has acted on from that peer, and MUST record the new
value **before** acting on the reset.

The mark MUST be moved only by a timestamp that was inside a signature. On the
v1 payload the timestamp is outside it and therefore attacker-rewritable, and a
verifier that honoured one there could have its mark parked beyond every future
reset, permanently denying that peer the ability to heal a forked session,
which is worse than the replay.

A verifier MUST NOT apply either this rule or the ratchet to a peer that has
never presented a v2 signature. A driven rekey *is* a reset, so a peer whose
resets are ignored is a peer that can no longer heal a session; holding a peer
to a payload it has never shown it can produce breaks exactly that.

#### A peer that holds no session

**A pair where one side holds a session and the other none is rebuilt, never
left.** The side without one cannot read anything the other seals, and the
other never re-enters the desync path, because the first sends nothing
sealed. A lost reset leaves a pair exactly so, and a sender cannot repeat the
reset flag to recover: a repeat that overtook the replacement session's
Welcome would tear that down too.

So a key package sent while the sender holds no session with the receiver
SHOULD set `no_session`, and MUST NOT set it otherwise, including when it
cannot tell, except as the split heal above, which sets it just before
dropping its group. A receiver holding a session that gets one, signed:

- **MUST**, when the Welcome it built for the session names this very key
  package, send that Welcome again and keep its session. The package is
  consumed by the Welcome built on it, so a peer still offering it has not
  processed the Welcome, and still can. This destroys nothing and needs no
  stamp.
- **MUST** otherwise drop its session as for a reset and build a new one from
  the package, but only on a frame whose stamp is signed and newer than the
  spent mark of rule 3, recording the stamp first. For ten minutes after the
  session was built it **MUST** also be newer than the unclamped stamp of the
  frame that built it: with more skew than the mark's clamp, a first-contact
  push the peer sent just before its Welcome would otherwise arrive behind
  the Welcome and tear down the session it had just built. An unstamped frame is
  refused here, because every first-contact push carries the flag and the
  mark could not refuse a recording of one.

The spent mark of rule 3 **MUST** also be moved when a session is built, and
only then: on the key package the session was created from, or the Welcome it
was joined from, to that frame's signed stamp clamped to five minutes past the
receiver's own clock, and never down. (A teardown that is acted on records the
frame's own stamp under rule 3, unclamped, as a reset always has.) A
`no_session` or `session_reset` frame
older than the frame that built the session predates the session it would
destroy, such as a first-contact push carried slowly or a recording, and the
mark refuses it.

Two failures fix those bounds. Moving the mark on every key package would let
a peer whose clock ran fast, and was then set back, have its resets refused
until its clock caught up, with neither side able to heal meanwhile; the clamp
limits that to five minutes. Clamping at the receiver's clock itself would let
ordinary skew put the mark below the peer's own stamp, so an honest
`no_session` push sent just before the session was built, and delivered late,
would tear it down.

A receiver that adopted the peer's Welcome in the both-create tiebreak gave
up its own group, and **MUST** then discard its own Welcome: it names a
package the peer never processed and still offers, so keeping it would
answer a later `no_session` with a Welcome for a group nobody holds.

A leaf never sets it.

### Exemption class 1: the data plane

Two prefixes are exempt because they are authenticated later, by MLS, rather
than by an Ed25519 signature:

| Prefix | Why exempt | What authenticates it instead |
|--------|-----------|-------------------------------|
| `__MLS_ENC__` | 1:1 envelopes are sent through the ordinary send path and never signed outbound | MLS decryption, plus the credential-to-wire-sender comparison |
| `__GROUP_MSG__` | The relay re-emits it per member from only `{group_id, sender, content}`, so the rebuilt frame is structurally unsigned | MLS decryption, plus the credential-to-wire-sender comparison; plaintext naming an MLS-secured group is dropped as spoofing |

The list is maintained as an **exclusion** list rather than an inclusion list, so
a newly added prefix is security-gated by default. An implementation MUST NOT
invert that: an inclusion list means every forgotten prefix is silently
ungated.

Residual, stated plainly: a group with no MLS state accepts unauthenticated
plaintext on `__GROUP_MSG__`. That is identical to the pre-gate behaviour and
unreachable in deployments where every group is MLS-secured.

### Exemption class 2: relay answers

Six prefixes are exempt for a different reason, and the two reasons MUST NOT be
conflated. A data-plane frame is authenticated later. A relay answer is not
authenticated by this protocol at all.

`__GROUP_CREATED__`, `__GROUP_MEMBER_ADDED__`, `__GROUP_MEMBER_REMOVED__`,
`__GROUP_INFO__`, `__USER_GROUPS__`, `__GROUP_ERROR__`.

These are not frames any peer transmitted. The relay answers over its own
channel and the local bridge synthesizes a message from that answer. There is no
private key anywhere in that path, so requiring a signature would drop every one
of them, taking group registration with it, and with that the sync gate that
group broadcast depends on.

Two things protect them, neither of them a signature:

1. The bridge restricts these prefixes to the relay channel, so a mesh peer
   cannot deliver a crafted relay answer through the ordinary message path.
2. The exemption is **narrower than the prefix**: it applies only to a frame
   that arrived on the internet transport carrying no transport peer identity,
   which is the shape a locally synthesized answer has. A peer frame on a mesh
   transport, or one carrying a carrier identity, is still required to be
   signed.

**Residual, stated plainly:** anything able to inject on the relay ingest path
can forge these frames. That is the pre-existing relay-trust surface. Closing it
means moving relay answers off the message plane onto dedicated entry points, the
way the group delivery report already works. See
[Threat model](../security/threat-model.md).

### The two exemption lists must stay disjoint

A prefix in both lists would make the narrow relay conditions unreachable for
it, because the data-plane exclusion is consulted first. Implementations SHOULD
assert disjointness in a test.

### Hand-mirrored lists

The relay-answer exemption list exists in four places that no single compiler
sees together: the protocol core, the Swift and Kotlin bridges, and the Python
binding. A prefix present in one
copy and absent from another fails **silently**: the bridge injects the answer
unattributed, the gate declines to exempt it, and the frame is dropped as
unsigned with no peer at fault.

Each copy MUST be pinned against literals in its own language's test suite. A
test that recomputes the list from the constant it is checking agrees with any
edit, which is precisely the failure mode. See
[Bridge contracts](../bridges/README.md).
