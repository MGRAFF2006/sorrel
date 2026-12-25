# Changelog

All notable changes to `sorrel-cli` are documented here.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Added

- Enable verified HTTPS connections in the CLI ([#101](https://github.com/MGRAFF2006/sorrel/pull/101)).
- Add durable local operation history, checkpoints, and guarded undo ([#166](https://github.com/MGRAFF2006/sorrel/pull/166)).
- Add opt-in fixed-lane isolated working directories with backed-up format enablement ([#170](https://github.com/MGRAFF2006/sorrel/pull/170)).

### Changed

- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Authenticate all CLI Hub requests with Bearer tokens ([#89](https://github.com/MGRAFF2006/sorrel/pull/89)).
- Enforce component boundaries in CLI authority scopes ([#97](https://github.com/MGRAFF2006/sorrel/pull/97)).
- Respect declared providers in secret run ([#103](https://github.com/MGRAFF2006/sorrel/pull/103)).
- Protect Git export branches from unintended overwrites ([#104](https://github.com/MGRAFF2006/sorrel/pull/104)).
- Keep Git export mappings flat across repeated exports ([#105](https://github.com/MGRAFF2006/sorrel/pull/105)).
- Resolve selected secrets with their declared providers and profiles ([#107](https://github.com/MGRAFF2006/sorrel/pull/107)).
- Require signed Core approval before issuing secret grants ([#117](https://github.com/MGRAFF2006/sorrel/pull/117)).
- Require Core authorization for private Hub collaboration ([#119](https://github.com/MGRAFF2006/sorrel/pull/119)).
- Show final-newline and CRLF changes in text diffs ([#120](https://github.com/MGRAFF2006/sorrel/pull/120)).
- Detect changed files before reusing stat-cache blobs ([#127](https://github.com/MGRAFF2006/sorrel/pull/127)).
- Report pending merge conflicts in repository status ([#130](https://github.com/MGRAFF2006/sorrel/pull/130)).
- Bound line-diff memory while preserving edit ordering ([#140](https://github.com/MGRAFF2006/sorrel/pull/140)).
- Keep status previews out of the permanent object store ([#149](https://github.com/MGRAFF2006/sorrel/pull/149)).
- Show file and directory mode transitions in CLI diffs ([#150](https://github.com/MGRAFF2006/sorrel/pull/150)).
- Declare and verify Rust 1.92 as the minimum toolchain ([#154](https://github.com/MGRAFF2006/sorrel/pull/154)).
- Bound Hub request bodies and sync traversal with configurable limits ([#155](https://github.com/MGRAFF2006/sorrel/pull/155)).
- Require explicit resolution of non-text merge conflicts ([#156](https://github.com/MGRAFF2006/sorrel/pull/156)).
- Redact inherited secret-like environment values from workflow logs ([#157](https://github.com/MGRAFF2006/sorrel/pull/157)).
- Keep Rust workspace checks compatible with stable Clippy ([#158](https://github.com/MGRAFF2006/sorrel/pull/158)).
- Explain workspace path selection without writing repository state ([#159](https://github.com/MGRAFF2006/sorrel/pull/159)).
- Persist Unix object and metadata directories before publishing references ([#161](https://github.com/MGRAFF2006/sorrel/pull/161)).
- Protect worktrees before restore, Git import, and Hub pull ([#162](https://github.com/MGRAFF2006/sorrel/pull/162)).
- Record selected files and directories without committing unrelated edits ([#169](https://github.com/MGRAFF2006/sorrel/pull/169)).
- Merge --abort no longer deletes files created during conflict resolution ([#182](https://github.com/MGRAFF2006/sorrel/pull/182)).
- Git export and first git sync no longer overwrite existing working-tree files ([#183](https://github.com/MGRAFF2006/sorrel/pull/183)).
- Commands that move HEAD refuse while a merge is pending ([#185](https://github.com/MGRAFF2006/sorrel/pull/185)).
- Revocable CLI tokens with owner list/revoke (managed CLI login 1/3) ([#187](https://github.com/MGRAFF2006/sorrel/pull/187)).
- Sorrel login/logout/auth status with stored Hub tokens (managed CLI login 3/3) ([#189](https://github.com/MGRAFF2006/sorrel/pull/189)).
- `sorrel status` lists which files changed ([#192](https://github.com/MGRAFF2006/sorrel/pull/192)).
- A failed first `sorrel git import` no longer leaves a half-created workspace ([#195](https://github.com/MGRAFF2006/sorrel/pull/195)).
- `sorrel lane switch` and `merge` accept lane names; `lane create` requires a name ([#197](https://github.com/MGRAFF2006/sorrel/pull/197)).
- Push and pull errors show why the Hub refused the request ([#198](https://github.com/MGRAFF2006/sorrel/pull/198)).
- Commands in a workspace subdirectory point to the workspace root instead of suggesting a nested `sorrel init` ([#205](https://github.com/MGRAFF2006/sorrel/pull/205)).
- Keep submitted lane proposals out of default pulls ([#219](https://github.com/MGRAFF2006/sorrel/pull/219)).
- Make Git export, sync and merge recovery keep work and state consistent ([#220](https://github.com/MGRAFF2006/sorrel/pull/220)).
- Report why Hub's Core bridge failed instead of a lease conflict ([#221](https://github.com/MGRAFF2006/sorrel/pull/221)).
- Keep required CI independent of live services and test order ([#222](https://github.com/MGRAFF2006/sorrel/pull/222)).
- Undo interrupted commands, remove and move linked workspaces, and record single hunks ([#223](https://github.com/MGRAFF2006/sorrel/pull/223)).
- Offer Sorrel to agents over MCP, with previews, integrity checks, tested snapshots and handoffs ([#224](https://github.com/MGRAFF2006/sorrel/pull/224)).
- Follow and cancel runs, and see proposals and their checks from the terminal ([#225](https://github.com/MGRAFF2006/sorrel/pull/225)).
- Stack lanes for review, and hand out and take back parts of a project as slices ([#227](https://github.com/MGRAFF2006/sorrel/pull/227)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).
- Reject unsupported workspace formats before commands and recovery ([#132](https://github.com/MGRAFF2006/sorrel/pull/132)).
- Fix docs for CLI login, starting the Hub without Docker, and lane review ([#209](https://github.com/MGRAFF2006/sorrel/pull/209)).
- Fix Hub integration of default submissions and keep executable modes on Windows ([#230](https://github.com/MGRAFF2006/sorrel/pull/230)).

## [0.1.0-alpha.2] - 2026-09-01

### Changed

- Forward Hub bearer tokens from the CLI ([#61](https://github.com/MGRAFF2006/sorrel/pull/61)).
- Replace deprecated Rust YAML parser ([#65](https://github.com/MGRAFF2006/sorrel/pull/65)).
- Polish CLI installation and contribution workflow ([#71](https://github.com/MGRAFF2006/sorrel/pull/71)).

### Removed

- Eliminate redundant Rust clones ([#68](https://github.com/MGRAFF2006/sorrel/pull/68)).

### Fixed

- Reject unsupported run log following ([#59](https://github.com/MGRAFF2006/sorrel/pull/59)).

## [0.1.0-alpha.1] - 2026-08-31

Initial coordinated alpha release.

### Capabilities

- Persistent content-addressed repositories with status, diff, change history,
  lanes, stacks, slices, grants, and secret-reference registries.
- Three-way lane merges with conflict continuation and abort.
- Git history import/export and bidirectional colocated mirror sync.
- Hub push/pull remotes and lane proposal submission.
- Policy evaluation plus policy-gated local workflow validation and execution.
- SecretSpec-backed `secret list|refs|sync|check|get|set|run` under Core
  `secret.read` / `secret.inject` grants (`keyring`, `dotenv`, and `env`).
- Authorized workflow `secretRefs` injection with persisted-output redaction.
- devenv-aware `env init|ensure|info|shell` with local-process fallback.
- Structured run records under `.sorrel/runs/` and `run list|show|logs`.
- Stable structured output through the global `--json` flag.

### Changed

- Default `grant create --agent` is `agent_mock_cli`, matching the CLI workflow
  principal.
- SecretSpec operations provide an operation-specific audit reason and honor a
  non-empty `SECRETSPEC_REASON` override.

### Limitations

- Alpha storage and JSON contracts may change before a stable release.
- Hub operations require a separately deployed compatible `sorrel-hub`.
- The devenv task shim is thin; secret-bearing workflows use the local runner.
- `run logs --follow` and Hub run streaming are not implemented.
- Git import rejects symlinks and submodule gitlinks.
- Hub clone and force-push workflows are not exposed.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
