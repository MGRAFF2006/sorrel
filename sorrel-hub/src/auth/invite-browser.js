/**
 * Browser sign-in with a personal invitation link, without an identity provider.
 *
 *   POST /auth/invite  { token, confirm: false }  whose link is this?
 *   POST /auth/invite  { token, confirm: true }   sign this browser in, once
 *   POST /auth/logout                             end this browser's session
 *
 * The link is `<origin>/invite#<token>`. Browsers never send the part after `#`,
 * so it reaches no server or proxy log, and fetching the link does not use it up.
 * Signing in grants nothing by itself: Core grants still decide.
 */

import { HttpError, readJsonBody, sendJson } from '../http.js';
import { auditLog } from './cli-tokens.js';
import { createSecret, findCurrent, findInvited, readPeople, secretMatches } from './people.js';

const COOKIE = '__Host-sorrel-session';
const COOKIE_PATTERN = /^([0-9a-f]{24})_([A-Za-z0-9_-]{43})$/;
export const INVITE_SESSION_TTL_MS = 7 * 24 * 60 * 60 * 1000;
const BODY_LIMIT_BYTES = 4096;
const FAILURE_LIMIT = { max: 30, windowMs: 60 * 1000 };

export const isInviteMode = env => (env.SORREL_HUB_AUTH ?? '').toLowerCase() === 'invite';

function readCookie(request) {
  const values = String(request.headers.cookie ?? '').split(';').map(value => value.trim())
    .filter(value => value.startsWith(`${COOKIE}=`));
  return values.length === 1 ? COOKIE_PATTERN.exec(values[0].slice(COOKIE.length + 1)) : null;
}

function setCookie(response, value, maxAge) {
  response.setHeader('set-cookie', `${COOKIE}=${value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=${maxAge}`);
}

export function publicOrigin(value) {
  try {
    const url = new URL(value);
    if (url.protocol === 'https:' && !url.username && !url.password && url.pathname === '/' && !url.search && !url.hash) return url.origin;
  } catch { /* reported below */ }
  throw new Error('SORREL_HUB_PUBLIC_URL must be an HTTPS origin without a path, query or credentials');
}

/**
 * @param {NodeJS.ProcessEnv} env
 * @param {import('../store.js').InMemoryStore} store
 */
export function createInviteBrowserAuth(env, store, { now = Date.now, audit = auditLog } = {}) {
  if (!isInviteMode(env)) return null;
  const origin = publicOrigin(env.SORREL_HUB_PUBLIC_URL);
  const file = env.SORREL_HUB_PEOPLE_FILE;
  if (!file) throw new Error('Sign-in by invitation needs SORREL_HUB_PEOPLE_FILE; create it with scripts/people.mjs');
  // A file that cannot be read must stop the start, not surprise the first person.
  try { readPeople(file); } catch (error) {
    throw new Error(`SORREL_HUB_PEOPLE_FILE cannot be used: ${error.code ?? 'it is not a valid people file'}`);
  }

  function people() {
    try { return readPeople(file); } catch {
      throw new HttpError(503, 'Sign-in is temporarily unavailable; the operator has to repair it', 'auth_unavailable');
    }
  }

  function requireSameOrigin(request) {
    if (request.headers.origin !== origin || request.headers['sec-fetch-site'] === 'cross-site') {
      throw new HttpError(403, 'Use Sorrel Hub from its configured origin', 'invalid_origin');
    }
  }

  /** The stored session and its person, or null unless it is usable right now. */
  function live(id) {
    const record = store.browserSessions.get(id);
    // An unreadable expiry must never read as "not yet expired".
    if (!record || record.revokedAt || !(Date.parse(record.expiresAt) > now())) return null;
    const person = findCurrent(people(), record.personId, record.generation);
    return person && { record, person };
  }

  function fromCookie(request) {
    const [, id, secret] = readCookie(request) ?? [];
    const session = id && live(id);
    return session && secretMatches(secret, session.record.secretHash) ? session : null;
  }

  function end({ record, person }, reason) {
    store.storeRecord('browserSessions', { ...record, revokedAt: new Date(now()).toISOString() });
    audit('browser_session.ended', { sessionId: record.id, personId: person.id, reason });
  }

  // Links cannot be guessed, so this only keeps a flood of wrong ones out of the
  // log. It never blocks a valid link: behind the web host all callers look alike.
  let failures = { count: 0, resetAt: 0 };
  function refuse() {
    if (failures.resetAt <= now()) failures = { count: 0, resetAt: now() + FAILURE_LIMIT.windowMs };
    failures.count += 1;
    if (failures.count > FAILURE_LIMIT.max) throw new HttpError(429, 'Too many invalid links; wait a minute', 'rate_limited');
    audit('invite.refused');
    throw new HttpError(404, 'This link is invalid, expired or already used; ask your Hub operator for a new one', 'invalid_invite');
  }

  async function signIn(request, response) {
    requireSameOrigin(request);
    const { token, confirm, ...rest } = await readJsonBody(request, BODY_LIMIT_BYTES);
    if (typeof confirm !== 'boolean' || Object.keys(rest).length) {
      throw new HttpError(400, 'only token and confirm may be supplied', 'invalid_request_body');
    }
    // Nothing awaits from here on, so of two requests with one link only one wins.
    const person = findInvited(people(), token, now());
    if (!person || store.browserSessions.has(person.link.id)) return refuse();
    if (!confirm) return sendJson(response, 200, { data: { name: person.name } });

    const { secret, secretHash } = createSecret();
    const at = now();
    const record = {
      // The session is stored under the id of its link: that marks the link as used.
      id: person.link.id,
      secretHash,
      personId: person.id,
      generation: person.generation,
      createdAt: new Date(at).toISOString(),
      expiresAt: new Date(at + INVITE_SESSION_TTL_MS).toISOString(),
      revokedAt: null,
    };
    store.storeRecord('browserSessions', record);
    audit('invite.accepted', { sessionId: record.id, personId: person.id, expiresAt: record.expiresAt });
    const previous = fromCookie(request);
    if (previous) end(previous, 'replaced');
    setCookie(response, `${record.id}_${secret}`, INVITE_SESSION_TTL_MS / 1000);
    return sendJson(response, 200, { data: { name: person.name, expiresAt: record.expiresAt } });
  }

  return {
    origin,
    requireSameOrigin,

    async resolveSession(request, response) {
      if (!String(request.headers.cookie ?? '').includes(`${COOKIE}=`)) return null;
      const session = fromCookie(request);
      if (!session) {
        setCookie(response, '', 0);
        return null;
      }
      if (!['GET', 'HEAD', 'OPTIONS'].includes(request.method)) requireSameOrigin(request);
      const { record, person } = session;
      return {
        principal: { type: 'user', id: person.principalId },
        sessionId: record.id,
        authMode: 'invite',
        idpSubject: person.id,
        generation: person.generation,
        expiresAt: Date.parse(record.expiresAt),
        transport: 'cookie',
      };
    },

    /** Requests wait in a queue; a session that ended meanwhile must not run them. */
    isSessionLive: session => Boolean(live(session.sessionId)),

    /** CLI tokens live and die with the sign-in that approved them. */
    acceptsCliToken(token) {
      const person = token.authMode === 'invite' && findCurrent(people(), token.idpSubject, token.generation);
      return Boolean(person) && token.principal?.type === 'user' && token.principal.id === person.principalId;
    },

    async handleRequest(request, response, url) {
      if (!url.pathname.startsWith('/auth/')) return false;
      response.setHeader('referrer-policy', 'no-referrer');
      if (request.method === 'POST' && url.pathname === '/auth/invite') {
        await signIn(request, response);
        return true;
      }
      if (request.method === 'POST' && url.pathname === '/auth/logout') {
        requireSameOrigin(request);
        const session = fromCookie(request);
        if (session) end(session, 'signed_out');
        setCookie(response, '', 0);
        sendJson(response, 200, { data: { logoutUrl: `${origin}/` } });
        return true;
      }
      throw new HttpError(405, 'Unsupported sign-in action', 'method_not_allowed');
    },
  };
}
