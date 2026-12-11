# Changelog

All notable changes to the Offline Protocol SDK are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). This changelog covers
everything after the **v0.7.1** release.

This file holds unreleased changes and the current release. Older releases are
archived by series under [docs/changelog/](docs/changelog/); see the
[archive index](docs/changelog/README.md).

Questions about a release, or about upgrading to one? Ask in the
[developer Discord](https://discord.gg/9TQGrxaPJk).

## [Unreleased]

### Added

- **The browser binding is packaged for npm as `@offline-protocol/web`.**
  The package carries the JavaScript and the engine module built from the
  same commit, with the licence files, and a `prepack` check refuses a pack
  without the module or with glue from another build. A bundled page passes
  the worker's URL to `OfflineNode.start({ workerUrl })` (the package
  exports `@offline-protocol/web/worker.js` for it); its
  [README](bindings/web/README.md) shows Vite. Every release builds and
  packs it, and publishes it to npm with provenance once the
  `NPM_WEB_PUBLISH` switch is on
  ([CONTRIBUTING](CONTRIBUTING.md#the-native-packages-and-pypi)).
- **`@offline-protocol/web` attributes the crates its module links.** Its
  `THIRD-PARTY-NOTICES.md` is generated from the browser crate's own graph
  for `wasm32-unknown-unknown`. `0.35.0`, published by hand, carried the
  native libraries' notices, which omit 16 crates only the module links
  (`web-sys`, `wasm-bindgen-futures`, `fluvio-wasm-timer`, `instant`, the
  `futures` family, `pin-utils`, and older `parking_lot` releases).

### Fixed

- **The Linux wheels install on glibc 2.34 again.** `0.35.0`'s Linux wheels
  were tagged `manylinux_2_38`, so on glibc 2.34 to 2.37
  `pip install offline-protocol-sdk` silently resolved `0.34.0`. The
  WebRTC Direct listener brought in C code that, compiled against glibc 2.38
  headers, imports `__isoc23_strtol` and `__isoc23_sscanf`, and the wheel tag
  followed the library's real floor with no error. The Linux library is now
  built on Ubuntu 22.04, and the release fails before anything is published
  if the library needs a glibc newer than 2.34.

## [0.35.0] — 2026-12-09

> **A browser page dials a phone from a code the phone shows.** With WebRTC
> Direct a native app opens a listener and shows one code, and a page on the
> same Wi-Fi network or on the phone's own hotspot dials it, with no internet,
> server or relay. Safari linked to an Android app in 56 to 209 ms.
>
> **Ephemeral sends and replicated documents reach the bindings that lacked
> them.** Every native binding can send state the next send replaces, once
> over a live link with nothing queued, and a web page gets the document store
> as `node.data`.
>
> **A group member who is away no longer slows the people who are present.**
> A message to the phone beside you leaves ahead of copies carried for
> someone out of range, a restart no longer replays the retry ladder for a
> whole backlog, and removing a member stops the retries to them.
>
> **The mesh `appId` is now `appLabel`.** Only the name changed, so keep your
> value. Swift, Kotlin, Java, C# and Ruby code needs a one-word edit.
>
> Upgrading from 0.34.x: read
> [§33](docs/UPGRADING.md#33-the-mesh-appid-is-now-applabel-v0350),
> [§34](docs/UPGRADING.md#34-ephemeral-sends-in-the-native-bindings-v0350) and
> [§35](docs/UPGRADING.md#35-behaviour-that-changes-without-a-compile-error-v0350).

### Added

- **Android: the keep-alive notification can be reworded.** The
  `androidNotification` config section sets the title, text, small icon,
  channel name, channel description and Stop label of the notification shown
  while the mesh runs, which was always "Mesh Active" / "Offline mesh
  networking is running". React Native and Flutter both read it; iOS ignores
  it. Every field is optional and falls back to the old wording on its own.
  The wording is stored on the device, so the notification Android re-creates
  after a process kill shows it too, and an icon name that matches no
  resource keeps the default icon instead of failing the start
  ([configuration](docs/configuration.md#android-notification)).
- **A browser page can dial a native app on the same Wi-Fi network, or on
  the phone's own hotspot, from one code the app shows: WebRTC Direct**
  ([ADR 0039](docs/adr/0039-a-browser-dials-a-native-device-from-a-code.md)).
  No internet, server or relay is involved, and Safari, Firefox and Chromium
  all dial. The app opens a listener with `openWebrtcDirect()` (React
  Native; `closeWebrtcDirect()` closes it) or `open_webrtc_direct(host,
  port=0)` (Python's `PeerStreamManager`; `close_webrtc_direct()`), and
  shows the code it returns as a QR code or text behind `#` in the page's
  URL. The page dials it with `carrier.dial(code)`, after reading it with
  `parseDirectCode` ([web bridge W16](docs/bridges/web.md#w16-a-page-dials-a-native-device-from-the-code-it-shows)).
  The stream fills the peer-stream slot like any other: the same preamble
  proves the address, and MLS seals the content. The page never edits its
  own session description, so the dial keeps working when libwebrtc stops
  accepting the edit libp2p's first WebRTC Direct relies on. The code
  carries the listener's ICE password and admits whoever holds it for as
  long as the listener is open
  ([R35](docs/security/threat-model.md#r35-a-dial-code-admits-whoever-holds-it-to-an-open-listener)),
  so show it only to the people meant to dial, never log it, and close the
  listener when done; on iOS it lives only while the app is in the
  foreground. When the bridge closes the listener itself (its network or
  hotspot went, the app left the foreground, the transport paused or
  stopped, its socket failed), React Native emits one `webrtc_direct_closed`
  event with the reason, so the app can stop showing a dead code. Opening
  again replaces the listener only once the new one is open, so an open
  that fails leaves the old code working. Custom
  platforms drive the sans-I/O listener through the FFI's
  `webrtc_direct_*` methods, behind the `webrtc-direct` feature, which the
  iOS, Android, desktop and Python release builds turn on; a library built
  without it refuses `webrtc_direct_open`. On two phones, Safari linked to
  the Android app in 56 to 209 ms and delivered 256 KiB in 1.7 to 1.8 s, on
  the home Wi-Fi and on the Android phone's hotspot with no internet alike;
  Chromium, Firefox and WebKit on a laptop linked to the iPhone app in 167
  to 326 ms ([device runs](docs/bridges/web-devices.md#webrtc-direct)). It adds about
  1.54 MB to the iOS library and 2.47 MB to the Android one.
- **Ephemeral sends in every native binding**
  ([ADR 0032](docs/adr/0032-ephemeral-sends-go-once-over-a-live-link.md)),
  for state the next send replaces, such as a location heartbeat. An
  ephemeral send goes once over a live Bluetooth or Wi-Fi Direct link and
  leaves no outbox entry, retry, mesh hand-off or relay mailbox copy, so a
  member who is away for days costs nothing while they are gone. React
  Native: `sendMessage({ …, ephemeral: true })` and
  `meshSendGroupMessage(groupId, content, priority, replyToMsg, { ephemeral:
  true })`. Swift, Kotlin, Python, Ruby, Java: `SendMessageOptions.ephemeral`
  on `send_message_rich`, and the new `send_group_message_with(group_id,
  content, GroupSendOptions)`. C and C#: the same over the C API. Flutter:
  `ephemeral` in the `sendMessageRich` options and the `meshSendGroupMessage`
  arguments. With no live link the send fails with `SendFailed` and nothing
  was queued. Before, only the browser binding had it.
- **Replicated documents in the browser.** A web page reaches the same
  document store every native binding has, as `node.data`
  ([web bridge W17](docs/bridges/web.md#w17-replicated-documents-are-the-engines-in-the-nodes-own-store)):
  create, edit, read and remove documents in a space, with maps, lists,
  text and counters, and attachments fetched from the device that holds
  them. A space replicates with the phone, the Python host or the other
  browser it is named after over whichever carriers the page has (WebRTC,
  Nostr, Web Bluetooth, the tab carrier), with no sync server. Values are
  the same `{ kind, value }` JSON every binding uses, so a document a page
  writes reads the same on a phone. Documents are sealed in the node's own
  OPFS log under its account's key, survive a restart, and arrive with the same
  `data_changed`, `data_doc_removed` and `data_attachment_*` events.
  `start({ data: { interest } })` declares which documents the page wants
  before the engine's first exchange. Stopping the node flushes every open
  document before its store closes, so an edit is not lost to a `stop()`;
  closing the page stops it only as a best effort, so flush while editing.

### Changed

- **The mesh `appId` is now `appLabel`** (`app_label` in Rust, Python, Ruby
  and the C API), so it is no longer mistaken for the App ID (`app_…`) the
  developer portal issues for telemetry. Only the name changed: the value
  still selects the storage namespace, is stamped on every frame as the wire
  field `app_id` and derives the Bluetooth app tag, so a shipped app keeps
  its value and old and new builds keep talking. React Native, the browser,
  Flutter and Python still take `appId` (`app_id=`) with a deprecation
  warning, and refuse both names set to different values; Rust keeps
  deprecated `app_id` send options and a `ProtocolConfig::app_id()` getter;
  Swift and Kotlin keep a deprecated `appId` property on the three records,
  and Swift its `appId:` helper overloads; the C API still reads the JSON key
  `app_id`. **Breaking at compile time:** the generated Swift initializer,
  Kotlin named arguments, the Java `appId()` accessor, C# `AppId` and Ruby
  `app_id:` take the new name. Events carry
  `app_label`, with `app_id` beside it for now. The docs now say plainly
  that the label is public and carries no authority. The portal App ID still
  goes to `enableTelemetry` only, and the SDK never reads it from the label.
  Upgrading: [§33](docs/UPGRADING.md#33-the-mesh-appid-is-now-applabel-v0350).

### Fixed

- **A message to the phone beside you no longer waits behind copies carried
  for someone out of range.** On Bluetooth LE and Wi-Fi Direct, frames
  addressed to the connected peer now leave before frames that peer only
  carries toward another recipient, with acknowledgements still first. Before,
  every resend to an absent group member handed the neighbour a copy through
  the same first-in-first-out queue, and a chat message between two adjacent
  phones waited minutes behind them. While both are waiting, one
  carried frame goes after every 16 direct frames, so the mesh still drains
  under steady direct traffic and a direct frame waits behind at most one
  carried frame however long the backlog. A resend of a carried frame still
  waiting for the same neighbour replaces the waiting copy instead of queueing
  another. Wi-Fi Direct also gains the acknowledgement-first ordering
  Bluetooth LE already had. No API or wire change.
- **A restart no longer replays the retry ladder for a whole backlog of
  messages nobody can reach.**
  The retry count lives only in memory, so every restored message started
  again at one second and climbed 2, 4, 8 s and on, all together: a group
  with one member away for two days logged over 1,100 resends in the four
  minutes after a relaunch, and each one handed a copy to the nearest
  neighbour ahead of live traffic. A resend that no carrier takes now waits at
  least half the rung its recipient's silence implies (measured from the
  message's first send, or the recipient's last acknowledgement if that is
  later, up to `maxDelayMs`), spread across the upper half of the rung by
  message id so a backlog is not due at one instant. The flush on
  `start()` and on a reconnect still sends at once, so a restart costs one
  attempt per message. Fresh messages keep the fast ladder, and so do a
  recipient some carrier reaches and one that answered recently, including
  through a neighbour. Nothing changes in the retry count that
  `message_retrying` reports, and these resends stay unlimited until the
  outbox lifetime expires them, as documented; the React Native `maxRetries`
  doc now says so.
- **An ephemeral group send's catch-up copy no longer goes by relay
  broadcast** ([ADR 0032](docs/adr/0032-ephemeral-sends-go-once-over-a-live-link.md)).
  When a member keeps missing ephemeral group sends, one send is made reliable
  so that member can still decrypt the group. With internet up and a relay
  offering group broadcast, that copy went by broadcast, which left nothing to
  hold the member until it arrived: on return they took newer ephemeral frames
  first, and the copy came too far behind to decrypt. It now goes one frame per
  member. Only native builds could reach this, and only through the API added
  above.
- **A counter increment that is not a finite number is refused.** A NaN or an
  infinity was accepted as an operation, and since a counter is the sum of
  every increment and none is ever retracted, it replicated to every member
  of the space and fixed the counter's value there for good. Every binding
  now gets `InvalidArgument` for it and records nothing. This stops a device
  creating one; an increment of that kind made by an earlier release is still
  accepted when it arrives.
- **A group message sent through the relay keeps its delivery backstop across
  a process death.** A broadcast waiting for the relay's delivery report was
  tracked in memory only, so an app killed inside the report window (up to
  60 s per attempt) lost the per-member re-send for members the relay could
  not reach, and nothing retried on restart. The tracker is now persisted in a
  new sealed protocol-state category, `relay_broadcast_pending`, and restored
  by `initialize_mls`: the first tick after `start()` re-sends the broadcast
  under the same logical id while the relay gate holds, or downgrades it to
  per-member fan-out. Receivers absorb any duplicate by that id. A
  `ProtocolStateStorage` adapter needs no change.
- **The shipped libraries build on `curve25519-dalek` 5.1.0.**
  RUSTSEC-2026-0620 reports that scalar multiplication on an attacker-chosen
  point can return a wrong result in the crate's AVX-512 backend, on x86_64,
  through 5.0.0. The copy beneath `ed25519-dalek` 3 moves to the patched
  release. A second copy, 4.1.3, stays: no 4.x release carries the fix and the
  openmls and mls-rs crypto providers hold it to `^4`. Its AVX-512 backend
  compiles only on a nightly compiler and every library we build is built on
  stable, so the affected code is in none of them. If you compile the crates
  yourself on nightly, the worst case the advisory names is a valid ed25519
  signature being rejected; X25519 is unaffected. That copy is waived in
  `deny.toml` and `.cargo/audit.toml` until the providers move off it.
- **Removing a member from a group stops the retries to them.**
  The group messages still queued for a removed member stayed on the retry
  ladder until their outbox lifetime ran out, a week by default, each resend
  handed to the nearest neighbour through the same send queue as live
  traffic, so `meshRemoveFromGroup` changed nothing for a member who had gone
  out of range. Every device that applies the removal, the admin who removed
  them and each member that receives the commit, now retires those messages
  and reports each with a terminal `message_failed`, reason `"Recipient
  removed from group"`. The removal notice to the member, their direct
  messages and other groups' messages to them are kept.

## Archived releases

Releases before the current one are archived by minor series. Each file carries
its own release table.

| Series | Releases |
|--------|----------|
| [0.34.x](docs/changelog/0.34.md) | 0.34.0 |
| [0.33.x](docs/changelog/0.33.md) | 0.33.0 |
| [0.32.x](docs/changelog/0.32.md) | 0.32.0 |
| [0.31.x](docs/changelog/0.31.md) | 0.31.0 |
| [0.30.x](docs/changelog/0.30.md) | 0.30.0 |
| [0.29.x](docs/changelog/0.29.md) | 0.29.0 |
| [0.28.x](docs/changelog/0.28.md) | 0.28.0 |
| [0.27.x](docs/changelog/0.27.md) | 0.27.0 |
| [0.26.x](docs/changelog/0.26.md) | 0.26.0 |
| [0.25.x](docs/changelog/0.25.md) | 0.25.0 |
| [0.24.x](docs/changelog/0.24.md) | 0.24.1, 0.24.0 |
| [0.23.x](docs/changelog/0.23.md) | 0.23.0 |
| [0.22.x](docs/changelog/0.22.md) | 0.22.0 |
| [0.21.x](docs/changelog/0.21.md) | 0.21.0 |
| [0.20.x](docs/changelog/0.20.md) | 0.20.1, 0.20.0 |
| [0.19.x](docs/changelog/0.19.md) | 0.19.0 |
| [0.18.x](docs/changelog/0.18.md) | 0.18.3, 0.18.2, 0.18.1, 0.18.0 |
| [0.17.x](docs/changelog/0.17.md) | 0.17.0 |
| [0.16.x](docs/changelog/0.16.md) | 0.16.6, 0.16.5, 0.16.4, 0.16.3, 0.16.2, 0.16.1, 0.16.0 |
| [0.15.x](docs/changelog/0.15.md) | 0.15.0 |
| [0.14.x](docs/changelog/0.14.md) | 0.14.0 |
| [0.13.x](docs/changelog/0.13.md) | 0.13.1, 0.13.0 |
| [0.12.x](docs/changelog/0.12.md) | 0.12.0 |
| [0.11.x](docs/changelog/0.11.md) | 0.11.1, 0.11.0 |
| [0.10.x](docs/changelog/0.10.md) | 0.10.0 |
| [0.9.x](docs/changelog/0.9.md) | 0.9.4, 0.9.3, 0.9.2, 0.9.1, 0.9.0 |
| [0.8.x](docs/changelog/0.8.md) | 0.8.0 |
