import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { test } from 'node:test';

const server = fileURLToPath(new URL('../src/server.js', import.meta.url));

function hubEnv(data, binary) {
  return {
    ...process.env,
    HOST: '127.0.0.1',
    PORT: '0',
    SORREL_HUB_SYNC_STORE: 'fs',
    SORREL_HUB_DATA_DIR: path.join(data, 'sync'),
    SORREL_HUB_METADATA_DIR: path.join(data, 'metadata'),
    SORREL_HUB_CORE_INTEGRATION_BIN: binary,
  };
}

async function run(args, env) {
  const child = spawn(process.execPath, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let stdout = '';
  let stderr = '';
  child.stdout.on('data', chunk => { stdout += chunk; });
  child.stderr.on('data', chunk => { stderr += chunk; });
  const [code] = await once(child, 'exit');
  return { code, stdout, stderr };
}

async function withDataDir(fn) {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), 'sorrel-hub-startup-'));
  try { await fn(data); } finally { fs.rmSync(data, { recursive: true, force: true }); }
}

test('a missing Core integration binary stops startup with a build hint, not a stack trace', () => withDataDir(async data => {
  const missing = path.join(data, 'no-such-sorrel-core-integration');
  const { code, stderr } = await run([server], hubEnv(data, missing));
  assert.equal(code, 1);
  assert.match(stderr, /^sorrel-hub: Core integration executable is required/);
  assert.ok(stderr.includes(missing), stderr);
  assert.ok(stderr.includes('cargo build -p sorrel-core --bins'), stderr);
  assert.ok(stderr.includes('SORREL_HUB_CORE_INTEGRATION_BIN'), stderr);
  assert.doesNotMatch(stderr, /\n\s+at /, 'no stack trace');
}));

test('a Core integration binary without execute permission points at permissions, not a rebuild', { skip: process.platform === 'win32' }, () => withDataDir(async data => {
  const notExecutable = path.join(data, 'sorrel-core-integration');
  fs.writeFileSync(notExecutable, '#!/bin/sh\nexit 0\n', { mode: 0o644 });
  const { code, stderr } = await run([server], hubEnv(data, notExecutable));
  assert.equal(code, 1);
  assert.match(stderr, /^sorrel-hub: Core integration executable is required/);
  assert.ok(stderr.includes('EACCES'), stderr);
  assert.ok(stderr.includes(`Check that ${notExecutable} is executable`), stderr);
  assert.doesNotMatch(stderr, /cargo build/);
}));

test('importing server.js with a missing Core binary rejects the import instead of exiting the host', () => withDataDir(async data => {
  const missing = path.join(data, 'no-such-sorrel-core-integration');
  const host = `
    try {
      await import(${JSON.stringify(pathToFileURL(server).href)});
      console.log('imported');
    } catch (error) {
      console.log('rejected: ' + error.message);
    }
    console.log('host continued');
  `;
  const { code, stdout, stderr } = await run(['--input-type=module', '-e', host], hubEnv(data, missing));
  assert.equal(code, 0, stderr);
  assert.match(stdout, /^rejected: Core integration executable is required/);
  assert.match(stdout, /host continued/);
  assert.doesNotMatch(stderr, /sorrel-hub:/);
}));
