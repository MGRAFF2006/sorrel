<!-- Generated from docs/GETTING_STARTED.md by npm run sync:docs. Do not edit. -->

# Getting started

Last updated: 2026-12-25

How to install Sorrel, record a first local change, host a release server, build
from source, and start the development Hub stack.

Pick a path:

- **Try the CLI in a minute:** [install the CLI](#install-the-cli), then
  [record your first change](#record-your-first-change).
- **Review lanes in a local Hub:** [host a release server](#host-a-release-server)
  with Docker, then [sync from the CLI](#sync-the-cli-with-a-hub).
- **Work on Sorrel or use unreleased changes:**
  [build from source](#build-from-source-or-run-the-development-hub).
- **Operate the invite-only hosted pilot:** [hosted pilot from current source](#hosted-pilot-from-current-source).

The published `v0.1.0-alpha.4` is a developer preview. Use disposable checkouts.

## Install the CLI

The [`v0.1.0-alpha.4` release](https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4)
provides binaries for Linux, macOS and Windows on x64 and ARM64. Only the Linux
x64 build was run; the macOS, Windows and Linux ARM64 builds are untested.

```sh
# Linux and macOS
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.4/sorrel-cli-installer.sh | sh
```

```powershell
# Windows PowerShell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.4/sorrel-cli-installer.ps1 | iex"
```

The installers select the correct archive, verify its SHA-256 checksum, install
`sorrel` in the Cargo-style user binary directory, and explain any required
`PATH` update. They do not install Rust. For environments that disallow piping
a downloaded script into a shell, download the platform archive and adjacent
`.sha256` file from the release, verify it with the platform SHA-256 tool, and
extract `sorrel` into a directory on `PATH`.

Confirm the installation:

```sh
sorrel --version
sorrel --help
```

## Install the desktop companion

The release contains unsigned desktop installers for Windows, macOS, and Linux
on x64 and ARM64. None of them was run before the release.

The current desktop app is a native companion for a Hub running on
`http://127.0.0.1:3000`; it does not replace the local `sorrel` CLI. Start a Hub
[with Docker](#host-a-release-server) or
[from source](#build-from-source-or-run-the-development-hub) before launching the
app.

Installer signing/notarization is not yet configured for this developer
preview, so operating systems may show their standard unverified-publisher
warning. Verify release checksums before installation.

## Host a release server

Releases produced by the current pipeline publish two OCI images for Linux
amd64 and arm64:

- `ghcr.io/mgraff2006/sorrel-hub:<VERSION>` — persistent Hub API and sync
  server.
- `ghcr.io/mgraff2006/sorrel-hub-web:<VERSION>` — browser UI host and `/api`
  proxy.

Releases from `v0.1.0-alpha.2` onward include `sorrel-server.compose.yml`,
immutable image digests in `sorrel-server-images.txt`, and
`sorrel-server-assets.sha256` (`v0.1.0-alpha.1` has none). Images run as an unprivileged user, include
health checks, and carry build provenance and an SBOM. Replace `<TAG>` with the
release tag and `<VERSION>` with the same value without the leading `v`:

```sh
curl --proto '=https' --tlsv1.2 -fLO \
  https://github.com/MGRAFF2006/sorrel/releases/download/<TAG>/sorrel-server.compose.yml &&
curl --proto '=https' --tlsv1.2 -fLO \
  https://github.com/MGRAFF2006/sorrel/releases/download/<TAG>/sorrel-server-images.txt &&
curl --proto '=https' --tlsv1.2 -fLO \
  https://github.com/MGRAFF2006/sorrel/releases/download/<TAG>/sorrel-server-assets.sha256 &&
sha256sum --check sorrel-server-assets.sha256 &&
SORREL_VERSION=<VERSION> \
SORREL_BIND_ADDRESS=127.0.0.1 \
SORREL_HUB_PORT=3000 \
SORREL_HUB_WEB_PORT=5180 \
SORREL_HUB_AUTH=dev \
SORREL_HUB_LOCAL_DEMO=1 \
SORREL_HUB_BOOTSTRAP_GRANTS=1 \
SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1 \
docker compose -p sorrel-demo-hub -f sorrel-server.compose.yml up -d --wait
```

When you are done, stop it from the same directory:

```sh
SORREL_VERSION=<VERSION> \
docker compose -p sorrel-demo-hub -f sorrel-server.compose.yml down
```

This development-auth example binds to `127.0.0.1` and pins the API and web
ports to 3000 and 5180, so inherited `SORREL_BIND_ADDRESS` or port values cannot
expose it or move it away from the address used in
[Sync the CLI with a Hub](#sync-the-cli-with-a-hub). Continue only after both
containers report healthy; if a port is taken, startup fails, so stop rather
than pushing to whatever is listening. The separate project name
`sorrel-demo-hub` keeps it from reconfiguring or stopping another Sorrel stack
on the same machine. `SORREL_HUB_LOCAL_DEMO=1` is needed from
`v0.1.0-alpha.4` on; the `v0.1.0-alpha.2` file does
not pass it through and works without it. The stack persists Hub state in the `hub-data` volume and explicitly
provisions broad local demo grants. Use these flags only for an isolated demo.
Without demo mode, private API reads and writes require a verified session and
matching operator-configured native Core grants. See the
[Hub capability matrix](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-hub/README.md#private-route-capabilities).

For bearer-authenticated API hosting, set `SORREL_HUB_AUTH=oidc` with
`SORREL_OIDC_ISSUER` and `SORREL_OIDC_AUDIENCE`, or configure the documented
WorkOS variables. Configure `SORREL_HUB_TRUSTED_GRANTS_FILE` and optionally
`SORREL_HUB_TRUSTED_POLICIES_FILE` with native Core records; in Compose these
paths refer to files mounted inside the API container. Use a read-only Compose
override mount for operator configuration. Put a TLS reverse proxy in front and set
`SORREL_BIND_ADDRESS` only after the network boundary is in place. Browser
sign-in needs the [hosted pilot setup](#hosted-pilot-from-current-source). No
alpha Hub should be treated as a production security boundary.

Pinning the `image@sha256:...` references from `sorrel-server-images.txt`
instead of version tags makes a deployment byte-for-byte immutable. Back up the
`hub-data` volume before changing versions because general Hub data migrations
are not available yet.

## Record your first change

Lane commands take a lane id or a name that matches exactly one lane; an
ambiguous name lists the matching ids. A selector that matches an existing lane id, such as `lane_main`, always selects
that lane, so a lane whose name equals another lane's id must be selected by its
own id. The block is one `&&` chain: if any step fails (for
example because `/tmp/sorrel-demo` already exists), nothing after it runs, so
nothing is written or recorded in the wrong place. If the block stops, fix the
cause and start again from the top rather than running the remaining lines by
hand.

```sh
mkdir /tmp/sorrel-demo && cd /tmp/sorrel-demo &&
sorrel init &&
echo hello > a.txt &&
sorrel status &&
sorrel change create -m "add a.txt" &&
sorrel log &&

# Lanes + merge
sorrel lane create --name feature &&
sorrel lane list &&
sorrel lane switch feature &&
echo feature > b.txt &&
sorrel change create -m "add b" &&
sorrel lane switch lane_main &&
sorrel merge feature
```

Longer walkthrough: [`sorrel-cli/DEMO.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/DEMO.md).  
Sync (push/pull) against Hub: [`sorrel-cli/SYNC.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/SYNC.md).  
Git import/export/sync: [`sorrel-cli/GIT.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/GIT.md).

## Import an existing Git repo

```sh
cd /path/to/git-checkout
sorrel git import
# optional: --ref main --limit 20 --json
sorrel log
sorrel status
```

Creates `.sorrel/` if needed, imports commits reachable from `HEAD` as Sorrel
snapshots/changes, writes `.sorrel/git-map.json`, and restores the working tree
to the tip. A first colocated import is rejected when its files differ
from the selected committed tree unless `--force` explicitly permits discarding
those edits. Selected history containing `.env` provider paths, or provider
files configured in the current checkout, is rejected before copying
blobs. This does not detect arbitrary credentials committed under other names;
audit history before uploading. Symlinks and submodules are unsupported.
Use `sorrel git export` for one-way export or `sorrel git sync` to
incrementally keep colocated Git and Sorrel histories aligned. Divergence is
parked on a normal `git/<branch>` lane for explicit merge resolution.

## Secrets, environments, and run logs

Secret values never enter Sorrel objects. The CLI discovers `SecretRef`
declarations, uses upstream SecretSpec providers after Core grant checks, and
redacts persisted workflow output:

```sh
sorrel secret list               # handles only, never values
sorrel secret sync               # generate/refresh secretspec.toml
sorrel secret check --provider dotenv:.env
sorrel env info                  # devenv when available, local fallback otherwise
sorrel workflow run test
sorrel run list
sorrel run show <run-id>
sorrel run logs <run-id>         # --follow while it runs
sorrel run cancel <run-id>
```

Resolution, `secret set`, and injection require scoped `secret.read` and/or
`secret.inject` grants. Prefer stdin over `--value` in real scripts, keep
provider files ignored, and set `SECRETSPEC_REASON` when you need an audit
reason more specific than Sorrel's operation default. See
[`sorrel-cli/README.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md) for the complete grant and
workflow examples. Full devenv task mapping, log streaming to Hub, and a hosted
secret backend are not part of this alpha.

## Build from source or run the development Hub

Source builds and the development Hub require Git, Rust 1.92+ with
`clippy` and `rustfmt`, and Node.js 22.11+. The Hub UI test suite uses jsdom,
which needs Node.js 22.x from 22.22.2, 24.x from 24.15.0, or 26 and later;
use one of those to run `npm run check` or `npm run test:modules`. Docker or
Podman is optional for the container preview.

```sh
git clone https://github.com/MGRAFF2006/sorrel.git
cd sorrel
rustup toolchain install stable --profile minimal -c clippy -c rustfmt
npm run setup
cargo build --release -p sorrel-cli
./target/release/sorrel --version
```

Sorrel is a single monorepo. No submodules or private dependency tokens are
required.

The CLI includes `operation log`, named checkpoint
creation/listing/restoration, and `undo`.
Checkpoints reference recorded snapshots. Creation and recovery require a clean
working tree with no pending merge; they do not save unfinished or ignored work.
Follow the
[local recovery guide](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#local-operations-checkpoints-and-undo).

It also supports literal file/subtree recording, for example
`sorrel change create -m "Parser fix" --path src/parser.rs --path tests/parser`.
Without `--path` or `--hunk` the whole visible workspace is recorded. Unselected edits remain
untouched and dirty for a later change; ignore and secret protections still
apply. `--hunk <id>` records a single change within a file, by the id that
`sorrel diff` shows.
See [selector rules](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#workspace-file-selection).

To give a lane its own working directory, opt the repository in once with
`sorrel workspace enable --apply` (preflight plus metadata backup), then run
`sorrel workspace add <lane-id> ../<dir>`. See
[isolated lane directories](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#isolated-lane-directories).

## Hub API + Hub UI

To try Hub locally, use the
[one-command local dashboard](#one-command-local-dashboard-recommended-for-testing)
or [Docker Compose](#with-docker-compose-from-repo-root). The hosted pilot section
below is for operators deploying an invite-only Hub.

### Hosted pilot from current source

Use one API instance with a persistent volume for the first invite-only pilot.
Docker Compose **2.24.4 or newer** is required for both direct hosted TLS and
Cloudflare Tunnel source deployments; their overlays use `!override`.

The pilot runs containers built from source, because the hosted Compose overlay
builds them. It is not verified with real teams yet.

People sign in with [personal links](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-hub/README.md#sign-in-by-invitation)
that you create on the server (`SORREL_HUB_AUTH=invite`), or through WorkOS
(`SORREL_HUB_AUTH=workos`). For WorkOS, register an AuthKit application with exact
callback `https://YOUR-HUB-HOST/api/auth/callback` and sign-out URI
`https://YOUR-HUB-HOST/`, and configure its login methods. Point
the chosen hostname at the deployment host; Caddy requires ports 80/443 to serve
HTTPS and obtain certificates. Keep the API/web ports on loopback.

```sh
cp deploy/.env.example deploy/.env
chmod 600 deploy/.env
mkdir -p deploy/config
```

Edit the ignored `.env` with the hostname, matching HTTPS origin and sign-in mode;
for WorkOS also its API key/client id and a random cookie password of at least 32
characters. Keep
credentials in Bitwarden and this private file, never in tracked examples or
issue text. Prepare the source-built images:

```sh
dc() {
  docker compose --env-file deploy/.env \
    -f deploy/sorrel-server.compose.yml -f deploy/sorrel-hosted.compose.yml "$@"
}
dc config --quiet
dc build
```

For an existing Cloudflare Tunnel, add `deploy/sorrel-tunnel.compose.yml` as the
last Compose file in `dc`. The same Compose 2.24.4+ prerequisite applies.
Set `SORREL_TUNNEL_NETWORK` to the tunnel container's existing Docker network
and `SORREL_HUB_DATA_PATH` to a persistent host directory. The overlay disables
Caddy unless the `direct-tls` profile is explicitly selected, attaches only the
web host to the tunnel network and bounds container logs. Add an ingress rule
for the chosen hostname with service `http://sorrel-hub-web:5180`, before the
tunnel's final catch-all. Create its DNS route only after local validation.
Keep Cloudflare caching disabled for `/api/*`, including authentication routes.
See [Cloudflare ingress configuration](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/local-management/configuration-file/)
and [DNS routing](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/routing-to-tunnel/dns/).

The selected operator pilot is `sorrel.humunkulud.com` on `homelab-services`,
using its existing tunnel. Put data under the services SSD's appdata root,
include it and private configuration in consistent backups, and verify a
restore before invitations. Keep the public HTTPS origin for cookies
and links even though the tunnel-to-web connection uses HTTP.

Add the first person and keep the printed link for them (skip this with WorkOS):

```sh
people() {
  dc run --rm --no-deps --user root -v "$PWD/deploy/config:/operator-config" hub \
    node scripts/people.mjs "$@" --people-file /operator-config/people.json
}
people create "First Person"
```

With Hub stopped, give the person access to a concrete workspace.
Use the printed `person_…` id, or the WorkOS `user_…` id, not an email address. Omit
`--write` to preview the records first. Repeat for another subject to share the same workspace;
choose different organization/project/repository ids for another team.

```sh
dc run --rm --no-deps --user root \
  -v "$PWD/deploy/config:/operator-config" hub sh -c '
    node scripts/provision-pilot.mjs --subject person_REPLACE \
      --organization org_pilot --project proj_pilot --repository repo_pilot \
      --name "Pilot project" --metadata-dir /app/data/metadata \
      --grants-file /operator-config/grants.json --write &&
    chown -R node:node /app/data /operator-config
  '
dc up -d
```

Provisioning is an operator action. It writes ordinary Core grants for exact
scopes and supplies no policy-administration privilege. `--role` gives less than
the default `member`, see [the steps for a second team](#add-a-second-team-and-a-test-reporter). WorkOS organization
membership does not grant Sorrel access automatically. Hub mounts operator
configuration read-only; restart it after later provisioning changes.

After signing in, the browser shows the projects shared through Core grants. Cookies
are HttpOnly, Secure, host-only and SameSite=Lax. With WorkOS, login uses browser-bound
state and PKCE, and AuthKit seals/verifies sessions and refreshes expired access tokens.
Cookie-authenticated writes require the configured origin. Signing out clears
the local cookie even when the identity provider is unavailable; in that case
the UI distinguishes local sign-out from incomplete identity-provider sign-out.

Invited users sign the CLI in themselves: `sorrel login https://<hub>/api` prints
a code and an activation link; approving it in the signed-in browser stores a
revocable Hub token (30 days by default) for that Hub only (see
[`sorrel-cli/SYNC.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/SYNC.md#sign-in-to-a-hosted-hub)). Signing
in grants no access by itself; Core grants still decide. Users review and
revoke their CLI tokens on their Hub profile. `SORREL_HUB_TOKEN` still overrides
stored logins, for example for automation with an AuthKit access token. Never
paste credentials into chat or command arguments. The web host's `/api` URL is
also the CLI remote URL. Pending CLI login codes, like pending browser logins,
belong to one API instance and expire after ten minutes.

The overlay builds local `sorrel-hub:pilot` and `sorrel-hub-web:pilot` images from
the checkout. Record its Git revision with deployment/backups. Pending login
transactions belong to one API instance; restarting it requires a new login
attempt. General migrations, quotas and multi-instance coordination are pending.
Hub “Mark as merged” records a human confirmation; it does not merge files.

Complete the live identity, two-team isolation, CLI upload, restart and
backup/restore checks in [RELEASE.md](RELEASE.md) before external invitations.

`deploy/backup-pilot.sh` pauses Hub writes, backs up data and the deployment
checkout (including private configuration) to an existing encrypted Restic
repository, then resumes the containers even after a failed backup. It discovers
the running Hub's `/app/data` mount, covering both the direct-TLS named volume
and the tunnel bind mount. Run it on the Docker host with access to that local
directory. Set `RESTIC_REPOSITORY` and `RESTIC_PASSWORD_FILE`; for the tunnel
overlay also set `SORREL_PILOT_TUNNEL=1`. If `SORREL_HUB_DATA_PATH` is supplied,
it must resolve to the actual mount or backup fails before stopping services.
A shared `SORREL_BACKUP_LOCK`
coordinates with other backups. It refuses to start an intentionally stopped
Hub. Backups retain all pilot snapshots; choose retention after measuring growth.

The optional `deploy/sorrel-backup.service` and `.timer` run at 00:30
Europe/Berlin. Install them through the host's normal systemd configuration;
`/etc/sorrel/pilot-backup.env` supplies the variables above and `SORREL_CHECKOUT`.
Keep it private and store the repository password in the existing password file.
Restore a tagged snapshot into a separate private directory with Restic's
`--verify` option, compare metadata, grants and configuration, and start an
isolated instance against the restored data before trusting recovery. Do not
restore over a live workspace. Off-host backups remain a separate launch check.
Do not run `down --volumes` on data you intend to retain.

#### Add a second team and a test reporter

This is how an operator prepares two-team isolation and the review → checks →
integration path of a pilot. Run it on the Docker host in the deployment checkout,
with the `dc` function from above. `person_A` works in the existing project and `person_B`
is the second identity. Create it with `people create`; `people list` shows the ids. Use the
`person_…` id also for someone who kept a WorkOS identity: their grants go to that identity.
With WorkOS the ids are in its dashboard. Keep them out of issues
and screenshots. The roles need a Hub built from source that has `--role`; after updating
the checkout, run the backup of step 1 before `dc build` and `dc up -d --wait hub hub-web`.

1. Back up. This pauses the Hub and starts it again:

   ```sh
   deploy/backup-pilot.sh
   restic snapshots --tag sorrel-pilot --latest 1
   ```

2. Stop the Hub and keep the grants as they were:

   ```sh
   dc stop hub-web hub
   cp -p deploy/config/grants.json deploy/config/grants.json.before
   cp -p deploy/.env deploy/.env.before
   ```

3. Preview the second team, which shares nothing with the first. `pilot` prints the
   records and writes only with `--write`:

   ```sh
   pilot() {
     dc run --rm --no-deps --user root -v "$PWD/deploy/config:/operator-config" hub sh -c '
       node scripts/provision-pilot.mjs --metadata-dir /app/data/metadata \
         --grants-file /operator-config/grants.json "$@"; result=$?
       chown -R node:node /app/data /operator-config; exit $result' sh "$@"
   }
   pilot --subject person_B --organization org_second --project proj_second --repository repo_second
   ```

   Check that every resource is one of the three new ids and the principal is the one that
   `people list` shows for `person_B`.
   Then run the last line again with `--write`.

4. Start the Hub with `dc up -d --wait hub hub-web` and test the isolation of the teams
   before `person_B` gets anything in the first project.

5. For reviews and checks, stop the Hub again and add three roles, each first without
   and then with `--write`. Use the ids of the existing workspace:

   ```sh
   pilot --role integrator --subject person_A --organization org_pilot --project proj_pilot --repository repo_pilot
   pilot --role reviewer --subject person_B --organization org_pilot --project proj_pilot --repository repo_pilot
   pilot --role reporter --subject person_B --organization org_pilot --project proj_pilot --repository repo_pilot
   ```

   A reviewer approves but cannot push. A reporter sends test results and an integrator
   integrates; neither can approve because of that role. Name the reporter in `deploy/.env`,
   next to the entries of other repositories if there are any:

   ```sh
   SORREL_HUB_REQUIRED_CHECKS_JSON='{"repo_pilot":{"version":1,"checks":[{"id":"tests","reporter":{"type":"user","id":"invite:person_B"}}]}}'
   ```

   The reporter is the `principalId` that `people list` shows. Start the Hub again. Reports need a browser session: CLI tokens cannot send them, approve
   or integrate.

To undo it, stop the Hub, move `grants.json.before` and `.env.before` back and start it.
Access ends with the grants. The empty second project stays in the metadata, where nobody
can see it. Restore the backup only if data was damaged. Two logins of one person test the
rules, but they are no independent review.

#### Move a Hub from WorkOS to invitations

People keep their grants, their proposals and their history, because `--as` keeps the
WorkOS identity as their name inside Sorrel. Nobody has to sign in to WorkOS for it, and
nothing is deleted there. Everyone has to sign in again, in the browser and with
`sorrel login`. Run it on the Docker host in the deployment checkout, with `dc` and
`people` from above.

1. Back up, update the checkout and build. This does not change the sign-in yet:

   ```sh
   deploy/backup-pilot.sh
   git log -1 --format=%H > deploy/config/revision.before
   git fetch origin && git merge --ff-only origin/main
   dc build
   ```

2. Add the people. The first keeps the WorkOS identity that is already in
   `deploy/config/grants.json`, for example `workos:user_A`. Nothing changes for them yet:

   ```sh
   grep -o 'workos:user_[A-Za-z0-9]*' deploy/config/grants.json | sort -u
   people create "First Person" --as workos:user_A
   ```

3. Switch. Set `SORREL_HUB_AUTH=invite` in `deploy/.env`. Leave the `WORKOS_` values for the way back. Then:

   ```sh
   dc config --quiet && dc up -d --wait hub hub-web
   dc logs --since 5m hub | grep 'auth=invite'
   ```

4. Check: `/api/capabilities` reports the mode `invite`; `/api/projects` returns 401
   without a session; the link signs in after the button and is refused the second time;
   the existing project is there; `sorrel login https://YOUR-HUB-HOST/api` and
   `sorrel auth status` work; the session survives `dc restart hub`.

To go back, set `SORREL_HUB_AUTH=workos` in `deploy/.env` and run `dc up -d --wait hub hub-web`. WorkOS
sign-in works as before, because the switch changed neither data nor grants. Browsers and
terminals that were used in the meantime have to sign in again. If the new version itself is the problem, also check out
the commit in `deploy/config/revision.before` and run `dc build` first; that version also
accepts CLI logins made in the meantime until they expire or are revoked on the profile
page. People created without `--as` cannot sign in with WorkOS.

### One-command local dashboard (recommended for testing)

From the repo root:

```sh
npm run dev
# or: node scripts/dev-dashboard.mjs
```

This builds the CLI and Hub UI, seeds `.dev/workspace`, starts Hub (:3000) + Hub UI
(:5180) with bootstrap grants and FS persistence under `.dev/hub-data`, then
opens a status dashboard at http://127.0.0.1:5200 with health checks and
copy-paste commands. Stop with Ctrl+C.

Flags: `--skip-build` (reuse existing builds), `--no-open`, `--no-seed`,
`--port 5200`.

### With Docker Compose (from repo root)

```sh
docker compose up --build
```

If a preview port is occupied, override it with `SORREL_HUB_PORT`,
`SORREL_HUB_WEB_PORT`, or `SORREL_WEB_PORT` before running Compose.

| Service | URL |
| --- | --- |
| Hub API | http://localhost:3000 |
| Hub UI | http://localhost:5180 |
| Landing (local preview only) | http://localhost:4173 |

Production landing is already on **Cloudflare Pages** from `sorrel-web`. The
compose `web` service is an optional local mirror; it does not replace Cloudflare.

### Without Docker

Run `npm run setup` from the repo root once first. Besides installing
dependencies, it builds the `sorrel-core-policy` and `sorrel-core-integration`
helpers into `target/debug` (or `$CARGO_TARGET_DIR/debug`). The Hub cannot start
on its filesystem store without `sorrel-core-integration`, and private requests
fail without `sorrel-core-policy`. Set `SORREL_HUB_CORE_INTEGRATION_BIN` and
`SORREL_HUB_CORE_POLICY_BIN` to use binaries built elsewhere.

```sh
# terminal 1 — API (explicit insecure local bootstrap for the demo)
cd sorrel-hub
SORREL_HUB_LOCAL_DEMO=1 SORREL_HUB_BOOTSTRAP_GRANTS=1 npm start  # http://127.0.0.1:3000

# terminal 2 — UI (proxies /api → Hub)
cd sorrel-hub-web
npm run dev        # http://127.0.0.1:5180
# or: npm run build && npm start
```

Useful Hub env vars:

- `SORREL_HUB_DATA_DIR` — sync store (default `./data/sync`)
- `SORREL_HUB_METADATA_DIR` — product metadata (default `./data/metadata`)
- `HOST` — listen address (default `127.0.0.1`; use `0.0.0.0` only in an
  isolated container/network)
- `SORREL_HUB_LOCAL_DEMO=1` — explicitly enable anonymous local/acting-header
  identities in development mode; Core grants are still required
- `SORREL_HUB_BOOTSTRAP_GRANTS=1` — explicitly enable broad local demo grants
  (disabled by default)
- `SORREL_HUB_AUTH` — `dev` (default), `invite`, `workos`, or `oidc`. `invite` and
  `workos` add browser sign-in for an invite-only Hub; `oidc` verifies
  bearer tokens only
- `SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1` — permit dev auth/bootstrap grants on
  a non-loopback bind for an isolated demo only
- `HUB_API_URL` — hub-web upstream for `/api`. `npm run dev` (Vite) defaults
  to `http://127.0.0.1:3000`; `npm start` (the static server) defaults to
  `http://localhost:3000`. Set it explicitly if `localhost` does not resolve to
  the address the Hub listens on.

### Optional Convex metadata profile

The filesystem store remains authoritative for VCS objects. To exercise the
optional Convex metadata mirror, configure the documented Convex environment
variables and layer the profile over the normal stack:

```sh
docker compose --profile convex -f docker-compose.yml -f docker-compose.convex.yml up --build
```

`CONVEX_URL` is the Hub's internal endpoint. Configure a server-only
`CONVEX_SELF_HOSTED_ADMIN_KEY` and deploy the internal functions as described in
[`sorrel-hub/convex/README.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-hub/convex/README.md). Without the key,
the mirror stays disabled. Product clients and counters use the authenticated
Hub API; no browser Convex URL is required. This profile is an integration
spike, not a production deployment recipe.

## Sync the CLI with a Hub

With a demo Hub listening on port 3000 (the
[local dashboard](#one-command-local-dashboard-recommended-for-testing),
[Docker Compose](#with-docker-compose-from-repo-root),
[Without Docker](#without-docker) or a [release server](#host-a-release-server)):

```sh
cd /tmp/sorrel-demo   # an initialized workspace
sorrel remote add origin http://127.0.0.1:3000
sorrel push origin

# elsewhere
mkdir /tmp/sorrel-pull && cd /tmp/sorrel-pull
sorrel init
sorrel remote add origin http://127.0.0.1:3000 --repo-id <repoId-from-source>
sorrel pull origin   # downloads objects and restores the working tree
```

### Submit a lane for review

`lane submit` uploads the active lane and the target lane's tip for comparison,
and opens a review proposal. It leaves remote refs unchanged, so other checkouts
still pull the last published snapshot by default.
Without `--project-id` it creates or reuses a Hub project named after the
repository id.

```sh
cd /tmp/sorrel-demo &&
sorrel lane create --name agent/tests &&
sorrel lane switch agent/tests &&
echo "test plan" > tests.txt &&
sorrel change create -m "Agent: add test plan" &&
sorrel lane submit --title "Add test plan" &&
sorrel lane switch lane_main
```

Open the Hub UI at [http://127.0.0.1:5180](http://127.0.0.1:5180), choose
that project under **Projects**, and open the proposal from its **Work** board to
compare the recorded before and after snapshots.

The CLI shows the same from the terminal. `sorrel proposal list` lists what
is still open; `sorrel proposal show <id>` adds review comments, required checks,
what blocks integration and whether the lane has changed since.

Work that needs a lane still in review can build on it: `sorrel lane create
--stacked --name <name>` and `sorrel stack submit` review each lane against the one below. See
[the CLI guide](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-cli/README.md#work-that-builds-on-other-work).

After review, run `sorrel merge agent/tests && sorrel push origin` on `lane_main`
to integrate locally and publish the result for other checkouts to pull.
A filesystem Hub with [required checks](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-hub/README.md#consequential-proposal-integration)
can do that instead: it integrates the submitted snapshot into the ref that
`sorrel push` publishes, and `sorrel pull origin` gets the result.
Hub's “Mark as merged” only records the decision.

### Hosted Hubs and authentication

The Hub verifies OIDC bearer tokens, or signs people in with an invitation link or WorkOS
in the browser and with a device code in the CLI on an operator-provisioned Hub. That
hosted setup is not verified with real teams yet; do not expose a Hub to an
untrusted network. See [`SECURITY.md`](https://github.com/MGRAFF2006/sorrel/blob/main/SECURITY.md).

For such a Hub, run `sorrel login <hub-url>` first;
`sorrel auth status` shows where you are signed in, and `sorrel logout` removes
the stored token and asks the Hub to revoke it. If the Hub is unreachable
or refuses the token, logout still removes the local copy and reports `revoked: false`; if your
Hub profile page still offers to revoke the token, do it there. For a bearer token from another
provider, set `SORREL_HUB_TOKEN`.

## Run the mobile Hub companion

The source app targets iPhone, iPad, Android phones, and Android tablets:

```sh
cd sorrel-hub-mobile
npm ci
npm start         # scan with Expo Go on a physical device
npm run ios       # macOS + Xcode simulator/device
npm run android   # Android emulator/device
```

Enter a Hub origin the device can reach, without `/api`. Remote deployments
should use HTTPS. Plain HTTP is reserved for a trusted development network and
requires the Hub's explicit non-loopback development-auth opt-in. Optional OIDC
bearer credentials are stored in iOS Keychain or Android Keystore and are never
prefilled. See [`sorrel-hub-mobile/README.md`](https://github.com/MGRAFF2006/sorrel/blob/main/sorrel-hub-mobile/README.md)
for navigation, tablet, and EAS build details.

## Validate modules

From the repo root, run the full-stack E2E (real Hub + CLI + vault + slices +
hub-web + SDKs + agents — **no mocks**):

```sh
npm run check:quick   # release metadata, conformance, docs and links
npm run test:module -- sorrel-hub  # focused package suite
npm test              # tests/e2e/happy-path.mjs
npm run test:modules  # each package's own suite
npm run check         # complete repository gate
```

Rust (`sorrel-core`, `sorrel-cli`, `sorrel-runners`, `sorrel-sdk-rust`):

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Node (`sorrel-protocol`, `sorrel-hub`, `sorrel-hub-ui`, `sorrel-hub-web`,
`sorrel-hub-mobile`, `sorrel-vault`, `sorrel-slices`, `sorrel-sdk-js`, `sorrel-agents`). Run each
package's complete local gate:

```sh
npm test
npm run check
```

## Landing site

- **Production:** Cloudflare Pages → publish `sorrel-web` root (no build).
- **Local preview:** `cd sorrel-web && python3 -m http.server 4173`
- **Docs on the site:** [/docs/](/docs/) (markdown under `sorrel-web/docs/`)

## More reading

- [STATUS.md](STATUS.md) — working vs missing
- [ARCHITECTURE.md](ARCHITECTURE.md) — package boundaries and data flow
- [DEVELOPMENT.md](DEVELOPMENT.md) — contributor and AI-agent workflow
- [RELEASE.md](RELEASE.md) — changelogs, tags, and publication
- [ROADMAP.md](https://github.com/MGRAFF2006/sorrel/blob/main/ROADMAP.md) — sequenced plan
- [CHANGELOG.md](https://github.com/MGRAFF2006/sorrel/blob/main/CHANGELOG.md) — shipped progress
- [AGENT_NATIVE_VERSION_CONTROL_REPORT.md](https://github.com/MGRAFF2006/sorrel/blob/main/AGENT_NATIVE_VERSION_CONTROL_REPORT.md) — design background
