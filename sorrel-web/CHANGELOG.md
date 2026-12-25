# Changelog

Notable changes to the Sorrel public website are documented here.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Added

- Ship desktop apps and Windows ARM64 releases ([#76](https://github.com/MGRAFF2006/sorrel/pull/76)).
- Ship native iOS and Android Hub companion ([#80](https://github.com/MGRAFF2006/sorrel/pull/80)).
- Add opt-in fixed-lane isolated working directories with backed-up format enablement ([#170](https://github.com/MGRAFF2006/sorrel/pull/170)).

### Changed

- Rebuild Hub around repository-first collaboration ([#82](https://github.com/MGRAFF2006/sorrel/pull/82)).
- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Evaluate Hub permissions through the packaged Rust Core adapter ([#111](https://github.com/MGRAFF2006/sorrel/pull/111)).
- Require Core authorization for private Hub collaboration ([#119](https://github.com/MGRAFF2006/sorrel/pull/119)).
- Keep Convex proposal metadata behind privileged server functions ([#123](https://github.com/MGRAFF2006/sorrel/pull/123)).
- Detect changed files before reusing stat-cache blobs ([#127](https://github.com/MGRAFF2006/sorrel/pull/127)).
- Publish engine API docs from the Cargo workspace target ([#144](https://github.com/MGRAFF2006/sorrel/pull/144)).
- Make copied documentation commands omit shell prompts ([#145](https://github.com/MGRAFF2006/sorrel/pull/145)).
- Declare and verify Rust 1.92 as the minimum toolchain ([#154](https://github.com/MGRAFF2006/sorrel/pull/154)).
- Bound Hub request bodies and sync traversal with configurable limits ([#155](https://github.com/MGRAFF2006/sorrel/pull/155)).
- Make the hosted pilot recoverable and document its launch limits ([#165](https://github.com/MGRAFF2006/sorrel/pull/165)).
- Explain source-only daily-work tools and remaining launch gates ([#168](https://github.com/MGRAFF2006/sorrel/pull/168)).
- Record selected files and directories without committing unrelated edits ([#169](https://github.com/MGRAFF2006/sorrel/pull/169)).
- Publish proposal candidates only after independent approval and trusted tests ([#172](https://github.com/MGRAFF2006/sorrel/pull/172)).
- Sorrel login/logout/auth status with stored Hub tokens (managed CLI login 3/3) ([#189](https://github.com/MGRAFF2006/sorrel/pull/189)).
- Explain Sorrel's agent review loop in the README and refresh status docs ([#190](https://github.com/MGRAFF2006/sorrel/pull/190)).
- Reposition the landing page around the agent work loop and correct stale status claims ([#191](https://github.com/MGRAFF2006/sorrel/pull/191)).
- Note that source builds select lanes by name ([#215](https://github.com/MGRAFF2006/sorrel/pull/215)).
- Keep submitted lane proposals out of default pulls ([#219](https://github.com/MGRAFF2006/sorrel/pull/219)).
- Undo interrupted commands, remove and move linked workspaces, and record single hunks ([#223](https://github.com/MGRAFF2006/sorrel/pull/223)).
- Offer Sorrel to agents over MCP, with previews, integrity checks, tested snapshots and handoffs ([#224](https://github.com/MGRAFF2006/sorrel/pull/224)).
- Follow and cancel runs, and see proposals and their checks from the terminal ([#225](https://github.com/MGRAFF2006/sorrel/pull/225)).
- Stack lanes for review, and hand out and take back parts of a project as slices ([#227](https://github.com/MGRAFF2006/sorrel/pull/227)).

### Fixed

- Keep slice generation inside its project root ([#83](https://github.com/MGRAFF2006/sorrel/pull/83)).
- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).
- Fix docs for CLI login, starting the Hub without Docker, and lane review ([#209](https://github.com/MGRAFF2006/sorrel/pull/209)).
- Fix Hub integration of default submissions and keep executable modes on Windows ([#230](https://github.com/MGRAFF2006/sorrel/pull/230)).

## [0.1.0-alpha.2] - 2026-09-01

### Added

- Add automatic coordinated changelog preparation ([#73](https://github.com/MGRAFF2006/sorrel/pull/73)).
- Publish hostable Sorrel server releases ([#75](https://github.com/MGRAFF2006/sorrel/pull/75)).

### Changed

- Use current logo on public website ([#56](https://github.com/MGRAFF2006/sorrel/pull/56)).
- Improve mobile navigation accessibility ([#58](https://github.com/MGRAFF2006/sorrel/pull/58)).
- Report only implemented Hub capabilities ([#60](https://github.com/MGRAFF2006/sorrel/pull/60)).
- Forward Hub bearer tokens from the CLI ([#61](https://github.com/MGRAFF2006/sorrel/pull/61)).
- Overhaul public website design ([#62](https://github.com/MGRAFF2006/sorrel/pull/62)).
- Replace deprecated Rust YAML parser ([#65](https://github.com/MGRAFF2006/sorrel/pull/65)).
- Polish CLI installation and contribution workflow ([#71](https://github.com/MGRAFF2006/sorrel/pull/71)).
- Overhaul public documentation design ([#72](https://github.com/MGRAFF2006/sorrel/pull/72)).
- Establish review-first Sorrel Hub product interface ([#74](https://github.com/MGRAFF2006/sorrel/pull/74)).

### Removed

- Remove agent project mirroring workaround ([#70](https://github.com/MGRAFF2006/sorrel/pull/70)).

### Fixed

- Reject unsupported run log following ([#59](https://github.com/MGRAFF2006/sorrel/pull/59)).

## [0.1.0-alpha.1] - 2026-08-31

### Added

- Static public landing page and documentation hub.
- Published project status and getting-started guides for the coordinated Sorrel
  alpha.
- Developer, architecture, release, and AI-oriented contribution guides synced
  from the monorepo documentation sources.
- Direct links to the coordinated GitHub release and changelog as the public
  record of shipped progress.
- A dependency-free static-site gate for JavaScript syntax and local HTML asset
  and navigation links.

### Alpha documentation scope

- Documents the working local VCS, Git import/export/colocated sync, Hub
  push/pull, and writable Hub review and selected administration UI.
- Calls out that the Hub and Hub UI are development-only and have no production
  authentication.
- Distinguishes shipped alpha capabilities from later embedding, app, hosted
  compute, and richer collaboration work.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
