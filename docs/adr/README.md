# Architecture decision records

Short records of decisions that are expensive to reverse or easy to undo by
accident. Each states the forces, the decision, and what it costs.

An ADR is written when a decision is **non-obvious**: when a reasonable engineer
would pick differently without knowing the context, or when a later change could
silently undo it. Decisions that follow from the obvious default do not need one.

## Index

| # | Decision | Status |
|---|----------|--------|
| [0001](0001-json-as-permanent-wire-floor.md) | JSON is the permanent wire floor; compact encodings are additive | Accepted |
| [0002](0002-frozen-dto-with-extension-tlv.md) | The binary encoding uses a frozen positional DTO with an extension TLV | Accepted |
| [0003](0003-self-certifying-addresses.md) | Identity is a self-certifying address, not a trust-on-first-use pin | Accepted |
| [0004](0004-control-plane-signature-gate.md) | Control frames are signature-gated with two documented exemption classes | Accepted |
| [0005](0005-defer-instead-of-drop-and-ack.md) | A receiver that cannot deliver withholds the acknowledgement | Accepted |
| [0006](0006-desync-classification-gates-rekey.md) | The desync classification gates the re-key, not the acknowledgement | Accepted |
| [0007](0007-reseal-on-resend.md) | Resends are re-sealed against the current session, never replayed | Accepted |
| [0008](0008-sealed-rich-payload.md) | Rich extras travel inside the MLS plaintext or not at all | Accepted |
| [0009](0009-report-membership-changes-by-default.md) | Unauthorized membership changes are reported; rejection is opt-in | Accepted |
| [0010](0010-unconditional-leaf-identity-binding.md) | Leaf identity binding is unconditional and checked at three seams | Accepted |
| [0011](0011-relay-broadcast-gated-on-delivery-report.md) | Relay broadcast defaults on, gated on a capability that guarantees a settled report | Accepted |
| [0012](0012-one-key-package-per-peer.md) | The push path assigns one MLS init key per peer | Accepted |
| [0013](0013-exhaustive-privacy-classifier.md) | Remote-influenced text is classified to a fixed vocabulary by an exhaustive match | Accepted |
| [0014](0014-dedicated-ffi-entry-points.md) | Security-relevant relay answers arrive through dedicated entry points | Accepted |
| [0015](0015-relay-hint-frames-unacked-and-pinned.md) | Relay hint frames are unacknowledged and transport-pinned | Accepted |
| [0016](0016-gateways-are-provisioned-not-emergent.md) | Gateways are provisioned, never emergent | Accepted |
| [0017](0017-nostr-is-a-carrier-not-a-gateway.md) | Nostr is a carrier, never a gateway | Accepted |
| [0018](0018-data-layer-engine-and-storage-seams.md) | The data layer has two seams: the engine and the backend | Accepted |
| [0019](0019-remote-document-imports-are-contained-not-trusted.md) | Remote document imports are contained, not trusted | Accepted |
| [0020](0020-core-compiles-without-std.md) | Core compiles without `std`, and `std` is a default-on feature | Accepted |
| [0021](0021-a-leaf-node-speaks-mls.md) | A leaf node speaks MLS, through a second implementation | Accepted |
| [0022](0022-one-sealed-layer-shared-with-the-leaf.md) | One sealed layer, shared with the leaf | Accepted |
| [0023](0023-a-control-frame-states-when-it-was-made.md) | A control frame states when it was made | Accepted |
| [0024](0024-the-sdk-ships-its-own-tls-stack.md) | The SDK ships its own TLS stack for telemetry | Accepted |
| [0025](0025-native-packages-are-assembled-in-place.md) | Native packages are assembled from the bridge sources in place | Accepted |
| [0026](0026-the-backbone-is-a-gateway-property.md) | The backbone is a gateway property | Accepted |
| [0027](0027-ios-peer-streams-ride-network-framework.md) | iOS peer streams ride Network framework and keep the lower-opened stream | Accepted |
| [0028](0028-android-peer-streams-join-the-lan.md) | Android peer streams join the LAN and keep the lower-opened stream | Accepted |
| [0029](0029-mobile-libraries-are-sized-not-aborting.md) | The mobile libraries are optimised for size and still unwind | Accepted |
| [0030](0030-one-bluetooth-le-link-per-peer-pair.md) | One Bluetooth LE link per peer pair | Accepted |
| [0031](0031-telemetry-trusts-only-the-ingests-issuers.md) | The telemetry uploader trusts only the ingest's issuers | Accepted |
| [0032](0032-ephemeral-sends-go-once-over-a-live-link.md) | Ephemeral sends go once, over a live link | Accepted |
| [0033](0033-a-session-is-confirmed-only-by-proof-of-the-same-group.md) | A session is confirmed only by proof of the same group | Accepted |
| [0034](0034-browsers-find-each-other-through-their-network-address.md) | Browsers on one network find each other through its address | Accepted |
| [0035](0035-a-service-can-be-subscribed-to.md) | A service can be subscribed to: sealed, leased, `latest` or `log`, recoverable | Accepted |
| [0036](0036-a-topic-can-be-backed-by-a-group.md) | A topic can be backed by a group: one encryption per publish, revocation by commit | Proposed |
| [0037](0037-an-applications-users-are-visible-only-to-that-application.md) | An application's users are visible only to that application | Proposed |
| [0038](0038-a-fast-link-is-offered-inside-the-session.md) | Two devices that meet over Bluetooth bring up Wi-Fi through their session | Accepted |
| [0039](0039-a-browser-dials-a-native-device-from-a-code.md) | A browser dials a native device on its network from a code the device shows | Proposed |
| [0040](0040-a-real-time-link-keeps-nothing.md) | A real-time link keeps nothing, and its certificate is vouched for by the session | Proposed |
| [0041](0041-a-groups-records-are-kept-while-storage-agrees.md) | A group's records are kept in memory while storage agrees | Accepted |
| [0042](0042-a-personal-space-links-one-users-devices.md) | A personal space links one user's devices, and a one-time code admits each | Proposed |
| [0043](0043-a-personal-space-shares-what-the-engine-knows.md) | A personal space shares the device list and the block list, and own devices are not strangers | Proposed |
| [0044](0044-an-identity-moves-it-is-never-copied.md) | An identity moves to a new device as a sealed blob, and is never copied | Proposed |

## Format

Keep them short. Context, decision, consequences, and where relevant an
explicit "what would undo this" note, because that is the part a future change
needs to see.

Status values: Proposed, Accepted, Superseded by NNNN, Deprecated.
