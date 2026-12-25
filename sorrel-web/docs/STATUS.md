<!-- Generated from docs/STATUS.md by npm run sync:docs. Do not edit. -->

# Sorrel status

Last updated: 2026-12-25

What works today, what does not, and where to look next. For how to run the
stack, see [GETTING_STARTED.md](GETTING_STARTED.md). The forward plan is
[`ROADMAP.md`](https://github.com/MGRAFF2006/sorrel/blob/main/ROADMAP.md).

## Snapshot

### Latest release

The latest release is
[`v0.1.0-alpha.4`](https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4)
(2026-12-25), a developer preview.

| Capability | `v0.1.0-alpha.2` | `v0.1.0-alpha.4` |
| --- | :---: | :---: |
| Local history, lanes, stacks, three-way merge | ✓ | ✓ |
| Git import, export, colocated sync | ✓ | ✓ first import (without `--force`), Hub pull and restore protect unfinished work |
| CLI ↔ Hub push/pull, `lane submit` review proposals | ✓ | ✓ |
| Hub web UI | ✓ | ✓ recorded before/after review comparison, file browsing |
| Secret references, local workflows, redacted run logs | ✓ | ✓ |
| Hub server images and release Compose file | ✓ (first release with them) | ✓ |
| Operation log, checkpoints, guarded undo | — | ✓ |
| Recording selected paths and hunks (`change create --path`, `--hunk`) | — | ✓ |
| Lane selection by unique name (`lane switch`, `merge`); `lane create` requires `--name` | — | ✓ |
| Opt-in fixed-lane isolated working directories | — | ✓ |
| Integrity check and storage accounting (`doctor`) | — | ✓ |
| Previews (`--dry-run`) of `lane switch`, `merge`, `undo` and `checkpoint restore` | — | ✓ |
| MCP tools for agents (`sorrel mcp`) | — | ✓ |
| Workflow runs name the snapshot they tested; secret denials name the missing approval | — | ✓ |
| Proposals with comments, checks and blockers in the CLI (`proposal list`, `proposal show`) | — | ✓ |
| Following and cancelling workflow runs (`run logs --follow`, `run cancel`) | — | ✓ |
| Handoffs pinned to recorded and tested work (`handoff`) | — | ✓ |
| Advisory agent path claims with leases | — | ✓ |
| Hub integration gated by non-author approval and trusted tests | — | ✓ |
| WorkOS browser sign-in for an invite-only hosted Hub | — | ✓ |
| CLI device login (`sorrel login`), revocable Hub tokens | — | ✓ |

Before the release the repository gate ran on Linux x64. The macOS, Windows and
Linux ARM64 builds and the desktop installers are built by the release workflow
but were not run.

### What `v0.1.0-alpha.4` adds

**Recovery.** A durable operation log records every HEAD and lane-pointer
transition. Named checkpoints point at recorded snapshots; `checkpoint restore`
and `undo` refuse dirty working trees and pending merges, append history and
leave unrelated lanes alone. They do not save unfinished work, ignored or
untracked files, or secrets. See
[the CLI recovery guide](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#local-operations-checkpoints-and-undo).

**Selective recording.** Repeatable `change create --path` selectors record
exact files and directory subtrees, and `--hunk` selectors single changes within
a file; unrelated edits stay dirty. See [selective recording](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#workspace-file-selection).

**Isolated lane directories.** `workspace enable --apply` opts a repository in
after a preflight and a durable metadata backup; `workspace add` then gives a
fixed lane its own directory. Directories share objects, lane heads and policy
and keep their own HEAD, merges, operations and checkpoints. Update every
client first: `v0.1.0-alpha.2` does not notice the new format. `workspace remove` frees a lane once its work is recorded
and `workspace move` relocates a directory. Linked Git commands, changing the
lane of an existing directory and SDK linkage are unsupported. This separates
files for cooperative clients; it is not a security sandbox. See
[the opt-in and backup guide](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#isolated-lane-directories).

**Agent claims.** The agent library adds owner-specific release, heartbeat and
15-minute default leases. Claims are local advisory coordination with
caller-supplied owner IDs, without authentication or enforcement. See
[claim lifecycle and limitations](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-agents/README.md#claim-lifecycle).

**Data safety.** First Git import without `--force` and Hub pull refuse to
overwrite unfinished work, non-fast-forward pulls are rejected, and restore
checks paths and objects before deleting files. Regression coverage is in
[`git_import.rs`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/tests/git_import.rs),
[`restore_safety.rs`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/tests/restore_safety.rs),
[`sync.rs`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/tests/sync.rs), and
[`workos-browser.test.js`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-hub/test/workos-browser.test.js).

**Hosted sign-in.** After `v0.1.0-alpha.4`, `main` adds sign-in by a personal
invitation link (`SORREL_HUB_AUTH=invite`): no identity provider, no passwords and
no e-mail. An [end-to-end test](https://github.com/MGRAFF2006/sorrel/blob/main/tests/e2e/invite-login.mjs) runs two teams through
upload, review, a trusted check, integration, expiry, sign-out and a restart.
The release has WorkOS browser sign-in with sealed cookies, refresh, logout,
authenticated UI gating, and an invite-only HTTPS deployment and provisioning
path. `sorrel login <hub-url>` signs the CLI in through a device code approved
in that browser session and stores a revocable, Hub-specific token;
`sorrel auth status` and `sorrel logout` manage it. Signing in grants nothing by
itself; Core grants decide access.

**Parallel work.** Also after `v0.1.0-alpha.4`, `sorrel lane conflicts` shows which
lanes with open work will not merge cleanly, and in which files, without changing
anything. `sorrel lane test` runs a workflow job on their combined work in a temporary
directory. See [the CLI guide](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#combining-lanes-before-a-review).

### Hosted pilot

An invite-only staging Hub runs on the operator's homelab behind a Cloudflare
Tunnel, using source-built containers. It is not open for sign-up and is not a
production-readiness claim. Acceptance is tracked in
[#171](https://github.com/MGRAFF2006/sorrel/issues/171).

Verified so far (bounded checks; the linked evidence comments include operator
configuration context):

- One operator completed real WorkOS email sign-in; session, granted private
  project reads, and a 403 for an unscoped ref behaved as expected, all with
  `no-store`
  ([evidence](https://github.com/MGRAFF2006/sorrel/issues/171#issuecomment-6189070173)).
- Ordinary CLI-style HTTP clients reach the app, anonymous session, 401 for
  private routes and the WorkOS login redirect without Cloudflare bot
  challenges ([evidence](https://github.com/MGRAFF2006/sorrel/issues/171#issuecomment-6189431323)).
- A daily encrypted Restic backup runs at 00:30 Europe/Berlin. A restore of the
  pilot data onto a separate VM matched every data and configuration file and
  served health, anonymous session and fail-closed 401 responses. The pilot sync
  store was empty at the time, so this does not prove populated or authenticated
  recovery ([evidence](https://github.com/MGRAFF2006/sorrel/issues/171#issuecomment-6188394580)).

The pilot will move from WorkOS to invitation links; the
[steps](GETTING_STARTED.md#move-a-hub-from-workos-to-invitations) are ready and not yet
run. Whether a standard provider (GitHub or any OIDC provider) follows is open.

Not yet verified on the live pilot: session end and revocation, two-team
isolation, CLI upload, proposal integration with trusted reporters, and
off-host recovery of populated data.

Important remaining product gaps:

- Lanes keep independent heads and share one checkout unless a repository opts
  into isolated lane directories. Authenticated remote agent coordination
  remains future work. Local leases do not isolate execution or authorize writes.
- Filesystem Hub integration prepares real Core candidates and conflicts,
  requires one authenticated non-author approval plus configured trusted test
  reporters bound to the exact candidate, and publishes with target CAS, a durable
  receipt and journal recovery. Required test reporting remains an external
  operator configuration step; missing reporters block integration. “Mark as
  merged” remains metadata only. Distributed writers, manual conflict resolution
  in Hub and CI execution/provider integrations are not included.
- Hosted access is operator-provisioned; self-service team access, quotas,
  pagination, safe format migrations, and general disaster-recovery validation
  are pending. Core grants remain authoritative after login.
- Managed CLI login: `sorrel login <hub-url>` uses a device flow approved in the
  signed-in browser and stores a Hub-issued, revocable `srl_cli_` token (30 days
  by default; hashed on the Hub; a `0600` file locally on Unix) for that Hub only. CLI tokens cannot
  perform policy administration or proposal approval/integration. Covered by a
  local root E2E; a real invited user's sign-in and push/pull on the hosted pilot
  are not yet verified.
- Restore preflight handles known invalid paths, missing blobs, inconsistent
  trees, ignored collisions, symlinks and Unix hardlinks. A command that fails or
  is killed while it changes working files is undone, and files edited since are
  kept. Power loss and concurrent external edits are not covered. Back up
  important work and use separate checkouts.
- Git import protects conventional provider paths and current provider
  configuration, not arbitrary leaked credentials or every historical provider
  configuration. Audit existing history and rotate any exposed credentials.
- Desktop installers are not signed or notarized, and nothing was run on macOS,
  Windows or Linux ARM64.
- GitHub's homepage field is empty, and the landing site's production URL is not
  recorded in this repository.

The forward plan in [`ROADMAP.md`](https://github.com/MGRAFF2006/sorrel/blob/main/ROADMAP.md) incorporates the hosted launch
choice and the recovery/isolation/review feedback. Architecture scope alone does
not establish market demand; validate a complete workflow with design partners.

### Published alpha baseline

[`v0.1.0-alpha.4`](https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4)
has a **working local VCS loop** (init → change → lanes → merge → push/pull) on
a content-addressed engine, **Git import/export and colocated sync**, a
hostable Hub API with a writable web UI, and downloadable CLI installers. Its
Hub supports development auth, OIDC bearer-token verification and WorkOS browser
sign-in for an invite-only Hub; it must not be exposed to an untrusted network. A root **no-mock E2E** (`npm test`) wires every active module
together. See the root [`CHANGELOG.md`](https://github.com/MGRAFF2006/sorrel/blob/main/CHANGELOG.md) for the shipped record.

## Working

| Area | What you can do |
| --- | --- |
| **Protocol** | Canonical object schemas, examples, sync-transport spec, policy conformance manifest + checksum drift guards. |
| **Engine (`sorrel-core`)** | Content-addressed object store, snapshots, changes, path/line-level diff helpers, lanes/stacks, policy/authority spine, sync closure helpers, stat-cache, three-way merge + protocol-aligned conflict/merge-result objects, **incremental `git_import` / `git_export`**. |
| **CLI (`sorrel-cli`)** | Persistent `.sorrel/` workspace: `init`, `status`, `change create`/`list`, `diff`, `log`, `lane create`/`list`/`switch`/`submit`, `stack create`/`list`/`show`, stacked lanes (`stack status`/`restack`/`submit`), `merge` / `merge --abort` / **`merge --continue`**, **`git import` / `git export` / `git sync`**, `grant`, `slice create`, `workflow validate`/`run`, **`secret list\|sync\|check\|get\|set\|run`**, **`env init\|ensure\|info\|shell`**, **`run list\|show\|logs`**, `remote add`/`list`, `push`, `pull`. |
| **Git bridge** | `sorrel git import`, `git export`, and colocated `git sync`; incremental fast-forwards in either direction, divergence parked on a normal Sorrel lane, `.sorrel/git-map.json` links SHAs ↔ snapshots. See `sorrel-cli/GIT.md`. |
| **Sync** | CLI ↔ Hub over HTTP sync transport; Hub FS-backed object/ref store; isolated demos can opt into `user:local` bootstrap grants with `SORREL_HUB_LOCAL_DEMO=1` and `SORREL_HUB_BOOTSTRAP_GRANTS=1`. |
| **Vault** | Secrets schema + local Node backend for tests. **Primary UX:** `sorrel secret *` resolves via upstream SecretSpec (`keyring` / `dotenv` / `env`) under Core grants; workflow jobs can inject authorized `secretRefs` with log redaction. |
| **Runners** | Shared CLI/library workflow parser and local executor, named/legacy YAML, job dependencies and literal env, native Core workflow policy, host-resolved secret injection/redaction. Simple CLI jobs prefer devenv; dependency/env jobs use `local-fallback`. ContainerRunner remains experimental. Structured logs under `.sorrel/runs/`; workflow failures return nonzero status. |
| **Slices** | TS/JS slice manifest generator (prototype). |
| **Hub API** | JSON HTTP server: health, projects/repository linking, admin collections with GET/PATCH, server-owned proposal transitions, lane-submit collaboration, sync transport, bounded tree/text browsing and recorded snapshot comparison, FS persistence; private reads/writes require verified sessions and Core grants; explicit local demo remains available. |
| **Hub UI** | Shared Solid `sorrel-hub-ui` — guided organization/repository connection, file previews and recorded before/after review comparisons, proposal-backed Work board, global Inbox, organization/profile surfaces; keyboard-accessible dialogs with pending/error/retry states. Hosted by thin `sorrel-hub-web`. |
| **Desktop app** | Tauri host for the shared Hub UI for Windows, macOS, and Linux; release installers are unsigned. The app connects to a local loopback Hub and wires scoped native notification/external-link adapters. |
| **Mobile app** | Native Expo/React Native Hub companion for iPhone, iPad, Android phones, and Android tablets; native stacks/tabs, secure bearer storage, project/review/comment lifecycle, and repository refs. Run from source; not in app stores. |
| **Hub install seams** | `GET /capabilities` + `GET /session`; AuthAdapter (`dev` / `workos` / OIDC JWKS); server-only internal `sorrel-hub/convex/` metadata mirror for SaaS + self-host; scoped proposal counters poll Hub. |
| **Server distribution** | Release automation for unprivileged, health-checked Linux amd64/arm64 Hub API and browser-host images, with GHCR publication, SBOM/provenance, immutable digests, checksums, and a release Compose file. |
| **Landing (`sorrel-web`)** | Static marketing site (Nord theme) deployed with Cloudflare Pages; local Docker is optional preview only. |
| **Root E2E / CI** | `npm test` E2E and `npm run test:modules` from one checkout. Root Actions checks out the monorepo directly — no submodule PAT. |

Privileged Hub sync and repository/policy administration now use the packaged
Rust Core policy adapter rather than a reduced JavaScript evaluator. Operator
trusted grant/policy records supply the effective policy; grant lifecycle and
Core deny/redact/review precedence are enforced. Unsupported conditions and
unresolved protocol object references fail closed. Private metadata, collaboration
and sync reads/writes require exact Core scope decisions; list results and summary
counts exclude inaccessible records. Local demos require explicit opt-in and
actual native grants. Authority-chain signatures remain unverified.

## Missing / not ready

| Area | Gap |
| --- | --- |
| **Production auth** | Sign-in by invitation (`main`) and WorkOS browser sign-in exist for an invite-only pilot; live revocation and two-team isolation are unverified. There is no self-service sign-up, and no browser sign-in with GitHub or a general OIDC provider. |
| **Format migrations** | Protocol and object stores are `v0`; unknown versions fail closed, but no general workspace/Hub migration framework is shipped. |
| **Agents control plane** | Register/claim/active-work with leased advisory claims; no authentication, enforcement, Hub API or instruction overlays yet. |
| **SDKs** | Minimal Hub JS client + Rust `Workspace` wrapper shipped; embedding surface (C ABI / N-API / WASM / daemon) not shipped. |
| **App embedding** | Desktop and mobile ship as thin Hub companions only; neither embeds Core or operates a local workspace until the stable embedding surface exists. Desktop remote-Hub selection, keychain use, and deep links are not yet shipped. |
| **Hub secret backend** | Optional hosted / BYO provider binding (Phase 4) not shipped; local keyring/dotenv remain default. |
| **devenv task mapping** | Prefer devenv when present; full `sorrel.workflow.yml` → devenv tasks shim and remote runners are still thin. |
| **Hub run stream** | Runs can be followed and cancelled where they run (`run logs --follow`, `run cancel`); streaming their logs to the Hub is not implemented. |

## Module map

| Module | Role | Maturity |
| --- | --- | --- |
| `sorrel-protocol` | Schemas + conformance | Active |
| `sorrel-core` | Rust engine | Active |
| `sorrel-cli` | Local VCS CLI | Active |
| `sorrel-vault` | Secrets | Active |
| `sorrel-runners` | Workflows | Active |
| `sorrel-slices` | Slice manifests, copied out of a snapshot by `sorrel slice materialize` and recorded back as a lane by `sorrel slice record` | Active (prototype) |
| `sorrel-hub` | Hub API | Active (collaboration + sync + capabilities/AuthAdapter; release container) |
| `sorrel-hub-ui` | Shared Solid Hub UI | Active (repository, work, review, Inbox, identity surfaces) |
| `sorrel-hub-desktop` | Native Tauri host for Hub UI | Active (local-Hub companion) |
| `sorrel-hub-mobile` | Native phone/tablet Hub companion | Active (HTTP companion) |
| `sorrel-hub-web` | Thin browser host | Active (Vite host over hub-ui; release container) |
| `sorrel-web` | Public landing | Active (static, Cloudflare Pages) |
| `sorrel-agents` | Agent control plane (register/claim/active work) | Active (minimal) |
| `sorrel-sdk-js` | Hub HTTP client SDK | Active (minimal) |
| `sorrel-sdk-rust` | Rust SDK over `sorrel-core` | Active (minimal) |

## Layout note

Packages that used to be private submodules now live in-tree. Prefer path
dependencies and workspace Cargo commands from the repo root.

## Next up (from roadmap)

1. Move the hosted pilot to invitation links and validate it, including
   managed CLI onboarding, two-team access boundaries and backup restoration.
2. Add authenticated remote agent coordination.
3. Validate operator-wired trusted proposal test reporters in a credentialed pilot;
   expand conflict resolution and distributed storage only with evidence.
4. Integrate stacked reviews in order on the Hub.
5. Add migrations, quotas, self-service access, workflow logs on the Hub
   and native remote-Hub integration as pilot use establishes priorities.
