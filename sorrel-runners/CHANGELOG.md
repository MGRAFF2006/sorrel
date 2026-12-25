# Changelog

All notable changes to `sorrel-runners` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

No changes yet.

## [0.1.0-alpha.4] - 2026-12-25

### Changed

- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Stop container workflows after a failed step ([#92](https://github.com/MGRAFF2006/sorrel/pull/92)).
- Declare and verify Rust 1.92 as the minimum toolchain ([#154](https://github.com/MGRAFF2006/sorrel/pull/154)).
- Redact inherited secret-like environment values from workflow logs ([#157](https://github.com/MGRAFF2006/sorrel/pull/157)).
- Keep Rust workspace checks compatible with stable Clippy ([#158](https://github.com/MGRAFF2006/sorrel/pull/158)).
- Follow and cancel runs, and see proposals and their checks from the terminal ([#225](https://github.com/MGRAFF2006/sorrel/pull/225)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).

## [0.1.0-alpha.2] - 2026-09-01

### Changed

- Replace deprecated Rust YAML parser ([#65](https://github.com/MGRAFF2006/sorrel/pull/65)).

## [0.1.0-alpha.1] - 2026-08-31

Initial alpha release.

### Added

- Portable `JobBundle`, job, runner-capability, policy, and result models.
- Experimental local-process and local Docker/Podman execution for development
  and testing.
- Version 1 `sorrel.workflow.yml` parsing with deterministic dependency order.
- Core-shaped permission evaluation before process or container execution.
- JSON Lines execution logs and output redaction metadata.

### Limitations

- Local and container execution are experimental, development-only interfaces.
- Secret injection is unsupported; secret references remain unresolved.
- Hosted compute, Kubernetes, SSH execution, production authentication, and
  external secret providers are not included.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.4...HEAD
[0.1.0-alpha.4]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4
