import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { acquireDatasetWriter } from './core-integration.js';
import { createApp } from './app.js';
import { createAuthAdapterFromEnv } from './auth/adapter.js';
import { assertSafeHubBind } from './bind-safety.js';
import { resolveTrustedGrants, resolveTrustedPolicies } from './bootstrap-grants.js';
import { createConvexMirror } from './convex-mirror.js';
import { createFsMetadataStore } from './fs-metadata-store.js';
import { createFsRepoSyncStore } from './fs-sync-store.js';
import { createInMemoryStore } from './store.js';
import { assertHostedConfiguration } from './hosted-config.js';

const port = Number.parseInt(process.env.PORT ?? '3000', 10);
const host = process.env.HOST ?? '127.0.0.1';

// Sync objects/refs and product metadata persist to disk by default so data
// survives restarts. SORREL_HUB_SYNC_STORE=memory restores ephemeral
// in-memory behavior for both sync and metadata (createApp() stays in-memory
// for tests regardless).
const syncStoreKind = process.env.SORREL_HUB_SYNC_STORE ?? 'fs';
const dataDir = process.env.SORREL_HUB_DATA_DIR ?? './data/sync';
const metadataDir =
  process.env.SORREL_HUB_METADATA_DIR ?? path.join(dataDir, '..', 'metadata');

// When run as the Hub process, a missing Core binary or a second writer is an
// operator setup problem: report the actionable message instead of an
// uncaught-exception stack trace. A host that imports this module keeps the
// normal rejected import so it can handle the failure itself.
let datasetLease;
if (syncStoreKind !== 'memory') {
  try {
    datasetLease = await acquireDatasetWriter([dataDir, metadataDir]);
  } catch (error) {
    if (!isEntryPoint()) throw error;
    console.error(`sorrel-hub: ${error.message}`);
    process.exit(1);
  }
}

function isEntryPoint() {
  if (!process.argv[1]) return false;
  try {
    return fs.realpathSync(process.argv[1]) === fileURLToPath(import.meta.url);
  } catch {
    return false;
  }
}

const store =
  syncStoreKind === 'memory'
    ? createInMemoryStore()
    : createFsMetadataStore(metadataDir, { sync: createFsRepoSyncStore(dataDir) });

// Optional local-development bootstrap grants let the CLI's `user:local`
// principal push/pull without a separate grant-distribution service. Explicit
// local demo identity also needs SORREL_HUB_LOCAL_DEMO=1; grants are disabled
// unless SORREL_HUB_BOOTSTRAP_GRANTS=1. See bootstrap-grants.js.
const trustedGrantsById = resolveTrustedGrants();
const trustedPoliciesById = resolveTrustedPolicies();
const authAdapter = createAuthAdapterFromEnv();
assertHostedConfiguration(process.env, trustedGrantsById);
if (authAdapter.mode === 'invite' && syncStoreKind === 'memory') {
  throw new Error('Sign-in by invitation needs persistent storage: a restart would make used links work again');
}
const bootstrapGrantsEnabled =
  process.env.SORREL_HUB_BOOTSTRAP_GRANTS === '1' ||
  process.env.SORREL_HUB_BOOTSTRAP_GRANTS === 'true';

assertSafeHubBind({
  host,
  authMode: authAdapter.mode,
  bootstrapGrantsEnabled,
});

const convexMirror = createConvexMirror();
const app = createApp({ datasetLease, store, trustedGrantsById, trustedPoliciesById, authAdapter, convexMirror });

await app.ready;
const server = http.createServer(app.handleRequest);

server.listen(port, host, () => {
  const address = server.address();
  const boundPort = typeof address === 'object' && address ? address.port : port;
  const persistence =
    syncStoreKind === 'memory'
      ? 'in-memory sync and metadata stores'
      : `sync store at ${dataDir}, metadata store at ${metadataDir}`;
  const grantCount = Object.keys(trustedGrantsById).length;
  console.log(
    `sorrel-hub listening on http://${host.includes(':') ? `[${host}]` : host}:${boundPort} (${persistence}; ${grantCount} trusted grant(s); auth=${authAdapter.mode}; convex=${convexMirror.enabled ? 'on' : 'off'})`,
  );
});

process.on('SIGTERM', () => {
  server.close(async () => {
    await app.close();
    process.exit(0);
  });
});
