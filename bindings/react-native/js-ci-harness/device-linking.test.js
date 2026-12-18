#!/usr/bin/env node
/**
 * Device linking (ADR 0042) through the JS SDK (`src/index.ts`): each method
 * reaches the native method of the same name with the argument shape the
 * shared bridges read (`ttlSecs` nested in an options map, which Android's
 * `@ReactMethod` needs because it has no nullable number), and the one
 * argument JavaScript can check before the bridge is refused here rather
 * than truncated by a native narrowing.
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
  const outDir = fs.mkdtempSync(path.join(os.tmpdir(), 'op-rn-device-link-'));
  execFileSync(
    process.execPath,
    [tsc, '--outDir', outDir, '--declaration', 'false', '--declarationMap', 'false'],
    { cwd: PACKAGE_DIR, stdio: 'inherit' }
  );
  return outDir;
}

let nativeOverrides = {};
let nativeCalls = [];

const nativeModule = new Proxy(
  {},
  {
    get(_target, method) {
      if (typeof method !== 'string') return undefined;
      return (...args) => {
        nativeCalls.push({ method, args });
        const override = nativeOverrides[method];
        if (override) return override(...args);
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

const tests = [];
const test = (name, fn) => tests.push({ name, fn });

let OfflineProtocol;

const newSdk = () => new OfflineProtocol({ appLabel: 'harness', profile: 'harness-profile' });

function onlyCall(method) {
  const matches = nativeCalls.filter((c) => c.method === method);
  assert.equal(matches.length, 1, `expected exactly one ${method} call, saw ${matches.length}`);
  return matches[0];
}

const ISSUER = 'off1qyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqszqgpqyqsxyz';

test('createPersonalSpace resolves the native space id', async () => {
  nativeOverrides.createPersonalSpace = () => Promise.resolve('space-1');
  assert.equal(await newSdk().createPersonalSpace(), 'space-1');
  assert.deepEqual(onlyCall('createPersonalSpace').args, []);
});

test('personalSpaceId maps an absent space to null', async () => {
  nativeOverrides.personalSpaceId = () => Promise.resolve(undefined);
  assert.equal(await newSdk().personalSpaceId(), null);
  nativeOverrides.personalSpaceId = () => Promise.resolve('space-1');
  assert.equal(await newSdk().personalSpaceId(), 'space-1');
});

test('createDeviceLinkCode without a lifetime sends an empty options map', async () => {
  nativeOverrides.createDeviceLinkCode = () => Promise.resolve('oplink1.x');
  assert.equal(await newSdk().createDeviceLinkCode(), 'oplink1.x');
  assert.deepEqual(onlyCall('createDeviceLinkCode').args, [{}]);
});

test('createDeviceLinkCode nests ttlSecs in the options map', async () => {
  await newSdk().createDeviceLinkCode(120);
  assert.deepEqual(onlyCall('createDeviceLinkCode').args, [{ ttlSecs: 120 }]);
});

test('createDeviceLinkCode leaves the range to the core', async () => {
  // 5 is below the core's minimum; JavaScript does not duplicate the bound,
  // so the core's refusal is the one the app sees.
  await newSdk().createDeviceLinkCode(5);
  assert.deepEqual(onlyCall('createDeviceLinkCode').args, [{ ttlSecs: 5 }]);
});

test('createDeviceLinkCode refuses a lifetime no bridge could pass unchanged', async () => {
  const sdk = newSdk();
  for (const bad of [600.5, -1, Number.NaN, Infinity]) {
    await assert.rejects(sdk.createDeviceLinkCode(bad), TypeError);
  }
  assert.equal(nativeCalls.length, 0);
});

test('linkDeviceWithCode passes the code through and resolves the issuer', async () => {
  nativeOverrides.linkDeviceWithCode = () => Promise.resolve(ISSUER);
  assert.equal(await newSdk().linkDeviceWithCode('oplink1.code'), ISSUER);
  assert.deepEqual(onlyCall('linkDeviceWithCode').args, ['oplink1.code']);
});

test('a native rejection reaches the caller unchanged', async () => {
  const error = Object.assign(new Error('already linked'), { code: 'InvalidState' });
  nativeOverrides.linkDeviceWithCode = () => Promise.reject(error);
  await assert.rejects(newSdk().linkDeviceWithCode('oplink1.code'), (e) => e === error);
});

test('listLinkedDevices resolves the native list', async () => {
  nativeOverrides.listLinkedDevices = () => Promise.resolve([ISSUER]);
  assert.deepEqual(await newSdk().listLinkedDevices(), [ISSUER]);
  assert.deepEqual(onlyCall('listLinkedDevices').args, []);
});

test('unlinkDevice passes the address through', async () => {
  await newSdk().unlinkDevice(ISSUER);
  assert.deepEqual(onlyCall('unlinkDevice').args, [ISSUER]);
});

test('linkedDevices resolves the native entries unchanged', async () => {
  const entries = [
    { address: ISSUER, name: 'Phone', lastActiveMs: 1700000000000, thisDevice: false },
    { address: 'off1me', name: null, lastActiveMs: null, thisDevice: true },
  ];
  nativeOverrides.linkedDevices = () => Promise.resolve(entries);
  assert.deepEqual(await newSdk().linkedDevices(), entries);
  assert.deepEqual(onlyCall('linkedDevices').args, []);
});

test('setDeviceName passes a name or null through', async () => {
  await newSdk().setDeviceName('Laptop');
  assert.deepEqual(onlyCall('setDeviceName').args, ['Laptop']);
  nativeCalls = [];
  await newSdk().setDeviceName(null);
  assert.deepEqual(onlyCall('setDeviceName').args, [null]);
});

test('setDeviceName refuses anything else rather than clear the name', async () => {
  const sdk = newSdk();
  for (const bad of [undefined, 42, {}, ['Laptop']]) {
    await assert.rejects(sdk.setDeviceName(bad), TypeError);
  }
  assert.equal(nativeCalls.length, 0);
});

(async () => {
  const outDir = compileSdk();
  try {
    ({ OfflineProtocol } = require(path.join(outDir, 'index.js')));

    let failed = 0;
    for (const { name, fn } of tests) {
      nativeOverrides = {};
      nativeCalls = [];
      try {
        await fn();
        console.log(`  ✓ ${name}`);
      } catch (error) {
        failed += 1;
        console.log(`  ✗ ${name}\n      ${error.message}`);
      }
    }

    console.log(failed === 0 ? `\n${tests.length} passed.` : `\n${failed} of ${tests.length} FAILED.`);
    process.exitCode = failed === 0 ? 0 : 1;
  } finally {
    fs.rmSync(outDir, { recursive: true, force: true });
  }
})();
