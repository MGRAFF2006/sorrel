# Changelog

All notable changes to `sorrel-core` are documented in this file.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.4] - 2026-12-25

### Added

- Add opt-in fixed-lane isolated working directories with backed-up format enablement ([#170](https://github.com/MGRAFF2006/sorrel/pull/170)).

### Changed

- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Protect Git export branches from unintended overwrites ([#104](https://github.com/MGRAFF2006/sorrel/pull/104)).
- Enforce path restrictions in Core authorization and delegation ([#108](https://github.com/MGRAFF2006/sorrel/pull/108)).
- Require previous authority for empty policy changes ([#109](https://github.com/MGRAFF2006/sorrel/pull/109)).
- Evaluate Hub permissions through the packaged Rust Core adapter ([#111](https://github.com/MGRAFF2006/sorrel/pull/111)).
- Detect changed files before reusing stat-cache blobs ([#127](https://github.com/MGRAFF2006/sorrel/pull/127)).
- Declare and verify Rust 1.92 as the minimum toolchain ([#154](https://github.com/MGRAFF2006/sorrel/pull/154)).
- Keep Rust workspace checks compatible with stable Clippy ([#158](https://github.com/MGRAFF2006/sorrel/pull/158)).
- Explain workspace path selection without writing repository state ([#159](https://github.com/MGRAFF2006/sorrel/pull/159)).
- Persist Unix object and metadata directories before publishing references ([#161](https://github.com/MGRAFF2006/sorrel/pull/161)).
- Protect worktrees before restore, Git import, and Hub pull ([#162](https://github.com/MGRAFF2006/sorrel/pull/162)).
- Record selected files and directories without committing unrelated edits ([#169](https://github.com/MGRAFF2006/sorrel/pull/169)).
- Publish proposal candidates only after independent approval and trusted tests ([#172](https://github.com/MGRAFF2006/sorrel/pull/172)).
- Restore green CI: Rust 1.100 clippy lint and Expo SDK 57 patch drift ([#180](https://github.com/MGRAFF2006/sorrel/pull/180)).
- Preserve private file permissions when restoring snapshots ([#181](https://github.com/MGRAFF2006/sorrel/pull/181)).
- Git export and first git sync no longer overwrite existing working-tree files ([#183](https://github.com/MGRAFF2006/sorrel/pull/183)).
- A failed first `sorrel git import` no longer leaves a half-created workspace ([#195](https://github.com/MGRAFF2006/sorrel/pull/195)).
- Make Git export, sync and merge recovery keep work and state consistent ([#220](https://github.com/MGRAFF2006/sorrel/pull/220)).
- Report why Hub's Core bridge failed instead of a lease conflict ([#221](https://github.com/MGRAFF2006/sorrel/pull/221)).
- Keep required CI independent of live services and test order ([#222](https://github.com/MGRAFF2006/sorrel/pull/222)).
- Undo interrupted commands, remove and move linked workspaces, and record single hunks ([#223](https://github.com/MGRAFF2006/sorrel/pull/223)).
- Offer Sorrel to agents over MCP, with previews, integrity checks, tested snapshots and handoffs ([#224](https://github.com/MGRAFF2006/sorrel/pull/224)).
- Follow and cancel runs, and see proposals and their checks from the terminal ([#225](https://github.com/MGRAFF2006/sorrel/pull/225)).
- Stack lanes for review, and hand out and take back parts of a project as slices ([#227](https://github.com/MGRAFF2006/sorrel/pull/227)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).
- Reject snapshot writes into version-control metadata ([#86](https://github.com/MGRAFF2006/sorrel/pull/86)).
- Reject corrupt objects during deduplicated writes ([#93](https://github.com/MGRAFF2006/sorrel/pull/93)).
- Prevent delegation from bypassing effective Core restrictions ([#112](https://github.com/MGRAFF2006/sorrel/pull/112)).
- Fix Hub integration of default submissions and keep executable modes on Windows ([#230](https://github.com/MGRAFF2006/sorrel/pull/230)).

## [0.1.0-alpha.2] - 2026-09-01

### Removed

- Eliminate redundant Rust clones ([#68](https://github.com/MGRAFF2006/sorrel/pull/68)).

## [0.1.0-alpha.1] - 2026-08-31

Initial alpha release of the Sorrel version-control engine.

### Capabilities

- BLAKE3 content-addressed in-memory and filesystem object stores with
  digest-verified reads and atomic filesystem writes.
- Deterministic trees and snapshots, workspace materialization and restore,
  stat-cache-assisted hashing, changes, and path-level diffs.
- Snapshot-DAG ancestry and merge-base queries, plus three-way file merging
  with persisted conflict and merge-result objects.
- Git repository import and export.
- Object-closure discovery, missing-object negotiation, verified transfer, and
  fast-forward ancestry checks for synchronization.
- Lane and stack metadata for coordinating changes.
- Deterministic policy evaluation and signed policy-change authority checks
  against the previous effective policy.

### Alpha limitations

- The Rust API and persisted `sorrel.protocol.v0` object representations are
  pre-stable and may change between alpha releases. There is no stable
  embedding ABI.
- There is no automatic object-store migration facility. Unknown schema
  versions are rejected, and stores must be backed up before an upgrade.
- Diffs are path-level and do not provide textual hunks or rename detection.
  Three-way merge does not yet resolve conflicts or recursively merge multiple
  merge bases.
- Snapshot materialization rejects unsupported filesystem entries such as
  symbolic links.
- The object store has no packfile or chunked large-file representation.
- Policy evaluation is an engine primitive, not a production authentication
  service.

See [the v0 compatibility policy](docs/COMPATIBILITY.md) for upgrade and
object-store expectations.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.4...HEAD
[0.1.0-alpha.4]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4
