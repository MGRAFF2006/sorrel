import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const server = fileURLToPath(new URL('../src/server.js', import.meta.url));

test('a missing Core integration binary stops startup with a build hint, not a stack trace', async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), 'sorrel-hub-startup-'));
  const missing = path.join(data, 'no-such-sorrel-core-integration');
  try {
    const child = spawn(process.execPath, [server], {
      env: {
        ...process.env,
        HOST: '127.0.0.1',
        PORT: '0',
        SORREL_HUB_SYNC_STORE: 'fs',
        SORREL_HUB_DATA_DIR: path.join(data, 'sync'),
        SORREL_HUB_METADATA_DIR: path.join(data, 'metadata'),
        SORREL_HUB_CORE_INTEGRATION_BIN: missing,
      },
      stdio: ['ignore', 'ignore', 'pipe'],
    });
    let stderr = '';
    child.stderr.on('data', chunk => { stderr += chunk; });
    const [code] = await once(child, 'exit');
    assert.equal(code, 1);
    assert.match(stderr, /^sorrel-hub: Core integration executable is required/);
    assert.ok(stderr.includes(missing), stderr);
    assert.ok(stderr.includes('cargo build -p sorrel-core --bins'), stderr);
    assert.ok(stderr.includes('SORREL_HUB_CORE_INTEGRATION_BIN'), stderr);
    assert.doesNotMatch(stderr, /\n\s+at /, 'no stack trace');
  } finally {
    fs.rmSync(data, { recursive: true, force: true });
  }
});
