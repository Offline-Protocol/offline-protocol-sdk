# The Android Bluetooth LE link on two devices

The unit suite runs the central's decisions on the JVM. What it cannot show is
what two phones do when one of their apps restarts while the radios stay
linked: a Bluetooth LE link outlives the app on either side (K9), and every
failure this checklist was written for appeared only then. Run it before a
release that changes `bindings/react-native/android/.../ble`, and record the
result at the bottom of this file.

## Setup

- An Android phone and an iPhone, a metre apart, each running an application
  on the SDK with Bluetooth LE on and internet off. Any application that sends
  a message when a neighbour appears works; the runs below used flush, a poker
  table where the host sends its table to every joiner.
- The Android phone in airplane mode with Bluetooth on, so nothing crosses
  another carrier.
- Logs from both sides. Android: `adb logcat -v time`. iPhone: launch with
  `xcrun devicectl device process launch --console --terminate-existing
  --environment-variables '{"NSUnbufferedIO":"YES"}' <bundle id>`. Without
  the variable the bridge's output is block-buffered and arrives only when the
  app exits.
- Leave at least 8 seconds between Android app starts. Android refuses a sixth
  scan start within 30 seconds ("app is scanning too frequently") and the
  scan then returns nothing for 30 seconds, which looks exactly like a failed
  connect.

## The checks

Each cycle passes when the first message from the other phone arrives within
40 seconds of the restart. On a cycle that passes, the Android log has no
"takes writes and returns nothing" line: that teardown is for links that
never deliver, and a healthy connect must never trigger it.

1. **Android restarts, iPhone stays.** Force-stop and relaunch the Android
   app, ten times.
2. **iPhone restarts, Android stays linked.** Terminate and relaunch the
   iPhone app, ten times. CoreBluetooth restores the iPhone's links, so the
   Android phone sees no disconnect, and the new process holds no hello and
   no subscription from before. This is the check that failed.
3. **Both restart, Android first.** Relaunch the Android app, then the iPhone
   app about 4 seconds later, so the Android phone first links to the old
   iPhone process. Ten times.
4. **Both restart, iPhone first.** Six times.
5. **A new identity over a live link.** With the two linked and a message
   through each way, wipe the identity in one running app (`destroy()`,
   `wipeAllPersistedState()`, then a new instance) without closing it. The
   other phone must report `neighbor_lost` for the old address and
   `neighbor_discovered` for the new one, and a message must cross each way
   under the new address, within 40 seconds. Five times on each phone.

6. **Two SDK apps on the Android phone.** Both running, the iPhone linked to
   the one with its app label and idle for 5 minutes. The iPhone may log "BLE
   hello names a different peer than this link", followed by the handshake
   running again; it must not disconnect, and must report no `neighbor_lost`.
7. **The app label arrives second.** The phones linked while the peer's phone
   runs only an app with another label. Open the one with ours beside it. The
   link must move to it within 40 seconds, the first peer be reported lost and
   ours discovered. Both ways round.
8. **The linked app restarts beside another SDK app.** Both open on the peer's
   phone, linked to the one with our label. Force-stop and relaunch that one
   within 3 seconds, ten times, with messages flowing. The link must come back
   to it, not settle on the other. Both ways round.
9. **The link drops with nothing restarting, beside another SDK app.** Both open
   on the peer's phone. Switch that phone's Bluetooth off for 8 seconds and on
   again, five times. The peer must come back within 20 seconds. The other
   app's may be reported in between: the phone returns under a new address, so
   nothing says who it is until it says hello. The same holds on the iPhone
   when the phones walk out of range, which it reports as a loss at once.

For 1 and 5, watch the iPhone log for "Service instance vanished", which must
be followed by a reconnect, and for "Message characteristic not found", which
must not repeat past 15 seconds. On the Android log, "running the handshake
again" with the cause `services_changed` must not repeat on an idle link: each
one is a whole handshake.

Known gap: when both phones' apps start at the same moment and the peer's phone
runs a second SDK app, the first hello can reach an iPhone before the
subscription it depends on, and is ignored. The link then settles on the second
app and nothing asks again until one of the two restarts or the link drops. Seen
once on 2027-01-01, and not in 12 relaunches of the iPhone app alone.

## Results

Add a row per run: the date, the commit, both devices with their OS, and the
outcome of each check.

| Date | Commit | Devices | Notes |
|------|--------|---------|-------|
| 2026-10-29 | aa01fe5e (0.31.0) | Samsung Galaxy M17 5G (SM-M176B), Android 16, airplane mode; iPhone 16, iOS 26. flush on `@offline-protocol/mesh-sdk` 0.31.0 | 1: 15 of 15. 3: 9 of 10; the tenth linked to the old iPhone process, and once the new one took over, every send was deferred as "not yet ready (CCCD unacked)" toward the address the iPhone's hello had mapped, beside a ready client link, for the 2 minutes watched. 4: 12 of 12, the first message about 11 s after the link. 2: failed on the first restart, the same way as 3's failure |
| 2026-10-29 | aa01fe5e with K9's three changes | The same two phones. The Android app rebuilt with the changed sources; the iPhone unchanged on 0.31.0 | 1: 10 of 10, about 0.9 s from link to message. 2: 20 of 20 over two runs, the message about 8 s after the iPhone relaunch; before the duplicate-dial binding, the second restart left the iPhone's writes to our server unattributed for good. 3: 20 of 20, the message about 13 s after the Android start, 9.5 s after its first link (to the old iPhone process). 4: 12 of 12. No silent-link teardown on any of these. The teardown itself, with writes swallowed and inbound dropped in a test build until the first teardown: the link was dropped 21.5 s after it came up, redialled and ready 3.3 s later, and the first message crossed 0.9 s after that; no teardown in the 2.5 minutes after. An earlier version that judged a link again after the peer answered tore it down every 30 to 40 s in that test, which is why it no longer does |
| 2026-10-29 | 57578e23 | The same two phones. The Android app rebuilt from this commit's Bluetooth LE sources; the iPhone unchanged on 0.31.0 | 1: 10 of 10, about 1 s from link to message after the first. The first cycle came seconds after the iPhone app relaunched: the iPhone saw neither the subscription nor the hello of Android's first link, the link was dropped as silent 22 s after it was ready, and the message crossed 2.7 s after that. 2: 10 of 10, no silent-link teardown and no duplicate-dial binding. 3: 10 of 10, the message about 9.5 s after the first link. 4: 6 of 6. No silent-link teardown in 2 to 4. The teardown with writes swallowed and inbound dropped until the first one: dropped 21.5 s after the link was ready; a fresh advertisement redialled it 0.1 s later, ahead of the reconnect backoff; ready 3.4 s after the teardown, and the first message 0.7 s after that; no teardown in the 3 minutes after |
| 2026-10-29 | b3d1b814 | The same two phones, the same way | 1: 10 of 10. The first cycle again came seconds after the iPhone app relaunched; this time the iPhone saw the subscription and the hello and received every write, but answered nothing for 22 s while its own dials to stale addresses timed out. The link was dropped as silent, and the iPhone answered 0.3 s after the redial's subscription. 2: 10 of 10, no silent-link teardown and no duplicate-dial binding. 3: 10 of 10. 4: 6 of 6, the first message about 11 s after the link, as before the change. No silent-link teardown in 2 to 4. The teardown with writes swallowed and inbound dropped until the first one: dropped 21.6 s after the link was ready, ready again 3.5 s after the teardown, and the first message 0.7 s after that; no teardown in the 3 minutes after |
| 2026-10-29 | a8628ac1 | The same two phones, the same way | 1: 10 of 10, about 1 s from link to message, the first cycle included. 2: 10 of 10, no silent-link teardown and no duplicate-dial binding. 3: 10 of 10. 4: 6 of 6. No silent-link teardown on any of these. The teardown with writes swallowed and inbound dropped until the first one: dropped 21.5 s after the link was ready, ready again 3.4 s after the teardown; 3.3 s later a refused duplicate dial mapped the iPhone's server link, and the first message crossed 0.07 s after that. No teardown in the 3 minutes after |
| 2026-12-28 | 0f8df3f6 with the identity re-read (K9, S11) | Samsung Galaxy M17 5G, Android 17; iPhone 16, iOS 27.2. The example app with a test screen sending an unacknowledged message each way every 3 s; two other SDK apps running on the iPhone for part of it | 1: 10 of 10, a message each way within 7 s of the relaunch. Before `notifyBlePeerLost` forgot the hello, 9 of 10: the tenth left the Android phone lost on the iPhone while its messages arrived. 5: Android 5 of 5 and iPhone 4 of 5, within 13 s; the fifth took about a minute, because the Android phone linked to another SDK app on the iPhone while the test app had no service registered. Before a refused hello re-read the identity, 0 of 10. Idle for 10 minutes in the foreground: 200 of 200 each way, no reconnect. With the iPhone app in the background the write buffer still stalls and the link is rebuilt, once in 3 minutes here and twice on the code before these changes |
| 2027-01-01 | 734d09b2 | The same two phones and test screen. Two other SDK apps running on the iPhone throughout | 1: 6 of 6, and 5 of 5 on the build before, a message each way within 10 s. 2: 12 of 12, 6 of them beside a second SDK app on the Android phone, within 4 s. 5: 10 of 10, within 15 s. 6: 100 of 100 messages each way in 5 minutes, no reconnect, on the build before. 7: seen as part of 8, the link moved to our app about 9 s after it came back. 8: 10 of 10, within 9 s; on the build before, the fourth restart left the iPhone with the other app, and the six after it did not bring it back. Idle in the foreground for 5 minutes: 100 and 99 of 100, no reconnect. With the iPhone app in the background, two runs of 90 s: 4 link rebuilds and 117 of 120 messages, against 10 and 87 on main the same evening. 3 and 4 were not run |
| 2027-01-01 | 5f8f3192 | The same two phones and test screen, two other SDK apps running on the iPhone | 1: 10 of 10, within 7 s. 5: 10 of 10, within 16 s. 7: once, 8 s after our app opened. 8: 10 of 10, within 10 s. On the build before (8eb015b6): 2, 3 of 3 within 4 s, and the Android phone's Bluetooth switched off and on beside a second SDK app, 3 of 3 within 4 s of switching it on. 3, 4 and 6 were not run |
| 2027-01-01 | 039bc92a | The same two phones and test screen, two other SDK apps running on the iPhone | 1: 5 of 5, within 5 s. 2: 3 of 3, within 5 s. 5: 4 of 4, within 15 s. 8: 5 of 5, within 7 s. 9: 6 of 6, within 13 s, and 12 of 12 within 10 s on the build before (04534978). On 4d676da6, before a hello refused as busy was written again, 9 took 18 to 49 s in 6 of 14. Idle in the foreground for 1 minute: 20 of 20 each way, no reconnect. 3, 4, 6 and 7 were not run |
