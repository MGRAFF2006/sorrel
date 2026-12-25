# Changelog

Notable changes to the shared Sorrel Hub UI (`sorrel-hub-ui`) are documented here.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Added

- Ship desktop apps and Windows ARM64 releases ([#76](https://github.com/MGRAFF2006/sorrel/pull/76)).
- Ship native iOS and Android Hub companion ([#80](https://github.com/MGRAFF2006/sorrel/pull/80)).
- Add managed WorkOS browser sign-in for invite-only Hub access ([#163](https://github.com/MGRAFF2006/sorrel/pull/163)).

### Changed

- Rebuild Hub around repository-first collaboration ([#82](https://github.com/MGRAFF2006/sorrel/pull/82)).
- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Resolve patched seroval in all Hub UI hosts ([#114](https://github.com/MGRAFF2006/sorrel/pull/114)).
- Use patched source-map parser in Hub build tooling ([#118](https://github.com/MGRAFF2006/sorrel/pull/118)).
- Use patched undici in the Hub UI test toolchain ([#122](https://github.com/MGRAFF2006/sorrel/pull/122)).
- Keep Convex proposal metadata behind privileged server functions ([#123](https://github.com/MGRAFF2006/sorrel/pull/123)).
- Recover Hub polling after temporary outages ([#129](https://github.com/MGRAFF2006/sorrel/pull/129)).
- Expose Hub filter names and selection to assistive technology ([#137](https://github.com/MGRAFF2006/sorrel/pull/137)).
- Improve contrast for Hub metadata and status text ([#139](https://github.com/MGRAFF2006/sorrel/pull/139)).
- Switch Hub projects with a searchable keyboard picker ([#152](https://github.com/MGRAFF2006/sorrel/pull/152)).
- Bound Hub request bodies and sync traversal with configurable limits ([#155](https://github.com/MGRAFF2006/sorrel/pull/155)).
- Publish proposal candidates only after independent approval and trusted tests ([#172](https://github.com/MGRAFF2006/sorrel/pull/172)).
- Device login flow and /cli/activate approval page (managed CLI login 2/3) ([#188](https://github.com/MGRAFF2006/sorrel/pull/188)).
- Report why Hub's Core bridge failed instead of a lease conflict ([#221](https://github.com/MGRAFF2006/sorrel/pull/221)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).

## [0.1.0-alpha.2] - 2026-09-01

### Changed

- Test rendered Hub UI behavior ([#55](https://github.com/MGRAFF2006/sorrel/pull/55)).
- Report only implemented Hub capabilities ([#60](https://github.com/MGRAFF2006/sorrel/pull/60)).
- Establish review-first Sorrel Hub product interface ([#74](https://github.com/MGRAFF2006/sorrel/pull/74)).

### Removed

- Remove confirmed dead code ([#64](https://github.com/MGRAFF2006/sorrel/pull/64)).

## [0.1.0-alpha.1] - 2026-08-31

### Added

- Shared SolidJS + Vite product UI for Projects, Reviews, and Sync.
- Platform stubs (`web` / `desktop` / `mobile`) for future Tauri shells.
- Live open-proposals badge (Convex subscription with Hub poll fallback).
- Thin-host mount API: `mountHubApp(element, options)`.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
