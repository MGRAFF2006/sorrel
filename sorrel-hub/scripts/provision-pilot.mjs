import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readPeople } from '../src/auth/people.js';
import { createFsMetadataStore } from '../src/fs-metadata-store.js';
import { atomicWrite } from '../src/fs-sync-store.js';
import { parseOnce, withLock } from './operator.mjs';

/** What each role may do, by scope. A subject can have several. */
const ROLES = {
  member: {
    org: ['org.read'],
    project: ['project.read', 'project.write', 'proposal.read', 'proposal.write', 'proposal.review', 'review.comment.read', 'review.comment.write', 'workflow.run.read'],
    repo: ['repo.read', 'repo.object.write', 'repo.ref.write'],
  },
  // Approves the work of others, without write access to the repository.
  reviewer: {
    project: ['project.read', 'proposal.read', 'proposal.review', 'review.comment.read', 'review.comment.write'],
    repo: ['repo.read'],
  },
  // Reports test results. SORREL_HUB_REQUIRED_CHECKS_JSON decides which count.
  reporter: { project: ['proposal.read'], repo: ['repo.read', 'proposal.check.report'] },
  // For a member who also integrates proposals.
  integrator: { repo: ['proposal.integrate'] },
};

/** The identity of a WorkOS user or of a person invited with people.mjs. */
function principalId(subject) {
  if (subject.startsWith('user_')) return `workos:${subject}`;
  if (/^person_[0-9a-f]{16}$/.test(subject)) return `invite:${subject}`;
  throw new Error('subject must be a WorkOS user id (user_…) or an invited person (person_…), not an email address');
}

/**
 * The subject that grants are for. An invited person can have kept the identity of
 * their WorkOS sign-in; grants for anything else would never apply to them.
 */
function grantedSubject(subject, peopleFile) {
  if (!subject?.startsWith('person_')) return subject;
  if (!peopleFile) throw new Error('--people-file is required for an invited person');
  const person = readPeople(resolve(peopleFile)).find(({ id }) => id === subject);
  if (!person) throw new Error(`there is no ${subject} in ${peopleFile}`);
  return person.principalId.replace(/^(?:invite|workos):/, '');
}

/** Operator-owned Core records, scoped to one invited subject and workspace. */
export function pilotGrants({ subject, organization, project, repository, role = 'member' }) {
  if (!Object.hasOwn(ROLES, role)) throw new Error(`role must be one of ${Object.keys(ROLES).join(', ')}`);
  for (const [name, value] of Object.entries({ subject, organization, project, repository })) {
    if (typeof value !== 'string' || !/^[a-zA-Z0-9_:-]+$/.test(value) || value.includes('*')) throw new Error(`${name} must be a concrete identifier`);
  }
  const principal = { kind: 'user', id: principalId(subject) };
  const ids = { org: organization, project, repo: repository };
  return Object.fromEntries(Object.entries(ROLES[role]).map(([kind, capabilities]) => {
    const id = ids[kind];
    // Members have the ids from before there were roles.
    const seed = `${subject}:${kind}:${id}${role === 'member' ? '' : `:${role}`}`;
    const grantId = `grant_pilot_${createHash('sha256').update(seed).digest('hex').slice(0, 20)}`;
    return [grantId, { schemaVersion: 'sorrel.protocol.v0', kind: 'Grant', id: grantId, principal,
      resource: { kind, id }, capabilities, effect: 'allow' }];
  }));
}

export function provisionPilot(options) {
  const work = () => provision({ ...options, subject: grantedSubject(options.subject, options.peopleFile) });
  return options.write ? withLock(resolve(options.grantsFile), work) : work();
}

function provision(options) {
  const grants = pilotGrants(options);
  const grantsPath = resolve(options.grantsFile);
  const existing = existsSync(grantsPath) ? JSON.parse(readFileSync(grantsPath, 'utf8')) : {};
  if (!existing || typeof existing !== 'object' || Array.isArray(existing)) throw new Error('grants file must be a JSON object');
  for (const [id, grant] of Object.entries(grants)) {
    if (Object.hasOwn(existing, id) && JSON.stringify(existing[id]) !== JSON.stringify(grant)) throw new Error(`refusing to replace changed authority record ${id}`);
  }
  const records = {
    organization: { id: options.organization, name: options.organization },
    project: { id: options.project, organizationId: options.organization, name: options.name ?? options.project, repositoryIds: [options.repository] },
    repository: { id: options.repository, projectId: options.project, organizationId: options.organization,
      provider: 'sorrel', owner: options.organization, name: options.repository, defaultBranch: 'HEAD' },
  };
  if (options.write) {
    const store = createFsMetadataStore(resolve(options.metadataDir));
    for (const [kind, record] of Object.entries(records)) {
      const existingRecord = store[kind === 'repository' ? 'repositories' : `${kind}s`].get(record.id);
      if (existingRecord && (kind === 'project' ? existingRecord.organizationId !== record.organizationId || !existingRecord.repositoryIds?.includes(options.repository)
        : kind === 'repository' ? existingRecord.projectId !== record.projectId || existingRecord.organizationId !== record.organizationId : false)) {
        throw new Error(`existing ${kind} belongs to another workspace`);
      }
    }
    if (!store.organizations.has(records.organization.id)) store.createOrganization(records.organization);
    if (!store.projects.has(records.project.id)) store.createProject(records.project);
    if (!store.repositories.has(records.repository.id)) store.createRepository(records.repository);
    atomicWrite(grantsPath, `${JSON.stringify({ ...existing, ...grants }, null, 2)}\n`, dirname(grantsPath));
  }
  return { principal: `user:${principalId(options.subject)}`, records, grants, written: Boolean(options.write) };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const { values } = parseOnce({ options: {
      subject: { type: 'string' }, organization: { type: 'string' }, project: { type: 'string' },
      repository: { type: 'string' }, role: { type: 'string' }, name: { type: 'string' }, 'metadata-dir': { type: 'string' },
      'grants-file': { type: 'string' }, 'people-file': { type: 'string' }, write: { type: 'boolean', default: false },
    } });
    if (!values['metadata-dir'] || !values['grants-file']) throw new Error('provide --metadata-dir and --grants-file; stop Hub before using --write, then restart it');
    const result = provisionPilot({ ...values, metadataDir: values['metadata-dir'], grantsFile: values['grants-file'],
      peopleFile: values['people-file'] ?? process.env.SORREL_HUB_PEOPLE_FILE });
    console.log(JSON.stringify(result, null, 2));
  } catch (error) {
    console.error(`provision-pilot: ${error.message}`);
    process.exitCode = 1;
  }
}
