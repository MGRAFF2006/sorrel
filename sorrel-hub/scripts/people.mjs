#!/usr/bin/env node
/**
 * Operator commands for `SORREL_HUB_AUTH=invite`. They change only the people
 * file and work while the Hub runs.
 */
import { randomBytes } from 'node:crypto';
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { publicOrigin } from '../src/auth/invite-browser.js';
import { createSecret, inviteToken, newGeneration, parsePeople, readPeople } from '../src/auth/people.js';
import { atomicWrite } from '../src/fs-sync-store.js';
import { parseOnce, withLock } from './operator.mjs';

const DEFAULT_LINK_HOURS = 24;
const MAX_LINK_HOURS = 72;

const USAGE = `Usage: node scripts/people.mjs <command> [options]

  create NAME [--as workos:user_…]  add a person and print their link
  list                              everyone, without secrets
  link PERSON                       print a new link; the previous one stops working
  sign-out PERSON                   end all sessions, CLI logins and open links
  disable PERSON                    the same, and refuse new links
  enable PERSON                     allow links again

  --people-file FILE   default: SORREL_HUB_PEOPLE_FILE
  --origin URL         public address of the Hub; default: SORREL_HUB_PUBLIC_URL
  --hours N            how long a link can be used, ${DEFAULT_LINK_HOURS} by default, at most ${MAX_LINK_HOURS}

--as keeps an identity from WorkOS sign-in with its grants and its history.`;

/** Which options each command takes, besides --people-file. */
const OPTIONS = { create: ['as', 'origin', 'hours'], list: [], link: ['origin', 'hours'], 'sign-out': [], disable: [], enable: [] };

function change(file, work) {
  return withLock(file, () => {
    const people = existsSync(file) ? readPeople(file) : [];
    const result = work(people);
    const text = `${JSON.stringify({ version: 1, people }, null, 2)}\n`;
    parsePeople(text);
    atomicWrite(file, text);
    return result;
  });
}

function newLink(person, { origin, hours = DEFAULT_LINK_HOURS }) {
  if (person.disabled) throw new Error(`${person.id} is disabled; enable them first`);
  if (!Number.isInteger(hours) || hours < 1 || hours > MAX_LINK_HOURS) throw new Error(`--hours must be a whole number from 1 to ${MAX_LINK_HOURS}`);
  const base = publicOrigin(origin);
  const { id, secret, secretHash } = createSecret();
  person.link = { id, secretHash, expiresAt: new Date(Date.now() + hours * 60 * 60 * 1000).toISOString() };
  return { url: `${base}/invite#${inviteToken({ id, secret })}`, expiresAt: person.link.expiresAt };
}

function signOut(person) {
  person.generation = newGeneration();
  person.link = null;
}

const view = ({ id, name, principalId, disabled, link }) => ({ id, name, principalId, disabled, linkExpiresAt: link?.expiresAt ?? null });

export function runPeople(command, target, options) {
  const file = resolve(options.file);
  if (command === 'list') return readPeople(file).map(view);
  if (!target) throw new Error(command === 'create' ? 'a name is required' : 'a person id (person_…) is required');
  return change(file, people => {
    if (command === 'create') {
      if (target.trim() !== target || target.length > 100 || /\p{Cc}/u.test(target)) throw new Error('the name must be 1-100 printable characters');
      const id = `person_${randomBytes(8).toString('hex')}`;
      const person = { id, name: target, principalId: options.as ?? `invite:${id}`, generation: newGeneration(), disabled: false,
        createdAt: new Date().toISOString(), link: null };
      if (!/^(?:invite:person_|workos:user_)[A-Za-z0-9]+$/.test(person.principalId) || (options.as && !options.as.startsWith('workos:'))) {
        throw new Error('--as must be a WorkOS identity, workos:user_…');
      }
      if (people.some(other => other.principalId === person.principalId)) throw new Error(`${person.principalId} already belongs to someone; use link for a new link`);
      people.push(person);
      const link = newLink(person, options);
      return { ...view(person), link };
    }
    const person = people.find(({ id }) => id === target);
    if (!person) throw new Error(`there is no ${target}; see list`);
    if (command === 'link') {
      const link = newLink(person, options);
      return { ...view(person), link };
    }
    if (command === 'sign-out') signOut(person);
    else if (command === 'disable') { signOut(person); person.disabled = true; }
    else if (command === 'enable') person.disabled = false;
    else throw new Error(`unknown command ${command}`);
    return view(person);
  });
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const { values, positionals } = parseOnce({ allowPositionals: true, options: {
      as: { type: 'string' }, 'people-file': { type: 'string' }, origin: { type: 'string' }, hours: { type: 'string' }, help: { type: 'boolean' },
    } });
    const [command, target, ...rest] = positionals;
    if (values.help || !command) {
      console.log(USAGE);
    } else {
      if (rest.length || (command === 'list' && target)) throw new Error('too many arguments; quote a name with spaces');
      if (!Object.hasOwn(OPTIONS, command)) throw new Error(`unknown command ${command}`);
      const unused = Object.keys(values).find(name => name !== 'people-file' && !OPTIONS[command].includes(name));
      if (unused) throw new Error(`${command} does not take --${unused}`);
      const file = values['people-file'] ?? process.env.SORREL_HUB_PEOPLE_FILE;
      if (!file) throw new Error('--people-file is required');
      const result = runPeople(command, target, { file, as: values.as, origin: values.origin ?? process.env.SORREL_HUB_PUBLIC_URL,
        ...(values.hours === undefined ? {} : { hours: Number(values.hours) }) });
      if (result.link) {
        const { link, ...person } = result;
        console.log(JSON.stringify(person, null, 2));
        console.log(`\nSend this link to ${person.name} only. It signs in one browser, once, until ${link.expiresAt}:\n${link.url}`);
      } else {
        console.log(JSON.stringify(result, null, 2));
      }
    }
  } catch (error) {
    console.error(`people: ${error.message}`);
    process.exitCode = 1;
  }
}
