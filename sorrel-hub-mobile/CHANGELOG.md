# Changelog

All notable changes to `sorrel-hub-mobile` are documented here.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.4] - 2026-12-25

### Added

- Ship native iOS and Android Hub companion ([#80](https://github.com/MGRAFF2006/sorrel/pull/80)).

### Changed

- Align mobile dependencies with Expo SDK 57 patch requirements ([#110](https://github.com/MGRAFF2006/sorrel/pull/110)).
- Use patched shell-quote in the mobile toolchain ([#135](https://github.com/MGRAFF2006/sorrel/pull/135)).
- Show explicitly linked repositories in the mobile Hub ([#147](https://github.com/MGRAFF2006/sorrel/pull/147)).
- Align Expo SDK patches so mobile validation passes ([#164](https://github.com/MGRAFF2006/sorrel/pull/164)).
- Restore green CI: Rust 1.100 clippy lint and Expo SDK 57 patch drift ([#180](https://github.com/MGRAFF2006/sorrel/pull/180)).
- Report Expo SDK patch drift weekly instead of failing the required gate ([#184](https://github.com/MGRAFF2006/sorrel/pull/184)).
- Keep required CI independent of live services and test order ([#222](https://github.com/MGRAFF2006/sorrel/pull/222)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).
- Align Expo SDK 57 patch dependencies ([#178](https://github.com/MGRAFF2006/sorrel/pull/178)).

## [0.1.0-alpha.2] - 2026-09-01

- Reserved the package version alongside the coordinated Sorrel alpha.2. Mobile
  binaries were not included in that release.

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.4...HEAD
[0.1.0-alpha.4]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4
