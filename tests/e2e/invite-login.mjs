#!/usr/bin/env node
// Root E2E for SORREL_HUB_AUTH=invite with the real Hub server, the real web
// proxy, the operator commands and the real CLI. Two teams work on one Hub:
//   link → sign-in → sorrel login → push → review → trusted check → integration,
//   then expiry, sign-out, sign-out everywhere, disabling and a restart.
//
// Usage: node tests/e2e/invite-login.mjs   (expects target/debug to be built)
import assert from 'node:assert/strict';
import { execFile, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { createHubWebServer } from '../../sorrel-hub-web/server/hub-web-server.mjs';

const ROOT = fileURLToPath(new URL('../../', import.meta.url));
const run = promisify(execFile);
const ORIGIN = 'https://hub.example.com';
const log = message => console.log(`✓ invited sign-in — ${message}`);
// Never inherit tokens, grants or another sign-in mode.
const cleanEnv = () => Object.fromEntries(Object.entries(process.env).filter(([key]) =>
  !/^(SORREL_|WORKOS_|CONVEX_|NODE_OPTIONS$|PORT$|HOST$)/.test(key)));

export async function runInviteLogin() {
  const env = cleanEnv();
  const target = resolve(ROOT, env.CARGO_TARGET_DIR ?? 'target');
  const binary = join(target, 'debug', process.platform === 'win32' ? 'sorrel.exe' : 'sorrel');
  const root = mkdtempSync(join(tmpdir(), 'sorrel-invite-login-'));
  const peopleFile = join(root, 'config/people.json');
  const grantsFile = join(root, 'config/grants.json');
  const hubEnv = {
    ...env, PORT: '0', SORREL_HUB_DEPLOY: 'saas', SORREL_HUB_AUTH: 'invite', SORREL_HUB_PUBLIC_URL: ORIGIN,
    SORREL_HUB_PEOPLE_FILE: peopleFile, SORREL_HUB_TRUSTED_GRANTS_FILE: grantsFile,
    SORREL_HUB_DATA_DIR: join(root, 'sync'), SORREL_HUB_METADATA_DIR: join(root, 'metadata'),
  };
  let output = '';
  let hub;
  let web;

  async function startHub() {
    const child = spawn(process.execPath, ['src/server.js'], { cwd: join(ROOT, 'sorrel-hub'), env: hubEnv, stdio: ['ignore', 'pipe', 'pipe'] });
    const closed = new Promise(done => child.once('close', done));
    child.stderr.on('data', chunk => { output += chunk; });
    child.stdout.on('data', chunk => { output += chunk; });
    const url = await new Promise((done, fail) => {
      createInterface({ input: child.stdout }).on('line', line => { const found = /listening on (http:\S+)/.exec(line); if (found) done(found[1]); });
      closed.then(() => fail(new Error(`Hub did not start: ${output}`)));
    });
    hub = { url, stop: async () => { child.kill('SIGTERM'); await closed; hub = null; } };
    web = createHubWebServer({ root, hubApiUrl: url });
    await new Promise(done => web.listen(0, '127.0.0.1', done));
    web.url = `http://127.0.0.1:${web.address().port}/api`;
  }
  async function stopHub() {
    web?.closeAllConnections();
    await new Promise(done => web ? web.close(done) : done());
    web = null;
    await hub?.stop();
  }

  async function call(path, { method = 'GET', body, cookie, bearer } = {}) {
    const response = await fetch(`${web.url}${path}`, {
      method: body ? 'POST' : method,
      headers: { origin: ORIGIN, 'content-type': 'application/json', ...(cookie ? { cookie } : {}), ...(bearer ? { authorization: `Bearer ${bearer}` } : {}) },
      ...(body ? { body: JSON.stringify(body) } : {}),
    });
    return { status: response.status, cookie: response.headers.getSetCookie().at(-1)?.split(';')[0], ...await response.json() };
  }
  const expect = (result, status) => { assert.equal(result.status, status, JSON.stringify(result)); return result; };

  const secrets = [];
  async function people(...args) {
    const { stdout } = await run(process.execPath, ['scripts/people.mjs', ...args, '--people-file', peopleFile,
      ...(['create', 'link'].includes(args[0]) ? ['--origin', ORIGIN] : [])], { cwd: join(ROOT, 'sorrel-hub') });
    const token = /\/invite#(\S+)/.exec(stdout)?.[1];
    if (token) secrets.push(token.slice(-43));
    return { ...JSON.parse(/^\{[\s\S]*?^\}/m.exec(stdout)[0]), token };
  }
  async function signIn(token) {
    const { cookie } = expect(await call('/auth/invite', { body: { token, confirm: true } }), 200);
    secrets.push(cookie.slice(-43));
    return cookie;
  }
  const who = async options => (await call('/session', options)).data.session?.principal.id ?? null;

  /** One checkout and one home directory per person, like two laptops. */
  function laptop(name) {
    const cwd = join(root, name);
    mkdirSync(cwd);
    const own = { ...env, HOME: join(root, `${name}-home`), SORREL_CONFIG_DIR: join(root, `${name}-home/config`) };
    const sorrel = async (...args) => JSON.parse((await run(binary, [...args, '--json'], { cwd, env: own, timeout: 30_000 })).stdout);
    return { cwd, own, sorrel, write: (file, text) => writeFileSync(join(cwd, file), text) };
  }
  async function login(machine, cookie) {
    const child = spawn(binary, ['login', web.url, '--json'], { cwd: machine.cwd, env: machine.own, stdio: ['ignore', 'pipe', 'pipe'] });
    const exited = new Promise(done => child.once('close', done));
    let errors = '';
    const code = await new Promise((done, fail) => {
      createInterface({ input: child.stderr }).on('line', line => { errors += line; const found = /confirm the code ([A-Z]{4}-[A-Z]{4})/.exec(line); if (found) done(found[1]); });
      exited.then(() => fail(new Error(errors)));
    });
    child.stdout.resume();
    expect(await call('/auth/cli/approve', { body: { user_code: code, decision: 'approve' }, cookie }), 200);
    assert.equal(await exited, 0, errors);
    const { token } = JSON.parse(readFileSync(join(machine.own.SORREL_CONFIG_DIR, 'credentials.json'), 'utf8')).hubs[web.url];
    secrets.push(token.slice(-43));
    return token;
  }

  try {
    // The operator prepares two teams while the Hub is down.
    const alice = await people('create', 'Alice');
    const bob = await people('create', 'Bob');
    const tests = await people('create', 'Test reporter');
    const eve = await people('create', 'Eve');
    const blue = laptop('alice');
    const red = laptop('eve');
    const repos = { blue: (await blue.sorrel('init')).repoId, red: (await red.sorrel('init')).repoId };
    for (const [person, team, role] of [[alice, 'blue', 'member'], [alice, 'blue', 'integrator'], [bob, 'blue', 'reviewer'], [tests, 'blue', 'reporter'], [eve, 'red', 'member']]) {
      const args = ['--subject', person.id, '--role', role, '--organization', `org_${team}`, '--project', `proj_${team}`, '--repository', repos[team]];
      await run(process.execPath, ['scripts/provision-pilot.mjs', ...args, '--metadata-dir', hubEnv.SORREL_HUB_METADATA_DIR, '--grants-file', grantsFile,
        '--people-file', hubEnv.SORREL_HUB_PEOPLE_FILE, '--write'], { cwd: join(ROOT, 'sorrel-hub') });
    }
    hubEnv.SORREL_HUB_REQUIRED_CHECKS_JSON = JSON.stringify({ [repos.blue]: { version: 1, checks: [{ id: 'test', reporter: { type: 'user', id: tests.principalId } }] } });
    await startHub();

    // Looking at a link does not use it; signing in does.
    for (let i = 0; i < 2; i += 1) assert.equal(expect(await call('/auth/invite', { body: { token: alice.token, confirm: false } }), 200).data.name, 'Alice');
    const cookies = { alice: await signIn(alice.token), bob: await signIn(bob.token), tests: await signIn(tests.token), eve: await signIn(eve.token) };
    expect(await call('/auth/invite', { body: { token: alice.token, confirm: true } }), 404);
    assert.equal(await who({ cookie: cookies.alice }), `invite:${alice.id}`);
    log('four people signed in with their links; a used link is refused');

    // Both teams upload from the terminal and see nothing of each other.
    const tokens = { alice: await login(blue, cookies.alice), eve: await login(red, cookies.eve) };
    for (const [machine, team] of [[blue, 'blue'], [red, 'red']]) {
      await machine.sorrel('remote', 'add', 'origin', web.url, '--repo-id', repos[team]);
      machine.write('base.txt', `${team}\n`);
      await machine.sorrel('change', 'create', '-m', 'base');
      await machine.sorrel('push', 'origin');
    }
    for (const [person, own, other] of [['alice', 'blue', 'red'], ['bob', 'blue', 'red'], ['tests', 'blue', 'red'], ['eve', 'red', 'blue']]) {
      for (const credentials of [{ cookie: cookies[person] }, ...(tokens[person] ? [{ bearer: tokens[person] }] : [])]) {
        const projects = expect(await call('/projects', credentials), 200).data.map(project => project.id);
        assert.deepEqual(projects, person === 'tests' ? [] : [`proj_${own}`]);
        expect(await call(`/${repos[own]}/refs`, credentials), 200);
        expect(await call(`/${repos[other]}/refs`, credentials), 403);
        expect(await call(`/projects/proj_${other}`, credentials), 404);
      }
    }
    await red.sorrel('remote', 'add', 'blue', web.url, '--repo-id', repos.blue);
    await assert.rejects(red.sorrel('push', 'blue'), /denied|403/);
    log('each team uploads with `sorrel login` and sees only its own project');

    // Submission, approval by someone else, the trusted check, integration, pull.
    await blue.sorrel('lane', 'create', '--name', 'feature');
    await blue.sorrel('lane', 'switch', 'feature');
    blue.write('feature.txt', 'feature\n');
    await blue.sorrel('change', 'create', '-m', 'feature');
    const { id } = (await blue.sorrel('lane', 'submit', '--project-id', 'proj_blue')).proposal;
    const endpoint = `/admin/proposals/${id}`;
    const { binding } = expect(await call(`${endpoint}/integration`, { body: {}, cookie: cookies.alice }), 201).data;
    const approval = { bindingId: binding.id, candidateSnapshot: binding.candidateSnapshot };
    const integrate = () => call(`${endpoint}/integrate`, { cookie: cookies.alice,
      body: { bindingId: binding.id, expectedTargetSnapshot: binding.inputs.targetSnapshot, idempotencyKey: randomUUID() } });
    const report = cookie => call(`${endpoint}/check-reports`, { cookie, body: { ...approval, sourceSnapshot: binding.inputs.sourceSnapshot,
      targetSnapshot: binding.inputs.targetSnapshot, requirementsDigest: binding.requirementsDigest, checkId: 'test', attempt: 1, runId: randomUUID(), outcome: 'succeeded' } });
    assert.ok((await call(`${endpoint}/approvals`, { body: approval, cookie: cookies.alice })).status >= 400, 'authors cannot approve their own work');
    expect(await call(`${endpoint}/approvals`, { body: approval, cookie: cookies.eve }), 404);
    expect(await call(`${endpoint}/approvals`, { body: approval, cookie: cookies.bob }), 201);
    expect(await integrate(), 409);
    for (const other of ['alice', 'bob']) assert.ok((await report(cookies[other])).status >= 400, `${other} is not the reporter`);
    expect(await report(cookies.tests), 201);
    assert.equal(expect(await integrate(), 200).data.state, 'integrated');
    await blue.sorrel('lane', 'switch', 'lane_main');
    assert.equal((await blue.sorrel('pull', 'origin')).snapshot.id, binding.candidateSnapshot);
    log('review, trusted check, integration and pull work between invited people');

    // A restart keeps sessions, terminals and used links.
    await stopHub();
    const sessionFile = join(hubEnv.SORREL_HUB_METADATA_DIR, 'browserSessions', `${cookies.bob.split('=')[1].slice(0, 24)}.json`);
    writeFileSync(sessionFile, `${JSON.stringify({ ...JSON.parse(readFileSync(sessionFile, 'utf8')), expiresAt: new Date(Date.now() - 1000).toISOString() })}\n`);
    await startHub();
    assert.equal(await who({ cookie: cookies.alice }), `invite:${alice.id}`);
    assert.equal(await who({ bearer: tokens.alice }), `invite:${alice.id}`);
    expect(await call('/auth/invite', { body: { token: eve.token, confirm: true } }), 404);
    assert.equal(await who({ cookie: cookies.bob }), null, 'expired');
    expect(await call('/projects', { cookie: cookies.bob }), 401);
    const again = await people('link', bob.id);
    cookies.bob = await signIn(again.token);
    assert.equal(await who({ cookie: cookies.bob }), `invite:${bob.id}`, 'a new link, the same person');
    assert.equal(expect(await call('/projects', { cookie: cookies.bob }), 200).data.length, 1);
    log('a restart keeps sessions; an expired one is replaced with a new link and the same access');

    // Ending access takes effect while the Hub runs.
    expect(await call('/auth/logout', { body: {}, cookie: cookies.bob }), 200);
    assert.equal(await who({ cookie: cookies.bob }), null);
    await people('sign-out', alice.id);
    const openLink = (await people('link', eve.id)).token;
    await people('disable', eve.id);
    for (const person of ['alice', 'eve']) {
      expect(await call('/projects', { cookie: cookies[person] }), 401);
      expect(await call('/projects', { bearer: tokens[person] }), 401);
    }
    expect(await call('/auth/invite', { body: { token: openLink, confirm: true } }), 404);
    assert.equal(await who({ cookie: await signIn((await people('link', alice.id)).token) }), `invite:${alice.id}`);
    assert.equal(await who({ bearer: tokens.alice }), null, 'the old terminal stays signed out');
    await assert.rejects(people('link', eve.id), /disabled/);
    log('sign-out, sign-out everywhere and disabling end browsers, terminals and links at once');

    await stopHub();
    const kept = output + readFileSync(peopleFile, 'utf8');
    for (const secret of secrets) assert.ok(!kept.includes(secret), 'no secret in the log or the people file');
    assert.ok(output.includes('invite.accepted'));
    log('no link, cookie or token in the Hub log or the people file');
  } finally {
    await stopHub();
    rmSync(root, { recursive: true, force: true });
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  runInviteLogin().catch(error => { console.error(error); process.exitCode = 1; });
}
