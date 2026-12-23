// The page's handle on a node running in its own worker.

export { WebRtcCarrier } from "./webrtc.js";
export { parseDirectCode } from "./direct-code.js";
export { NostrSignaller } from "./nostr-signal.js";
export { NearbyRoom, publicAddress } from "./nearby.js";
export { BluetoothCarrier } from "./bluetooth.js";
import { checkRelays } from "./nostr-relays.js";

/// `appLabel`, or `appId`, its name before 0.35. Only the name changed: the
/// value still scopes the node's traffic, its storage and the tab carrier's
/// channel, so an app that shipped must keep passing the same string. Both
/// names with different values is refused rather than one silently winning,
/// since a wrong guess would start the app on fresh storage. `null` under
/// either name counts as not set.
let warnedAppId = false;
function resolveAppLabel(rawAppLabel, rawAppId) {
  const appLabel = rawAppLabel ?? undefined;
  const appId = rawAppId ?? undefined;
  if (appLabel !== undefined && appId !== undefined && appLabel !== appId) {
    throw new Error(
      `appLabel "${appLabel}" and appId "${appId}" disagree; appId is the old name of appLabel, set only appLabel`,
    );
  }
  if (appLabel === undefined && appId !== undefined && !warnedAppId) {
    warnedAppId = true;
    console.warn(
      "[OfflineProtocol] appId on the mesh is now appLabel. Your App ID (app_…) from the dashboard is what turns on telemetry.",
    );
  }
  const label = appLabel ?? appId;
  if (!label) throw new Error("appLabel is required");
  return label;
}

/// A value as the definition's JSON text, for the engine to decode. The one
/// liberty taken: a `bytes` value may be any typed array, a DataView or an
/// ArrayBuffer, written as the array of its bytes the definition names, the
/// rule the worker applies to attachment bytes. JSON.stringify would write a
/// typed array as an object keyed by index and an ArrayBuffer as `{}`, and
/// `Array.from` copies a view's elements rather than its bytes: a DataView,
/// which has none, would cross as an empty value with no error.
function valueJson(value) {
  return JSON.stringify(value, (_, v) => {
    if (v instanceof ArrayBuffer) return Array.from(new Uint8Array(v));
    if (ArrayBuffer.isView(v)) return Array.from(new Uint8Array(v.buffer, v.byteOffset, v.byteLength));
    return v;
  });
}

/// Replicated documents (W17): `node.data`. A space is the MLS scope it is
/// named for, a 1:1 peer's address or a group's id, and the engine derives
/// it on both ends, so a document a page writes in a phone's address
/// arrives on the phone in the page's. Values are the definition's
/// `{ kind, value }` objects, or `{ kind: "attachment", hash, size, name?,
/// mime? }`, and read back the same on every binding. Edits are neither
/// durable nor replicated until `flush`: flush on a short throttle while a
/// person edits (at most about twice a second) and when editing stops.
/// Stopping the node flushes every open document. Changes and attachment
/// traffic arrive as `data_*` events on the node.
class DataStore {
  #call;

  constructor(call) {
    this.#call = call;
  }

  /// Creates a document, or does nothing if it already exists.
  createDoc(spaceId, docId) {
    return this.#call("dataCreateDoc", { spaceId, docId });
  }

  /// Drops this device's copy; the peers keep theirs and the next exchange
  /// refills it. `removeDoc` removes it from the room.
  deleteDoc(spaceId, docId) {
    return this.#call("dataDeleteDoc", { spaceId, docId });
  }

  /// Removes a document from every replica of its space. A concurrent edit
  /// wins, and comes back as `data_changed`.
  removeDoc(spaceId, docId) {
    return this.#call("dataRemoveDoc", { spaceId, docId });
  }

  removeSpace(spaceId) {
    return this.#call("dataRemoveSpace", { spaceId });
  }

  /// The documents this device wants in a space: names, each optionally
  /// ending in "*". Not persisted; `start({ data: { interest } })` declares
  /// it before the engine's start-up exchange.
  setInterest(spaceId, patterns) {
    return this.#call("dataSetInterest", { spaceId, patterns });
  }

  listDocs(spaceId) {
    return this.#call("dataListDocs", { spaceId });
  }

  listSpaces() {
    return this.#call("dataListSpaces");
  }

  mapSet(spaceId, docId, collection, key, value) {
    return this.#call("dataMapSet", { spaceId, docId, collection, key, value: valueJson(value) });
  }

  mapDelete(spaceId, docId, collection, key) {
    return this.#call("dataMapDelete", { spaceId, docId, collection, key });
  }

  /// The value, or null when the key is absent.
  mapGet(spaceId, docId, collection, key) {
    return this.#call("dataMapGet", { spaceId, docId, collection, key });
  }

  listPush(spaceId, docId, collection, value) {
    return this.#call("dataListPush", { spaceId, docId, collection, value: valueJson(value) });
  }

  listDelete(spaceId, docId, collection, index, count) {
    return this.#call("dataListDelete", { spaceId, docId, collection, index, count });
  }

  listLength(spaceId, docId, collection) {
    return this.#call("dataListLength", { spaceId, docId, collection });
  }

  /// `position` is a character offset, not a byte offset.
  textInsert(spaceId, docId, collection, position, text) {
    return this.#call("dataTextInsert", { spaceId, docId, collection, position, text });
  }

  textDelete(spaceId, docId, collection, position, count) {
    return this.#call("dataTextDelete", { spaceId, docId, collection, position, count });
  }

  textValue(spaceId, docId, collection) {
    return this.#call("dataTextValue", { spaceId, docId, collection });
  }

  counterIncrement(spaceId, docId, collection, amount) {
    return this.#call("dataCounterIncrement", { spaceId, docId, collection, amount });
  }

  counterValue(spaceId, docId, collection) {
    return this.#call("dataCounterValue", { spaceId, docId, collection });
  }

  /// The document's state as plain JSON: the half of the escape hatch that
  /// needs no SDK to read.
  docJson(spaceId, docId) {
    return this.#call("dataDocJson", { spaceId, docId });
  }

  /// The document's full history, engine-encoded, as a Uint8Array.
  exportRaw(spaceId, docId) {
    return this.#call("dataExportRaw", { spaceId, docId });
  }

  /// Persists the document's pending edits and pushes them to its space.
  flush(spaceId, docId) {
    return this.#call("dataFlush", { spaceId, docId });
  }

  flushAll() {
    return this.#call("dataFlushAll");
  }

  /// The compacted size of a document, in bytes.
  docSize(spaceId, docId) {
    return this.#call("dataDocSize", { spaceId, docId });
  }

  /// Deletes every record the data layer owns on this device. It records no
  /// removal: a peer that holds a document hands it back. `removeSpace`
  /// clears the room.
  wipeAll() {
    return this.#call("dataWipeAll");
  }

  /// The hash an attachment reference names `bytes` by. Compute it here: two
  /// spellings of one address are two addresses.
  attachmentHash(bytes) {
    return this.#call("dataAttachmentHash", { bytes });
  }

  /// Asks the peer a 1:1 space is named after for a reference's bytes. The
  /// answer is `data_attachment_received` (the bytes in `data`, base64) or
  /// `data_attachment_unavailable`.
  fetchAttachment(spaceId, hash) {
    return this.#call("dataFetchAttachment", { spaceId, hash });
  }

  /// Asks one member of a group space; at most 1 MiB.
  fetchAttachmentFrom(spaceId, peerId, hash) {
    return this.#call("dataFetchAttachmentFrom", { spaceId, peerId, hash });
  }

  /// Answers `data_attachment_requested` with the bytes, which must hash to
  /// `hash`. The application holds blobs; the SDK keeps no copy.
  provideAttachment(spaceId, peerId, hash, bytes) {
    return this.#call("dataProvideAttachment", { spaceId, peerId, hash, bytes });
  }

  /// Answers `data_attachment_requested` with a refusal, so the asker is not
  /// left waiting out a timeout.
  declineAttachment(spaceId, peerId, hash) {
    return this.#call("dataDeclineAttachment", { spaceId, peerId, hash });
  }
}

export class OfflineNode extends EventTarget {
  #worker;
  #next = 1;
  #pending = new Map();
  #failed = null;
  #appId;
  #instance;
  #tabs;
  // link -> { send(bytes), close() }: the page's carriers.
  #links = new Map();
  // { write(peer, bytes), close() }: where Bluetooth fragments go (W14).
  #bleSink = null;
  #onPageHide = () => this.#worker.postMessage({ id: 0, op: "stop" });
  // A page restored from the back-forward cache had its node stopped on
  // pagehide; say so once rather than leave a node that answers nothing.
  #onPageShow = (event) => {
    if (event.persisted) this.#fail("the page was restored after its node stopped");
  };

  constructor(worker, { appId, instance, tabs }) {
    super();
    this.#worker = worker;
    this.#appId = appId;
    this.#instance = instance;
    this.#tabs = tabs;
    this.#worker.onmessage = ({ data }) => this.#receive(data);
    // A worker that fails to load or throws outside a call ends here. Without
    // it every call in flight would wait for a reply that never comes.
    this.#worker.onerror = (event) => {
      event.preventDefault?.();
      this.#fail(event.message || "the node's worker failed");
    };
    this.#worker.onmessageerror = () => this.#fail("the node's worker sent an unreadable message");
    this.address = null;
    this.data = new DataStore((op, args) => this.#call(op, args));
  }

  /// Starts a node in a new module worker and resolves once it has an address.
  ///
  /// `storage` is "durable" (the default: the identity and groups outlive the
  /// worker, in sealed origin-private files) or "memory" (a new device every
  /// start). `tabs: false` leaves out the carrier between this origin's tabs,
  /// for a node that links only through carriers the page attaches.
  ///
  /// `nostr: { relays, coldContact, usernameDiscovery }` adds the Nostr
  /// transport over the relays the application names (W12). The SDK names
  /// none, so `relays` is required. `coldContact` (default on) publishes key
  /// packages so a device that knows only this node's address can reach it;
  /// `usernameDiscovery` (default off) publishes `profile` as a username.
  ///
  /// `ble: true` adds the Bluetooth LE slot, which a BluetoothCarrier on this
  /// page drives over Web Bluetooth (W14): Chromium only, as a central.
  ///
  /// `data: { interest: { [spaceId]: patterns } }` declares which documents
  /// this device wants in each space before the engine's start-up exchange
  /// (see `node.data.setInterest`); a refused pattern rejects the start.
  ///
  /// `signal` aborts a start that has not finished: its worker ends, and with
  /// it the account's lock or its place in the queue for one (W8), and the
  /// start rejects with the signal's reason. A start left to finish would
  /// hold the account at least until it had replayed the logs.
  static async start({
    appLabel,
    appId: oldAppId,
    profile = "default",
    storage = "durable",
    tabs = true,
    nostr,
    ble = false,
    data,
    workerUrl,
    wasm,
    signal,
  } = {}) {
    const appId = resolveAppLabel(appLabel, oldAppId);
    signal?.throwIfAborted();
    if (nostr !== undefined) checkRelays(nostr?.relays);
    const interest = data?.interest;
    // A Map or an array would spread to no spaces or to spaces named "0",
    // "1", ...: the start would succeed with the real space unnarrowed,
    // which is the whole-space replication a refused pattern prevents.
    if (interest !== undefined && (interest === null || Object.getPrototypeOf(interest) !== Object.prototype)) {
      throw new TypeError("data.interest must be a plain object of space id to an array of patterns");
    }
    if (storage === "durable") {
      // Best effort: without it the browser may evict the origin's files
      // under storage pressure, identity included. Never awaited: Firefox
      // answers by asking the user, and the promise stays pending until they
      // do, so a node that waited for it would not start while the prompt
      // is ignored (or ever, in a headless browser).
      navigator.storage?.persist?.().catch(() => false);
    }
    const url = workerUrl ?? new URL("./worker.js", import.meta.url);
    const instance = crypto.randomUUID();
    const node = new OfflineNode(new Worker(url, { type: "module" }), { appId, instance, tabs });
    const abort = () => node.#fail("the start was aborted");
    signal?.addEventListener("abort", abort, { once: true });
    try {
      node.address = await node.#call("start", {
        appId,
        profile,
        storage,
        tabs,
        instance,
        wasm,
        ble: Boolean(ble),
        data: interest === undefined ? undefined : { interest: { ...interest } },
        // The worker applies the defaults; it is the one place that does.
        nostr:
          nostr === undefined
            ? undefined
            : {
                relays: [...nostr.relays],
                coldContact: nostr.coldContact,
                usernameDiscovery: nostr.usernameDiscovery,
              },
      });
    } catch (error) {
      // The worker kept nothing (no engine, lock or handle), but it is still
      // a running worker with a module in it.
      node.#worker.terminate();
      throw signal?.aborted ? signal.reason : error;
    } finally {
      signal?.removeEventListener("abort", abort);
    }
    addEventListener("pagehide", node.#onPageHide);
    addEventListener("pageshow", node.#onPageShow);
    return node;
  }

  /// `ephemeral: true` sends once over the live link and never retries:
  /// for state the next send replaces, such as a game's positions. It fails
  /// at once with no link or no session (docs/bridges/web.md, W10).
  /// `expiresAtMs` is the time after which the message is not worth
  /// delivering (W19).
  sendMessage(to, content, { ephemeral = false, expiresAtMs } = {}) {
    return this.#call("sendMessage", { to, content, ephemeral, expiresAtMs });
  }

  /// Takes back a message that has not been delivered. Resolves with whether
  /// this device still held it; a copy that already left is not recalled (W19).
  cancelOutgoingMessage(messageId) {
    return this.#call("cancelOutgoingMessage", { messageId });
  }

  createGroup(name) {
    return this.#call("createGroup", { name });
  }

  inviteToGroup(groupId, member) {
    return this.#call("inviteToGroup", { groupId, member });
  }

  /// Removes a member from a group this device administers. The others move
  /// to a new epoch the removed member holds no keys for.
  removeFromGroup(groupId, member) {
    return this.#call("removeFromGroup", { groupId, member });
  }

  /// The group's members and epoch, or null for a group this device does
  /// not hold.
  groupInfo(groupId) {
    return this.#call("groupInfo", { groupId });
  }

  // Device linking (ADR 0042, W18). A personal space is a group only this
  // user's devices join; its id is a data space on every one of them.

  /// Creates this device's personal space, or resolves with the one it has.
  createPersonalSpace() {
    return this.#call("createPersonalSpace", {});
  }

  /// This device's personal space id, or null when it has none.
  personalSpaceId() {
    return this.#call("personalSpaceId", {});
  }

  /// A one-time code another of this user's devices passes to
  /// linkDeviceWithCode. Whoever presents it first is admitted; ending this
  /// node's worker (a reload, a closed tab) revokes it.
  createDeviceLinkCode(options = {}) {
    // A bare number, the React Native shape, would destructure to no
    // lifetime and issue the 600 s default: a longer exposure than asked.
    if (options === null || Object.getPrototypeOf(options) !== Object.prototype) {
      return Promise.reject(new TypeError("createDeviceLinkCode takes { ttlSecs }, not a bare lifetime"));
    }
    return this.#call("createDeviceLinkCode", { ttlSecs: options.ttlSecs });
  }

  /// Asks the device that issued `code` to admit this one. Resolves with its
  /// address once the request is queued; the outcome is `device_linked` or
  /// `device_link_refused`.
  linkDeviceWithCode(code) {
    return this.#call("linkDeviceWithCode", { code });
  }

  /// Every device in the personal space, this one included, sorted.
  listLinkedDevices() {
    return this.#call("listLinkedDevices", {});
  }

  /// Removes a device from the personal space; this node's own address
  /// leaves it.
  unlinkDevice(deviceAddress) {
    return this.#call("unlinkDevice", { deviceAddress });
  }

  /// Every device in the personal space with its name and last activity.
  linkedDevices() {
    return this.#call("linkedDevices", {});
  }

  /// What this node calls itself in the personal space; null clears it.
  setDeviceName(name) {
    return this.#call("setDeviceName", { name });
  }

  /// `ephemeral` as for sendMessage, to every member holding a live link.
  sendGroupMessage(groupId, content, { ephemeral = false, expiresAtMs } = {}) {
    // Refused, not ignored: dropping it would send a message that never
    // expires to a caller who asked for one that does.
    if (expiresAtMs !== undefined && expiresAtMs !== null) {
      return Promise.reject(new TypeError("a group message cannot carry expiresAtMs"));
    }
    return this.#call("sendGroupMessage", { groupId, content, ephemeral });
  }

  // Services and subscriptions (ADR 0035). Every subscription frame is
  // sealed in the 1:1 session, with no plaintext fallback. Updates arrive as
  // `service_update_received`, state changes as
  // `service_subscription_changed`, and a subscriber waiting for this page's
  // decision as `service_subscribe_received`.

  registerService(serviceId, { version = "", capabilities = {} } = {}) {
    return this.#call("registerService", { serviceId, version, capabilities });
  }

  unregisterService(serviceId) {
    return this.#call("unregisterService", { serviceId });
  }

  /// `mode` is "latest" (state, one current value per key) or "log" (every
  /// event, in order). `topic` may be a pattern, "prefix*" or "*": every
  /// matching topic in the mode, each update naming its own. `keys` limits a
  /// "latest" subscription to those keys (exact, or a prefix ending in "*").
  /// Resolves to the subscription id its events carry.
  subscribeService(provider, serviceId, topic, { mode = "latest", params = "", keys = [] } = {}) {
    return this.#call("subscribeService", { provider, serviceId, topic, mode, params, keys });
  }

  unsubscribeService(subId) {
    return this.#call("unsubscribeService", { subId });
  }

  /// Asks the provider for the whole state again, now.
  resyncServiceSubscription(subId) {
    return this.#call("resyncServiceSubscription", { subId });
  }

  serviceSubscriptions() {
    return this.#call("serviceSubscriptions");
  }

  /// `{ kind: "restricted" }` (the default: this page is asked),
  /// `{ kind: "accept_all" }`, or `{ kind: "rules", allowPeers, allowGroups,
  /// fallback: "ask" | "reject" }`.
  setServiceSubscriptionPolicy(serviceId, policy) {
    return this.#call("setServiceSubscriptionPolicy", { serviceId, policy });
  }

  acceptServiceSubscription(subId) {
    return this.#call("acceptServiceSubscription", { subId });
  }

  rejectServiceSubscription(subId, reason = "") {
    return this.#call("rejectServiceSubscription", { subId, reason });
  }

  endServiceSubscription(subId, reason = "") {
    return this.#call("endServiceSubscription", { subId, reason });
  }

  /// With a `key` the topic is `latest`; without one it is `log`.
  publishServiceUpdate(serviceId, topic, body, { key = null } = {}) {
    return this.#call("publishServiceUpdate", { serviceId, topic, key, body });
  }

  setServiceTopicCheckpoint(serviceId, topic, body) {
    return this.#call("setServiceTopicCheckpoint", { serviceId, topic, body });
  }

  clearServiceTopic(serviceId, topic) {
    return this.#call("clearServiceTopic", { serviceId, topic });
  }

  serviceSubscribers(serviceId = null) {
    return this.#call("serviceSubscribers", { serviceId });
  }

  /// Starts a session with `address`: "created" (the Welcome went out now),
  /// "existing", or "pending" while its key package has not arrived. On a
  /// node with relays, the engine has asked them for the packages the device
  /// published, and `secure_session_established` follows. A message sent
  /// meanwhile waits for the session, so calling this first is optional.
  establishSecureSession(address) {
    return this.#call("establishSecureSession", { address });
  }

  /// Looks a username up in the directory the relays hold (W12). Resolves
  /// once the lookup is under way; the answer is one `username_resolved`
  /// event carrying every device that claims the name. A name is a claim,
  /// not an identity: show the person the whole set, and keep the address
  /// they choose.
  resolveUsername(username) {
    return this.#call("resolveUsername", { username });
  }

  /// An invite naming this device (base64url): its address and key, and an
  /// optional petname that `sign: true` binds to the key.
  createInvite({ petname, sign = false } = {}) {
    return this.#call("createInvite", { petname, sign });
  }

  /// Opens an invite: `{ address, publicKey, petname, signed }`, the address
  /// checked to derive from the key. Rejects an invite that does not verify.
  parseInvite(blob) {
    return this.#call("parseInvite", { blob });
  }

  /// A fresh room code for NostrSignaller: eighty bits a person can read out.
  newRoom() {
    return this.#call("signalNewRoom");
  }

  /// NostrSignaller's half in the worker (W11): the relay REQ text for a
  /// room, a sealed and signed EVENT text, and the signal a relay message
  /// carries (`{ role, session, code, freshUntilMs }`, where `freshUntilMs` is
  /// when the offer stops being fresh, or null for anything else).
  signalSubscription(room, subscriptionId) {
    return this.#call("signalSubscription", { room, subscriptionId });
  }

  signalEvent(room, role, session, code) {
    return this.#call("signalEvent", { room, role, session, code });
  }

  signalOpen(room, message) {
    return this.#call("signalOpen", { room, message });
  }

  /// NearbyRoom's half in the worker (W13): open a room for this network's
  /// address under a label (`{ id, key }`), its REQ text, sealed EVENT texts,
  /// and what a relay message carries (`{ kind, peer, label, session, code,
  /// createdAtMs, freshUntilMs }`, or null).
  nearbyOpen(network, label) {
    return this.#call("nearbyOpen", { network, label });
  }

  nearbySubscription(id, subscriptionId) {
    return this.#call("nearbySubscription", { id, subscriptionId });
  }

  nearbyPresence(id) {
    return this.#call("nearbyPresence", { id });
  }

  nearbyOffer(id, to, session, code) {
    return this.#call("nearbyOffer", { id, to, session, code });
  }

  nearbyAnswer(id, to, session, code) {
    return this.#call("nearbyAnswer", { id, to, session, code });
  }

  nearbyOpenMessage(id, message) {
    return this.#call("nearbyOpenMessage", { id, message });
  }

  nearbyClose(id) {
    return this.#call("nearbyClose", { id });
  }

  /// The Bluetooth slot's half in the worker (W14), for BluetoothCarrier:
  /// this device's hello, this application's App tag, a peripheral's Device
  /// id and Identity checked (resolving to the address proved), a verified
  /// link announced with its write payload, a notified fragment, a link gone.
  bleHello() {
    return this.#call("bleHello");
  }

  bleAppTag() {
    return this.#call("bleAppTag");
  }

  bleVerify(deviceId, identity) {
    return this.#call("bleVerify", { deviceId, identity });
  }

  bleLinkUp(peer, maxPayload) {
    return this.#call("bleLinkUp", { peer, maxPayload });
  }

  bleFragmentReceived(peer, bytes) {
    return this.#call("bleFragmentReceived", { peer, bytes });
  }

  bleLinkDown(peer) {
    return this.#call("bleLinkDown", { peer }).catch(() => {});
  }

  /// Where the engine's outbound Bluetooth fragments go:
  /// `{ write(peer, bytes), close() }`, `close` called once when the node
  /// stops or fails. A `write` that returns a promise holds the next
  /// fragments until it settles, a few per peer at most, so a backlog stays
  /// in the engine, which can see it. One sink per node, which
  /// BluetoothCarrier takes: replacing a sink another carrier holds throws,
  /// since that carrier's links would go deaf with no error. `null` gives it
  /// back.
  setBluetoothSink(sink) {
    if (sink !== null && this.#bleSink !== null) {
      throw new Error("another BluetoothCarrier holds this node's Bluetooth; release() it first");
    }
    this.#bleSink = sink;
  }

  /// What the durable store has cost since the node started (flushes, log
  /// and live bytes, compactions per log), or null for a node in memory.
  stats() {
    return this.#call("stats");
  }

  /// Registers a carrier the page opened toward one other node. `send` puts
  /// bytes on it, in order; `close` closes it. Resolves to the link id the
  /// carrier reports its bytes and its close under.
  ///
  /// `expect`, for a carrier opened toward a known address (a dial code's,
  /// W16), is the address the other end's preamble must prove. The engine
  /// closes a link whose preamble proves anyone else and announces nothing,
  /// and refuses an `expect` that is not a canonical address.
  async openLink({ send, close, expect }) {
    const link = await this.#call("openLink", expect === undefined ? undefined : { expect });
    this.#links.set(link, { send, close });
    return link;
  }

  /// Bytes a page carrier delivered, in order. Resolves to the reason the
  /// engine closed the link, or undefined; on a reason the carrier has
  /// already been closed.
  async linkReceived(link, bytes) {
    const reason = await this.#call("linkReceived", { link, bytes });
    if (reason !== undefined && reason !== null) this.#closeCarrier(link);
    return reason ?? undefined;
  }

  /// A page carrier closed.
  closeLink(link) {
    this.#links.delete(link);
    return this.#call("closeLink", { link }).catch(() => {});
  }

  /// Stops the engine and ends its worker. Every later call rejects: the
  /// worker is gone, so a call that waited for its reply would wait for ever.
  /// No `fatal` event, as nothing failed.
  async stop() {
    removeEventListener("pagehide", this.#onPageHide);
    removeEventListener("pageshow", this.#onPageShow);
    try {
      await this.#call("stop");
    } finally {
      this.#failed ??= new Error("the node was stopped");
      this.#worker.terminate();
      this.#closeAllCarriers();
    }
  }

  /// Ends the worker at once, without stopping the engine: what a crash or a
  /// killed tab does. Everything the engine had acknowledged is durable, so
  /// starting a node again with the same `appLabel` and `profile` is the same
  /// device; a document edit not yet flushed is lost, as it is in a crash
  /// (W17). The tab carrier's other ends are told now, as the worker can no
  /// longer tell them.
  terminate() {
    this.#fail("the node was terminated");
  }

  /// Ends the node: rejects every call in flight and every later one, and
  /// dispatches one `fatal` event. The engine traps on a panic (W5); the
  /// recovery is to start the node again, which a durable store makes the
  /// same device.
  #fail(reason) {
    if (this.#failed) return;
    this.#failed = new Error(reason);
    removeEventListener("pagehide", this.#onPageHide);
    removeEventListener("pageshow", this.#onPageShow);
    for (const { reject } of this.#pending.values()) reject(this.#failed);
    this.#pending.clear();
    this.#worker.terminate();
    this.#sayByeForWorker();
    this.#closeAllCarriers();
    this.dispatchEvent(new CustomEvent("fatal", { detail: reason }));
  }

  // The tab carrier's `bye`, sent from the worker's carrier address.
  #sayByeForWorker() {
    if (!this.#tabs) return;
    try {
      const channel = new BroadcastChannel(`offline-protocol/${this.#appId}`);
      channel.postMessage({ type: "bye", from: this.#instance });
      channel.close();
    } catch {
      // Without a channel the other ends wait out their silence instead.
    }
  }

  #closeCarrier(link) {
    const carrier = this.#links.get(link);
    this.#links.delete(link);
    try {
      carrier?.close();
    } catch {
      // A carrier that throws on close is closed.
    }
  }

  #closeAllCarriers() {
    for (const link of [...this.#links.keys()]) this.#closeCarrier(link);
    const ble = this.#bleSink;
    this.#bleSink = null;
    try {
      ble?.close();
    } catch {
      // A carrier that throws on close is closed.
    }
  }

  #call(op, args) {
    if (this.#failed) return Promise.reject(this.#failed);
    const id = this.#next++;
    return new Promise((resolve, reject) => {
      this.#pending.set(id, { resolve, reject });
      this.#worker.postMessage({ id, op, args });
    });
  }

  #receive(message) {
    if (message.kind === "reply") {
      const pending = this.#pending.get(message.id);
      this.#pending.delete(message.id);
      if (message.error !== undefined) pending?.reject(new Error(message.error));
      else pending?.resolve(message.result);
    } else if (message.kind === "bleFragment") {
      // The worker pulls more only as writes finish (worker.js, flush), so
      // every write is reported, even one that threw: an unreported one holds
      // its slot, and four of them stop every link.
      let written;
      try {
        written = this.#bleSink?.write(message.peer, new Uint8Array(message.data));
      } finally {
        Promise.resolve(written)
          .catch(() => {})
          .finally(() => this.#call("bleWritten", { peer: message.peer }).catch(() => {}));
      }
    } else if (message.kind === "frame") {
      this.#links.get(message.link)?.send(new Uint8Array(message.data));
    } else if (message.kind === "linkClosed") {
      // The engine closed a page link on its own (a preamble that never came).
      this.#closeCarrier(message.link);
    } else if (message.kind === "event") {
      // One DOM event per engine event, named by its `type`
      // (message_received, neighbor_discovered, ...), with the engine's JSON
      // as `detail`.
      this.dispatchEvent(new CustomEvent(message.event.type, { detail: message.event }));
      this.dispatchEvent(new CustomEvent("event", { detail: message.event }));
    } else if (message.kind === "error") {
      this.dispatchEvent(new CustomEvent("error", { detail: message.message }));
    } else if (message.kind === "fatal") {
      this.#fail(message.message);
    }
  }
}
