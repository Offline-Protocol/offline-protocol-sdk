#!/usr/bin/env bash
# Regenerates THIRD-PARTY-NOTICES.md from the shipped-binary dependency graph
# (the offline-protocol-uniffi crate — what actually links into the iOS/Android
# libraries and the Python wheel's native library) and copies it to every
# package that redistributes those binaries. Run after dependency changes.
# The notices job in ci.yml reruns this and fails on any diff, so a missed
# regeneration no longer ships.
set -euo pipefail
cd "$(dirname "$0")/.."

# Pinned because output formatting can change across cargo-about releases,
# which the CI drift gate would misread as stale attribution. ci.yml reads
# this assignment with sed; keep the NAME="value" shape on its own line.
CARGO_ABOUT_VERSION="0.9.1"

installed="$(cargo about --version 2>/dev/null || true)"
if [ "$installed" != "cargo-about $CARGO_ABOUT_VERSION" ]; then
  echo "error: cargo-about $CARGO_ABOUT_VERSION required (found: ${installed:-none})" >&2
  echo "       cargo install cargo-about --version $CARGO_ABOUT_VERSION --features cli --locked" >&2
  exit 1
fi

# With `webrtc-direct`: the iOS, Android and Python libraries ship the WebRTC
# Direct listener (ADR 0039, decision 10), so str0m and its crypto are in the
# graph those packages redistribute even though the crate leaves it off.
cargo about generate \
  --manifest-path crates/offline-protocol-uniffi/Cargo.toml \
  --features webrtc-direct \
  --locked \
  -o THIRD-PARTY-NOTICES.md \
  about.hbs

cp THIRD-PARTY-NOTICES.md bindings/react-native/THIRD-PARTY-NOTICES.md
cp THIRD-PARTY-NOTICES.md bindings/python/THIRD-PARTY-NOTICES.md
# The browser package's graph (crates/offline-protocol-web) is the engine
# without the telemetry thread and the file store, plus wasm-bindgen and
# js-sys, both already in this graph: the same notices cover it.
cp THIRD-PARTY-NOTICES.md bindings/web/THIRD-PARTY-NOTICES.md

echo "Regenerated THIRD-PARTY-NOTICES.md (root, react-native, python, web)."
