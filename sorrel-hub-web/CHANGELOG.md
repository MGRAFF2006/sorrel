# Changelog

Notable changes to the Sorrel Hub web companion are documented here.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Added

- Ship desktop apps and Windows ARM64 releases ([#76](https://github.com/MGRAFF2006/sorrel/pull/76)).
- Add managed WorkOS browser sign-in for invite-only Hub access ([#163](https://github.com/MGRAFF2006/sorrel/pull/163)).

### Changed

- Serve Hub project and organization routes with dotted IDs ([#106](https://github.com/MGRAFF2006/sorrel/pull/106)).
- Resolve patched seroval in all Hub UI hosts ([#114](https://github.com/MGRAFF2006/sorrel/pull/114)).
- Use patched source-map parser in Hub build tooling ([#118](https://github.com/MGRAFF2006/sorrel/pull/118)).
- Require Core authorization for private Hub collaboration ([#119](https://github.com/MGRAFF2006/sorrel/pull/119)).
- Keep Convex proposal metadata behind privileged server functions ([#123](https://github.com/MGRAFF2006/sorrel/pull/123)).
- Cancel abandoned browser requests through the Hub proxy ([#131](https://github.com/MGRAFF2006/sorrel/pull/131)).
- Restrict browser development hosts by default ([#141](https://github.com/MGRAFF2006/sorrel/pull/141)).
- Bound Hub request bodies and sync traversal with configurable limits ([#155](https://github.com/MGRAFF2006/sorrel/pull/155)).
- Hub web static server listens on loopback by default ([#193](https://github.com/MGRAFF2006/sorrel/pull/193)).
- Report why Hub's Core bridge failed instead of a lease conflict ([#221](https://github.com/MGRAFF2006/sorrel/pull/221)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).

## [0.1.0-alpha.2] - 2026-09-01

### Added

- Publish hostable Sorrel server releases ([#75](https://github.com/MGRAFF2006/sorrel/pull/75)).

### Changed

- Share Hub web server implementation ([#63](https://github.com/MGRAFF2006/sorrel/pull/63)).
- Build Hub web from its declared UI package ([#69](https://github.com/MGRAFF2006/sorrel/pull/69)).
- Establish review-first Sorrel Hub product interface ([#74](https://github.com/MGRAFF2006/sorrel/pull/74)).

## [0.1.0-alpha.1] - 2026-08-31

### Added

- A thin Vite/Solid browser host for the shared `sorrel-hub-ui` package.
- Development and production static servers with `/api/*` proxying to Hub.
- Forwarding for development acting principals and bearer authorization.
- Locked multi-stage container builds from the monorepo root context.

### Alpha limitations

- This is a development-only companion to a compatible `sorrel-hub`; it has no
  complete login/SSO flow or production authentication.
- Product behavior belongs to `sorrel-hub-ui`; this package intentionally owns
  only browser mounting, build configuration, static serving, and API proxying.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
