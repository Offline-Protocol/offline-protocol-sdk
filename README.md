<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-white.png">
    <img src="docs/assets/logo-black.png" width="120" alt="Offline Protocol logo">
  </picture>
</p>

# Offline Protocol SDK

> Offline-first messaging protocol with intelligent multi-transport switching, mesh networking, and automatic end-to-end encryption

[![CI](https://github.com/Offline-Protocol/offline-protocol-sdk/actions/workflows/ci.yml/badge.svg)](https://github.com/Offline-Protocol/offline-protocol-sdk/actions/workflows/ci.yml)
[![npm](https://img.shields.io/npm/v/@offline-protocol/mesh-sdk.svg?logo=npm)](https://www.npmjs.com/package/@offline-protocol/mesh-sdk)
[![PyPI](https://img.shields.io/pypi/v/offline-protocol-sdk.svg?logo=pypi)](https://pypi.org/project/offline-protocol-sdk/)
[![crates.io](https://img.shields.io/crates/v/offline-protocol.svg?logo=rust)](https://crates.io/crates/offline-protocol)
[![License](https://img.shields.io/badge/license-AGPL--3.0--only%20or%20Commercial-blue.svg)](#license)
[![Platforms](https://img.shields.io/badge/platforms-iOS%20%7C%20Android%20%7C%20macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg)](#building-the-sdk)
[![Discord](https://img.shields.io/badge/chat-Discord-5865F2.svg?logo=discord&logoColor=white)](https://discord.gg/9TQGrxaPJk)

**Dual-licensed:** use it under [AGPL-3.0-only](LICENSE), or buy a [commercial license](LICENSE-COMMERCIAL.md), your call — see the [License](#license) section for the full breakdown. **Choosing?** Start with the [license decision tree](docs/licensing-decision-tree.md) (then [Licensing FAQ](docs/licensing-faq.md)).

## Features

- **Multi-Transport**: Automatically switches between BLE, WiFi Direct, Internet, Reticulum, and Nostr relays
- **Mesh Networking**: Automatic peer discovery and message relay
- **End-to-End Encryption**: Automatic MLS encryption with forward secrecy (RFC 9420)
- **Group Roles**: Admin/member role management with last-admin safety invariants
- **Replicated Documents**: Maps, lists, text and counters that people edit offline and that merge when they meet ([guide](docs/data.md))
- **Device Linking**: One person's devices link with a one-time code and share documents, device names and one block list, with no server ([spec](docs/spec/device-linking.md))
- **Portable Identity**: A person's address moves to a new phone as a sealed blob ([spec](docs/spec/identity.md#moving-the-key-to-another-install))
- **Real-Time Links**: Low-latency links between two devices on one network, for pointers and game input ([spec](docs/spec/realtime-link.md))
- **DORS**: Dynamic Offline Relay Switch for optimal transport selection
- **Reliability**: ACKs, retries, and deduplication built-in, with message expiry and cancellation
- **Cross-Platform Bindings**: React Native for iOS/Android and Python for macOS/Linux/Windows, Java and Ruby for desktop and server, early Swift, Android, Flutter and C# bindings, an experimental browser package, and a C API for every other language

> **What you must implement:** the Rust crates are I/O-free protocol engines for everything that moves a message. They queue, route, encrypt, and select transports, but never open a socket or touch a radio for the protocol itself. A *platform bridge* does the actual I/O: it drains each transport's outbound queue, performs the send, reports the outcome, and injects inbound bytes. The React Native binding ships these bridges for iOS and Android (BLE, WiFi Direct, Internet, Nostr, Reticulum), and the Python binding ships BLE, Internet, LAN peer-stream (the WiFi Direct slot) and gateway client (the Reticulum slot) bridges. If you consume the Rust crates directly via `cargo add`, you write the bridge yourself; the contract is documented in the [`offline-protocol-transport`](crates/offline-protocol-transport/src/lib.rs) crate docs. The one socket the crates do open is the [telemetry pipe](docs/telemetry.md)'s HTTPS upload, and only once an app enables telemetry with a key.

## Install

Every channel carries the version number of the release it came from.

| Platform | Package | Install |
|----------|---------|---------|
| React Native (iOS, Android) | [`@offline-protocol/mesh-sdk`](https://www.npmjs.com/package/@offline-protocol/mesh-sdk) on npm | `npm install @offline-protocol/mesh-sdk` |
| Python (macOS, Linux, Windows) | [`offline-protocol-sdk`](https://pypi.org/project/offline-protocol-sdk/) on PyPI | `pip install offline-protocol-sdk` |
| Rust | [`offline-protocol`](https://crates.io/crates/offline-protocol) and its sibling `offline-protocol-*` crates on crates.io | `cargo add offline-protocol` |
| Swift, iOS (preview) | [`offline-protocol-swift`](https://github.com/Offline-Protocol/offline-protocol-swift), product `OfflineProtocolSDK` | Swift Package Manager, see below |
| Android, Kotlin (preview) | [`com.offlineprotocol:offline-protocol-sdk`](https://central.sonatype.com/artifact/com.offlineprotocol/offline-protocol-sdk) on Maven Central | `implementation("com.offlineprotocol:offline-protocol-sdk:0.36.0")`, see below |
| C, and any language that calls C | `offline_protocol.h` and the native library in each [GitHub release](https://github.com/Offline-Protocol/offline-protocol-sdk/releases)'s desktop archives | See [bindings/c](bindings/c/README.md) |
| Flutter (iOS, Android, preview) | [`offline_protocol`](bindings/flutter/README.md) plugin in this repository | Path dependency; see [bindings/flutter](bindings/flutter/README.md) |
| Java (JVM 22+, desktop and server) | [`com.offlineprotocol:offline-protocol-java`](https://central.sonatype.com/artifact/com.offlineprotocol/offline-protocol-java) on Maven Central, over the native library in each release's desktop archives | `implementation("com.offlineprotocol:offline-protocol-java:0.36.0")`, see [bindings/java](bindings/java/README.md) |
| C# (.NET 8, desktop and server, preview) | Source in [bindings/csharp](bindings/csharp/README.md), over the C API and the native library in each release's desktop archives; not on NuGet | Project reference; see [bindings/csharp](bindings/csharp/README.md) |
| Ruby (desktop and server) | [`offline_protocol`](https://rubygems.org/gems/offline_protocol) on RubyGems, over the native library in each release's desktop archives | `gem install offline_protocol`, see [bindings/ruby](bindings/ruby/README.md) |
| Browser (Chromium, Firefox, Safari; experimental) | [`@offline-protocol/web`](https://www.npmjs.com/package/@offline-protocol/web) on npm | `npm install @offline-protocol/web`, see [bindings/web](bindings/web/README.md) |

**Python.** Wheels are published for Python 3.10 or later on macOS arm64
(macOS 14 or later), Linux x86_64 and aarch64 (`manylinux_2_34`, so glibc
2.34 or later) and Windows x86_64. There is no wheel for Intel macOS, for musl
Linux such as Alpine, or for an older glibc, and no source distribution, so on
those hosts pip finds nothing to install: [build from
source](#build-python-desktop-bindings) instead. The import name is
`offline_protocol_sdk`.

**Swift (preview).** The package needs no React Native. It is iOS only (iOS
13 or later; no macOS or Mac Catalyst slice):

```swift
dependencies: [
    .package(url: "https://github.com/Offline-Protocol/offline-protocol-swift.git", from: "0.36.0")
],
targets: [
    .target(name: "YourApp", dependencies: [
        .product(name: "OfflineProtocolSDK", package: "offline-protocol-swift")
    ])
]
```

It is an early package. `OfflineProtocolReferenceStorage` opens the built-in
Keychain and file stores; wiring the transports to the engine is the
application's to write; and the public API is not a decided one, so names in
it may change. The [native iOS guide](docs/ios-native-distribution.md) has the
steps. The package repository is generated by each release, so issues
and pull requests belong in this repository. See [bindings/swift](bindings/swift/README.md).

**Android (preview).** The library is on Maven Central and needs no React
Native:

```kotlin
dependencies {
    implementation("com.offlineprotocol:offline-protocol-sdk:0.36.0")
}
```

It is built from the React Native module's sources, less the files that need
React, so it carries the transport managers, as described in
[bindings/kotlin](bindings/kotlin/README.md), and it is as early as the Swift
package. Each release also attaches `offline-protocol-X.Y.Z-android.zip`, which
holds only the generated Kotlin bindings
(`uniffi/offline_protocol/offline_protocol.kt`, which call the library through
JNA) and the native libraries for `arm64-v8a`, `armeabi-v7a`, `x86` and
`x86_64`.

The release also attaches native libraries for Linux (x86_64, aarch64), macOS
(arm64) and Windows (x86_64), and the iOS XCFramework. Contributors, and
anyone on a platform without a published package, use [Building the
SDK](#building-the-sdk).

## Quick Start

### For React Native Apps

```bash
npm install @offline-protocol/mesh-sdk
```

```typescript
import { OfflineProtocol, MessagePriority } from '@offline-protocol/mesh-sdk';

const protocol = new OfflineProtocol({
  appLabel: 'my-app',
  profile: 'user123',
  // Encryption is enabled by default!
});

// start() also initializes MLS with the platform's secure storage,
// unless encryption.enabled is false
await protocol.start();

// Messages are automatically encrypted!
const messageId = await protocol.sendMessage({
  recipient: peerAddress,  // the peer's off1… address; a username reaches nobody
  content: 'Hello!',  // Automatically encrypted
  priority: MessagePriority.Medium,
});
```

### For Python Desktop Apps

The Python binding supports macOS, Linux, and Windows. Install it from PyPI
(the [wheel platforms](#install) are above):

```bash
pip install offline-protocol-sdk
```

On a host without a wheel, [build it from source](#build-python-desktop-bindings).

```python
from offline_protocol_sdk import ProtocolManager
from offline_protocol_sdk.offline_protocol import ProtocolConfig, OverflowPolicy

config = ProtocolConfig(
    app_label="my-app",
    profile="user123",
    ble_enabled=False,
    wifi_direct_enabled=False,
    internet_enabled=True,
    reticulum_enabled=False,
    nostr_enabled=False,
    prefer_online=True,
    initial_ttl=8,
    encryption_enabled=True,
    auto_key_exchange=True,
    store_pending=True,
    require_encryption=False,
    max_pending_per_peer=64,
    max_pending_global=4096,
    pending_ttl_ms=86_400_000,  # 24 h — matches the SDK default
    overflow_policy=OverflowPolicy.DROP_OLDEST,
)
protocol = ProtocolManager(
    config,
    # Must be removed by the application uninstaller.
    state_root="/app/install-owned-data/offline-protocol",
)
```

See the [Python binding guide](bindings/python/README.md) for transport setup,
secure storage, and complete lifecycle examples.

### Encryption Configuration

Encryption is **fail-closed by default**: if a message cannot be encrypted
(e.g. MLS was never initialized), the send fails with a typed error instead of
silently falling back to plaintext. Messages to peers whose secure session is
still being established are queued and delivered encrypted once it is ready.

```typescript
const protocol = new OfflineProtocol({
  appLabel: 'my-app',
  profile: 'user123',
  encryption: {
    enabled: true,           // Auto-encrypt (default)
    autoKeyExchange: true,   // Exchange keys on peer discovery (default)
    storePending: true,      // Queue messages until session ready (default)
    requireEncryption: true, // Fail closed, never silent plaintext (default)
  },
});
```

To deliberately operate in plaintext (e.g. an open-broadcast mesh with no
provisioned key storage), opt out explicitly with `requireEncryption: false` —
each plaintext send then emits a `security_warning` event with the
`PLAINTEXT_SEND` reason code (once per peer).


## Building the SDK

### Prerequisites
- Rust (via rustup)
- uniffi-bindgen: `cargo install uniffi --version 0.32.2 --features cli --locked` (must match the workspace `uniffi = "0.32"` pin)
- uniffi-bindgen-java: `cargo install uniffi-bindgen-java --version 0.5.2 --locked` (the 0.5 series generates for UniFFI 0.32)
- For Android: the Android NDK (set `ANDROID_NDK_HOME`); for iOS: Xcode

### Build Mobile UniFFI Libraries

```bash
cd bindings/react-native

# Build for all platforms
npm run build:uniffi:all

# Or build individually
npm run build:uniffi:ios      # iOS only
npm run build:uniffi:android  # Android only
```

### Regenerate Bindings After a UDL Change

```bash
./scripts/generate-bindings.sh
```

One script generates all five languages — Swift, Kotlin, Python, Ruby and Java — because
they are one artifact set produced from one UDL and carry the FFI checksums of
the library they were generated against. Regenerating a subset leaves the rest
describing a different ABI, which no build catches; the app fails at the first
call instead. `npm run generate:bindings` and the platform build scripts
delegate here, so every path produces the whole set. Commit all five together.

### Build Python Desktop Bindings

```bash
cd bindings/python
bash scripts/build-desktop.sh
pip install -e .
```

The desktop build produces the native `.dylib`, `.so`, or `.dll` for the host
platform and regenerates the bindings (all five languages, via the shared
script above).


## Architecture

The SDK consists of modular Rust crates:

- **offline-protocol-core** - Core types and data structures
- **offline-protocol-sealed** - Sealed-envelope codec, address derivation and canonical signing payloads, shared with bare-metal leaf nodes
- **offline-protocol-transport** - Multi-transport abstraction (BLE, WiFi, Internet, Reticulum, Nostr)
- **offline-protocol-router** - DORS routing and relay management
- **offline-protocol-reliability** - ACKs, retries, deduplication
- **offline-protocol-mls** - End-to-end encryption using MLS (RFC 9420)
- **offline-protocol-services** - Service discovery and request/response over mesh
- **offline-protocol-data** - Replicated documents (CRDT) that merge after offline edits
- **offline-protocol-leaf** - A constrained device (lock, sensor) as a never-committing MLS member, for bare metal
- **offline-protocol-telemetry-wire** - The telemetry pipe's batch envelope and event payloads, shared with the ingest
- **offline-protocol** - Main protocol engine with auto-encryption
- **offline-protocol-webrtc-direct** - A WebRTC Direct listener: a page on the local network dials a native device from a code it shows
- **offline-protocol-uniffi** - UniFFI bindings for Swift, Kotlin, Python, Ruby and Java, and the C API
- **offline-protocol-web** - The engine for the browser, driven from a Web Worker

## DORS: Dynamic Offline Relay Switch

DORS automatically selects and switches between Internet, BLE Mesh, Wi-Fi Direct, Reticulum, and Nostr based on real-time network conditions. It scores each transport on signal strength, proximity, bandwidth, congestion, energy efficiency, reliability, and available capacity, then applies hysteresis, cooldown, and stability checks to prevent flapping.

For details, see the [DORS Deep Dive](docs/dors.md) and [DORS Configuration Guide](docs/dors-configuration.md).

## Mesh Networking

The SDK implements a cluster-based, self-organizing mesh network. Devices discover peers via BLE advertisements, form clusters with scored peer connections, and bridge separate clusters automatically.

A message addressed to someone out of radio range is carried by the devices in between: each hands it onward to a bounded set of neighbors until it arrives or runs out of hops. Delivery acknowledgements travel back the same way, so a message that crossed several devices is not mistaken for a lost one. Devices only carry traffic when their own battery policy allows it, and every device caps how much it forwards — per second overall and per neighbor — so a crowded room stays usable rather than filling with repeated copies.

For details, see the [Mesh Networking Guide](docs/mesh.md).

## Documentation

See the [docs/](docs/) directory for detailed guides:

- [Integrator Map](docs/integrator-map.md): **start here** to pick a platform and its guide
- [Upgrading](docs/UPGRADING.md): **read first if you are moving an existing app to a new version**
- [Architecture Deep Dive](docs/architecture.md)
- [API Reference](docs/api-reference.md)
- [Configuration Guide](docs/configuration.md)
- [Message Delivery](docs/message-delivery.md) — ACK ladder, retries, offline park/push, group delivery reports
- [DORS Deep Dive](docs/dors.md) / [DORS Configuration](docs/dors-configuration.md)
- [Mesh Networking Guide](docs/mesh.md)
- [MLS Encryption Integration](docs/mls-integration.md)
- [Transport Architecture](docs/transport-architecture.md)
- [Replicated Documents](docs/data.md)
- [Service Discovery](docs/service-discovery.md)
- [React Native Integration](docs/react-native-integration.md)
- [Python Desktop Bindings](bindings/python/README.md)
- [Reticulum Transport](docs/reticulum.md) / [Nostr Transport](docs/nostr.md)
- [Telemetry](docs/telemetry.md) / [Privacy](docs/privacy.md)
- [iOS Integration](docs/ios-integration.md) / [Android Integration](docs/android-integration.md)

Reference material for anyone implementing against the protocol or changing its
behaviour:

- [Protocol Specification](docs/spec/README.md), the wire and behaviour contract,
  independent of this implementation
- [Threat Model](docs/security/threat-model.md), including the residual risks
  stated plainly
- [State Machines](docs/state-machines/README.md) for delivery, retries,
  sessions, groups, and transports
- [Architecture Decision Records](docs/adr/README.md), why the non-obvious
  choices are what they are
- [Bridge Contracts](docs/bridges/README.md) for Swift, Kotlin, Python, Ruby, Java,
  C, C#, Flutter, TypeScript and the browser

## Community

Building on the SDK? Join the [developer Discord](https://discord.gg/9TQGrxaPJk) to ask questions, get
help debugging a mesh or a transport, share what you are building and hear about
releases first. Bugs and feature requests still go to
[GitHub issues](https://github.com/Offline-Protocol/offline-protocol-sdk/issues),
and security reports follow [SECURITY.md](SECURITY.md), never Discord.

## Development

```bash
cargo build --workspace            # Build
cargo test --workspace             # Test
cargo clippy --workspace -- -D warnings  # Lint
cargo fmt --all                    # Format
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for development guidelines and [QUICKSTART.md](QUICKSTART.md) for platform-specific setup.

## License

Copyright © 2025-2026 Offline Protocol, Inc.

The Offline Protocol SDK is **dual-licensed**:

- **GNU Affero General Public License v3.0** (AGPL-3.0-only) — see [LICENSE](LICENSE).
  Free for use in projects that comply with AGPL-3.0, including its network-use
  source-disclosure requirement (section 13).
- **Commercial License** — for organizations that cannot or do not wish to comply
  with the AGPL (e.g., shipping the SDK inside a proprietary mobile app or SaaS
  without releasing source). See [LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md)
  for terms and contact details.

You may use the SDK under **either** license; you do not need both. Contributions
are accepted under the terms described in [CONTRIBUTING.md](CONTRIBUTING.md).

App-store distribution has consequences under the AGPL — see the
[Licensing FAQ](docs/licensing-faq.md). And this software contains encryption:
[EXPORT.md](EXPORT.md) describes its export-control status and what app teams
must handle themselves.

Neither license grants rights to the "Offline Protocol" name or logo — see
[TRADEMARKS.md](TRADEMARKS.md).
