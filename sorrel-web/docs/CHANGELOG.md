<!-- Generated from CHANGELOG.md by npm run sync:docs. Do not edit. -->

# Changelog

This is the authoritative history of coordinated Sorrel releases. Package-level
details live in each `sorrel-*/CHANGELOG.md`; future work lives in
[`ROADMAP.md`](https://github.com/MGRAFF2006/sorrel/blob/main/ROADMAP.md), not in ad hoc progress notes.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

No changes yet.

## [0.1.0-alpha.4] - 2026-12-25

Third developer preview. It covers the loop from handing work to an agent to
undoing it: separate lane directories, checkpoints and undo, selected recording,
stacked lanes, slices, tested snapshots and handoffs, MCP tools for agents, and a
Hub that integrates a reviewed proposal only after an approval and trusted tests.

`v0.1.0-alpha.3` was tagged but never published, because its installers could not
be built. This release has the same contents.

### What was and was not tested

- The full repository gate ran on Linux x64. **Nothing was run on macOS, Windows
  or Linux ARM64**: those CLI builds and all desktop installers come from the
  release workflow without having been started.
- **The hosted pilot is not verified yet.** Sign-in by one operator worked;
  session refresh and revocation, separation of two teams, CLI upload, gated
  integration and recovery of real data have not been tried on the live Hub. Do
  not expose a Hub to an untrusted network.

### Before you upgrade

- Back up `.sorrel/` and Hub data. Formats are `v0`, and `v1` for
  workspaces with separate lane directories, without a general migration path.
- `sorrel lane create` needs `--name`.
- Update every client of a repository before turning on separate lane
  directories (`sorrel workspace enable --apply`). `v0.1.0-alpha.2` does not
  check the new format and can damage such a repository.
- Update the Hub before the CLI, together with the release Compose file. The new
  CLI cannot push to an `v0.1.0-alpha.2` Hub.
- A local demo Hub also needs `SORREL_HUB_LOCAL_DEMO=1`, which the old Compose
  file does not pass on. The Hub web server listens on loopback unless `HOST` is
  set.
- Hub grants need an explicit `effect` and either `resource` or `resources`, and
  reading projects,
  proposals and comments now needs
  [grants too](https://github.com/MGRAFF2006/sorrel/blob/v0.1.0-alpha.4/sorrel-hub/README.md#private-route-capabilities).
- Secret grants recorded by `v0.1.0-alpha.2` no longer count; create them again
  with a [signed approval](https://github.com/MGRAFF2006/sorrel/blob/v0.1.0-alpha.4/sorrel-cli/README.md).
- OIDC bearer tokens must carry an expiry and the configured audience, and WorkOS
  tokens an expiry and this application's client id.
- With a Convex mirror, deploy its functions again. Until then the old public
  functions stay reachable, and the Hub needs a server key to keep mirroring; see
  [the instructions](https://github.com/MGRAFF2006/sorrel/blob/v0.1.0-alpha.4/sorrel-hub/convex/README.md).

### Known limitations

- Desktop installers are not signed or notarized. The mobile app is built from
  source only.
- Git import refuses history that contains example files such as
  `.env.production.example`
  ([#229](https://github.com/MGRAFF2006/sorrel/issues/229)).
- Path claims are advisory, and separate lane directories are not a sandbox.

### Added

- Ship desktop apps and Windows ARM64 releases ([#76](https://github.com/MGRAFF2006/sorrel/pull/76)).
- Ship native iOS and Android Hub companion ([#80](https://github.com/MGRAFF2006/sorrel/pull/80)).
- Enable verified HTTPS connections in the CLI ([#101](https://github.com/MGRAFF2006/sorrel/pull/101)).
- Add managed WorkOS browser sign-in for invite-only Hub access ([#163](https://github.com/MGRAFF2006/sorrel/pull/163)).
- Add durable local operation history, checkpoints, and guarded undo ([#166](https://github.com/MGRAFF2006/sorrel/pull/166)).
- Release, renew, and expire advisory path claims ([#167](https://github.com/MGRAFF2006/sorrel/pull/167)).
- Add opt-in fixed-lane isolated working directories with backed-up format enablement ([#170](https://github.com/MGRAFF2006/sorrel/pull/170)).

### Changed

- Rebuild Hub around repository-first collaboration ([#82](https://github.com/MGRAFF2006/sorrel/pull/82)).
- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Bind local preview services to loopback ([#87](https://github.com/MGRAFF2006/sorrel/pull/87)).
- Validate inherited Rust package release versions ([#88](https://github.com/MGRAFF2006/sorrel/pull/88)).
- Authenticate all CLI Hub requests with access tokens ([#89](https://github.com/MGRAFF2006/sorrel/pull/89)).
- Validate Hub snapshot closure before publishing refs ([#90](https://github.com/MGRAFF2006/sorrel/pull/90)).
- Stop container workflows after a failed step ([#92](https://github.com/MGRAFF2006/sorrel/pull/92)).
- Fail redaction when protected secrets cannot be resolved ([#95](https://github.com/MGRAFF2006/sorrel/pull/95)).
- Mask short resolved secrets without exposing full values ([#96](https://github.com/MGRAFF2006/sorrel/pull/96)).
- Enforce component boundaries in CLI authority scopes ([#97](https://github.com/MGRAFF2006/sorrel/pull/97)).
- Validate Hub collaboration parent relationships ([#99](https://github.com/MGRAFF2006/sorrel/pull/99)).
- Refresh cached OIDC keys when signing keys rotate ([#100](https://github.com/MGRAFF2006/sorrel/pull/100)).
- Respect declared providers in secret run ([#103](https://github.com/MGRAFF2006/sorrel/pull/103)).
- Protect Git export branches from unintended overwrites ([#104](https://github.com/MGRAFF2006/sorrel/pull/104)).
- Keep Git export mappings flat across repeated exports ([#105](https://github.com/MGRAFF2006/sorrel/pull/105)).
- Serve Hub project and organization routes with dotted IDs ([#106](https://github.com/MGRAFF2006/sorrel/pull/106)).
- Resolve selected secrets with their declared providers and profiles ([#107](https://github.com/MGRAFF2006/sorrel/pull/107)).
- Enforce path restrictions in Core authorization and delegation ([#108](https://github.com/MGRAFF2006/sorrel/pull/108)).
- Require previous authority for empty policy changes ([#109](https://github.com/MGRAFF2006/sorrel/pull/109)).
- Align mobile dependencies with Expo SDK 57 patch requirements ([#110](https://github.com/MGRAFF2006/sorrel/pull/110)).
- Evaluate Hub permissions through the packaged Rust Core adapter ([#111](https://github.com/MGRAFF2006/sorrel/pull/111)).
- Resolve patched seroval in all Hub UI hosts ([#114](https://github.com/MGRAFF2006/sorrel/pull/114)).
- Require expiry and Hub audience for authentication tokens ([#116](https://github.com/MGRAFF2006/sorrel/pull/116)).
- Require signed Core approval before issuing secret grants ([#117](https://github.com/MGRAFF2006/sorrel/pull/117)).
- Use patched source-map parser in Hub build tooling ([#118](https://github.com/MGRAFF2006/sorrel/pull/118)).
- Require Core authorization for private Hub collaboration ([#119](https://github.com/MGRAFF2006/sorrel/pull/119)).
- Show final-newline and CRLF changes in text diffs ([#120](https://github.com/MGRAFF2006/sorrel/pull/120)).
- Use patched undici in the Hub UI test toolchain ([#122](https://github.com/MGRAFF2006/sorrel/pull/122)).
- Keep Convex proposal metadata behind privileged server functions ([#123](https://github.com/MGRAFF2006/sorrel/pull/123)).
- Keep read-only Hub requests from creating phantom repositories ([#124](https://github.com/MGRAFF2006/sorrel/pull/124)).
- Validate typed Hub metadata before persisting it ([#125](https://github.com/MGRAFF2006/sorrel/pull/125)).
- Avoid repeated object traversal in Hub sync negotiation ([#126](https://github.com/MGRAFF2006/sorrel/pull/126)).
- Detect changed files before reusing stat-cache blobs ([#127](https://github.com/MGRAFF2006/sorrel/pull/127)).
- Preserve workflow run lifecycle and completion times ([#128](https://github.com/MGRAFF2006/sorrel/pull/128)).
- Recover Hub polling after temporary outages ([#129](https://github.com/MGRAFF2006/sorrel/pull/129)).
- Report pending merge conflicts in repository status ([#130](https://github.com/MGRAFF2006/sorrel/pull/130)).
- Cancel abandoned browser requests through the Hub proxy ([#131](https://github.com/MGRAFF2006/sorrel/pull/131)).
- Report the actual Hub storage and mirror capabilities ([#134](https://github.com/MGRAFF2006/sorrel/pull/134)).
- Use patched shell-quote in the mobile toolchain ([#135](https://github.com/MGRAFF2006/sorrel/pull/135)).
- Preserve proposal mirror order within each Hub instance ([#136](https://github.com/MGRAFF2006/sorrel/pull/136)).
- Expose Hub filter names and selection to assistive technology ([#137](https://github.com/MGRAFF2006/sorrel/pull/137)).
- Improve contrast for Hub metadata and status text ([#139](https://github.com/MGRAFF2006/sorrel/pull/139)).
- Bound line-diff memory while preserving edit ordering ([#140](https://github.com/MGRAFF2006/sorrel/pull/140)).
- Restrict browser development hosts by default ([#141](https://github.com/MGRAFF2006/sorrel/pull/141)).
- Clarify the Vault development policy authorization boundary ([#142](https://github.com/MGRAFF2006/sorrel/pull/142)).
- Preserve the repository template in automated changelog PRs ([#143](https://github.com/MGRAFF2006/sorrel/pull/143)).
- Publish engine API docs from the Cargo workspace target ([#144](https://github.com/MGRAFF2006/sorrel/pull/144)).
- Make copied documentation commands omit shell prompts ([#145](https://github.com/MGRAFF2006/sorrel/pull/145)).
- Ignore property and identifier lookalikes in slice imports ([#146](https://github.com/MGRAFF2006/sorrel/pull/146)).
- Show explicitly linked repositories in the mobile Hub ([#147](https://github.com/MGRAFF2006/sorrel/pull/147)).
- Decode escaped module paths when generating slices ([#148](https://github.com/MGRAFF2006/sorrel/pull/148)).
- Keep status previews out of the permanent object store ([#149](https://github.com/MGRAFF2006/sorrel/pull/149)).
- Show file and directory mode transitions in CLI diffs ([#150](https://github.com/MGRAFF2006/sorrel/pull/150)).
- Log sanitized diagnostics for unexpected Hub failures ([#151](https://github.com/MGRAFF2006/sorrel/pull/151)).
- Switch Hub projects with a searchable keyboard picker ([#152](https://github.com/MGRAFF2006/sorrel/pull/152)).
- Verify WorkOS AuthKit client recipients and signing keys ([#153](https://github.com/MGRAFF2006/sorrel/pull/153)).
- Declare and verify Rust 1.92 as the minimum toolchain ([#154](https://github.com/MGRAFF2006/sorrel/pull/154)).
- Bound Hub request bodies and sync traversal with configurable limits ([#155](https://github.com/MGRAFF2006/sorrel/pull/155)).
- Require explicit resolution of non-text merge conflicts ([#156](https://github.com/MGRAFF2006/sorrel/pull/156)).
- Redact inherited secret-like environment values from workflow logs ([#157](https://github.com/MGRAFF2006/sorrel/pull/157)).
- Keep Rust workspace checks compatible with stable Clippy ([#158](https://github.com/MGRAFF2006/sorrel/pull/158)).
- Explain workspace path selection without writing repository state ([#159](https://github.com/MGRAFF2006/sorrel/pull/159)).
- Flush Hub storage before acknowledging persistent writes ([#160](https://github.com/MGRAFF2006/sorrel/pull/160)).
- Persist Unix object and metadata directories before publishing references ([#161](https://github.com/MGRAFF2006/sorrel/pull/161)).
- Protect worktrees before restore, Git import, and Hub pull ([#162](https://github.com/MGRAFF2006/sorrel/pull/162)).
- Align Expo SDK patches so mobile validation passes ([#164](https://github.com/MGRAFF2006/sorrel/pull/164)).
- Make the hosted pilot recoverable and document its launch limits ([#165](https://github.com/MGRAFF2006/sorrel/pull/165)).
- Explain source-only daily-work tools and remaining launch gates ([#168](https://github.com/MGRAFF2006/sorrel/pull/168)).
- Record selected files and directories without committing unrelated edits ([#169](https://github.com/MGRAFF2006/sorrel/pull/169)).
- Publish proposal candidates only after independent approval and trusted tests ([#172](https://github.com/MGRAFF2006/sorrel/pull/172)).
- Preserve authoritative Hub data in pilot backups ([#173](https://github.com/MGRAFF2006/sorrel/pull/173)).
- Keep hosted Hub API and web ports on loopback ([#174](https://github.com/MGRAFF2006/sorrel/pull/174)).
- Verify the pilot workflow across real CLI and Hub processes ([#175](https://github.com/MGRAFF2006/sorrel/pull/175)).
- Pass required trusted-check configuration into hosted Hub containers ([#176](https://github.com/MGRAFF2006/sorrel/pull/176)).
- Run Rust compatibility and end-to-end checks on Boat ([#177](https://github.com/MGRAFF2006/sorrel/pull/177)).
- Run minimum Rust and full repository checks on one Boat job ([#179](https://github.com/MGRAFF2006/sorrel/pull/179)).
- Restore green CI: Rust 1.100 clippy lint and Expo SDK 57 patch drift ([#180](https://github.com/MGRAFF2006/sorrel/pull/180)).
- Preserve private file permissions when restoring snapshots ([#181](https://github.com/MGRAFF2006/sorrel/pull/181)).
- Merge --abort no longer deletes files created during conflict resolution ([#182](https://github.com/MGRAFF2006/sorrel/pull/182)).
- Git export and first git sync no longer overwrite existing working-tree files ([#183](https://github.com/MGRAFF2006/sorrel/pull/183)).
- Report Expo SDK patch drift weekly instead of failing the required gate ([#184](https://github.com/MGRAFF2006/sorrel/pull/184)).
- Commands that move HEAD refuse while a merge is pending ([#185](https://github.com/MGRAFF2006/sorrel/pull/185)).
- Revocable CLI tokens with owner list/revoke (managed CLI login 1/3) ([#187](https://github.com/MGRAFF2006/sorrel/pull/187)).
- Device login flow and /cli/activate approval page (managed CLI login 2/3) ([#188](https://github.com/MGRAFF2006/sorrel/pull/188)).
- Sorrel login/logout/auth status with stored Hub tokens (managed CLI login 3/3) ([#189](https://github.com/MGRAFF2006/sorrel/pull/189)).
- Explain Sorrel's agent review loop in the README and refresh status docs ([#190](https://github.com/MGRAFF2006/sorrel/pull/190)).
- Reposition the landing page around the agent work loop and correct stale status claims ([#191](https://github.com/MGRAFF2006/sorrel/pull/191)).
- `sorrel status` lists which files changed ([#192](https://github.com/MGRAFF2006/sorrel/pull/192)).
- Hub web static server listens on loopback by default ([#193](https://github.com/MGRAFF2006/sorrel/pull/193)).
- Hub explains how to build a missing Core binary instead of crashing with a stack trace ([#194](https://github.com/MGRAFF2006/sorrel/pull/194)).
- A failed first `sorrel git import` no longer leaves a half-created workspace ([#195](https://github.com/MGRAFF2006/sorrel/pull/195)).
- `sorrel lane switch` and `merge` accept lane names; `lane create` requires a name ([#197](https://github.com/MGRAFF2006/sorrel/pull/197)).
- Push and pull errors show why the Hub refused the request ([#198](https://github.com/MGRAFF2006/sorrel/pull/198)).
- Tolerate apt source Label changes on the Boat runner ([#204](https://github.com/MGRAFF2006/sorrel/pull/204)).
- Commands in a workspace subdirectory point to the workspace root instead of suggesting a nested `sorrel init` ([#205](https://github.com/MGRAFF2006/sorrel/pull/205)).
- Note that source builds select lanes by name ([#215](https://github.com/MGRAFF2006/sorrel/pull/215)).
- Keep submitted lane proposals out of default pulls ([#219](https://github.com/MGRAFF2006/sorrel/pull/219)).
- Make Git export, sync and merge recovery keep work and state consistent ([#220](https://github.com/MGRAFF2006/sorrel/pull/220)).
- Report why Hub's Core bridge failed instead of a lease conflict ([#221](https://github.com/MGRAFF2006/sorrel/pull/221)).
- Keep required CI independent of live services and test order ([#222](https://github.com/MGRAFF2006/sorrel/pull/222)).
- Undo interrupted commands, remove and move linked workspaces, and record single hunks ([#223](https://github.com/MGRAFF2006/sorrel/pull/223)).
- Offer Sorrel to agents over MCP, with previews, integrity checks, tested snapshots and handoffs ([#224](https://github.com/MGRAFF2006/sorrel/pull/224)).
- Follow and cancel runs, and see proposals and their checks from the terminal ([#225](https://github.com/MGRAFF2006/sorrel/pull/225)).
- Stack lanes for review, and hand out and take back parts of a project as slices ([#227](https://github.com/MGRAFF2006/sorrel/pull/227)).

### Fixed

- Keep slice generation inside its project root ([#83](https://github.com/MGRAFF2006/sorrel/pull/83)).
- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).
- Reject snapshot writes into version-control metadata ([#86](https://github.com/MGRAFF2006/sorrel/pull/86)).
- Prevent approved proposal inputs from changing ([#91](https://github.com/MGRAFF2006/sorrel/pull/91)).
- Reject corrupt objects during deduplicated writes ([#93](https://github.com/MGRAFF2006/sorrel/pull/93)).
- Reject expired and invalid Vault grants ([#94](https://github.com/MGRAFF2006/sorrel/pull/94)).
- Reject invalid organization and project slug types ([#102](https://github.com/MGRAFF2006/sorrel/pull/102)).
- Prevent delegation from bypassing effective Core restrictions ([#112](https://github.com/MGRAFF2006/sorrel/pull/112)).
- Reject corrupt persisted Hub refs before reading or advancing ([#121](https://github.com/MGRAFF2006/sorrel/pull/121)).
- Reject unsupported workspace formats before commands and recovery ([#132](https://github.com/MGRAFF2006/sorrel/pull/132)).
- Reject persisted Hub metadata with mismatched record identity ([#133](https://github.com/MGRAFF2006/sorrel/pull/133)).
- Reject oversized Hub filesystem names with clear client errors ([#138](https://github.com/MGRAFF2006/sorrel/pull/138)).
- Align Expo SDK 57 patch dependencies ([#178](https://github.com/MGRAFF2006/sorrel/pull/178)).
- Fix docs for CLI login, starting the Hub without Docker, and lane review ([#209](https://github.com/MGRAFF2006/sorrel/pull/209)).
- Fix Hub integration of default submissions and keep executable modes on Windows ([#230](https://github.com/MGRAFF2006/sorrel/pull/230)).

## [0.1.0-alpha.2] - 2026-09-01

Second developer preview focused on installability, a more complete Hub
interface, and repeatable releases. It adds downloadable CLI artifacts and
hostable server images while preserving Sorrel's prerelease boundaries.

### Added

- Add automatic coordinated changelog preparation ([#73](https://github.com/MGRAFF2006/sorrel/pull/73)).
- Publish hostable Sorrel server releases ([#75](https://github.com/MGRAFF2006/sorrel/pull/75)).

### Changed

- Test rendered Hub UI behavior ([#55](https://github.com/MGRAFF2006/sorrel/pull/55)).
- Use current logo on public website ([#56](https://github.com/MGRAFF2006/sorrel/pull/56)).
- Improve mobile navigation accessibility ([#58](https://github.com/MGRAFF2006/sorrel/pull/58)).
- Report only implemented Hub capabilities ([#60](https://github.com/MGRAFF2006/sorrel/pull/60)).
- Forward Hub bearer tokens from the CLI ([#61](https://github.com/MGRAFF2006/sorrel/pull/61)).
- Overhaul public website design ([#62](https://github.com/MGRAFF2006/sorrel/pull/62)).
- Share Hub web server implementation ([#63](https://github.com/MGRAFF2006/sorrel/pull/63)).
- Replace deprecated Rust YAML parser ([#65](https://github.com/MGRAFF2006/sorrel/pull/65)).
- Build Hub web from its declared UI package ([#69](https://github.com/MGRAFF2006/sorrel/pull/69)).
- Polish CLI installation and contribution workflow ([#71](https://github.com/MGRAFF2006/sorrel/pull/71)).
- Overhaul public documentation design ([#72](https://github.com/MGRAFF2006/sorrel/pull/72)).
- Establish review-first Sorrel Hub product interface ([#74](https://github.com/MGRAFF2006/sorrel/pull/74)).

### Removed

- Remove confirmed dead code ([#64](https://github.com/MGRAFF2006/sorrel/pull/64)).
- Remove unused Rust SDK dependencies ([#67](https://github.com/MGRAFF2006/sorrel/pull/67)).
- Eliminate redundant Rust clones ([#68](https://github.com/MGRAFF2006/sorrel/pull/68)).
- Remove agent project mirroring workaround ([#70](https://github.com/MGRAFF2006/sorrel/pull/70)).

### Fixed

- Guard module test inventory against release manifest ([#57](https://github.com/MGRAFF2006/sorrel/pull/57)).
- Reject unsupported run log following ([#59](https://github.com/MGRAFF2006/sorrel/pull/59)).
- Correct policy conformance architecture notes ([#66](https://github.com/MGRAFF2006/sorrel/pull/66)).

### Security

- Published server images run as non-root users, include provenance and SBOM
  attestations, and ship with a localhost-only, read-only Compose example.
- Hosting the images on an untrusted network still requires a production
  AuthAdapter and carefully scoped bootstrap grants; development auth and the
  insecure-demo override are not production-safe.

### Known limitations

- This remains a prerelease. Protocol, CLI JSON, Rust APIs, and persisted
  formats may change before 1.0, and general workspace/Hub migrations are not
  available yet.
- Hub production sessions and login UI remain incomplete. WorkOS sealed
  sessions, IdP login, and a production authorization-provisioning path are not
  shipped in this release.

## [0.1.0-alpha.1] - 2026-08-31

First coordinated, local-first developer preview of the Sorrel monorepo.

### Added

- A Rust content-addressed engine with BLAKE3 object ids, filesystem and
  in-memory stores, trees, snapshots, changes, stat-cache-assisted
  materialization, history traversal, lanes, stacks, and sync closure helpers.
- Three-way snapshot and line merge with merge-base discovery, persisted
  `Conflict`/`MergeResult` objects, and CLI `merge --continue`/`--abort` flows.
- A persistent `sorrel` CLI covering repository initialization, status, diff,
  history, changes, lanes, stacks, grants, SecretSpec-backed secret management,
  devenv-aware environments/workflows, structured local run logs, slices,
  remotes, push/pull, and stable `--json` output.
- Incremental Git import/export plus colocated bidirectional `sorrel git sync`;
  true divergence is parked on a normal Sorrel lane for explicit resolution.
- Canonical `sorrel.protocol.v0` schemas, examples, compatibility documents,
  and a checksum-protected policy-conformance manifest shared across Rust and
  JavaScript consumers.
- A filesystem-backed Hub API for projects, administration metadata,
  proposals, review comments, workflow runs, lane submission, and negotiated
  content-addressed sync.
- Hub installation seams: `/capabilities`, `/session`, development, WorkOS,
  and OIDC/JWKS AuthAdapters, non-loopback bind safety, and an optional Convex
  metadata schema/mirror for open-proposal counts.
- A shared SolidJS Hub product UI (`sorrel-hub-ui`) with project-first
  navigation, Reviews and Sync views, a Convex/Hub live-count fallback, and a
  thin Vite browser host (`sorrel-hub-web`).
- Experimental local-process and Docker/Podman workflow runners, a versioned
  workflow parser, Core-policy gates, JSONL execution logs, and redaction. The
  CLI can resolve `keyring`, `dotenv`, and environment SecretSpec providers,
  inject authorized workflow secrets, prefer devenv, and persist redacted run
  records under `.sorrel/runs/`.
- Experimental Vault schemas/local tooling, TS/JS slice manifests, a persistent
  advisory agent-control plane, a Hub JavaScript client, and a Rust workspace
  wrapper over Core.
- A public static website and developer documentation, a one-command local
  dashboard, Docker Compose previews, deterministic workspace setup, focused
  module checks, documentation drift guards, and a no-mock full-stack E2E.
- A Node 24-based GitHub Actions toolchain using the current checkout and
  setup-node action majors.
- Nord-themed brand marks, a wordmark, and a social banner under `assets/`,
  with the root README refreshed around the release and documentation paths.

### Security

- The Hub binds to loopback by default and refuses development auth or broad
  bootstrap grants on non-loopback addresses unless an explicit insecure-demo
  override is set.
- Object reads and uploads verify content ids; ref updates require complete
  closures and fast-forward/expected-head checks.
- Policy changes are evaluated against previous authority, and conformance
  vectors prevent self-grants, unsigned escalation, and scope broadening.
- Secret values remain outside Sorrel objects. CLI resolution and injection
  happens only after Core grant checks, includes an explicit SecretSpec audit
  reason, and redacts persisted output.

### Known limitations

- This is a prerelease. `sorrel.protocol.v0`, CLI JSON, Rust APIs, and persisted
  formats may change before 1.0; automatic workspace/Hub migrations do not yet
  exist.
- Hub production sessions and login UI are incomplete. WorkOS sealed sessions,
  IdP login, and a production authorization-provisioning path are not shipped.
- The Vault has no production or hosted backend. The standalone runner library
  does not inject values; the CLI integration does so through SecretSpec under
  Core grants. Full devenv task mapping and `run logs --follow` are not shipped.
- There is no stable C ABI, N-API, WASM, or daemon embedding surface; SDKs are
  intentionally small and desktop/mobile applications are not shipped.
- Hub lists are unpaginated, typed uploaded objects are not schema-validated,
  and merge queue, hosted compute, virtualized review diffs, and sophisticated
  conflict resolution remain future work.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.4...HEAD
[0.1.0-alpha.4]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4
