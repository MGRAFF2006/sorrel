import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { networkInterfaces } from 'node:os';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const script = fileURLToPath(new URL('../server/static-server.mjs', import.meta.url));

// The production static server proxies /api to a Hub that may run development
// auth, so without an explicit HOST it must not listen on every interface.
async function listeningLine(env) {
  const child = spawn(process.execPath, [script], {
    env: { ...process.env, PORT: '0', HUB_API_URL: 'http://127.0.0.1:9', ...env },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  try {
    let output = '';
    for await (const chunk of child.stdout) {
      output += chunk;
      if (output.includes('\n')) return output.split('\n')[0];
    }
    throw new Error('static server exited before listening');
  } finally {
    child.kill();
    await once(child, 'exit').catch(() => {});
  }
}

test('static server binds to loopback unless HOST is set', async () => {
  // An empty HOST counts as unset, so an inherited HOST cannot leak in.
  const line = await listeningLine({ HOST: '' });
  assert.match(line, /^sorrel-hub-web listening on http:\/\/127\.0\.0\.1:\d+$/);
});

test('static server honors an explicit HOST', async () => {
  const line = await listeningLine({ HOST: '0.0.0.0' });
  assert.match(line, /^sorrel-hub-web listening on http:\/\/0\.0\.0\.0:\d+$/);
});

test('static server prints an IPv6 address as a usable URL', async (t) => {
  if (!Object.values(networkInterfaces()).flat().some((address) => address.address === '::1')) {
    t.skip('no IPv6 loopback');
    return;
  }
  const line = await listeningLine({ HOST: '::1' });
  assert.match(line, /^sorrel-hub-web listening on http:\/\/\[::1\]:\d+$/);
});
