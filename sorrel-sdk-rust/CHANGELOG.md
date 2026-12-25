# Changelog

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Changed

- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Declare and verify Rust 1.92 as the minimum toolchain ([#154](https://github.com/MGRAFF2006/sorrel/pull/154)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).

## [0.1.0-alpha.2] - 2026-09-01

### Removed

- Remove unused Rust SDK dependencies ([#67](https://github.com/MGRAFF2006/sorrel/pull/67)).

## [0.1.0-alpha.1] - 2026-08-31

Initial experimental release.

### API

- Re-exports selected `sorrel-core` object-store and snapshot types.
- Provides `Workspace::init` for local object-store initialization.
- Provides `Workspace::snapshot_working_tree` for snapshots that exclude
  `.sorrel`.
- Exposes workspace root, repository ID, and object-store accessors.

### Limitations

- The API is unstable and may change before a stable release.
- Only local filesystem storage and basic snapshot creation are wrapped.
- Broader `sorrel-core` embedding, collaboration, runners, and remote
  operations are not covered.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
