// The engine's home: one dedicated worker per node.
//
// Invariants (docs/bridges/web.md):
// - The engine lives here and nowhere else. The page talks to it by message,
//   so nothing the page does can re-enter the engine while it holds its lock.
// - This file moves bytes. What a link's bytes mean (the identity preamble,
//   the frame boundary, one link per address) is decided in Rust, by
//   WebEngine.linkReceived and WebEngine.nextOutbound.
// - One tick every 100 ms, as both mobile bridges run: process, then close
//   every carrier the engine closed, then hand every queued frame to its
//   carrier, then every queued event to the page.
// - Links have one of two owners. The tab carrier lives here; every other
//   carrier (WebRTC, which exists only on the main thread) lives on the page,
//   which opens a link by message and gets its frames back by message. The
//   engine cannot tell them apart, and the page's carriers obey the same
//   rules: the bytes are opaque, and every close reaches the other end.
// - The Nostr transport's sockets live here too, beside the engine they
//   feed, when the application gives the node relays (W12). They are the
//   application's relays: nothing here names one.
// - Storage opens before the engine does (W8). A durable node holds its
//   account's lock and its four log handles until it stops or the worker
//   ends, and the store key is zeroed once the engine has it.
// - Replicated documents are the engine's and live in its store (W17).
//   Nothing here reads a value or a document; stopping the engine flushes
//   every open one before the store below it closes.
// - A trap is fatal (W5). A Rust panic aborts the module, and JavaScript sees
//   it as a catchable WebAssembly.RuntimeError, so a worker that caught it and
//   ticked on would drive a module whose state stopped mid-update. The worker
//   says so once and stops.

import init, {
  WebEngine,
  storageNamespace,
  signalNewRoom,
  signalSubscription,
  signalEvent,
  signalOpen,
  parseInvite,
  NearbyRoomKeys,
  bleAppTag,
  dataAttachmentHash,
} from "../pkg/offline_protocol_web.js";
import { openDurableStore } from "./store.js";
import { TabCarrier } from "./tab-carrier.js";
import { NostrRelays, checkRelays } from "./nostr-relays.js";

const TICK_MS = 100;

let engine = null;
let carrier = null;
let nostr = null;
let store = null;
let startedAppId = null;
// Open nearby rooms, by id (W13). A page holds a few at most.
const nearby = new Map();
let nextNearby = 1;
const MAX_NEARBY_ROOMS = 4;
let timer = null;
let dead = null;
// Links whose carrier is on the page.
const pageLinks = new Set();

// Stops everything after a trap. The page rejects every call in flight and
// every later one; the module is not called again.
function die(error) {
  dead = String(error?.message ?? error);
  clearInterval(timer);
  try {
    carrier?.close();
    nostr?.close();
    store?.close();
  } catch {
    // The carriers and the store are JavaScript and do not trap.
  }
  post({ kind: "fatal", message: dead });
  self.close();
}

const trapped = (error) => error instanceof WebAssembly.RuntimeError;

// Bluetooth fragments handed to the page and not yet written, per peer.
// ponytail: four is a guess at a few writes of link time, not measured on a
// phone; the native bridges hold 32 (OutboundFragmentQueue).
const BLE_WRITES_AHEAD = 4;
const bleWriting = new Map();
const bleLinkFull = () => {
  for (const n of bleWriting.values()) if (n >= BLE_WRITES_AHEAD) return true;
  return false;
};

function tick() {
  try {
    engine.process();
    flush();
  } catch (error) {
    if (trapped(error)) return die(error);
    post({ kind: "error", message: String(error) });
    flush();
  }
}

// Frames and events produced by a call are delivered before the call returns
// to the page, so a send does not wait for the next tick to leave.
function flush() {
  for (let link = engine.nextClosed(); link !== undefined; link = engine.nextClosed()) {
    if (pageLinks.delete(link)) post({ kind: "linkClosed", link });
    else carrier?.engineClosed(link);
  }
  for (let frame = engine.nextOutbound(); frame; frame = engine.nextOutbound()) {
    const link = frame.link;
    const data = frame.data;
    frame.free();
    if (pageLinks.has(link)) self.postMessage({ kind: "frame", link, data }, [data.buffer]);
    else carrier?.send(link, data);
  }
  // Bluetooth fragments go to the page, which holds the GATT connections
  // (W14). Transferred, as a carrier frame is. Pulled only while no link has
  // BLE_WRITES_AHEAD of them unwritten: what is left in the engine, it can
  // order, putting a receipt ahead of any message not yet started, and a
  // message none of whose fragments was pulled still counts as queued, so it
  // holds a resend. Drained all at once, a slow link's backlog sat in the page where
  // the engine could see neither, and receipts waited behind resends.
  while (!bleLinkFull()) {
    const next = engine.bleNextFragment();
    if (!next) break;
    const peer = next.peer;
    const data = next.data;
    next.free();
    bleWriting.set(peer, (bleWriting.get(peer) ?? 0) + 1);
    self.postMessage({ kind: "bleFragment", peer, data }, [data.buffer]);
  }
  if (nostr?.live) {
    for (let next = engine.nostrNextEvent(); next !== undefined; next = engine.nostrNextEvent()) {
      nostr.publish(JSON.parse(next));
    }
    for (let next = engine.nostrNextQuery(); next !== undefined; next = engine.nostrNextQuery()) {
      nostr.query(JSON.parse(next));
    }
  }
  for (let event = engine.pollEvent(); event !== undefined; event = engine.pollEvent()) {
    post({ kind: "event", event: JSON.parse(event) });
  }
}

// What the relay sockets call. Each runs the engine, so each flushes: an
// answer to a relay leaves on the call that produced it, and a fatal trap in
// any of them ends the worker as a trap in a tick does.
function guarded(run) {
  return (...args) => {
    if (dead) return undefined;
    try {
      const result = run(...args);
      flush();
      return result;
    } catch (error) {
      if (trapped(error)) die(error);
      else post({ kind: "error", message: String(error?.message ?? error) });
      return undefined;
    }
  };
}

function relaysFor() {
  return {
    // Not `guarded`: it returns text rather than running the engine, and the
    // driver treats a throw as a relay lost. A trap is still fatal here, as
    // everywhere: without this the driver would take it for a lost relay and
    // call the stopped module again on every redial.
    subscription: (id) => {
      try {
        return engine.nostrSubscription(id);
      } catch (error) {
        if (trapped(error)) die(error);
        throw error;
      }
    },
    event: guarded((text) => engine.nostrRelayEvent(text)),
    status: guarded((live) => engine.nostrStatusChanged(live)),
    confirmed: guarded((messageId) => engine.nostrConfirmSent(messageId)),
    failed: guarded((messageId, reason) => engine.nostrSendFailed(messageId, reason)),
    completed: guarded((queryId) => engine.nostrQueryCompleted(queryId)),
    // A relay the node cannot use reaches the page as an `error` event.
    warn: (text) => post({ kind: "error", message: text }),
  };
}

function post(message) {
  self.postMessage(message);
}

function nearbyRoom(id) {
  const room = nearby.get(id);
  if (!room) throw new Error("that nearby room is closed");
  return room;
}

// A document argument is checked here, before it reaches the module, because
// wasm-bindgen converts what it is given rather than refusing it: an
// ArrayBuffer has no `length` and crosses as zero bytes, and a u32 parameter
// takes `undefined` as 0. Either would be a wrong edit or a wrong address
// that replicates to every replica of the space, with no error anywhere.
function documentBytes(name, bytes) {
  if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes);
  if (ArrayBuffer.isView(bytes)) return new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  throw new TypeError(`${name} must be a Uint8Array, another typed array or an ArrayBuffer`);
}

function documentPosition(name, value) {
  if (!Number.isInteger(value) || value < 0 || value > 0xffffffff) {
    throw new TypeError(`${name} must be an integer from 0 to ${0xffffffff}, not ${value}`);
  }
  return value;
}

function interestJson(spaceId, patterns) {
  if (!Array.isArray(patterns)) {
    throw new TypeError(`the interest for ${spaceId} must be an array of names, not ${typeof patterns}`);
  }
  return JSON.stringify(patterns);
}

const handlers = {
  async start({ appId, profile, storage = "durable", tabs = true, instance, wasm, nostr: relays, ble = false, data }) {
    if (engine) throw new Error("this worker already runs a node");
    const nostrRelays = relays === undefined ? undefined : checkRelays(relays.relays);
    // A host that cannot serve the module beside this file (an editor
    // plugin, an extension) hands over its bytes or a compiled module.
    await init(wasm === undefined ? undefined : { module_or_path: wasm });
    // Nothing is kept from a start that fails: no engine, and no lock or
    // handle, so the page can start the node again once the cause is gone.
    let address;
    const next = WebEngine.withOptions(
      appId,
      profile,
      relays !== undefined,
      relays?.coldContact ?? true,
      relays?.usernameDiscovery ?? false,
      Boolean(ble),
    );
    try {
      if (storage === "durable") {
        store = await openDurableStore(storageNamespace(appId, profile));
        try {
          address = next.initializeDurable(store.key, ...store.handles);
        } finally {
          store.key.fill(0);
        }
      } else if (storage === "memory") {
        address = next.initialize();
      } else {
        throw new Error(`unknown storage ${storage}; expected "durable" or "memory"`);
      }
      // Document interest goes in before the engine starts: its start-up
      // exchange offers every space it holds with the interest in force
      // then, and narrowing later deletes nothing that exchange pulled in.
      // A refused pattern fails the start, as starting would replicate the
      // space whole.
      for (const [spaceId, patterns] of Object.entries(data?.interest ?? {})) {
        next.dataSetInterest(spaceId, interestJson(spaceId, patterns));
      }
      next.start();
    } catch (error) {
      if (!trapped(error)) next.free();
      store?.close();
      store = null;
      throw error;
    }
    engine = next;
    startedAppId = appId;
    if (tabs) {
      carrier = new TabCarrier(
        appId,
        {
          open: () => engine.openLink(),
          received: (link, bytes) => {
            const reason = engine.linkReceived(link, bytes);
            flush();
            return reason;
          },
          closed: (link) => {
            engine.closeLink(link);
            flush();
          },
        },
        instance,
      );
    }
    if (nostrRelays) {
      nostr = new NostrRelays(nostrRelays, relaysFor());
      nostr.open();
    }
    timer = setInterval(tick, TICK_MS);
    flush();
    return address;
  },
  // `expect`: the address the link's preamble must prove (a dial code's
  // `a`, W16). The engine closes a link that proves another, announcing
  // nothing.
  openLink({ expect } = {}) {
    const link = expect === undefined ? engine.openLink() : engine.openLinkExpecting(expect);
    pageLinks.add(link);
    return link;
  },
  linkReceived({ link, bytes }) {
    if (!pageLinks.has(link)) return "unknown link";
    const reason = engine.linkReceived(link, bytes);
    if (reason !== undefined) pageLinks.delete(link);
    return reason;
  },
  closeLink({ link }) {
    if (pageLinks.delete(link)) engine.closeLink(link);
  },
  stats() {
    const stats = engine.storeStats();
    return stats === undefined ? null : JSON.parse(stats);
  },
  sendMessage({ to, content, ephemeral = false, expiresAtMs }) {
    // Checked here because the module takes any number: a Date or a string
    // would be coerced, and NaN would read as 1970. Whether the time is still
    // ahead is the engine's to judge.
    if (expiresAtMs !== undefined && expiresAtMs !== null && !Number.isSafeInteger(expiresAtMs)) {
      throw new TypeError("expiresAtMs must be a whole number of milliseconds since the epoch");
    }
    return engine.sendMessage(to, content, Boolean(ephemeral), expiresAtMs ?? undefined);
  },
  cancelOutgoingMessage({ messageId }) {
    if (typeof messageId !== "string") throw new TypeError("messageId must be a string");
    return engine.cancelOutgoingMessage(messageId);
  },
  createGroup({ name }) {
    return JSON.parse(engine.createGroup(name));
  },
  inviteToGroup({ groupId, member }) {
    engine.inviteToGroup(groupId, member);
  },
  removeFromGroup({ groupId, member }) {
    engine.removeFromGroup(groupId, member);
  },
  groupInfo({ groupId }) {
    const info = engine.groupInfo(groupId);
    return info === undefined ? null : JSON.parse(info);
  },
  // Device linking (ADR 0042, W18). Codes live in the engine in this worker
  // only: ending the worker revokes every code it issued.
  createPersonalSpace() {
    return engine.createPersonalSpace();
  },
  personalSpaceId() {
    return engine.personalSpaceId() ?? null;
  },
  createDeviceLinkCode({ ttlSecs }) {
    // Checked here for the reason documentPosition is: wasm-bindgen would
    // narrow 600.5 to 600 and wrap -1 to 2^32-1, a lifetime nobody asked
    // for. The range itself is the engine's to judge.
    const ttl = ttlSecs === undefined || ttlSecs === null ? undefined : documentPosition("ttlSecs", ttlSecs);
    return engine.createDeviceLinkCode(ttl);
  },
  linkDeviceWithCode({ code }) {
    if (typeof code !== "string") throw new TypeError("code must be a string");
    return engine.linkDeviceWithCode(code);
  },
  listLinkedDevices() {
    return JSON.parse(engine.listLinkedDevices());
  },
  unlinkDevice({ deviceAddress }) {
    if (typeof deviceAddress !== "string") throw new TypeError("deviceAddress must be a string");
    engine.unlinkDevice(deviceAddress);
  },
  linkedDevices() {
    return JSON.parse(engine.linkedDevices());
  },
  setDeviceName({ name }) {
    // Anything but a string or null is refused, never read as a clear, which
    // would erase the name the user gave.
    if (name !== null && typeof name !== "string") {
      throw new TypeError("name must be a string or null");
    }
    engine.setDeviceName(name === null ? undefined : name);
  },
  // Signalling through Nostr (W11). The page holds the relay sockets; these
  // build and open what crosses them.
  signalNewRoom() {
    return signalNewRoom();
  },
  signalSubscription({ room, subscriptionId }) {
    return signalSubscription(room, subscriptionId);
  },
  signalEvent({ room, role, session, code }) {
    return signalEvent(room, role, session, code);
  },
  signalOpen({ room, message }) {
    const opened = signalOpen(room, message);
    return opened === undefined ? null : JSON.parse(opened);
  },
  // Sessions and the directory (W12). They work on any node; reaching a
  // device by its address alone, and the directory, need relays.
  establishSecureSession({ address }) {
    return engine.establishSecureSession(address);
  },
  resolveUsername({ username }) {
    return engine.resolveUsername(username);
  },
  createInvite({ petname, sign = false }) {
    return engine.createInvite(petname ?? undefined, Boolean(sign));
  },
  parseInvite({ blob }) {
    return JSON.parse(parseInvite(blob));
  },
  // A nearby room's half in the worker (W13). The page holds the relay
  // sockets and the STUN lookup; these derive, seal and open.
  nearbyOpen({ network, label = "" }) {
    if (nearby.size >= MAX_NEARBY_ROOMS) throw new Error(`${MAX_NEARBY_ROOMS} nearby rooms are already open`);
    const room = new NearbyRoomKeys(startedAppId, network, label);
    const id = nextNearby++;
    nearby.set(id, room);
    return { id, key: room.key };
  },
  nearbySubscription({ id, subscriptionId }) {
    return nearbyRoom(id).subscription(subscriptionId);
  },
  nearbyPresence({ id }) {
    return nearbyRoom(id).presence();
  },
  nearbyOffer({ id, to, session, code }) {
    return nearbyRoom(id).offer(to, session, code);
  },
  nearbyAnswer({ id, to, session, code }) {
    return nearbyRoom(id).answer(to, session, code);
  },
  nearbyOpenMessage({ id, message }) {
    const opened = nearby.get(id)?.open(message);
    return opened === undefined ? null : JSON.parse(opened);
  },
  nearbyClose({ id }) {
    nearby.get(id)?.free();
    nearby.delete(id);
  },
  // The Bluetooth slot's half in the worker (W14). The page holds the GATT
  // connection and moves bytes; these verify, announce and reassemble.
  bleHello() {
    return engine.bleHello();
  },
  bleAppTag() {
    return bleAppTag(startedAppId);
  },
  bleVerify({ deviceId, identity }) {
    return engine.bleVerify(deviceId, identity);
  },
  bleLinkUp({ peer, maxPayload }) {
    engine.bleLinkUp(peer, maxPayload);
  },
  bleFragmentReceived({ peer, bytes }) {
    engine.bleFragmentReceived(peer, bytes);
  },
  bleLinkDown({ peer }) {
    bleWriting.delete(peer);
    engine.bleLinkDown(peer);
  },
  // The page finished a write to `peer`, or dropped it with its link.
  bleWritten({ peer }) {
    const left = (bleWriting.get(peer) ?? 0) - 1;
    if (left > 0) bleWriting.set(peer, left);
    else bleWriting.delete(peer);
  },
  sendGroupMessage({ groupId, content, ephemeral = false }) {
    return JSON.parse(engine.sendGroupMessage(groupId, content, Boolean(ephemeral)));
  },
  // Services and subscriptions (ADR 0035). Records cross as JSON.
  registerService({ serviceId, version = "", capabilities = {} }) {
    engine.registerService(serviceId, version, JSON.stringify(capabilities));
  },
  unregisterService({ serviceId }) {
    return engine.unregisterService(serviceId);
  },
  subscribeService({ provider, serviceId, topic, mode = "latest", params = "", keys = [] }) {
    return engine.subscribeService(provider, serviceId, topic, mode, params, JSON.stringify(keys));
  },
  unsubscribeService({ subId }) {
    return engine.unsubscribeService(subId);
  },
  resyncServiceSubscription({ subId }) {
    engine.resyncServiceSubscription(subId);
  },
  serviceSubscriptions() {
    return JSON.parse(engine.serviceSubscriptions());
  },
  setServiceSubscriptionPolicy({ serviceId, policy }) {
    engine.setServiceSubscriptionPolicy(serviceId, JSON.stringify(policy));
  },
  acceptServiceSubscription({ subId }) {
    engine.acceptServiceSubscription(subId);
  },
  rejectServiceSubscription({ subId, reason = "" }) {
    engine.rejectServiceSubscription(subId, reason);
  },
  endServiceSubscription({ subId, reason = "" }) {
    engine.endServiceSubscription(subId, reason);
  },
  publishServiceUpdate({ serviceId, topic, key = null, body }) {
    return JSON.parse(engine.publishServiceUpdate(serviceId, topic, key ?? undefined, body));
  },
  setServiceTopicCheckpoint({ serviceId, topic, body }) {
    engine.setServiceTopicCheckpoint(serviceId, topic, body);
  },
  clearServiceTopic({ serviceId, topic }) {
    engine.clearServiceTopic(serviceId, topic);
  },
  serviceSubscribers({ serviceId = null } = {}) {
    return JSON.parse(engine.serviceSubscribers(serviceId ?? undefined));
  },
  // Replicated documents. The engine merges, encodes, seals and replicates;
  // a value crosses as the definition's JSON text, which only the engine
  // reads, and a list of names comes back parsed.
  dataCreateDoc({ spaceId, docId }) {
    engine.dataCreateDoc(spaceId, docId);
  },
  dataDeleteDoc({ spaceId, docId }) {
    engine.dataDeleteDoc(spaceId, docId);
  },
  dataRemoveDoc({ spaceId, docId }) {
    engine.dataRemoveDoc(spaceId, docId);
  },
  dataRemoveSpace({ spaceId }) {
    engine.dataRemoveSpace(spaceId);
  },
  dataSetInterest({ spaceId, patterns }) {
    engine.dataSetInterest(spaceId, interestJson(spaceId, patterns));
  },
  dataListDocs({ spaceId }) {
    return JSON.parse(engine.dataListDocs(spaceId));
  },
  dataListSpaces() {
    return JSON.parse(engine.dataListSpaces());
  },
  dataMapSet({ spaceId, docId, collection, key, value }) {
    engine.dataMapSet(spaceId, docId, collection, key, value);
  },
  dataMapDelete({ spaceId, docId, collection, key }) {
    engine.dataMapDelete(spaceId, docId, collection, key);
  },
  dataMapGet({ spaceId, docId, collection, key }) {
    const value = engine.dataMapGetJson(spaceId, docId, collection, key);
    return value === undefined ? null : JSON.parse(value);
  },
  dataListPush({ spaceId, docId, collection, value }) {
    engine.dataListPush(spaceId, docId, collection, value);
  },
  dataListDelete({ spaceId, docId, collection, index, count }) {
    engine.dataListDelete(
      spaceId,
      docId,
      collection,
      documentPosition("index", index),
      documentPosition("count", count),
    );
  },
  dataListLength({ spaceId, docId, collection }) {
    return engine.dataListLen(spaceId, docId, collection);
  },
  dataTextInsert({ spaceId, docId, collection, position, text }) {
    engine.dataTextInsert(spaceId, docId, collection, documentPosition("position", position), text);
  },
  dataTextDelete({ spaceId, docId, collection, position, count }) {
    engine.dataTextDelete(
      spaceId,
      docId,
      collection,
      documentPosition("position", position),
      documentPosition("count", count),
    );
  },
  dataTextValue({ spaceId, docId, collection }) {
    return engine.dataTextValue(spaceId, docId, collection);
  },
  dataCounterIncrement({ spaceId, docId, collection, amount }) {
    // wasm-bindgen would take null as 0 and "5" as 5; a NaN or an infinity
    // reaches the data layer, which refuses it on every binding.
    if (typeof amount !== "number") throw new TypeError(`amount must be a number, not ${typeof amount}`);
    engine.dataCounterIncrement(spaceId, docId, collection, amount);
  },
  dataCounterValue({ spaceId, docId, collection }) {
    return engine.dataCounterValue(spaceId, docId, collection);
  },
  dataDocJson({ spaceId, docId }) {
    return JSON.parse(engine.dataDocJson(spaceId, docId));
  },
  dataExportRaw({ spaceId, docId }) {
    return engine.dataExportRaw(spaceId, docId);
  },
  dataFlush({ spaceId, docId }) {
    engine.dataFlush(spaceId, docId);
  },
  dataFlushAll() {
    engine.dataFlushAll();
  },
  dataDocSize({ spaceId, docId }) {
    return engine.dataDocSize(spaceId, docId);
  },
  dataWipeAll() {
    engine.dataWipeAll();
  },
  dataAttachmentHash({ bytes }) {
    return dataAttachmentHash(documentBytes("bytes", bytes));
  },
  dataFetchAttachment({ spaceId, hash }) {
    engine.dataFetchAttachment(spaceId, hash);
  },
  dataFetchAttachmentFrom({ spaceId, peerId, hash }) {
    engine.dataFetchAttachmentFrom(spaceId, peerId, hash);
  },
  dataProvideAttachment({ spaceId, peerId, hash, bytes }) {
    engine.dataProvideAttachment(spaceId, peerId, hash, documentBytes("bytes", bytes));
  },
  dataDeclineAttachment({ spaceId, peerId, hash }) {
    engine.dataDeclineAttachment(spaceId, peerId, hash);
  },
  stop() {
    clearInterval(timer);
    carrier?.close();
    carrier = null;
    nostr?.close();
    nostr = null;
    for (const room of nearby.values()) room.free();
    nearby.clear();
    engine.stop();
    flush();
    pageLinks.clear();
    bleWriting.clear();
    store?.close();
    store = null;
  },
};

self.onmessage = async ({ data: { id, op, args } }) => {
  if (dead) return post({ kind: "reply", id, error: `the node stopped: ${dead}` });
  try {
    const handler = handlers[op];
    if (!handler) throw new Error(`unknown operation ${op}`);
    if (op !== "start" && !engine) throw new Error("start the node first");
    const result = await handler(args ?? {});
    if (op === "openLink") {
      // The page learns the link id from this reply, and drops a frame for a
      // link it does not know, so the reply goes ahead of the link's preamble.
      post({ kind: "reply", id, result });
      return flush();
    }
    if (engine) flush();
    post({ kind: "reply", id, result });
  } catch (error) {
    post({ kind: "reply", id, error: String(error?.message ?? error) });
    if (trapped(error)) die(error);
  }
};
