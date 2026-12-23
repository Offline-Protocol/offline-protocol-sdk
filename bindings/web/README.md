# @offline-protocol/web

The Offline Protocol engine in the browser: a full mesh node that runs in a
Web Worker. A page mints its own identity, forms MLS sessions, joins groups,
and links to other pages and to native apps with no server:

- **Tabs** of one origin, over a `BroadcastChannel`.
- **Devices on one network**, over WebRTC set up with two codes and no
  signalling server.
- **A native app on the same Wi-Fi or the phone's hotspot**, from one code the
  app shows (WebRTC Direct: the app calls `openWebrtcDirect()`, the page calls
  `carrier.dial(code)`).
- **Any device by address**, over Nostr relays the application names.
- **A phone or a board over Bluetooth LE**, in Chromium.

Pages also edit replicated documents (maps, lists, text, counters) that sync
with phones and other browsers, as `node.data`.

**Experimental.** The browser binding's contract, and what is not built yet,
is in [docs/bridges/web.md](https://github.com/Offline-Protocol/offline-protocol-sdk/blob/main/docs/bridges/web.md).

## Install

```bash
npm i @offline-protocol/web
```

The package is ES modules with no dependencies: the JavaScript in `src/`, and
the engine compiled to WebAssembly in `pkg/`.

## Use

```js
import { OfflineNode, WebRtcCarrier } from "@offline-protocol/web";

// The same appLabel as the native apps you want to reach.
const node = await OfflineNode.start({ appLabel: "my-app" });
console.log("this device is", node.address);

node.addEventListener("message_received", ({ detail }) => {
  console.log(detail.sender, detail.content);
});

// Dial a native app from the code it shows (a QR code or a pasted link).
const carrier = new WebRtcCarrier(node);
const { address } = await carrier.dial(codeFromTheApp);
// The session forms over the new link; the message waits for it.
await node.sendMessage(address, "hello");
```

`sendMessage(address, text, { expiresAtMs })` stops this device sending the
message after that time, in milliseconds since the epoch, and
`cancelOutgoingMessage(messageId)` takes back one that has not been delivered.

A page needs a secure context (HTTPS, or `localhost`): the node uses OPFS, Web
Locks and WebRTC, which exist only there.

### The worker

`OfflineNode.start` runs the engine in a module worker at `./worker.js` beside
`src/index.js`, which loads the module from `../pkg/`. Served as files, as
the package is laid out, that works with no configuration.

A bundler may not follow that worker on its own. Then hand it the worker's
URL. With Vite:

```js
import workerUrl from "@offline-protocol/web/worker.js?worker&url";
const node = await OfflineNode.start({ appLabel: "my-app", workerUrl });
```

and exclude the package from dependency pre-bundling
(`optimizeDeps: { exclude: ["@offline-protocol/web"] }`) so the worker can
still fetch the module beside it. A host whose worker cannot fetch the module
(a Blob URL worker) passes its bytes as `OfflineNode.start({ wasm })`.

## Licence

Copyright © 2025-2026 Offline Protocol, Inc.

Dual-licensed: [AGPL-3.0-only](./LICENSE), or a
[commercial licence](./LICENSE-COMMERCIAL.md). See
[THIRD-PARTY-NOTICES.md](./THIRD-PARTY-NOTICES.md) and [EXPORT.md](./EXPORT.md).

## Community

Questions, or something you built? The
[developer Discord](https://discord.gg/9TQGrxaPJk).
