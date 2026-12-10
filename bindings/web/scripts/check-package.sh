#!/usr/bin/env bash
# Runs before `npm pack` and `npm publish` (the `prepack` script). Refuses a
# package without the engine module, or with one that does not match the
# package's JavaScript.
#
# pkg/ is build output and ignored by git, so a checkout that never ran
# build.sh still packs without a word: npm drops a `files` entry that matches
# nothing. Glue and module from two different builds pack just as quietly. The package would install and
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

# The glue and the module come from one wasm-bindgen run, checked both ways.
#
# The module's imports are what tell two builds apart. wasm-bindgen names
# each one with a hash of the build (`__wbg_write_5e82f05f3bafd79b`), and the
# glue supplies every one by that name, so glue from any other build lacks
# them and the worker fails to instantiate the module. The exports are
# checked too, but they are the Rust API's names and stay the same from one
# commit to the next: on their own they would pass a neighbouring build.
node --input-type=module - <<'JS' || fail "pkg/offline_protocol_web.js and the module are from different builds"
import { readFileSync } from "node:fs";
const bytes = readFileSync("pkg/offline_protocol_web_bg.wasm");
const module = new WebAssembly.Module(bytes);
const glue = readFileSync("pkg/offline_protocol_web.js", "utf8");
const report = (what, names) => {
  if (!names.length) return false;
  console.error(`${names.length} ${what}: ${names.slice(0, 5).join(", ")}`);
  return true;
};
const imports = WebAssembly.Module.imports(module).map((i) => i.name);
const unsupplied = [...new Set(imports)].filter((name) => !glue.includes(name));
const exported = new Set(WebAssembly.Module.exports(module).map((e) => e.name));
const used = [...glue.matchAll(/\bwasm\.([A-Za-z_$][\w$]*)/g)].map((m) => m[1]);
const missing = [...new Set(used)].filter((name) => !exported.has(name));
const bad = report("module imports the glue does not supply", unsupplied)
  | report("exports the glue uses that the module lacks", missing);
if (bad) process.exit(1);
JS

# stderr: `npm pack --json` prints the listing on stdout.
echo "bindings/web: package contents check out (module $size bytes)" >&2
