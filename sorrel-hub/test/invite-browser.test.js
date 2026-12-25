import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import http from 'node:http';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { createApp } from '../src/app.js';
import { createInviteBrowserAuth, INVITE_SESSION_TTL_MS } from '../src/auth/invite-browser.js';
import { createFsMetadataStore } from '../src/fs-metadata-store.js';
import { createInMemoryStore } from '../src/store.js';
import { runPeople } from '../scripts/people.mjs';

const ORIGIN = 'https://hub.example.com';
const HOUR = 60 * 60 * 1000;

function files(t) {
  const root = mkdtempSync(join(tmpdir(), 'sorrel-invite-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const file = join(root, 'people.json');
  const people = (command, target, options) => runPeople(command, target, { file, origin: ORIGIN, ...options });
  return { root, file, people, env: { SORREL_HUB_AUTH: 'invite', SORREL_HUB_PUBLIC_URL: ORIGIN, SORREL_HUB_PEOPLE_FILE: file } };
}

async function hub(t, { env, store = createInMemoryStore(), clock = { offset: 0 } }) {
  const log = [];
  t.mock.method(console, 'info', line => log.push(line));
  const now = () => Date.now() + clock.offset;
  const app = createApp({ env, store, browserAuth: createInviteBrowserAuth(env, store, { now }) });
  const server = http.createServer(app.handleRequest);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const close = () => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); });
  t.after(close);
  async function call(path, { method = 'GET', body, cookie, bearer, origin = ORIGIN, headers = {} } = {}) {
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, { method,
      headers: { ...(origin ? { origin } : {}), ...(cookie ? { cookie } : {}), ...(bearer ? { authorization: `Bearer ${bearer}` } : {}),
        ...(body ? { 'content-type': 'application/json' } : {}), ...headers },
      body: body && JSON.stringify(body) });
    return { status: response.status, body: await response.json(), setCookie: response.headers.getSetCookie() };
  }
  const post = (path, body, options) => call(path, { method: 'POST', body, ...options });
  const token = link => new URL(link.url).hash.slice(1);
  const invite = (link, confirm = true, options) => post('/auth/invite', { token: token(link), confirm }, options);
  async function signIn(link, options) {
    const result = await invite(link, true, options);
    assert.equal(result.status, 200, JSON.stringify(result.body));
    return result.setCookie.at(-1).split(';')[0];
  }
  const who = async options => (await call('/session', options)).body.data.session?.principal.id ?? null;
  return { app, call, post, invite, signIn, who, token, log, close, store };
}

test('a link signs in one browser once, and looking at it changes nothing', async t => {
  const { people, env, file } = files(t);
  const alice = people('create', 'Alice Example');
  const { invite, who, call, token, log, store } = await hub(t, { env });

  assert.deepEqual((await call('/capabilities')).body.data.auth, { mode: 'invite', session: 'cookie', browserLogin: true, cliLogin: 'device', cliTokenTtlDays: 30 });
  for (let i = 0; i < 3; i += 1) {
    const seen = await invite(alice.link, false);
    assert.deepEqual([seen.status, seen.body.data, seen.setCookie], [200, { name: 'Alice Example' }, []]);
  }
  assert.equal((await call(`/auth/invite?token=${token(alice.link)}`)).status, 405, 'GET never signs in');

  // Of several requests at the same time exactly one wins.
  const results = await Promise.all(Array.from({ length: 5 }, () => invite(alice.link)));
  assert.deepEqual(results.map(result => result.status).sort(), [200, 404, 404, 404, 404]);
  const [header] = results.find(result => result.status === 200).setCookie;
  assert.match(header, /^__Host-sorrel-session=[0-9a-f]{24}_[\w-]{43}; Path=\/; HttpOnly; Secure; SameSite=Lax; Max-Age=604800$/);
  const cookie = header.split(';')[0];
  assert.equal(await who({ cookie }), `invite:${alice.id}`);
  assert.equal((await invite(alice.link, false)).status, 404, 'a used link is not shown either');

  // Neither the link nor the cookie can be found in what the server keeps.
  const kept = `${readFileSync(file, 'utf8')}${JSON.stringify([...store.browserSessions.values()])}${log.join()}`;
  for (const secret of [token(alice.link), cookie.split('=')[1]]) assert.ok(!kept.includes(secret.slice(-43)));
  assert.ok(!log.join().includes('Alice'), 'the log names the id, not the person');
  assert.ok(log.some(line => line.includes('invite.accepted') && line.includes(alice.id)));
});

test('wrong, expired, replaced and foreign links are refused in the same way', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice');
  const bob = people('create', 'Bob', { hours: 1 });
  const clock = { offset: 0 };
  const { invite, post, token, signIn } = await hub(t, { env, clock });
  const good = token(alice.link);
  const mixed = `${good.slice(0, 35)}_${token(bob.link).slice(-43)}`;
  const refused = [];
  for (const wrong of [mixed, `${good}x`, good.slice(0, -1), good.toUpperCase(), '', null, 7, [good], { good }, undefined]) {
    refused.push(await post('/auth/invite', { token: wrong, confirm: true }));
  }
  clock.offset = HOUR;
  refused.push(await invite(bob.link));
  const second = people('link', alice.id);
  refused.push(await invite(alice.link));
  assert.equal(new Set(refused.map(result => JSON.stringify(result))).size, 1);
  assert.deepEqual([refused[0].status, refused[0].body.error.code, refused[0].setCookie], [404, 'invalid_invite', []]);
  await signIn(second.link);

  for (const body of [{ token: good }, { token: good, confirm: 'yes' }, { token: good, confirm: true, principal: 'x' }]) {
    assert.equal((await post('/auth/invite', body)).status, 400);
  }
  assert.equal((await post('/auth/invite', { token: 'x'.repeat(5000), confirm: true })).status, 413);
});

test('a flood of wrong links is cut off without locking out a real one', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice');
  const { post, signIn, log } = await hub(t, { env });
  const wrong = await Promise.all(Array.from({ length: 60 }, () => post('/auth/invite', { token: 'wrong', confirm: true })));
  assert.equal(wrong.filter(result => result.status === 429).length, 30);
  assert.equal(log.filter(line => line.includes('invite.refused')).length, 30);
  await signIn(alice.link);
});

test('only the Hub\'s own pages can sign in, act or sign out', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice');
  const { invite, signIn, post, who } = await hub(t, { env });
  for (const foreign of [{ origin: 'https://evil.example' }, { origin: null }, { headers: { 'sec-fetch-site': 'cross-site' } }]) {
    assert.equal((await invite(alice.link, true, foreign)).status, 403);
    assert.equal((await invite(alice.link, false, foreign)).status, 403);
  }
  const cookie = await signIn(alice.link);
  for (const foreign of [{ origin: 'https://evil.example' }, { origin: null }]) {
    assert.equal((await post('/projects', { name: 'x' }, { cookie, ...foreign })).status, 403);
    assert.equal((await post('/auth/logout', {}, { cookie, ...foreign })).status, 403);
  }
  assert.equal(await who({ cookie }), `invite:${alice.id}`);
});

test('sign-out, a new sign-in and expiry end a session', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice');
  const clock = { offset: 0 };
  const { signIn, post, who, call } = await hub(t, { env, clock });
  const first = await signIn(alice.link);
  const second = await signIn(people('link', alice.id).link, { cookie: first });
  assert.equal(await who({ cookie: first }), null, 'the browser replaced its session');
  const out = await post('/auth/logout', {}, { cookie: second });
  assert.deepEqual([out.body.data, out.setCookie.length], [{ logoutUrl: `${ORIGIN}/` }, 1]);
  assert.match(out.setCookie[0], /^__Host-sorrel-session=;.*Max-Age=0$/);
  assert.equal(await who({ cookie: second }), null);

  const third = await signIn(people('link', alice.id).link);
  clock.offset = INVITE_SESSION_TTL_MS - 1000;
  assert.equal(await who({ cookie: third }), `invite:${alice.id}`, 'the same person with every link');
  clock.offset = INVITE_SESSION_TTL_MS;
  assert.equal(await who({ cookie: third }), null);
  assert.equal((await call('/projects', { cookie: third })).status, 401);

  // Forged, doubled and swapped cookies are nobody.
  clock.offset = 0;
  const [id, secret] = third.split('=')[1].split(/_(.*)/s);
  for (const cookie of [`__Host-sorrel-session=${id}_${'A'.repeat(43)}`, `__Host-sorrel-session=${first.split('=')[1].slice(0, 24)}_${secret}`,
    `${third}; ${third}`, `sorrel-session=${id}_${secret}`, '__Host-sorrel-session=constructor']) {
    assert.equal(await who({ cookie }), null, cookie);
  }
  assert.equal(await who({ headers: { 'x-sorrel-acting-principal': '{"type":"user","id":"local"}' } }), null);
  assert.equal(await who({ bearer: secret }), null);
});

async function cliToken(hub, cookie) {
  const { post } = hub;
  const device = (await post('/auth/cli/device', { label: 'laptop' })).body;
  assert.equal((await post('/auth/cli/approve', { user_code: device.user_code, decision: 'approve' }, { cookie })).status, 200);
  return () => post('/auth/cli/token', { grant_type: 'urn:ietf:params:oauth:grant-type:device_code', device_code: device.device_code });
}

test('signing out everywhere and disabling end sessions, terminals and open links at once', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice');
  const bob = people('create', 'Bob');
  const running = await hub(t, { env });
  const { signIn, who, invite, post, call } = running;
  const bobCookie = await signIn(bob.link);
  for (const command of ['sign-out', 'disable']) {
    const cookie = await signIn(people('link', alice.id).link);
    const exchange = await cliToken(running, cookie);
    const bearer = (await exchange()).body.access_token;
    assert.equal(await who({ bearer }), `invite:${alice.id}`);
    const late = await cliToken(running, cookie);
    const open = people('link', alice.id).link;

    people(command, alice.id);
    assert.equal(await who({ cookie }), null);
    assert.equal(await who({ bearer }), null);
    assert.equal((await call('/projects', { bearer })).status, 401);
    assert.equal((await invite(open)).status, 404);
    assert.deepEqual([(await late()).body.error], ['access_denied'], 'an approval does not outlive the sign-in');
    assert.equal(await who({ cookie: bobCookie }), `invite:${bob.id}`, 'nobody else is affected');
  }
  assert.throws(() => people('link', alice.id), /disabled/);
  people('enable', alice.id);
  const cookie = await signIn(people('link', alice.id).link);
  const { data } = (await call('/auth/cli/tokens', { cookie })).body;
  assert.deepEqual(data.map(token => token.status), ['unusable', 'unusable'], 'old terminals stay signed out');
  assert.ok(data.every(token => !('secretHash' in token) && !('generation' in token)));
  assert.equal((await post('/auth/cli/approve', { user_code: 'BCDF-GHJK', decision: 'approve' })).status, 401);
});

test('a session that ends while a request waits does not run it', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice');
  const { signIn, app } = await hub(t, { env });
  const cookie = await signIn(alice.link);
  const auth = createInviteBrowserAuth(env, app.store);
  const resolved = await auth.resolveSession({ method: 'GET', headers: { cookie } }, {});
  assert.equal(auth.isSessionLive(resolved), true);
  people('sign-out', alice.id);
  assert.equal(auth.isSessionLive(resolved), false);
});

test('a kept WorkOS identity stays the same, and tokens do not cross modes', async t => {
  const { people, env } = files(t);
  const alice = people('create', 'Alice', { as: 'workos:user_fixture' });
  const invited = await hub(t, { env });
  const cookie = await invited.signIn(alice.link);
  assert.equal(await invited.who({ cookie }), 'workos:user_fixture');
  const bearer = (await (await cliToken(invited, cookie))()).body.access_token;
  assert.equal(await invited.who({ bearer }), 'workos:user_fixture');

  // The same data in another mode: the token of the invited sign-in is nobody.
  const other = createApp({ env: { SORREL_HUB_AUTH: 'oidc' }, store: invited.store });
  assert.equal(other.cliTokens.resolve(`Bearer ${bearer}`), null);
  const foreign = other.cliTokens.issue({ principal: { type: 'user', id: 'workos:user_fixture' }, authMode: 'workos', idpSubject: 'user_fixture' });
  assert.ok(other.cliTokens.resolve(`Bearer ${foreign.token}`));
  assert.equal(await invited.who({ bearer: foreign.token }), null);
  // Its owner sees that it is not gone, and can revoke it for every mode.
  const { data } = (await invited.call('/auth/cli/tokens', { cookie })).body;
  assert.deepEqual(data.map(token => token.status).sort(), ['active', 'unusable']);
  assert.equal((await invited.call('/auth/cli/tokens', { method: 'DELETE', cookie })).body.data.revoked, 2);
  assert.equal(other.cliTokens.resolve(`Bearer ${foreign.token}`), null);
});

test('used links and sessions survive a restart, and damaged records stop it', async t => {
  const { people, env, root } = files(t);
  const alice = people('create', 'Alice');
  const metadata = join(root, 'metadata');
  const before = await hub(t, { env, store: createFsMetadataStore(metadata) });
  const cookie = await before.signIn(alice.link);
  await before.close();
  await before.app.close();
  const after = await hub(t, { env, store: createFsMetadataStore(metadata) });
  assert.equal(await after.who({ cookie }), `invite:${alice.id}`);
  assert.equal((await after.invite(alice.link)).status, 404);
  await after.app.close();
  const [record] = readdirSync(join(metadata, 'browserSessions'));
  writeFileSync(join(metadata, 'browserSessions', record), '{');
  assert.throws(() => createFsMetadataStore(metadata), /browserSessions is corrupt/);
});

test('a missing or damaged configuration admits nobody', async t => {
  const { people, env, file } = files(t);
  const start = overrides => createApp({ env: { ...env, ...overrides } });
  assert.throws(() => start(), /SORREL_HUB_PEOPLE_FILE cannot be used: ENOENT/);
  const alice = people('create', 'Alice');
  assert.throws(() => start({ SORREL_HUB_PEOPLE_FILE: '' }), /needs SORREL_HUB_PEOPLE_FILE/);
  for (const url of [undefined, 'http://hub.example.com', 'https://hub.example.com/path', 'https://a:b@hub.example.com']) {
    assert.throws(() => start({ SORREL_HUB_PUBLIC_URL: url }), /HTTPS origin/);
  }
  assert.throws(() => createApp({ env: { SORREL_HUB_AUTH: 'invites' } }), /must be dev, workos, oidc or invite/);

  const { signIn, call, invite } = await hub(t, { env });
  const cookie = await signIn(alice.link);
  const good = readFileSync(file, 'utf8');
  const [person] = JSON.parse(good).people;
  const damaged = ['', '{', '{"version":2,"people":[]}', ...[{ generation: undefined }, { disabled: 'no' }, { principalId: 'user:local' },
    { principalId: 'invite:person_0000000000000000' }, { link: {} }, { id: '../x' }].map(change => JSON.stringify({ version: 1, people: [{ ...person, ...change }] })),
  JSON.stringify({ version: 1, people: [person, person] })];
  for (const text of damaged) {
    writeFileSync(file, text);
    assert.equal((await call('/projects', { cookie })).status, 503, text);
    assert.equal((await invite(alice.link)).status, 503);
    assert.throws(() => start(), /cannot be used/);
  }
  writeFileSync(file, good);
  assert.equal((await call('/projects', { cookie })).status, 200);
});

test('operator commands refuse mistakes and leave the file alone', t => {
  const { people, file } = files(t);
  const alice = people('create', 'Alice', { as: 'workos:user_fixture' });
  const before = readFileSync(file, 'utf8');
  for (const [args, message] of [
    [['create', ' Bob'], /printable/], [['create', 'Bob\u0007'], /printable/], [['create'], /name is required/],
    [['create', 'Bob', { as: 'workos:user_fixture' }], /already belongs/], [['create', 'Bob', { as: 'user_x' }], /workos:user_/],
    [['create', 'Bob', { as: 'invite:person_0000000000000000' }], /workos:user_/],
    [['create', 'Bob', { hours: 73 }], /--hours/], [['create', 'Bob', { hours: 1.5 }], /--hours/], [['create', 'Bob', { origin: 'http://x' }], /HTTPS/],
    [['link', 'Alice'], /there is no Alice/], [['remove', alice.id], /unknown command/],
  ]) assert.throws(() => people(...args), message);
  assert.equal(readFileSync(file, 'utf8'), before);
  assert.equal(existsSync(`${file}.lock`), false);

  writeFileSync(`${file}.lock`, '');
  assert.throws(() => people('disable', alice.id), /another command is changing/);
  rmSync(`${file}.lock`);

  const run = (...args) => spawnSync(process.execPath, [fileURLToPath(new URL('../scripts/people.mjs', import.meta.url)), ...args,
    '--people-file', file, '--origin', ORIGIN].filter(arg => args[0] !== 'list' || arg !== '--origin' && arg !== ORIGIN), { encoding: 'utf8' });
  for (const [args, message] of [
    [['link', alice.id, '--as', 'workos:user_other'], 'link does not take --as'],
    [['disable', alice.id], 'disable does not take --origin'],
    [['create', 'Bob', '--as', 'workos:user_a', '--as', 'workos:user_b'], '--as is given twice'],
    [['list', alice.id], 'too many arguments; quote a name with spaces'], [['remove', alice.id], 'unknown command remove'],
  ]) assert.equal(run(...args).stderr, `people: ${message}\n`);
  assert.equal(readFileSync(file, 'utf8'), before);
  assert.equal(JSON.parse(run('list').stdout)[0].id, alice.id);

  const [listed] = people('list');
  assert.deepEqual(listed, { id: alice.id, name: 'Alice', principalId: 'workos:user_fixture', disabled: false, linkExpiresAt: alice.link.expiresAt });
});
