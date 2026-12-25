# Changelog

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Changed

- Ignore property and identifier lookalikes in slice imports ([#146](https://github.com/MGRAFF2006/sorrel/pull/146)).
- Decode escaped module paths when generating slices ([#148](https://github.com/MGRAFF2006/sorrel/pull/148)).
- Stack lanes for review, and hand out and take back parts of a project as slices ([#227](https://github.com/MGRAFF2006/sorrel/pull/227)).

### Fixed

- Keep slice generation inside its project root ([#83](https://github.com/MGRAFF2006/sorrel/pull/83)).
- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).

## [0.1.0-alpha.2] - 2026-09-01

No package-specific changes.

## [0.1.0-alpha.1] - 2026-08-31

### Capabilities

- Generates deterministic TypeScript/JavaScript slice manifests from one or
  more entrypoints.
- Follows local static imports and records package metadata, included and
  excluded files, and unresolved imports.
- Exposes both a command-line interface and a JavaScript library API.

### Limitations

- This prototype does not extract files, create repositories, or inspect
  package registries.
- It does not yet project permissions or secret-schema references.
- Dynamic, external, unsupported, and outside-root imports are reported but not
  resolved.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
