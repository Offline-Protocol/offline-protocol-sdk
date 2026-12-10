#!/usr/bin/env bash
# Runs before `npm pack` and `npm publish` (the `prepack` script). Refuses a
# package without the engine module, or with one that does not match the
# package's JavaScript.
#
# pkg/ is build output and ignored by git, so a checkout that never ran
# build.sh, or ran it at another commit, still packs without a word: npm
# drops a `files` entry that matches nothing. The package would install and
# then fail in the browser, at the worker's first import, for every user.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
  echo "error: $*" >&2
  echo "       run: bash bindings/web/scripts/build.sh (from the repository root)" >&2
  exit 1
}

for f in pkg/offline_protocol_web.js pkg/offline_protocol_web.d.ts \
  pkg/offline_protocol_web_bg.wasm pkg/offline_protocol_web_bg.wasm.d.ts; do
  [ -s "$f" ] || fail "$f is missing"
done

# A release build is several MB; a debug build is several times larger and
# far slower, and is not something to ship.
size="$(wc -c < pkg/offline_protocol_web_bg.wasm | tr -d ' ')"
if [ "$size" -gt 20000000 ]; then
  fail "pkg/offline_protocol_web_bg.wasm is $size bytes: a debug build? Build with PROFILE=release"
fi

# The glue and the module come from one wasm-bindgen run. Every function the
# glue imports from the module must be one the module exports, or the worker
# fails to instantiate it.
node --input-type=module - <<'JS' || fail "pkg/offline_protocol_web.js and the module are from different builds"
import { readFileSync } from "node:fs";
const bytes = readFileSync("pkg/offline_protocol_web_bg.wasm");
const module = new WebAssembly.Module(bytes);
const exported = new Set(WebAssembly.Module.exports(module).map((e) => e.name));
const glue = readFileSync("pkg/offline_protocol_web.js", "utf8");
const used = [...glue.matchAll(/\bwasm\.([A-Za-z_$][\w$]*)/g)].map((m) => m[1]);
const missing = [...new Set(used)].filter((name) => !exported.has(name));
if (missing.length) {
  console.error(`the glue uses ${missing.length} exports the module lacks: ${missing.slice(0, 5).join(", ")}`);
  process.exit(1);
}
JS

# stderr: `npm pack --json` prints the listing on stdout.
echo "bindings/web: package contents check out (module $size bytes)" >&2
