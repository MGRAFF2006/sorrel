# sorrel-hub

Sorrel module: sorrel-hub.

**Sorrel Hub is the collaboration API server** — a Node HTTP service exposing
JSON endpoints. It is the **backend**, not a web interface. The shared product
UI is [`sorrel-hub-ui`](../sorrel-hub-ui), hosted in browsers by
[`sorrel-hub-web`](../sorrel-hub-web).

| Package | Role |
| --- | --- |
| `sorrel-hub` | Hub **API server** (this package; JSON over HTTP) |
| `sorrel-hub-ui` | Shared SolidJS product UI |
| `sorrel-hub-web` | Thin browser host and API proxy |
| `sorrel-web` | Public marketing landing page (static, unrelated) |

Hub stores product metadata and administration surfaces over Core policy
semantics; it does not define a separate authorization language. Principals use
the protocol `Principal` shape, policies reference protocol `Policy` and
`AgentPolicy` objects, and Core grants, policy decisions, and audit events are
kept as external references.

The server has development, WorkOS, OIDC and invitation sign-in and an
invite-only hosting path;
see the browser login and operator provisioning settings below.
Live credentialed deployment remains a launch gate. The alpha also
omits merge queue behavior, hosted compute, and secret values. Two further
declared gaps: list endpoints return full arrays (no pagination), and object
upload verifies BLAKE3 content ids but does not JSON-Schema-validate object
bodies (blobs are raw bytes, so structural validation only applies to typed
objects; deferred).

Hub model objects reference the Core permission spine (`Principal`, `ResourceRef`,
`Policy`, `PolicyDecision`, `Grant`, and `SecretRef`) so Hub can administer and
display policy without becoming the only source of truth.

### Optional private Convex mirror

Convex proposal functions are internal and require the server's deployment/admin
key. Configure `CONVEX_URL` plus `CONVEX_DEPLOY_KEY` or
`CONVEX_SELF_HOSTED_ADMIN_KEY`; otherwise the mirror stays disabled. Capabilities
report configuration without a backend URL. Product counters use the
Core-authorized Hub proposal list, never a public Convex subscription.
See [Convex setup and existing-deployment migration](convex/README.md); operators
must redeploy the functions to revoke their former public visibility.

Each server mirror instance sends mutations for a proposal ID in invocation
order; different IDs can proceed concurrently. This prevents late successful
upserts from overwriting newer ones within that instance. The queue is in memory
and offers no ordering across Hub processes or restarts. Mirroring remains best
effort: failed requests are logged without retries or reconciliation, and a
transport failure can leave the backend outcome uncertain. Client-supplied
timestamps do not determine mutation order.

### Policy conformance

To keep Hub's administration guard aligned with Core, `test/policy-conformance.test.js`
runs the canonical `sorrel-protocol` policy conformance manifest
(vendored at `test/conformance/policy-conformance.json`) against Hub's
`evaluate()` and asserts Hub agrees on allow/deny for the actions it administers.
Signature-trust decisions (unsigned/forged changes, rotation thresholds) remain
Core's responsibility and are intentionally not re-decided by Hub.

The vendored manifest is paired with a sidecar `policy-conformance.meta.json`
(version + SHA-256) from `sorrel-protocol`. `test/conformance-sync.test.js`
recomputes the manifest hash and fails if it drifts from the sidecar, so a stale
vendored copy is caught by `npm test`. To refresh, re-export from a
canonical package:

```sh
# from the monorepo root
./scripts/sync-conformance.sh
```

(or run the root `scripts/sync-conformance.sh`), then re-run `npm test`. See
`test/conformance/README.md`.

## Getting started

```sh
npm ci
npm run check
npm start
```

The server listens on `127.0.0.1` and `PORT=3000` by default. `HOST` overrides
the bind address.

> **Local development only:** dev auth and bootstrap grants are rejected on a
> non-loopback bind unless `SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1` is explicitly
> set for an isolated demo. Do not expose that override to an untrusted network.

### Persistence

Sync objects/refs and product metadata persist to disk by default so data
survives restarts:

- `SORREL_HUB_DATA_DIR` — sync store directory (default `./data/sync`).
- `SORREL_HUB_METADATA_DIR` — metadata store directory (default
  `<SORREL_HUB_DATA_DIR>/../metadata`, i.e. `./data/metadata` when using the
  sync default).
- `SORREL_HUB_SYNC_STORE=memory` — use ephemeral in-memory stores for both
  sync and metadata (the default inside tests via `createApp()`).

Filesystem storage requires each complete percent-encoded component to fit
255 bytes: repository IDs and ref names include all escaped bytes; metadata IDs
also include the `.json` suffix. Oversized names return HTTP 400 with
`filesystem_name_too_long` before writing. Filesystems with lower component
limits can also return this error. The memory store keeps its existing identifier
contract; storage encoding and existing filenames are unchanged.

Unexpected HTTP 500 failures emit a server diagnostic with the HTTP method,
fixed category, and recognized filesystem error code. Raw exceptions and
request data are omitted; the client response remains redacted.

### Authentication adapters

`SORREL_HUB_AUTH` selects one of these request-authentication adapters:

- `dev` (default) provides no identity until `SORREL_HUB_LOCAL_DEMO=1` explicitly
  enables development headers and anonymous `user:local` demo sessions. It is
  restricted to loopback unless the insecure-demo bind override is explicit.
- `oidc` verifies RS256/ES256 Bearer JWTs using
  required `SORREL_OIDC_ISSUER` and `SORREL_OIDC_AUDIENCE`; keys are read from
  `<issuer>/.well-known/jwks.json` unless `SORREL_OIDC_JWKS_URI` selects the
  provider's actual JWKS endpoint. Issuer-only configuration fails closed until
  an audience identifying this Hub is supplied. Keys are cached for ten minutes.
  An unknown signing-key ID triggers a shared refresh, limited to once per issuer
  URI every 30 seconds (including failed refreshes); HTTP fetches time out after
  five seconds. A failed refresh rejects the new key while previously cached keys
  remain usable until cache expiry. A rotation during cooldown may require a
  retry after the remaining cooldown.
- `workos` uses `WORKOS_API_KEY` and `WORKOS_CLIENT_ID` to verify AuthKit
  Bearer JWTs. It requires a string `client_id` exactly matching
  `WORKOS_CLIENT_ID` and reads keys from
  `https://api.workos.com/sso/jwks/<encoded-client-id>`. The issuer defaults to
  `https://api.workos.com` or the client-scoped
  `https://api.workos.com/user_management/<client-id>`; `WORKOS_ISSUER` replaces
  these with an exact expected issuer without changing the API JWKS endpoint.
  Both browser and bearer sessions use these issuer rules. AuthKit tokens do not
  require `aud`; optional `WORKOS_AUDIENCE` adds an `aud` restriction without
  replacing the `client_id` check. See the
  [WorkOS session-token contract](https://workos.com/docs/reference/authkit/session-tokens).

- `invite` signs people in with a personal link from the operator, without an
  identity provider; see [sign-in by invitation](#sign-in-by-invitation).

Any other value stops the start. OIDC and WorkOS tokens must contain a finite numeric `exp` claim. Generic OIDC
also requires an `aud` claim matching its configured audience (a string or
array of strings). Expiry retains the existing 60-second clock-skew allowance.
Tokens without expiry are rejected.

These adapters authenticate a principal; authorization still requires trusted
Core grant references. For browser sign-in, configure `SORREL_HUB_PUBLIC_URL` and `WORKOS_COOKIE_PASSWORD` alongside
WorkOS credentials for `/auth/login`, `/auth/callback`, and POST `/auth/logout`.
The official AuthKit SDK owns sealing, verification and refresh. Public origins
must use HTTPS; cookie writes require a matching Origin. `/session` exposes only
identity and expiry, never access/refresh tokens. CLI bearer authentication still
works; browser login does not provision authority. Hosted startup
(`SORREL_HUB_DEPLOY=saas`) requires operator grants and rejects demo bypasses.

For an invited person, preview native Core grants and workspace metadata
with `node scripts/provision-pilot.mjs --subject person_ID (or user_ID for WorkOS) --organization org_ID
--project proj_ID --repository repo_ID --metadata-dir <metadata-directory>
--grants-file <grants-file>`. Stop Hub, repeat with `--write`, configure
`SORREL_HUB_TRUSTED_GRANTS_FILE` and `SORREL_HUB_METADATA_DIR` to those paths,
then restart. These grants do not include project creation or policy administration.
For a `person_…`, the grants go to the principal in the people file (`--people-file`, by
default `SORREL_HUB_PEOPLE_FILE`). `--role reviewer`, `reporter` or `integrator` adds only that ability instead of the
access of a member.
Pending browser logins are bounded to 1,000 transactions for ten minutes in one
API instance; a restart requires starting login again. Multiple API instances
require a shared transaction store before hosting this flow.

### Sign-in by invitation

`SORREL_HUB_AUTH=invite` needs `SORREL_HUB_PUBLIC_URL` (an HTTPS origin),
`SORREL_HUB_PEOPLE_FILE` and persistent storage; otherwise the Hub does not start.
There are no passwords, no e-mails and no sign-up. The operator runs these commands on
the server, also while the Hub runs:

| `node scripts/people.mjs …` | Effect |
| --- | --- |
| `create NAME` | Add a person and print their link. `--as workos:user_…` keeps an identity from WorkOS sign-in, with its grants and history. |
| `list` | Everyone with id, principal and state; no secrets. |
| `link PERSON` | Print a new link for the same person. The previous one stops working. |
| `sign-out PERSON` | End all browser sessions, CLI logins and open links. |
| `disable PERSON`, `enable PERSON` | The same and refuse new links, until enabled again. |

A link looks like `<origin>/invite#srl_invite_…`. Browsers do not send the part after
`#`, so it reaches no server or proxy log, and the page takes it out of the address bar.
Opening it shows whose link it is; only the button signs in, so previews in mail and
chat do not use it up. It works once, for 24 hours (`--hours`, at most 72). Whoever has
the link can sign in as that person: send it to them alone, and use `sign-out` if it went
elsewhere.

- `POST /auth/invite` with `{ "token", "confirm": false }` returns the name; with
  `"confirm": true` it signs in and sets the cookie `__Host-sorrel-session` (HttpOnly,
  Secure, SameSite=Lax). It requires the configured origin. Wrong, used, replaced and
  expired links all return `404 invalid_invite`; more than 30 of them a minute return
  `429`, which never affects a valid link.
- A session lasts seven days and is not extended. Signing in again replaces it.
  `POST /auth/logout` ends this one session; `sign-out` ends everything.
- The people file and the session records contain only SHA-256 hashes of the secrets.
  Audit lines `invite.accepted`, `invite.refused` and `browser_session.ended` name ids.
- The principal is `user:invite:person_…`, or the one given with `--as`. Signing in
  grants nothing; Core grants decide. `sorrel login` works as below. Its tokens end with
  "sign out everywhere", and tokens from another sign-in mode do not work in this one.
- If the people file is missing or damaged, requests with a session return `503`.
- After restoring a backup, sign everyone out: it can bring back ended sessions and used
  links.

### CLI tokens

Hub issues its own opaque, revocable CLI credentials of the form
`srl_cli_<id>_<secret>`. A bearer with that prefix is resolved only through the
Hub token store; it never falls through to JWT verification, browser cookies or
local-demo identities. Unknown, malformed, expired and revoked tokens return
`401 authentication_required` from protected endpoints; session discovery at
`GET /session` returns `200` with `session: null`. A token revoked while a
request waits in the Hub writer queue is rejected when that request starts.

- Records live in the metadata store (`cliCredentials/<id>.json`) and survive
  restarts and backups. They hold a SHA-256 hash of the secret (compared in
  constant time), the principal copied from the verified session that approved
  the token, a label, scopes, `createdAt`, `expiresAt`, `lastUsedAt` (written at
  most hourly) and `revokedAt`. The plaintext secret is shown once and never
  stored or logged.
- Tokens expire 30 days after issue, with no refresh. A stored record without a
  valid `expiresAt` is treated as expired.
  `SORREL_HUB_CLI_TOKEN_TTL_DAYS` (1–90) changes the lifetime for new tokens.
  Each principal can hold at most 50 active tokens.
- A token authenticates its principal; it never grants access. Core grants stay
  authoritative, so a valid token without a matching grant gets `403
  policy_denied`. Token scopes can only narrow access: v1 tokens may attempt
  repository read/write, project read/create, proposal read/write, review
  comment read/write and read-only organization, policy and workflow-run
  actions. `policy.grant` (policy and repository administration),
  `org.write`, `project.write`, `proposal.review`, `workflow.run.write` and
  proposal approval, check-report and integration mutations are refused with
  `403 credential_scope_denied`, even when a grant exists.
- Audit lines (`[sorrel-hub] audit {"event":"cli_token.…"}`) record issue,
  revoke and first use with the token id and principal, never the secret.

#### Device login (`sorrel login`)

When browser sign-in is configured, `GET /capabilities` and `GET /session`
advertise `auth.cliLogin: "device"` (otherwise `"none"`, and these routes return
`404 cli_login_unavailable`); `GET /capabilities` then also reports
`auth.cliTokenTtlDays`, the lifetime of issued tokens. The flow follows RFC 8628 with JSON bodies:

1. `POST /auth/cli/device` with an optional `{ "label": "work laptop" }` returns
   `device_code`, `user_code` (`XXXX-XXXX`), `verification_uri`
   (`<SORREL_HUB_PUBLIC_URL>/cli/activate`), `verification_uri_complete`,
   `expires_in` (600) and `interval` (5). Each caller address may start 10
   logins a minute; at most 1,000 codes are pending (`429 slow_down`).
2. The user opens the activation page in `sorrel-hub-ui`, signs in
   (WorkOS returns to the page; invited people open their link and reload it), checks the code and
   approves or denies it. `POST /auth/cli/approve` with
   `{ "user_code", "decision": "approve" | "deny" }` requires a cookie session
   from the configured origin. The principal always comes from that session;
   any other body field is rejected. Ten invalid codes per user within ten
   minutes return `429 rate_limited`.
3. The CLI polls `POST /auth/cli/token` with
   `{ "grant_type": "urn:ietf:params:oauth:grant-type:device_code", "device_code" }`.
   Until approval it gets `400` with `error` `authorization_pending`, `slow_down`
   (polling faster than `interval`, which then grows by five seconds),
   `access_denied` or `expired_token`. After approval it receives
   `access_token` (the `srl_cli_…` token), `token_type`, `expires_in`,
   `token_id`, `label`, `principal` and `expires_at` exactly once; later polls
   get `invalid_grant`.

Codes expire after ten minutes and work once. Pending codes live in memory on
one Hub instance, like pending browser logins; a restart means running
`sorrel login` again. Audit lines record `cli_device.approved` and
`cli_device.denied` with a request id that also appears on the matching
`cli_token.issued` line; codes and tokens are never logged. All `/auth/cli/*`
responses are `no-store`.

Owners manage their tokens with a browser or identity-provider session (the
Hub UI profile lists and revokes them):

| Route | Behavior |
| --- | --- |
| `GET /auth/cli/tokens` | The caller's tokens, newest first, with `status` (`active`, `unusable`, `expired`, `revoked`); no hashes. `unusable` tokens were approved in another sign-in mode or before the operator's `sign-out`; they do not work, but can be revoked. |
| `DELETE /auth/cli/tokens/:id` | Revoke one of the caller's tokens; other principals' tokens are `404`. |
| `DELETE /auth/cli/tokens` | Revoke all of the caller's active and unusable tokens; returns `{ revoked }`. |
| `DELETE /auth/cli/tokens/current` | Revoke the CLI token that authenticated this request (`sorrel logout`). |

A CLI-token session may only call `DELETE /auth/cli/tokens/current`; listing
and revoking other tokens is refused with `403 credential_scope_denied`.
`GET /session` adds a `credential` object (`kind`, `id`, `label`, `scopes`,
`expiresAt`) for CLI-token sessions. All `/auth/cli/*` responses are
`no-store`, and cookie-authenticated revocation requires the configured origin.

Every collaboration, metadata and sync read or write requires an authenticated
session and a native Core allow decision. Without one, private endpoints return
`401 authentication_required`. Verified AuthAdapter identity wins over acting
headers and claimed authors; organization ownership and mutation attribution are
bound to that identity. Only `/healthz`, `/capabilities` and `/session` discovery
remain public. No credentials are returned by discovery.

`SORREL_HUB_LOCAL_DEMO=1` with `auth=dev` is the explicit compatibility mode for
isolated local clients: absent headers act as `user:local`, and supplied acting
headers select a development identity. Actual configured Core grants are still
required. Set `SORREL_HUB_BOOTSTRAP_GRANTS=1` as well to provision the local demo
read/write grants. This flag never supplies a development identity in another
sign-in mode.

### Private route capabilities

Capabilities are native Core strings. Resources are exact Core kind/id pairs;
an organization grant does not implicitly grant access to its projects, and a
project grant does not implicitly grant repository byte access. Operators may
use native resource id `*` deliberately. All effective grants and policies apply,
including denies that clients omit from references.

| Routes | Capability | Resource |
| --- | --- | --- |
| `GET /projects`, `/projects/:id` | `project.read` | Each stored project id |
| `POST /projects` | `project.create` | Requested organization namespace id |
| `POST /projects/:id/repositories` | `project.read`, `project.write`, `repo.read` | URL project id; requested sync repository id |
| Organization metadata GET / POST | `org.read` / `org.write` | Stored/new organization id |
| Repository metadata GET | `repo.read` | Stored Hub repository record id |
| Repository metadata POST | `project.read`, `policy.grant` | Actual stored parent project id; organization must match |
| Policy metadata GET / POST | `policy.read` / `policy.grant` | Stored parent project id, or organization namespace id |
| Proposal GET / POST / PATCH | `proposal.read` / `proposal.write` | Actual stored parent project id |
| Approve, reject or merge a proposal | Also `proposal.review` | Same actual project id |
| Review comments GET / POST / PATCH | `review.comment.read` / `review.comment.write` | Stored parent proposal's project id |
| Workflow runs GET / POST / PATCH | `workflow.run.read` / `workflow.run.write` | Actual stored parent project id |
| `/collaboration/lane-submit`, `/collaboration/proposal-summary` | `proposal.write` + `proposal.read` / `proposal.read` | Each actual project id |
| `GET /admin/sync-repos`, `/:repo/refs`, `/:repo/objects/:id`, `/:repo/tree`, `/:repo/files`, `POST /:repo/objects/missing` | `repo.read` | Each sync repository id |
| `GET /admin/proposals/:id/changes` | `proposal.read` + `repo.read` | Stored project id; stored sync repository id |
| `POST /:repo/objects`, `POST /:repo/refs/*` | `repo.object.write` / `repo.ref.write` | URL sync repository id |

Metadata creation and PATCH require the corresponding read capability as well
as write capability on their existing parent scope. New organizations and
projects use their creation capability. Comments additionally require reading
the actual parent proposal; runs linked to a proposal require `proposal.read`.
Proposal repository/workflow-run links require reading those actual targets and
matching their stored project. A Hub repository metadata id can differ from its
sync repository id: provision `repo.read` for both scopes when needed. None of
these metadata links supplies Core authority.

Lists, nested comments and summary counts contain only authorized records.
Unreadable records and records with missing or inconsistent local
project/proposal/repository parents return the same `404 not_found` response
as missing records. Organization namespace ids do not require local organization
records; external Core reference hydration remains separate. Sync authorization runs before looking up objects/refs, so
private and absent repository scopes have the same denial. Snapshot comparison
also requires whole-repository byte access. Subprocess errors propagate rather
than producing a successful empty list. Within one request, repeated identical
action/resource decisions are reused; request authorization references are
validated separately on sync and privileged administration mutations.

For example, an operator can configure this native project-reader record under
its matching key in `SORREL_HUB_TRUSTED_GRANTS_FILE`:

```json
{
  "grant_project_reader": {
    "schemaVersion": "sorrel.protocol.v0",
    "kind": "Grant",
    "id": "grant_project_reader",
    "principal": { "kind": "user", "id": "oidc:member-subject" },
    "capabilities": ["project.read", "proposal.read", "review.comment.read", "workflow.run.read"],
    "resource": { "kind": "project", "id": "proj_example" },
    "effect": "allow"
  }
}
```

Creating a project does not automatically provision grants for the new id.
Grant/policy metadata creation does not modify the configured effective records.

### Trusted grants (sync push/pull)

Mutating sync routes and privileged repository/policy administration evaluate
authorization through the packaged `sorrel-core-policy` Rust executable. Hub has
no JavaScript policy evaluator. The adapter calls Core `evaluate_policy` with all
configured trusted grants and policies, including denies omitted from request
references. Only a native Core `allow` decision authorizes the operation. The
server has no local bootstrap grants by default. For local development only,
the explicit opt-in below lets the CLI acting principal
`{"type":"user","id":"local"}` push/pull without a separate grant service:

- `grant_local_repo_read` → `repo.read`
- `grant_local_object_write` → `repo.object.write`
- `grant_local_ref_write` → `repo.ref.write`

Environment:

- `SORREL_HUB_BOOTSTRAP_GRANTS=1` — enable the development-only,
  repo-wide bootstrap grants. With `SORREL_HUB_LOCAL_DEMO=1`, also provision
  the native local organization/project collaboration grants. No other value enables them.
- `SORREL_HUB_TRUSTED_GRANTS_FILE` — path to a JSON object of extra
  `id → grant` records merged on top of bootstrap grants.
- `SORREL_HUB_TRUSTED_POLICIES_FILE` — path to a JSON object of native Core
  `id → policy` records. Every configured policy participates in evaluation.
- `SORREL_HUB_CORE_POLICY_BIN` — explicit executable path when using a packaged
  or separately built adapter. Local runs default to the workspace debug binary
  under `CARGO_TARGET_DIR` (or `target`); `npm run setup` and Hub `npm test` build it.

Trusted grants use native Core shapes: `schemaVersion: "sorrel.protocol.v0"`,
`kind: "Grant"`, `principal: { kind, id }`, string `capabilities`, a concrete
`resource: { kind, id }`, and an explicit `effect`. Concrete plural `resources`
are also supported. Older `action` / `principal.type` records require explicit
`effect` and `resource`; omitted effects or universal missing resources are rejected.
Grant `status`, `issuedAt`, `expiresAt`, and `revokedAt` are enforced in the
Core-owned adapter. Invalid dates/versions, unresolved protocol object references,
nonempty conditions, unsupported fields, and path-scoped resources fail closed.
Native policies use Core `resource`, `rules`, and optional `defaultDecision`.
Service IDs map to `service:<id>` and workflow IDs to `workflow:<id>` in Core's
service domain, consistently for native and legacy inputs, keeping them distinct.

The configured files are an operator trust boundary; Hub does not verify their
authority-chain signatures. Request `authorityRootRef` is metadata, not proof of
verified authority. Request policy references must resolve to configured policies;
request grant/policy payloads never supply authority. Each subprocess has a
five-second timeout and one-MiB request/response limit; at most 16 run concurrently.
An unavailable, invalid, overloaded, or timed-out adapter fails closed with
`503 policy_evaluation_failed`. Denials carry a native Core `PolicyDecision`.

The CLI sends no grant references: the Hub decides from its configured grants.
Because the bootstrap grants match every repository id, never enable them for
an internet-facing or multi-user Hub. They are a development convenience, not
production authentication or authorization provisioning.

For a local CLI-compatible development server:

```sh
SORREL_HUB_LOCAL_DEMO=1 SORREL_HUB_BOOTSTRAP_GRANTS=1 npm start
```

### Deployment

Coordinated releases publish the API image for Linux amd64 and arm64 as
`ghcr.io/mgraff2006/sorrel-hub:<VERSION>`. The same GitHub Release attaches a
Compose file for this API plus `sorrel-hub-web`, the image digests, and asset
checksums. See [`docs/GETTING_STARTED.md`](../docs/GETTING_STARTED.md#host-a-release-server)
for the verified download and hosting flow.

To build the API image from the current checkout instead:

```sh
docker build -t sorrel-hub --file Dockerfile ..
docker run --rm -p 127.0.0.1:3000:3000 \
  -e HOST=0.0.0.0 \
  -e SORREL_HUB_LOCAL_DEMO=1 \
  -e SORREL_HUB_BOOTSTRAP_GRANTS=1 \
  -e SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1 \
  -v hub-data:/app/data \
  sorrel-hub
```

This is a demo for this machine only: anyone who reaches the port can act as
anyone. Without the last three variables, the Hub refuses to start on `0.0.0.0`
with development sign-in.

The release image runs as an unprivileged user, persists only `/app/data`, and
has a built-in `/healthz` container health check.

Binding `0.0.0.0` is required for a published Docker port, but it does not
enable bootstrap grants or add authentication. Root-repo
E2E must opt in explicitly too:

```sh
SORREL_HUB_LOCAL_DEMO=1 SORREL_HUB_BOOTSTRAP_GRANTS=1 npm test
```

The same variable must be forwarded when an E2E harness spawns
`scripts/listen.mjs`. Docker and root E2E opt-in is development-only; do not use
these settings as a public deployment recipe. OIDC bearer verification is
available, but the alpha still lacks a complete production login/session flow.

The sync on-disk layout mirrors Core's `FileObjectStore` semantics:
content-addressed fanout (`<repo>/objects/<id[0..2]>/<id>`), atomic
temp-file + rename writes, digest-verified reads, and one JSON document per
ref under `<repo>/refs/`.

Ref reads validate the JSON record, its name against the filename, and its
64-character hexadecimal snapshot id. Corrupt records fail with a server error;
they are never treated as absent or overwritten by a ref advance. The file is
preserved for diagnosis. Restore a known-good ref record from a backup before
retrying the affected operation.

Product metadata (organizations, projects, repositories, proposals, review
comments, workflow runs, policies) is stored as one JSON document per record
under `<metadataDir>/<collection>/<id>.json`, also written atomically.
Writes flush file bytes before rename. On Unix, directory entries are then
flushed from the containing directory up to the configured store root; startup
also flushes the root's ancestor chain to reconcile earlier interrupted
directory creation. Unix startup requires directory-open and `fsync` permissions
on those ancestors and fails if durability cannot be established. Existing
deduplicated sync objects are flushed before a successful `put` returns.
HTTP ref publication flushes every object in its already validated closure
before renaming the ref; direct store callers can pass that closure as the
fourth `setRef` argument. An omitted closure retains the low-level store API's
opaque-ref behavior and does not establish object durability.

Failures before rename preserve prior metadata and remove temporary files.
A failure after rename reports an error even though the new record or ref may
already be visible. Metadata adopts that published record in memory so live
reads agree with disk and subsequent restart. Inspect the current record or ref
before retrying an uncertain write; duplicate record IDs return `409`. Windows
flushes newly written file bytes but does not provide the Unix directory-flush
guarantee. These barriers depend on the filesystem and storage honoring `fsync`;
they do not provide multi-record transactions or hardware-failure recovery.

On restart, metadata records load only when their canonical encoded filename
matches their valid record ID; malformed identities and alias filenames are
skipped with a diagnostic that omits record contents. Files remain untouched.
This identity check does not validate or repair every collection field; backups
with malformed field schemas still need separate validation before restoration.

## License

Licensed under either the Apache License, Version 2.0
([`LICENSE-APACHE`](LICENSE-APACHE)) or the MIT License
([`LICENSE-MIT`](LICENSE-MIT)), at your option.

## API

### `GET /healthz`

Returns service health.

### `GET /projects`

Lists projects.

Optional query parameters:

- `organizationId` filters projects to one organization.

### `POST /projects`

Creates a project.

Required JSON fields:

- `organizationId`
- `name`

Optional JSON fields:

- `slug` (optional string; omitted, null, or blank derives it from the name)
- `description`
- `status`
- `repositoryIds`
- `policyIds`
- `createdByPrincipal`
- `principalRefs`
- `policyRefs`
- `grantRefs`
- `policyDecisionRefs`
- `auditEventRefs`
- `metadata`

Example:

```sh
curl -X POST http://localhost:3000/projects \
  -H 'content-type: application/json' \
  -d '{"organizationId":"org_local","name":"Platform Collaboration","policyRefs":[{"kind":"Policy","id":"policy_project_access"}]}'
```

### Administration collections

Lightweight collection endpoints for administration data:

- `GET|POST /admin/organizations`
- `GET /admin/organizations/:id`
- `GET|POST /admin/repositories` (filters: `organizationId`, `projectId`)
- `GET /admin/repositories/:id`
- `GET|POST /admin/proposals` (filters: `projectId`, `repositoryId`, `syncRepoId`, `status`, `sourceLane`)
- `GET|PATCH /admin/proposals/:id` — detail; PATCH status (`draft`→`open`→`approved`/`rejected`/`merged`/`closed`) and editable fields. Repository, branch, lane, and snapshot inputs cannot change in an update involving approved or merged status (`400 model_validation_failed`); title and description remain editable. Reopen an approved proposal in a separate status-only update before replacing its inputs.
- `GET /admin/proposals/:id?include=comments` — proposal plus nested review comments
- `GET /admin/proposals/:id/comments` — comments only
- `GET|POST /admin/review-comments` (filters: `proposalId`, `state`)
- `GET|PATCH /admin/review-comments/:id` — resolve via `{ "state": "resolved" }`
- `GET|POST /admin/workflow-runs` (filters: `projectId`, `proposalId`, `status`)
- `GET|PATCH /admin/workflow-runs/:id` — status updates for one workflow attempt
- `GET|POST /admin/policies`

Metadata with a `projectId` must refer to an existing Hub project. Repository and
project-scoped policy organization IDs must match that project's organization
namespace. Proposal repository IDs and workflow-run proposal IDs must belong to
the same project; proposal workflow-run links must resolve in that project and
cannot identify a run attached to another proposal. Missing parents return
`404 not_found`; scope mismatches return `400 model_validation_failed` before
any record is saved. Project organization IDs remain namespace identifiers and
do not require a local organization record. Core references and external sync,
lane, snapshot, and provider IDs do not require local metadata records.
- `GET /admin/policies/:id`
- `GET /admin/sync-repos` — sync transport repos (`{ "repos": [ { "id", "refCount" } ] }`)

Workflow-run updates allow `queued` → `in_progress`, `failed`, or `cancelled`,
and `in_progress` → `succeeded`, `failed`, or `cancelled`. A terminal attempt
cannot switch to another status; create a new run record for another attempt.
Same-status updates and metadata/provider-id edits remain valid. Repeating a
terminal status preserves `startedAt`; `completedAt` is preserved unless an
explicit completion-time correction is supplied. Invalid transitions return
`400 model_validation_failed` without changing the record. POST still accepts
any known status for imported runs.

Proposal records may carry lane-submit fields: `syncRepoId`, `sourceLane`,
`targetLane`, `sourceSnapshot`, `targetSnapshot`.

### Collaboration (CLI / agent companions)

- `POST /collaboration/lane-submit` — create (or reuse) an open proposal for a
  lane tip. Required: `projectId`, `title`, `sourceLane`, `sourceSnapshot`.
  Optional: `syncRepoId`, `targetLane`, `targetBranch`, `targetSnapshot`, `exactTarget`,
  `authorPrincipal`, Core refs.
  Idempotent for the same `projectId` + `syncRepoId` + `sourceLane` +
  `sourceSnapshot` + `targetLane` + `targetBranch`, and with `exactTarget: true` also the same
  `targetSnapshot`, while status is `open` or `draft` (`{ data, reused }`). Proposals
  made in other ways are not reused, as they follow their source ref.
- `GET /collaboration/proposal-summary?projectId=&syncRepoId=` — counts by
  status plus open/draft list.

### Projects

- `GET|POST /projects`
- `GET /projects/:id`

- `POST /projects/:id/repositories` with `{ "syncRepoId": "repo_…" }` links
  an already synchronized repository to a project. Repeating the link is
  idempotent; unknown repositories or projects return 404. The updated project
  is returned as `{ "data": ... }` with its `repositoryIds`.
- `GET /admin/proposals/:id/changes` compares the proposal's recorded
  `targetSnapshot` (before) and `sourceSnapshot` (after), returning
  `{ "data": { "repoId", "sourceSnapshot", "targetSnapshot", "changes" } }`.
  Each change includes `path`, `status` (`added`, `modified`, `deleted`), and
  `before`/`after` previews with `content`, optional `objectId`, and optional
  `reason`. Binary and files above 512 KiB have null content; total text is
  bounded to 4 MiB, snapshots to 10,000 entries, and comparisons to 500 changed
  files. Missing comparison snapshots return 409; excessive counts return 413.
  This endpoint never performs a merge or advances a ref. Proposal status
  updates likewise record metadata only.
- `/capabilities` includes `collaboration.proposalTransitions`, derived from
  the same state-transition rules that validate proposal mutations.
  Object storage and Convex availability describe the wired sync store and
  server mirror, including instances supplied to `createApp()`. Mirror
  availability reports configuration, not backend health. The standalone
  `resolveCapabilities({ env })` helper retains environment-based defaults.

### Consequential proposal integration

The filesystem source implementation can publish a real Core-computed proposal
candidate. It is a bounded single-target native three-way merge, including
fast-forward-shaped and divergent histories. Clean candidates have parents
`[target, source]`; unresolved content, add/add, modify/delete, binary and
file/directory conflicts do not advance any ref. Multiple/no merge bases block
instead of choosing a synthetic resolution. This is not market/production
readiness, a CI service, or an authority-chain verification service.

Both filesystem stores and the packaged `sorrel-core-integration` executable are
required. Setup and the Hub container package it beside `sorrel-core-policy`;
`SORREL_HUB_CORE_INTEGRATION_BIN` overrides its location. `/capabilities` exposes
`collaboration.integration` only for the wired implementation. `available` means
the prepare/readiness API exists, not that any repository is eligible to publish.
Legacy proposals without server-recorded authenticated authorship must be
recreated; old statuses, workflow runs and metadata never become evidence.

The operator must configure **repository-scoped, versioned required tests** via
`SORREL_HUB_REQUIRED_CHECKS_JSON` (or `createApp({ requiredChecks })`):

```json
{
  "repo_example": {
    "version": 1,
    "checks": [{"id": "tests", "reporter": {"type": "service", "id": "trusted-ci"}}]
  }
}
```

This is an identity reference, not a credential. The operator separately wires a
verified AuthAdapter identity and trusted native Core grants for its actual test
producer. There is no built-in test execution or automatic reporter provisioning.
No configuration, no required tests, or missing/unsuccessful/untrusted reports
leaves integration blocked. Engine checks and clean merge labels cannot satisfy
required test checks. Unknown config fields fail closed. Increment the version
when requirements change. Standalone configuration/grants/policies load on start;
apply operator changes by restarting the sole writer, never editing data files.

The proposal's sync repository must belong to its project; `sorrel lane submit` links
it when it creates the project, others need `POST /projects/:id/repositories`. The initiating actor
needs `proposal.read` and `proposal.review` on the actual project, plus `repo.read`,
`repo.object.write`, `repo.ref.write` and explicit `proposal.integrate` on the
actual repository. A reviewer needs project `proposal.read`/`proposal.review`
and repository `repo.read`; a reporter needs project `proposal.read` and
repository `repo.read`/`proposal.check.report`, and must exactly match the
configured identity for that check. Every configured grant and policy participates
in Core evaluation. Revoked evidence authority, `needs_review`, deny, redact and
missing grants remain blocking; an approval does not consume native policy review
requirements. Generic proposal creation/PATCH cannot forge integration evidence
or change authorship.

All endpoints below require a verified session and existing private-read checks:

| Endpoint | Contract |
| --- | --- |
| `POST /admin/proposals/:id/integration` | Empty body; explicitly prepare a new immutable binding from current canonical ref tips. Every refresh creates a new binding and requires fresh evidence. |
| `GET /admin/proposals/:id/integration` | Current readiness, blockers, exact binding, required test states, or historical successful publication receipt. |
| `GET /admin/proposals/:id/integration-changes?bindingId=` | Compare the bound target with the actual candidate; requires the current binding ID. |
| `POST /admin/proposals/:id/approvals` | `{bindingId, candidateSnapshot}`; explicit authenticated non-author approval, bound to this candidate. |
| `POST /admin/proposals/:id/check-reports` | Trusted producer attestation described below. |
| `POST /admin/proposals/:id/integrate` | `{bindingId, expectedTargetSnapshot, idempotencyKey}`; revalidate Core eligibility, closure and target CAS, then publish. |

A check report contains `bindingId`, `candidateSnapshot`, `sourceSnapshot`,
`targetSnapshot`, `requirementsDigest`, `checkId`, positive integer `attempt`,
unique `runId`, and `outcome` (`pending`, `succeeded`, `failed`, `cancelled`). Hub
binds the producer from the session. The highest attempt supersedes every older
success. A pending attempt may finish once; terminal results are immutable,
identical delivery is idempotent, and a new attempt cannot reuse an earlier run
identity. Producers must execute the actual candidate and attest real results.
Hub trusts configured producers' attestations; it does not independently execute
or verify their test harness.

A lane is not a ref. The source is the ref named like the source lane if there is
one, otherwise the proposal's `sourceSnapshot`, which `sorrel lane submit` uploads
without publishing a ref. A proposal of `sorrel lane submit` keeps its
`sourceSnapshot`, and preparation is refused if that ref is not at the submitted
snapshot; other proposals follow their ref. A ref that appears later invalidates
the binding. For the target lane `lane_main`, a `targetBranch` other than `main`
names the ref. Otherwise it is `HEAD`, where `sorrel push` publishes by default,
`main` or `lane_main`. If the repository has more than one of them, preparation is
refused until `targetLane` and `targetBranch` of the proposal both name one.
Without any `targetBranch`, which only other clients than the CLI leave out, a
published `lane_main` is used directly. Every other target lane must be a
published ref.

The binding covers project/repository/proposal identities, canonical source and
target refs, exact tips and ref generations, merge base/result/candidate, the
entire proposal plus linked workflow records and review comments, a server-owned edit revision and
requirements digest. Arbitrary metadata edits, workflow link/content changes,
source/target moves (even away and back), or requirements changes invalidate
outstanding evidence. Recorded proposal comparisons remain available separately;
the integration panel shows the actual prepared candidate comparison.

**One Hub writer per dataset is enforced by OS locks**, not PID files. The
standalone server locks both canonical sync/metadata roots before hydration;
embedded `createApp` locks and reloads before serving. A second process sharing
either root or a symlink alias refuses to start/serve. Close embedded apps with
`await app.close()`. Parent death and close release the lease. The lock helper
uses Rust's standard library, needs no `flock` program, and writes only inside
configured writable data volumes. Low-level store helpers are not independent
Hub servers; never mutate a live dataset through another tool.

The native process holding the OS locks performs every protected metadata,
object and ref replacement, and Core integration work. Node uses a bounded
private loopback channel; its per-process capability is never exposed through
HTTP or persisted. A cached Node liveness flag cannot authorize writes after
helper death. The native writer repeats source/target generation checks and the
authority lifetime check immediately before the ref rename. Closing an embedded
app awaits startup and active requests; startup failure releases the writer.
Filesystem wiring is fixed at startup and requires a restart to change.
Configured root symlink aliases resolve before locking. Descendant repository,
object and ref symlinks are rejected before reads, directory creation or writes;
they cannot redirect candidate output into another dataset.

Readiness and preparation return a public binding projection without full
`inputs.review` records. Private comments/workflow records remain internal even
when a test reporter can read the proposal. Reading an old binding or candidate
comparison rechecks access to that binding's actual repository. A reporter does
not need comment-read or workflow-run-read permission to submit its configured
test result, including when a workflow is linked. Direct workflow reads still
require their normal collection permission; linked workflow status is metadata.

One queue serializes proposal/evidence writes and ordinary ref pushes. Core
bounds object bytes, graph/tree/line complexity and verifies terminal blobs;
Hub bounds subprocess input/output/concurrency and time. Current limits include
1 MiB per object, 64 MiB cumulative engine object I/O, 4,096 graph objects,
64 tree levels, 2,000 newlines per blob, 2 MiB bridge messages and a 10-second
subprocess deadline. Oversized inputs fail closed; large-repository support
requires measured changes to these limits.

Publication flushes the closure, writes a durable journal, atomically replaces
the expected ref with **candidate and receipt in the same file**, then completes
proposal metadata and the journal. Startup and later requests recover pending
operations before further mutations. A matching receipt completes metadata;
an unpublished operation records `not_published`, requiring fresh readiness and a
new key. Contradictory evidence blocks without overwriting refs. A ref merely
equaling the candidate is not proof. Keep the same key and identical payload when
a response is lost; retries return the exact recorded outcome. Reusing the key
with different inputs or identity is rejected. Only a successful receipt earns
**Integrated** in the UI. Manual “Mark as merged” remains metadata and external
merges do not acquire receipts. These guarantees rely on the existing local
filesystem fsync/atomic-rename behavior, not distributed/network storage.

Admin proposal creation, updates, and lane submissions share verified
attribution and best-effort Convex mirroring. Lane-submit reuse is scoped to
the project as well as repository, lane, and source snapshot.

These endpoints accept the same Core/protocol reference fields used by projects:

- `principalRefs` and actor fields such as `ownerPrincipal`, `authorPrincipal`,
  `requestedByPrincipal`, or `runnerPrincipal`
- `policyRefs` for protocol `Policy` or `AgentPolicy` object references
- `grantRefs`, `policyDecisionRefs`, and `auditEventRefs` for Core-owned records

`/admin/policies` records Hub-side metadata and a `policyRef`; policy rules stay
owned by Core/protocol policy objects.

Typed metadata fields are validated before persistence. Supplied `createdAt` and
`updatedAt` values must be strings; absent/null values use the server timestamp.
Creation `metadata` must be an object (absent/null becomes `{}`), and its
extension keys and nested JSON values remain unrestricted. PATCH metadata must
be an object and merges into the existing metadata. Review-comment `line` is
optional and must be a positive safe integer; null clears it on PATCH. Policy
`enabled` must be a boolean; absent/null keeps the default `true`. Invalid
field types return `400 model_validation_failed` without changing memory or
disk records. This does not add date-format or workflow-transition rules.

### Sync transport (`/{repoId}/...`)

Per-repo object and ref transport for Core snapshot graphs (content-addressed
BLAKE3 objects, filesystem-backed by default — see Persistence above):

- `GET /{repoId}/refs` — list ref names and snapshot ids (`{ repoId, refs }`)
- `GET /{repoId}/tree?ref=main&path=src` — resolve a named ref and list the
  normalized entries in a protocol Tree; `path` is optional and relative to
  the snapshot root
- `GET /{repoId}/files?ref=main&path=README.md` — resolve a Sorrel Blob and
  return at most 512 KiB of valid UTF-8 text with snapshot context
- `POST /{repoId}/objects/missing` — negotiate missing object ids (`want`, `have`)
- `POST /{repoId}/objects` — upload objects (`repo.object.write` + acting
  principal + `grantRefs`; response `{ stored, skipped }`)
- `GET /{repoId}/objects/{id}` — download one object as `{ id, bytes }` (base64)
- `POST /{repoId}/refs/{name}` — advance a ref (`repo.ref.write`, closure +
  fast-forward + optimistic `expected` checks; response
  `{ name, snapshot, previous }`; ref names may contain `/`, e.g. `lane/main`)

The wire contract is the `sorrel-protocol` sync-transport spec
(`docs/sync-transport.md` there); error envelopes carry `code`, `message`, and
code-specific fields (`missing` for `closure_incomplete`, `current` for
`non_fast_forward` / `expected` mismatches).
Ref updates reject non-snapshot targets and malformed snapshot/tree links with
`422 invalid_sync_object` before changing the ref.

Tree and file reads reject absolute paths, traversal segments, backslashes,
non-protocol object kinds, non-Blob payloads, invalid UTF-8, and oversized text
previews. They expose structured repository content rather than raw object
bytes and follow the same read boundary as refs and object downloads.

Example push:

```sh
curl -sS -X POST "http://localhost:3000/repo_local/objects/missing" \
  -H 'content-type: application/json' \
  -d '{"want":["<snapshot-id>","<tree-id>","<blob-id>"],"have":["<snapshot-id>","<tree-id>","<blob-id>"]}'

curl -sS -X POST "http://localhost:3000/repo_local/objects" \
  -H 'content-type: application/json' \
  -H 'x-sorrel-acting-principal: {"type":"user","id":"user_pusher"}' \
  -d '{"grantRefs":[{"id":"grant_repo_object_write","source":"core"}],"objects":[{"id":"<blob-id>","bytes":"..."}]}'

curl -sS -X POST "http://localhost:3000/repo_local/refs/main" \
  -H 'content-type: application/json' \
  -H 'x-sorrel-acting-principal: {"type":"user","id":"user_pusher"}' \
  -d '{"snapshot":"<snapshot-id>","grantRefs":[{"id":"grant_repo_ref_write","source":"core"}]}'
```

## Domain models

Initial in-memory model factories live in `src/models.js` for:

- Organization
- Project
- Repository
- Proposal
- ReviewComment
- WorkflowRun
- Policy

Organizations, projects, repositories, proposals, review comments, workflow
runs, and policies carry Core principal/resource/policy references where useful.

## Request and sync safety limits

Hub rejects oversized JSON bodies and sync traversals with HTTP 413 and
`request_body_too_large` or `sync_traversal_too_large`. Configure positive safe
integer values before starting the server:

| Environment variable | Default | Unit |
| --- | --- | --- |
| `SORREL_HUB_MAX_BODY_BYTES` | 67108864 (64 MiB) | Raw request-body bytes, including JSON/base64 overhead |
| `SORREL_HUB_MAX_TRAVERSAL_LINKS` | 100000 | Queued roots and outgoing references, including duplicates |
| `SORREL_HUB_MAX_TRAVERSAL_OBJECTS` | 100000 | Unique referenced object IDs, including missing objects |
| `SORREL_HUB_MAX_TRAVERSAL_BYTES` | 268435456 (256 MiB) | Object bytes read during traversal |

The body limit applies to every JSON-writing route. Traversal budgets apply to
sync missing-object negotiation and ref validation; closure and ancestry checks
share one request budget. Repeated references do not reread terminal blobs within
a closure, but repeated links still consume the link budget. Bytes reread during
ancestry checks count again. A ref is never published after exceeding its budget.
Invalid settings fail startup rather than disabling limits.

The CLI currently uploads objects in one JSON batch. Large pushes may require a
higher body limit (allow for base64 expansion), and repositories with long
histories or large closures may require higher traversal limits. Increase limits
only to fit the deployment's memory budget; these limits do not provide a global
concurrency quota or streaming uploads. Bytes are counted after each store read,
so one already-stored large object can still be allocated before rejection.
