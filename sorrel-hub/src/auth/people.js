/**
 * The people an operator invited, for `SORREL_HUB_AUTH=invite`.
 *
 * One file next to the operator's grants is the only authority on who may sign
 * in. `scripts/people.mjs` writes it; the Hub only reads it, on every use, so a
 * change counts at once and needs no restart and no administration API.
 */

import { createHash, randomBytes, timingSafeEqual } from 'node:crypto';
import { readFileSync } from 'node:fs';

const INVITE_PATTERN = /^srl_invite_([0-9a-f]{24})_([A-Za-z0-9_-]{43})$/;
const PERSON_ID = /^person_[0-9a-f]{16}$/;
/** Their own identity, or a WorkOS identity that already has grants and history. */
const PRINCIPAL_ID = /^(?:invite:person_[0-9a-f]{16}|workos:user_[A-Za-z0-9]+)$/;

const isDate = value => typeof value === 'string' && Number.isFinite(Date.parse(value));
const hash = secret => createHash('sha256').update(secret).digest('hex');

/** A random secret under `id`; only `secretHash` may be stored. */
export function createSecret() {
  const secret = randomBytes(32).toString('base64url');
  return { id: randomBytes(12).toString('hex'), secret, secretHash: hash(secret) };
}

export function secretMatches(secret, secretHash) {
  return typeof secretHash === 'string' && /^[0-9a-f]{64}$/.test(secretHash)
    && timingSafeEqual(Buffer.from(hash(secret), 'hex'), Buffer.from(secretHash, 'hex'));
}

export const newGeneration = () => randomBytes(8).toString('hex');

export const inviteToken = ({ id, secret }) => `srl_invite_${id}_${secret}`;

function isPerson(person) {
  return person && typeof person === 'object' && PERSON_ID.test(person.id)
    && typeof person.name === 'string' && person.name !== ''
    && PRINCIPAL_ID.test(person.principalId)
    && (!person.principalId.startsWith('invite:') || person.principalId === `invite:${person.id}`)
    && typeof person.generation === 'string' && /^[0-9a-f]{16}$/.test(person.generation)
    && typeof person.disabled === 'boolean'
    && (person.link === null || (person.link && typeof person.link === 'object'
      && /^[0-9a-f]{24}$/.test(person.link.id) && /^[0-9a-f]{64}$/.test(person.link.secretHash) && isDate(person.link.expiresAt)));
}

/** Everyone in the file. Throws on anything it does not fully understand. */
export function parsePeople(text) {
  const { version, people } = JSON.parse(text);
  if (version !== 1 || !Array.isArray(people) || !people.every(isPerson)) throw new Error('people file is not valid');
  for (const key of [person => person.id, person => person.principalId, person => person.link?.id]) {
    const values = people.map(key).filter(Boolean);
    if (new Set(values).size !== values.length) throw new Error('people file names someone or something twice');
  }
  return people;
}

export const readPeople = file => parsePeople(readFileSync(file, 'utf8'));

/** The person a link is for, or null when it is wrong, replaced or expired. */
export function findInvited(people, token, now) {
  const [, id, secret] = INVITE_PATTERN.exec(typeof token === 'string' ? token : '') ?? [];
  const person = id && people.find(candidate => candidate.link?.id === id);
  if (!person || !secretMatches(secret, person.link.secretHash)) return null;
  return person.disabled || Date.parse(person.link.expiresAt) <= now ? null : person;
}

/**
 * The person behind an earlier sign-in, or null when they were disabled or
 * signed out everywhere since: both replace `generation` by a new random value.
 */
export function findCurrent(people, personId, generation) {
  const person = people.find(candidate => candidate.id === personId);
  return person && !person.disabled && person.generation === generation ? person : null;
}
