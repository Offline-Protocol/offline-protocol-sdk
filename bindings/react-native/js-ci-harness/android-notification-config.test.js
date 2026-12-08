#!/usr/bin/env node
/**
 * Behavioral tests for the JS-layer marshalling of `androidNotification`
 * (`src/index.ts`), the wording of the Android keep-alive notification.
 *
 * The section is read natively by `MeshNotificationConfig.fromConfig` when the
 * engine is created, and the service falls back to its own wording field by
 * field. So two things have to hold here: what the app set arrives under the
 * key the Android bridge reads, and what it did not set (or set blank) does
 * not arrive at all, so the native default is the one that applies.
 *
 * See README.md for why the package has no other JS test setup.
 */
'use strict';

const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const Module = require('node:module');
const os = require('node:os');
const path = require('node:path');

const PACKAGE_DIR = path.resolve(__dirname, '..');

function compileSdk() {
  const tsc = path.join(PACKAGE_DIR, 'node_modules', 'typescript', 'bin', 'tsc');
  if (!fs.existsSync(tsc)) {
    throw new Error(`TypeScript not found at ${tsc} — run \`npm ci\` in ${PACKAGE_DIR} first.`);
  }
  const outDir = fs.mkdtempSync(path.join(os.tmpdir(), 'op-rn-android-notification-'));
  execFileSync(
    process.execPath,
    [tsc, '--outDir', outDir, '--declaration', 'false', '--declarationMap', 'false'],
    { cwd: PACKAGE_DIR, stdio: 'inherit' }
  );
  return outDir;
}

let nativeCalls = [];

const nativeModule = new Proxy(
  {},
  {
    get(_target, method) {
      if (typeof method !== 'string') return undefined;
      return (...args) => {
        nativeCalls.push({ method, args });
        return Promise.resolve();
      };
    },
  }
);

class StubNativeEventEmitter {
  addListener() {
    return { remove: () => {} };
  }
}

const realLoad = Module._load;
Module._load = function loadWithReactNativeStub(request) {
  if (request === 'react-native') {
    return {
      NativeModules: { OfflineProtocolModule: nativeModule },
      NativeEventEmitter: StubNativeEventEmitter,
    };
  }
  return realLoad.apply(this, arguments);
};

const realConsole = { log: console.log, warn: console.warn, error: console.error };

function captureConsole() {
  console.log = () => {};
  console.warn = () => {};
  console.error = () => {};
}

function releaseConsole() {
  Object.assign(console, realConsole);
}

const tests = [];
const test = (name, fn) => tests.push({ name, fn });

let OfflineProtocol;

const newSdk = (config = {}) =>
  new OfflineProtocol({ appLabel: 'harness', profile: 'harness-profile', ...config });

function payloadOf(method) {
  const matches = nativeCalls.filter((c) => c.method === method);
  assert.equal(matches.length, 1, `expected exactly one ${method} call, saw ${matches.length}`);
  return JSON.parse(matches[0].args[0]);
}

// ---------------------------------------------------------------------------
// The create-time androidNotification section
// ---------------------------------------------------------------------------

test('every notification field reaches native under androidNotification', async () => {
  const notification = {
    title: 'Chat is on',
    text: 'Messages keep arriving with no signal',
    channelName: 'Nearby messaging',
    channelDescription: 'Shown while nearby messaging runs',
    smallIcon: 'ic_stat_mesh',
    stopActionLabel: 'Turn off',
  };
  const sdk = newSdk({ androidNotification: notification });
  await sdk.start();

  assert.deepEqual(payloadOf('create').androidNotification, notification);
});

test('an unset section is absent from the create payload', async () => {
  const sdk = newSdk({});
  await sdk.start();

  assert.equal('androidNotification' in payloadOf('create'), false);
});

test('only the fields the app set cross the bridge', async () => {
  // The service falls back field by field, so a field this layer filled in
  // would pin today's default wording into every app that changed one line.
  const sdk = newSdk({ androidNotification: { title: 'Chat is on' } });
  await sdk.start();

  assert.deepEqual(payloadOf('create').androidNotification, { title: 'Chat is on' });
});

test('blank fields are dropped, and an all-blank section stays absent', async () => {
  // A blank title would post a notification that says nothing about why the
  // app is running, so blank means "keep the default", here and natively.
  const partly = newSdk({ androidNotification: { title: '  ', text: 'Running' } });
  await partly.start();
  assert.deepEqual(payloadOf('create').androidNotification, { text: 'Running' });

  nativeCalls = [];
  const blank = newSdk({ androidNotification: { title: '', stopActionLabel: ' ' } });
  await blank.start();
  assert.equal('androidNotification' in payloadOf('create'), false);
});

test('a non-string value from an untyped config is dropped, not thrown on', async () => {
  // A plain-JS app or a config read from JSON can carry anything. The field
  // is cosmetic, so it must not be the reason the engine fails to create.
  const sdk = newSdk({ androidNotification: { title: 7, text: null, smallIcon: 'ic_stat_mesh' } });
  await sdk.start();

  assert.deepEqual(payloadOf('create').androidNotification, { smallIcon: 'ic_stat_mesh' });
});

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

(async () => {
  const outDir = compileSdk();
  try {
    ({ OfflineProtocol } = require(path.join(outDir, 'index.js')));

    let failed = 0;
    for (const { name, fn } of tests) {
      nativeCalls = [];
      captureConsole();
      try {
        await fn();
        releaseConsole();
        realConsole.log(`  ✓ ${name}`);
      } catch (error) {
        failed += 1;
        releaseConsole();
        realConsole.log(`  ✗ ${name}\n      ${error.message}`);
      }
    }

    realConsole.log(
      failed === 0 ? `\n${tests.length} passed.` : `\n${failed} of ${tests.length} FAILED.`
    );
    process.exitCode = failed === 0 ? 0 : 1;
  } finally {
    releaseConsole();
    fs.rmSync(outDir, { recursive: true, force: true });
  }
})();
