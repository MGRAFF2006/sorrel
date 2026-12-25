# Changelog

Notable changes to Sorrel Hub are documented here.

## [Unreleased]

No changes yet.

## [0.1.0-alpha.3] - 2026-12-25

### Added

- Add managed WorkOS browser sign-in for invite-only Hub access ([#163](https://github.com/MGRAFF2006/sorrel/pull/163)).

### Changed

- Rebuild Hub around repository-first collaboration ([#82](https://github.com/MGRAFF2006/sorrel/pull/82)).
- Improve workspace onboarding, review inspection, and shared execution safety ([#85](https://github.com/MGRAFF2006/sorrel/pull/85)).
- Validate Hub snapshot closure before publishing refs ([#90](https://github.com/MGRAFF2006/sorrel/pull/90)).
- Validate Hub collaboration parent relationships ([#99](https://github.com/MGRAFF2006/sorrel/pull/99)).
- Refresh cached OIDC keys when signing keys rotate ([#100](https://github.com/MGRAFF2006/sorrel/pull/100)).
- Evaluate Hub permissions through the packaged Rust Core adapter ([#111](https://github.com/MGRAFF2006/sorrel/pull/111)).
- Require expiry and Hub audience for authentication tokens ([#116](https://github.com/MGRAFF2006/sorrel/pull/116)).
- Require Core authorization for private Hub collaboration ([#119](https://github.com/MGRAFF2006/sorrel/pull/119)).
- Keep Convex proposal metadata behind privileged server functions ([#123](https://github.com/MGRAFF2006/sorrel/pull/123)).
- Keep read-only Hub requests from creating phantom repositories ([#124](https://github.com/MGRAFF2006/sorrel/pull/124)).
- Validate typed Hub metadata before persisting it ([#125](https://github.com/MGRAFF2006/sorrel/pull/125)).
- Avoid repeated object traversal in Hub sync negotiation ([#126](https://github.com/MGRAFF2006/sorrel/pull/126)).
- Preserve workflow run lifecycle and completion times ([#128](https://github.com/MGRAFF2006/sorrel/pull/128)).
- Report the actual Hub storage and mirror capabilities ([#134](https://github.com/MGRAFF2006/sorrel/pull/134)).
- Preserve proposal mirror order within each Hub instance ([#136](https://github.com/MGRAFF2006/sorrel/pull/136)).
- Log sanitized diagnostics for unexpected Hub failures ([#151](https://github.com/MGRAFF2006/sorrel/pull/151)).
- Verify WorkOS AuthKit client recipients and signing keys ([#153](https://github.com/MGRAFF2006/sorrel/pull/153)).
- Bound Hub request bodies and sync traversal with configurable limits ([#155](https://github.com/MGRAFF2006/sorrel/pull/155)).
- Flush Hub storage before acknowledging persistent writes ([#160](https://github.com/MGRAFF2006/sorrel/pull/160)).
- Publish proposal candidates only after independent approval and trusted tests ([#172](https://github.com/MGRAFF2006/sorrel/pull/172)).
- Revocable CLI tokens with owner list/revoke (managed CLI login 1/3) ([#187](https://github.com/MGRAFF2006/sorrel/pull/187)).
- Device login flow and /cli/activate approval page (managed CLI login 2/3) ([#188](https://github.com/MGRAFF2006/sorrel/pull/188)).
- Hub explains how to build a missing Core binary instead of crashing with a stack trace ([#194](https://github.com/MGRAFF2006/sorrel/pull/194)).
- Report why Hub's Core bridge failed instead of a lease conflict ([#221](https://github.com/MGRAFF2006/sorrel/pull/221)).
- Stack lanes for review, and hand out and take back parts of a project as slices ([#227](https://github.com/MGRAFF2006/sorrel/pull/227)).

### Fixed

- Fix data loss, crashes, credential leaks, and incorrect results across Sorrel ([#84](https://github.com/MGRAFF2006/sorrel/pull/84)).
- Prevent approved proposal inputs from changing ([#91](https://github.com/MGRAFF2006/sorrel/pull/91)).
- Reject invalid organization and project slug types ([#102](https://github.com/MGRAFF2006/sorrel/pull/102)).
- Reject corrupt persisted Hub refs before reading or advancing ([#121](https://github.com/MGRAFF2006/sorrel/pull/121)).
- Reject persisted Hub metadata with mismatched record identity ([#133](https://github.com/MGRAFF2006/sorrel/pull/133)).
- Reject oversized Hub filesystem names with clear client errors ([#138](https://github.com/MGRAFF2006/sorrel/pull/138)).
- Fix Hub integration of default submissions and keep executable modes on Windows ([#230](https://github.com/MGRAFF2006/sorrel/pull/230)).

## [0.1.0-alpha.2] - 2026-09-01

### Added

- Publish hostable Sorrel server releases ([#75](https://github.com/MGRAFF2006/sorrel/pull/75)).

### Changed

- Report only implemented Hub capabilities ([#60](https://github.com/MGRAFF2006/sorrel/pull/60)).
- Forward Hub bearer tokens from the CLI ([#61](https://github.com/MGRAFF2006/sorrel/pull/61)).

### Removed

- Remove confirmed dead code ([#64](https://github.com/MGRAFF2006/sorrel/pull/64)).

## [0.1.0-alpha.1] - 2026-08-31

### Added

- Filesystem-backed sync objects, refs, and product metadata.
- Core-policy-conformant administration and sync authorization surfaces.
- Collaboration APIs for proposals, reviews, workflow runs, and lane submission.
- Capability and session discovery through `GET /capabilities` and
  `GET /session`.
- Development, WorkOS, and OIDC/JWKS AuthAdapter seams, with verified bearer
  token support for OIDC.
- Optional shared Convex schema and best-effort proposal metadata mirror for
  SaaS or self-hosted deployments.
- Development-only local bootstrap grants, available only when
  `SORREL_HUB_BOOTSTRAP_GRANTS=1`.

### Security defaults

- The standalone server binds to `127.0.0.1` by default.
- Non-loopback development auth and bootstrap-grant binds fail closed unless
  `SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1` is explicitly set.
- Local `user:local` bootstrap grants are disabled by default. When explicitly
  enabled, they grant object and ref writes across every local repository.

### Alpha limitations

- WorkOS sealed sessions and the product login UI are not complete; the Hub is
  not yet a production authentication boundary.
- Core remains the source of truth for grants, policy decisions, signatures,
  rotation thresholds, and audit events.
- List endpoints are not paginated.
- Object uploads verify BLAKE3 content ids but do not JSON-Schema-validate typed
  object bodies.
- There is no merge queue, hosted compute, or secret-value storage.

[0.1.0-alpha.1]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.1

[0.1.0-alpha.2]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2

[Unreleased]: https://github.com/MGRAFF2006/sorrel/compare/v0.1.0-alpha.3...HEAD
[0.1.0-alpha.3]: https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.3
