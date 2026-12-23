/** An engine event: the engine's JSON, tagged by `type`. */
export interface EngineEvent {
  type: string;
  [field: string]: unknown;
}

export interface StartOptions {
  /**
   * The app label: scopes the node's traffic, its storage and the tab
   * carrier's channel (required, here or under its old name `appId`). An app
   * that shipped must keep its value. It is public and carries no authority:
   * anyone can read it and any app can use the same one. It is not the App ID
   * (`app_…`) the developer portal issues, which goes in telemetry.
   */
  appLabel?: string;
  /**
   * @deprecated appId on the mesh is now appLabel. Your App ID (app_…) from
   * the dashboard is what turns on telemetry.
   */
  appId?: string;
  /** The local account name. Not the identity, which the node mints. */
  profile?: string;
  /**
   * "durable" (the default): the identity and groups live in sealed
   * origin-private files and outlive the worker. One node per account per
   * origin; a second is refused. "memory": a new device every start.
   */
  storage?: "durable" | "memory";
  /** Link to this origin's other tabs over a BroadcastChannel. Default true. */
  tabs?: boolean;
  /** The Nostr transport over relays the application names (W12). */
  nostr?: NostrOptions;
  /** The Bluetooth LE slot, driven by a BluetoothCarrier on this page (W14). */
  ble?: boolean;
  /** Replicated documents (W17). The layer is always on; this tunes it. */
  data?: DataOptions;
  /** Where worker.js is served, if not beside this module. */
  workerUrl?: string | URL;
  /**
   * The engine module, for a host that cannot serve it beside worker.js:
   * its bytes or a compiled module. By default the worker fetches it.
   */
  wasm?: BufferSource | WebAssembly.Module;
  /**
   * Aborts a start that has not finished: its worker ends, and with it the
   * account's lock or its place in the queue for one (W8). The start rejects
   * with the signal's reason. No effect once the start has resolved.
   */
  signal?: AbortSignal;
}

export interface NostrOptions {
  /**
   * The relays to use, as ws:// or wss:// URLs. Required: the SDK names no
   * relay of its own.
   */
  relays: string[];
  /**
   * Publish key packages so a device that knows only this node's address
   * can reach it, and fetch others' (cold first contact). Default true.
   */
  coldContact?: boolean;
  /**
   * Publish `profile` as a username in the relays' directory, and resolve
   * others'. Default false: it binds a readable name to this address in
   * public. Needs `coldContact`.
   */
  usernameDiscovery?: boolean;
}

export interface DataOptions {
  /**
   * The documents this device wants in each space, declared before the
   * engine's start-up exchange: names, each optionally ending in `*`; `["*"]`
   * (the default) is everything and `[]` nothing, at most 32 per space. Not
   * persisted, so declare it at every start. A refused pattern rejects the
   * start.
   */
  interest?: Record<string, string[]>;
}

/**
 * A document value, in the JSON every binding writes and reads: a value a
 * page writes reads the same on a phone. An attachment is a reference; its
 * bytes never enter the document.
 */
export type DataValue =
  | { kind: "null" }
  | { kind: "bool"; value: boolean }
  /**
   * A 64-bit integer on every other binding, but a JavaScript number here:
   * one beyond ±2^53 (`Number.MAX_SAFE_INTEGER`) reads back rounded, and a
   * page that writes it back replicates the rounded value.
   */
  | { kind: "int"; value: number }
  | { kind: "float"; value: number }
  | { kind: "text"; value: string }
  /**
   * Read back as an array of byte values; written as one, or as any typed
   * array, DataView or ArrayBuffer, which is written as its bytes.
   */
  | { kind: "bytes"; value: number[] | BufferSource }
  | {
      kind: "attachment";
      /** Lowercase hex SHA-256 of the blob, from `attachmentHash`. */
      hash: string;
      /** Length of the blob in bytes. Non-zero. */
      size: number;
      /** Display name, if the writer had one. Never treat it as a path. */
      name?: string;
      /** Media type, if the writer knew it. */
      mime?: string;
    };

/**
 * Replicated documents (W17), reached as `node.data`. A space is the MLS
 * scope it is named for: a 1:1 peer's address, or a group's id. The engine
 * derives it on both ends, so a document written in a phone's address
 * arrives on the phone in this page's address. Documents are sealed in the
 * node's own store, and replicate over every carrier the node has.
 *
 * Edits are neither durable nor replicated until `flush` (stopping the node
 * flushes every open document). Flush on a short throttle while a person
 * edits, at most about twice a second, and once when editing stops.
 *
 * Changes arrive as `data_changed`, removals as `data_doc_removed`, and
 * attachment traffic as `data_attachment_requested`,
 * `data_attachment_received` and `data_attachment_unavailable` events on the
 * node, carrying the engine's JSON (see `DataEvent`).
 */
export interface DataStore {
  /** Creates a document, or does nothing if it already exists. */
  createDoc(spaceId: string, docId: string): Promise<void>;
  /** Drops this device's copy; the peers keep theirs and refill it. */
  deleteDoc(spaceId: string, docId: string): Promise<void>;
  /**
   * Removes a document from every replica of its space. An edit made
   * concurrently wins, and returns as `data_changed`. Give new content a
   * fresh name.
   */
  removeDoc(spaceId: string, docId: string): Promise<void>;
  /** Removes every document of a space from every replica of it. */
  removeSpace(spaceId: string): Promise<void>;
  /**
   * The documents this device wants in a space. Narrowing deletes nothing
   * held; widening asks the peers. Prefer `start({ data: { interest } })`.
   */
  setInterest(spaceId: string, patterns: string[]): Promise<void>;
  listDocs(spaceId: string): Promise<string[]>;
  listSpaces(): Promise<string[]>;
  mapSet(spaceId: string, docId: string, collection: string, key: string, value: DataValue): Promise<void>;
  mapDelete(spaceId: string, docId: string, collection: string, key: string): Promise<void>;
  /** The value, or null when the key is absent. */
  mapGet(spaceId: string, docId: string, collection: string, key: string): Promise<DataValue | null>;
  listPush(spaceId: string, docId: string, collection: string, value: DataValue): Promise<void>;
  listDelete(spaceId: string, docId: string, collection: string, index: number, count: number): Promise<void>;
  listLength(spaceId: string, docId: string, collection: string): Promise<number>;
  /** `position` is a character offset, not a byte offset. */
  textInsert(spaceId: string, docId: string, collection: string, position: number, text: string): Promise<void>;
  textDelete(spaceId: string, docId: string, collection: string, position: number, count: number): Promise<void>;
  textValue(spaceId: string, docId: string, collection: string): Promise<string>;
  /** A negative amount subtracts. */
  counterIncrement(spaceId: string, docId: string, collection: string, amount: number): Promise<void>;
  counterValue(spaceId: string, docId: string, collection: string): Promise<number>;
  /** The document's state as plain JSON. */
  docJson(spaceId: string, docId: string): Promise<unknown>;
  /** The document's full history, engine-encoded. */
  exportRaw(spaceId: string, docId: string): Promise<Uint8Array>;
  /** Persists a document's pending edits and pushes them to its space. */
  flush(spaceId: string, docId: string): Promise<void>;
  flushAll(): Promise<void>;
  /** The compacted size of a document, in bytes. */
  docSize(spaceId: string, docId: string): Promise<number>;
  /**
   * Deletes every record the data layer owns on this device. Records no
   * removal, so a peer that holds a document hands it back; `removeSpace`
   * clears the room.
   */
  wipeAll(): Promise<void>;
  /** The hash an attachment reference names these bytes by. */
  attachmentHash(bytes: BufferSource): Promise<string>;
  /** Asks the peer a 1:1 space is named after for a reference's bytes. */
  fetchAttachment(spaceId: string, hash: string): Promise<void>;
  /** Asks one member of a group space for a reference's bytes (at most 1 MiB). */
  fetchAttachmentFrom(spaceId: string, peerId: string, hash: string): Promise<void>;
  /** Answers `data_attachment_requested`; rejects bytes that do not hash to `hash`. */
  provideAttachment(spaceId: string, peerId: string, hash: string, bytes: BufferSource): Promise<void>;
  /** Answers `data_attachment_requested` with a refusal. */
  declineAttachment(spaceId: string, peerId: string, hash: string): Promise<void>;
}

/** The data layer's events, as the engine emits them. */
export type DataEvent =
  | { type: "data_changed"; space_id: string; doc_id: string; delta_bytes: number }
  | { type: "data_doc_removed"; space_id: string; doc_id: string; by: "local" | "peer" }
  | {
      type: "data_doc_size_warning";
      space_id: string;
      doc_id: string;
      compacted_bytes: number;
      cap_bytes: number;
    }
  | { type: "data_attachment_requested"; space_id: string; peer_id: string; hash: string }
  /** `data` is the blob, base64, already checked against `hash`. */
  | { type: "data_attachment_received"; space_id: string; peer_id: string; hash: string; data: string }
  /** `reason`: declined, timeout, evicted, hash_mismatch, peer_gone, or a transfer failure. */
  | { type: "data_attachment_unavailable"; space_id: string; peer_id: string; hash: string; reason: string }
  | { type: "data_doc_unsyncable"; space_id: string; doc_id: string; bytes: number; reason: string };

/** Where `establishSecureSession` left a session. */
export type SessionStart = "created" | "existing" | "pending";

/** An invite another device shared, verified. */
export interface InviteInfo {
  /** The address, checked to derive from `publicKey`. */
  address: string;
  /** The Ed25519 identity key, base64. */
  publicKey: string;
  /** A suggested name; the person may change it. */
  petname: string | null;
  /** Whether a signature binds the petname to the key. */
  signed: boolean;
}

/** A group as this device holds it. */
export interface GroupInfo {
  group_id: string;
  name: string | null;
  members: string[];
  members_count: number;
  /** Advances on every membership change; a removed member never holds the next one's keys. */
  epoch: number;
  [field: string]: unknown;
}

/** One device in the personal space (ADR 0043). */
export interface LinkedDevice {
  /** The device's address. */
  address: string;
  /** What the device calls itself, or null when it has not said. */
  name: string | null;
  /** When it last started with the space, wall-clock ms by its own clock. */
  lastActiveMs: number | null;
  /** Whether this is the node answering. */
  thisDevice: boolean;
}

export interface SendOptions {
  /**
   * Send once over the live link and never retry (W10). For state the next
   * send replaces; never `message_delivered` or `message_failed`.
   */
  ephemeral?: boolean;
}

export interface DirectSendOptions extends SendOptions {
  /**
   * When the message stops being worth delivering, in milliseconds since the
   * epoch (W19). After it, this device never sends the message again and
   * `message_failed` reports `"Message expired"`; a recipient on an SDK that
   * knows it drops a late copy by its own clock. It travels in the clear and
   * unsigned, so a relay can read or change it. Rejects when it is not a whole
   * number, not in the future, or given with `ephemeral`.
   */
  expiresAtMs?: number;
}

/** What one durable log has cost since the node started. */
export interface LogStats {
  flushes: number;
  log_bytes: number;
  live_bytes: number;
  compactions: number;
}

/** A carrier the page owns, toward one other node. */
export interface PageCarrier {
  /** Puts bytes on the carrier, in order. */
  send(bytes: Uint8Array): void;
  /** Closes the carrier; the other end must see it close. */
  close(): void;
  /**
   * The address the other end's preamble must prove, for a carrier opened
   * toward a known address (a dial code's, W16). The engine closes a link
   * whose preamble proves anyone else and announces nothing.
   */
  expect?: string;
}

/**
 * A node running in its own worker. Every engine event is dispatched twice:
 * as a DOM event named by its `type` and as `event`, with the JSON as `detail`.
 *
 * Two more events are the binding's own. `error` carries a tick that failed
 * and the node carried on, or a Nostr relay the node cannot use (one the
 * browser will not dial, or one that closed this device's subscription). `fatal` carries why the node ended (its module
 * trapped, its worker failed, or it was terminated): every call in flight and
 * every later one rejects. Starting the node again with the same `appLabel` and
 * `profile` is the same device when its storage is durable.
 */
export class OfflineNode extends EventTarget {
  /** This device's `off1…` address. */
  readonly address: string;
  /** Replicated documents (W17). */
  readonly data: DataStore;
  static start(options: StartOptions): Promise<OfflineNode>;
  /**
   * `ephemeral` sends once over the live link, never acknowledged or
   * retried, for state the next send replaces. Rejects at once with no link
   * or no session. `expiresAtMs` bounds how long the message is worth
   * delivering.
   */
  sendMessage(to: string, content: string, options?: DirectSendOptions): Promise<string>;
  /**
   * Takes back a message that has not been delivered, so this device never
   * sends it again. Resolves with whether it was still held. A copy that has
   * already left is not recalled: one handed to a carrier, held by a relay, or
   * received and not yet acknowledged. No event reports the cancel.
   */
  cancelOutgoingMessage(messageId: string): Promise<boolean>;
  /**
   * Starts a session with a device. "pending" means its key package has not
   * arrived; with relays, the engine has asked them for it, and
   * `secure_session_established` follows.
   */
  establishSecureSession(address: string): Promise<SessionStart>;
  /**
   * Starts a directory lookup; the answer is one `username_resolved` event
   * with every claim. Needs `nostr.usernameDiscovery`.
   */
  resolveUsername(username: string): Promise<boolean>;
  /** An invite naming this device, base64url. */
  createInvite(options?: { petname?: string; sign?: boolean }): Promise<string>;
  /** Opens and verifies an invite; rejects one that does not verify. */
  parseInvite(blob: string): Promise<InviteInfo>;
  createGroup(name: string): Promise<{ group_id: string; [field: string]: unknown }>;
  inviteToGroup(groupId: string, member: string): Promise<void>;
  /**
   * Removes a member from a group this device administers. The others move
   * to a new epoch; the removed member gets `group_member_removed`.
   */
  removeFromGroup(groupId: string, member: string): Promise<void>;
  /** The group's members and epoch, or null for a group this device does not hold. */
  groupInfo(groupId: string): Promise<GroupInfo | null>;
  /**
   * Creates this device's personal space (ADR 0042), or resolves with the
   * one it has: a group only this user's devices join, whose id is a data
   * space on every one of them. Abandons a link attempt this device is
   * waiting on.
   */
  createPersonalSpace(): Promise<string>;
  /** This device's personal space id, or null when it has none. */
  personalSpaceId(): Promise<string | null>;
  /**
   * A one-time `oplink1.` code another of this user's devices passes to
   * `linkDeviceWithCode`, creating the personal space first if needed. Show
   * it on this device only (a QR code or text): whoever presents it first is
   * admitted. It works once, for `ttlSecs` (30 to 3600, 600 by default), and
   * ending this node's worker (a reload, a closed tab) revokes it.
   */
  createDeviceLinkCode(options?: { ttlSecs?: number }): Promise<string>;
  /**
   * Asks the device that issued `code` to admit this one to its personal
   * space. Resolves with the issuer's address once the request is queued;
   * the outcome arrives as `device_linked` or `device_link_refused`. Rejects
   * when this device already has a personal space, or the code is malformed,
   * expired or its own.
   */
  linkDeviceWithCode(code: string): Promise<string>;
  /** Every device in the personal space, this one included, sorted; empty without one. */
  listLinkedDevices(): Promise<string[]>;
  /**
   * Removes a device from the personal space; it keeps the documents it has
   * and receives no later edits. This node's own address leaves the space.
   */
  unlinkDevice(deviceAddress: string): Promise<void>;
  /**
   * Every device in the personal space with what each says about itself
   * (ADR 0043), sorted by address; empty without one. `name` and
   * `lastActiveMs` are null until that device's entry arrives. Listen for
   * `linked_devices_changed` to refresh.
   */
  linkedDevices(): Promise<LinkedDevice[]>;
  /**
   * What this node calls itself in the personal space's device list, or null
   * to clear it. At most 64 UTF-8 bytes once trimmed. Kept in the engine's
   * sealed store, so it survives a reload.
   */
  setDeviceName(name: string | null): Promise<void>;
  /** `ephemeral` as for sendMessage, to every member holding a live link. */
  sendGroupMessage(groupId: string, content: string, options?: SendOptions): Promise<string[]>;
  /** Registers a service this device offers. */
  registerService(
    serviceId: string,
    options?: { version?: string; capabilities?: Record<string, string> },
  ): Promise<void>;
  /** Unregisters a service; every subscription on it ends. */
  unregisterService(serviceId: string): Promise<boolean>;
  /**
   * Subscribes to a provider's topic (ADR 0035); resolves to the subscription
   * id. Every subscription frame is sealed in the 1:1 session.
   *
   * `topic` may be a pattern, `"prefix*"` or `"*"`: every matching topic in
   * the mode, up to 64, each update naming its own. `keys` limits a `latest`
   * subscription to those keys, each exact or a prefix ending in `*`; the
   * provider applies it.
   */
  subscribeService(
    provider: string,
    serviceId: string,
    topic: string,
    options?: { mode?: SubscriptionMode; params?: string; keys?: string[] },
  ): Promise<string>;
  unsubscribeService(subId: string): Promise<boolean>;
  /** Asks the provider for the whole state again, now. */
  resyncServiceSubscription(subId: string): Promise<void>;
  serviceSubscriptions(): Promise<ServiceSubscriptionInfo[]>;
  /** Who may subscribe to a service; `restricted` asks this page. */
  setServiceSubscriptionPolicy(serviceId: string, policy: SubscriptionPolicy): Promise<void>;
  acceptServiceSubscription(subId: string): Promise<void>;
  rejectServiceSubscription(subId: string, reason?: string): Promise<void>;
  endServiceSubscription(subId: string, reason?: string): Promise<void>;
  /** With a `key` the topic is `latest`; without one it is `log`. */
  publishServiceUpdate(
    serviceId: string,
    topic: string,
    body: string,
    options?: { key?: string | null },
  ): Promise<ServicePublishReport>;
  setServiceTopicCheckpoint(serviceId: string, topic: string, body: string): Promise<void>;
  clearServiceTopic(serviceId: string, topic: string): Promise<void>;
  serviceSubscribers(serviceId?: string | null): Promise<ServiceSubscriberInfo[]>;
  /** The durable logs' costs, or null for a node in memory. */
  stats(): Promise<{ mls: LogStats; protocol_state: LogStats } | null>;
  /** A fresh NostrSignaller room code: eighty bits a person can read out. */
  newRoom(): Promise<string>;
  /** NostrSignaller's half in the worker: the relay REQ text for a room. */
  signalSubscription(room: string, subscriptionId: string): Promise<string>;
  /** A sealed, signed relay EVENT text carrying one connection code. */
  signalEvent(room: string, role: "offer" | "answer", session: string, code: string): Promise<string>;
  /** The signal a relay message carries for the room, or null. */
  signalOpen(
    room: string,
    message: string,
  ): Promise<{ role: "offer" | "answer"; session: string; code: string; freshUntilMs: number } | null>;
  /** NearbyRoom's half in the worker (W13). */
  nearbyOpen(network: string, label: string): Promise<{ id: number; key: string }>;
  nearbySubscription(id: number, subscriptionId: string): Promise<string>;
  nearbyPresence(id: number): Promise<string>;
  nearbyOffer(id: number, to: string, session: string, code: string): Promise<string>;
  nearbyAnswer(id: number, to: string, session: string, code: string): Promise<string>;
  nearbyOpenMessage(
    id: number,
    message: string,
  ): Promise<{
    kind: "presence" | "offer" | "answer";
    peer: string;
    label: string;
    session: string | null;
    code: string | null;
    createdAtMs: number;
    freshUntilMs: number;
  } | null>;
  nearbyClose(id: number): Promise<void>;
  /** BluetoothCarrier's half in the worker (W14). */
  bleHello(): Promise<Uint8Array>;
  bleAppTag(): Promise<Uint8Array>;
  bleVerify(deviceId: Uint8Array, identity: Uint8Array): Promise<string>;
  bleLinkUp(peer: string, maxPayload: number): Promise<void>;
  bleFragmentReceived(peer: string, bytes: Uint8Array): Promise<void>;
  bleLinkDown(peer: string): Promise<void>;
  /**
   * Where the engine's outbound Bluetooth fragments go; BluetoothCarrier sets
   * it. `close` runs once when the node stops or fails. Throws when another
   * carrier holds it; `null` gives it back.
   */
  setBluetoothSink(sink: { write(peer: string, bytes: Uint8Array): void | Promise<unknown>; close(): void } | null): void;
  /** Registers a carrier the page opened; resolves to its link id. */
  openLink(carrier: PageCarrier): Promise<number>;
  /** Bytes the carrier delivered; resolves to the reason it was closed, if it was. */
  linkReceived(link: number, bytes: Uint8Array): Promise<string | undefined>;
  /** The carrier closed. */
  closeLink(link: number): Promise<void>;
  /** Stops the node; every later call rejects. */
  stop(): Promise<void>;
  /** Ends the worker at once, as a crash would. */
  terminate(): void;
}

/**
 * WebRTC links between devices, set up with two codes: the offering side
 * shows a code and reads the answer back, by hand or through a
 * NostrSignaller. With no ICE servers (the default) links stay on the local
 * network; `iceServers` names STUN and TURN servers for networks where
 * devices cannot reach each other directly.
 */
export class WebRtcCarrier extends EventTarget {
  /**
   * `disconnectedMs` (default 15000) is how long a connection may stay
   * "disconnected" before the carrier closes it and the engine reports the
   * peer lost. `Infinity` leaves it to the browser, which may never decide.
   */
  constructor(node: OfflineNode, options?: { iceServers?: RTCIceServer[]; disconnectedMs?: number });
  offer(): Promise<OfferedConnection>;
  answer(offerCode: string): Promise<AnsweredConnection>;
  /**
   * Dials a native device's WebRTC Direct listener from the code it shows
   * (W16): the code's text (a whole URL, a `#fragment` or a bare fragment)
   * or what `parseDirectCode` returned. Resolves once the data channel is
   * open. The link's preamble must prove the code's `address`, or the
   * engine closes it and announces nothing. Closes this carrier's earlier
   * dialled connection to the same address once the channel opens (a dial
   * that fails leaves it as it was; one still setting up is abandoned at
   * once), and uses no ICE server.
   * Rejects, closing the connection, on a refused code, on a connection
   * that fails (a certificate that does not match the code fails DTLS:
   * `state` "failed") or closes first (`state` "closed"), or when the
   * channel has not opened within `timeoutMs` (default 15000; `state`
   * "timeout"). A listener that does not admit the dial answers nothing.
   */
  dial(code: string | DirectCode, options?: { timeoutMs?: number }): Promise<DialledConnection>;
  close(): void;
}

/** What `dial()` resolves to. */
export interface DialledConnection {
  /** The code's address, which the link's preamble proved or will close on. */
  address: string;
  close(): void;
}

/** A dial code, as `parseDirectCode` read it. */
export interface DirectCode {
  /** The listener's IP literal: IPv4 dotted decimal or RFC 5952 IPv6, no brackets. */
  host: string;
  /** The listener's UDP port. */
  port: number;
  /** SHA-256 of the listener's DER certificate, 32 bytes. */
  certhash: Uint8Array;
  /** The listener's ICE username fragment. */
  ufrag: string;
  /** The listener's ICE password. */
  password: string;
  /** The listener's `off1…` address, the claim the link's preamble must prove. */
  address: string;
}

/**
 * Why `parseDirectCode` refused a code: an Error named "DirectCodeError"
 * whose `reason` names the rule, as the conformance vectors do, and whose
 * `key` names the key for a missing or repeated one.
 */
export interface DirectCodeError extends Error {
  reason:
    | "too_long"
    | "percent_encoded"
    | "malformed"
    | "missing_key"
    | "repeated_key"
    | "unsupported_version"
    | "host_not_literal"
    | "host_loopback"
    | "host_not_local"
    | "port"
    | "certhash"
    | "ufrag"
    | "password"
    | "address";
  key?: string;
}

/**
 * Reads a dial code (docs/spec/stream-framing.md, "The dial code") from a
 * whole URL, a `#fragment` or a bare fragment, under every rule the format
 * states. Throws a DirectCodeError naming the rule a code breaks. A page
 * that read the code from its own address bar should remove it with
 * `history.replaceState`: it admits dials for as long as its listener is
 * open.
 */
export function parseDirectCode(input: string): DirectCode;

/** What `offer()` resolves to: show `code`, then pass the answer to `accept`. */
export interface OfferedConnection {
  code: string;
  accept(answerCode: string): Promise<void>;
  close(): void;
}

/** What `answer()` resolves to: show `code` to the device that offered. */
export interface AnsweredConnection {
  code: string;
  close(): void;
}

/**
 * The detail of a WebRtcCarrier `connection` event, one per change of state.
 * "disconnected" means the last connectivity checks went unanswered and may
 * recover; the connection closes, and the engine reports the peer lost, when
 * the browser gives up ("failed": in Chrome 10 s after "disconnected", 15 s
 * after the last answered check) or when it has stayed "disconnected" for
 * the carrier's `disconnectedMs`, whichever comes first. "closed" comes
 * once, at the end.
 * Events start once `offer()`, `answer()` or `dial()` has resolved; a call that
 * rejects, including one whose connection closed while it gathered, reports
 * nothing.
 */
export interface ConnectionStateDetail {
  state: "connected" | "disconnected" | "closed";
  connection: OfferedConnection | AnsweredConnection | DialledConnection;
}

/** A connection one side of a NostrSignaller room made. */
export interface SignalledConnection {
  close(): void;
}

/**
 * WebRTC signalling through Nostr relays by room code (W11). The room code is
 * a shared secret, not an identity: who is on a link is what the engine's
 * session proves.
 */
export class NostrSignaller {
  /**
   * `keepAliveMs` (default 60000) is how often a hosted room asks each relay
   * to confirm its subscription, dropping and redialling one that does not.
   * A relay has the lesser of ten seconds and `keepAliveMs` to confirm.
   */
  constructor(node: OfflineNode, options: { relays: string[]; keepAliveMs?: number });
  newRoom(): Promise<string>;
  /**
   * Answers every device that joins `room`; resolves once listening. Until
   * it is closed the room redials a relay that drops, with backoff, and
   * probes the live ones, at once when the page comes back online or into
   * view, so it outlasts a device that slept or changed networks. A room
   * whose node stops closes itself.
   */
  host(
    room: string,
    carrier: WebRtcCarrier,
    options?: { onConnection?(connection: SignalledConnection): void },
  ): Promise<{ room: string; close(): void }>;
  /** Joins the device hosting `room`; rejects when no answer comes in time. */
  join(room: string, carrier: WebRtcCarrier, options?: { timeoutMs?: number }): Promise<SignalledConnection>;
}

/** A device announced in a nearby room. */
export interface NearbyPeer {
  /** Its key in this room; what `connect` takes. Not an identity. */
  peer: string;
  /** The label its application chose. A claim, not a name anyone checked. */
  label: string;
  /** When this device last heard it, in milliseconds since the epoch. */
  seenAt: number;
}

export interface NearbyRoomOptions {
  /** The relays to use, as ws:// or wss:// URLs. Required: the SDK names none. */
  relays: string[];
  /**
   * Servers to learn the network's public address from, with at least one
   * STUN server. Required unless `network` is given. The SDK names none.
   */
  iceServers?: RTCIceServer[];
  /** The network's public address, when the application already knows it. */
  network?: string;
  /** What this device is shown as to the others. At most 64 characters. */
  label?: string;
  /**
   * Decides every offer this device receives. Anyone who can guess the
   * network's address can offer, so ask the person; only `true` answers.
   * `signal` aborts when the offer stops being fresh or the room closes:
   * take the question down then, as nobody is waiting for the answer. A
   * session is asked about once; its repeats are not asked again.
   */
  admit(offer: { peer: string; label: string; signal: AbortSignal }): boolean | Promise<boolean>;
}

/**
 * The devices behind this network's public address for one application,
 * found through Nostr relays (W13). Each one announces a room key and a
 * label, sees the others in `peers`, and links over WebRTC to the one its
 * person picks. The room is weak by construction: anyone who can guess the
 * address can read who is present and offer, and none can read a
 * connection code, which is sealed to one device's key. A `peers` event
 * carries the list whenever it changes. A `full` event carries `{ peer,
 * label }` for an offer dropped because sixteen were already waiting on
 * `admit`.
 */
export class NearbyRoom extends EventTarget {
  constructor(node: OfflineNode, carrier: WebRtcCarrier, options: NearbyRoomOptions);
  /** The devices present now, newest first. */
  readonly peers: NearbyPeer[];
  /** This device's key in the room, once open. */
  readonly key: string | null;
  /** Learns the address, subscribes, and starts announcing. A room opens once. */
  open(): Promise<NearbyRoom>;
  /** Links to `peer` once it admits this device; rejects when it does not answer. */
  connect(peer: string, options?: { timeoutMs?: number }): Promise<SignalledConnection>;
  /** Stops announcing and answering; links already made stay up. */
  close(): void;
}

/**
 * The network's public address, from a server-reflexive candidate: IPv4 when
 * one arrives, else IPv6 after waiting `settleMs` for an IPv4 one.
 */
export function publicAddress(
  iceServers: RTCIceServer[],
  options?: { timeoutMs?: number; settleMs?: number },
): Promise<string>;

/**
 * A Bluetooth LE carrier over Web Bluetooth (W14): this page as a GATT
 * central to phones and boards running the SDK as a peripheral. Chromium
 * only. The page is never discoverable: every link starts from a person
 * picking a device in the browser's chooser, inside a user gesture, or from a
 * device this origin was granted before. Start the node with `ble: true`.
 * A `connection` event carries `{ peer, state: "connected" | "closed" }`.
 */
export class BluetoothCarrier extends EventTarget {
  /**
   * `bluetooth` defaults to `navigator.bluetooth`. A write still pending after
   * `writeTimeoutMs` (default 10 000) closes its link, since the node holds
   * every link's output while one has four writes unsettled. One carrier per
   * node: throws while another carrier on `node` has not been released.
   */
  constructor(node: OfflineNode, options?: { bluetooth?: unknown; writeTimeoutMs?: number });
  /** Whether this browser exposes Web Bluetooth at all. */
  static readonly supported: boolean;
  /** The addresses linked now. */
  readonly peers: string[];
  /** Opens the chooser and links the device picked; call inside a user gesture. */
  request(): Promise<string>;
  /** Devices this origin was granted before, where the browser remembers them. */
  known(): Promise<unknown[]>;
  /**
   * Links a device; resolves to the address its identity proves. Rejects for
   * a device that does not verify, serves no Hello, refuses the hello, or
   * disconnects before the link is up.
   */
  connect(device: unknown): Promise<string>;
  /** Closes the link to `peer` and reports it lost at once. */
  close(peer: string): void;
  closeAll(): void;
  /** Closes every link and gives the node's Bluetooth back to another carrier. */
  release(): void;
}

/** How a topic treats its updates: state per key, or every event in order. */
export type SubscriptionMode = "latest" | "log";

/** Who may subscribe to a service. */
export type SubscriptionPolicy =
  | { kind: "restricted" }
  | { kind: "accept_all" }
  | { kind: "rules"; allowPeers?: string[]; allowGroups?: string[]; fallback?: "ask" | "reject" };

/** What one publish did, per subscriber. */
export interface ServicePublishReport {
  subscribers: number;
  sentLive: number;
  queued: number;
  coalesced: number;
  failed: number;
}

/** A subscription this device holds on another. */
export interface ServiceSubscriptionInfo {
  subId: string;
  provider: string;
  serviceId: string;
  topic: string;
  mode: SubscriptionMode;
  state: "pending" | "active" | "paused" | "ended";
  /** The `latest` keys asked for; empty for every key. */
  keys: string[];
  /** The topics heard of: the topic itself, or each one a pattern matched. */
  topics: string[];
}

/** A subscription another device holds on this one. */
export interface ServiceSubscriberInfo {
  subId: string;
  subscriber: string;
  serviceId: string;
  topic: string;
  mode: SubscriptionMode;
  state: "pending" | "active";
  params: string;
  /** The `latest` keys the subscriber asked for; empty for every key. */
  keys: string[];
}
