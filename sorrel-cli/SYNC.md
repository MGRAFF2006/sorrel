# Sorrel CLI — Sync with sorrel-hub

This document covers pushing and pulling Sorrel snapshots over the HTTP sync
transport against [`sorrel-hub`](../sorrel-hub/).
For the local-only persistent workflow, see [`DEMO.md`](DEMO.md).

In current source, `sorrel lane submit` uploads the recorded source and target
snapshots, including diverged target history, for Hub review. It leaves all
remote refs unchanged. A second checkout pulling `origin/HEAD` still gets the
last published snapshot. If nobody has pushed yet, there is no default ref to
pull. With `--no-push`, both snapshots must already be available remotely for
comparison. In JSON, `pushed` indicates whether the upload step ran.

The published `v0.1.0-alpha.2` CLI advances remote `HEAD` to the proposed tip
before opening the review. Use a disposable Hub repository with that release.

The Hub's “Mark as merged” action updates review metadata; use the local merge
command to integrate file contents.

## Prerequisites

1. **sorrel-hub** running locally (default `http://127.0.0.1:3000`).
2. A Sorrel workspace initialized in your project (`sorrel init`).
3. The monorepo dependencies installed with `npm run setup`. It also builds the
   `sorrel-core-policy` and `sorrel-core-integration` helpers the Hub needs to
   start and to authorize requests.

### Sign in to a hosted Hub

For a Hub with browser sign-in (`GET /capabilities` reports
`auth.cliLogin: "device"`), sign the CLI in once per Hub:

```bash
"$SORREL" login https://hub.example/api            # add --open to launch the browser
```

The CLI prints a short code and an activation link. Open the link in a browser,
sign in with your usual Hub account, check that the code matches and approve it.
The CLI then stores a Hub-issued token (`srl_cli_…`) that can be revoked at any
time. It expires after 30 days by default; Hub operators can configure a
different lifetime. Use the same URL you use for remotes; for the
hosted web UI that is its `/api` URL.

- `--label <text>` names the token in the Hub UI (default `Sorrel CLI on <host>`).
- Tokens go to `<config dir>/sorrel/credentials.json` (`~/.config` on Linux,
  `~/Library/Application Support` on macOS, `%APPDATA%` on Windows;
  `SORREL_CONFIG_DIR` replaces `<config dir>/sorrel`). The file is written
  atomically, and concurrent logins and logouts never overwrite each other's
  changes. On Unix the directory is `0700` and the file `0600`, and the CLI
  refuses a credentials file that group or others can access (`login` included):
  run `chmod 600` on it, or delete it and sign in again. On Windows the file inherits its directory's
  permissions.
- A token is looked up by the normalized Hub URL (lower-case scheme and host,
  no default port or trailing slash) and is only sent to that Hub. `push`,
  `pull`, `lane submit` and its project lookup use it automatically and build
  every request from that normalized URL. The remote's repository id (for
  example `repo_…` or `sorrel://…`, optionally already percent-encoded) is sent
  as exactly one encoded path segment, and `push --ref` names must follow the
  Hub's ref grammar (for example `lane/main`).
- Without any config location (no `SORREL_CONFIG_DIR`, `XDG_CONFIG_HOME` or
  `HOME`), sync and lane submit simply have no stored login; `login`, `logout`
  and `auth status` still report the missing directory.
- `sorrel login` refuses plain `http://` Hubs except on loopback.
- `sorrel auth status` shows each Hub, principal, label and expiry (never the
  token). `sorrel logout [<hub-url>]` removes the token locally and asks the
  Hub to revoke it; without a URL it signs out of the only stored Hub. If the
  Hub cannot be reached, logout still succeeds locally and reports
  `revoked: false`; revoke the token from your Hub profile page then. All three
  commands accept `--json`.
- Signing in never grants access: Core grants on the Hub still decide what the
  token may do, and CLI tokens cannot administer policies or approve and
  integrate proposals. Review and revoke tokens on your Hub profile page.

`SORREL_HUB_TOKEN` still works and overrides stored credentials for every Hub,
for example to pass an OIDC/WorkOS access token in automation. It is never
written to `.sorrel/remotes.json`:

```bash
export SORREL_HUB_TOKEN="$(your-idp-token-command)"
"$SORREL" push
```

Unset `SORREL_HUB_TOKEN` when returning to development acting-principal auth or
to your stored login.

## Build

From the monorepo root (the Cargo workspace puts binaries in its root
`target/`). `SORREL` is an absolute path so it keeps working after the steps
below change directory:

```bash
cargo build -p sorrel-cli
SORREL="$PWD/target/debug/sorrel"
```

## 1. Start sorrel-hub

From the monorepo root:

```bash
cd sorrel-hub && SORREL_HUB_LOCAL_DEMO=1 SORREL_HUB_BOOTSTRAP_GRANTS=1 npm start
# listening on http://127.0.0.1:3000
```

To review in a browser (step 5), start the Hub UI in a second terminal, also
from the monorepo root. It proxies `/api` to `http://127.0.0.1:3000`:

```bash
cd sorrel-hub-web && npm run dev
# http://127.0.0.1:5180
```

Create or note the hub repository id (must match the `repoId` that `sorrel status --json`
shows, or pass `--repo-id` explicitly when adding the remote). A new checkout gets
the id of the repository with its first pull.

## 2. Add a remote

```bash
"$SORREL" remote add origin http://127.0.0.1:3000
# Added remote origin -> http://127.0.0.1:3000 (repo_<hex>)
```

When the local and hub repo ids differ, pass `--repo-id`:

```bash
"$SORREL" remote add origin http://127.0.0.1:3000 --repo-id repo_hub_abc123
```

List configured remotes:

```bash
"$SORREL" remote list
# origin  http://127.0.0.1:3000  repo_<hex>

"$SORREL" remote list --json
```

Remotes persist in `.sorrel/remotes.json`:

```json
{
  "remotes": {
    "origin": {
      "url": "http://127.0.0.1:3000",
      "repoId": "repo_<hex>"
    }
  }
}
```

## 3. Record local changes

```bash
echo "hello" > hello.txt
"$SORREL" change create -m "add hello.txt"
```

## 4. Push to the hub

```bash
"$SORREL" push
# Pushed <snapshot> to origin/HEAD (N object(s))

"$SORREL" push --json
```

Push flow (per sync-transport spec):

1. `GET /{repoId}/refs` — read remote `HEAD` (and `grantRefs` when present)
2. `POST /{repoId}/objects/missing` with `want` = `[localSnapshot]`, `have` = remote object ids
3. `POST /{repoId}/objects` — upload missing objects from `.sorrel/objects/`
4. `POST /{repoId}/refs/HEAD` — advance remote ref

Current CLI mutating calls send an empty `grantRefs` list and rely on the Hub's
configured effective Core grants. They do not require local-demo grant IDs.
Development acting-principal headers are accepted only in explicit demo mode;
hosted calls require `sorrel login` or `SORREL_HUB_TOKEN`. Bootstrap grants are
disabled by default.

Local workflow and secret permissions can be recorded separately:

```bash
"$SORREL" grant create \
  --action secret.read \
  --agent docs \
  --workflow validate-protocol \
  --runner local-container \
  --secret secret_npm_token_dev \
  --environment dev \
  --reason "CI read access"
```

Creating or uploading a local grant does not authorize a hosted Hub action.
If the Hub denies an upload, its operator must inspect the authenticated
principal and trusted Core grants for the intended repository. Hosted access
comes from operator-provisioned authority, not client-supplied grant objects.

## 5. Submit a lane for review

Replace `/path/to/workspace` with your workspace; the chain stops at the first
failure, so nothing is written after a failed lane switch.

```bash
cd /path/to/workspace &&
LANE=$("$SORREL" lane create --name agent/tests --json | jq -r .object.id) &&
"$SORREL" lane switch "$LANE" &&
echo "test plan" > tests.txt &&
"$SORREL" change create -m "Agent: add test plan" &&
"$SORREL" lane submit --title "Add test plan" &&
"$SORREL" lane switch lane_main
# Submitted proposal prop_<id> (open) on project proj_<id> via origin
```

`lane submit` uploads the snapshots, ensures a project named after the repository id
(or uses `--project-id`), and opens a proposal targeting `lane_main` (change it
with `--target-lane`). Open the Hub UI started in step 1
([http://127.0.0.1:5180](http://127.0.0.1:5180)), choose the project under
**Projects**, and open the proposal from its **Work** board to compare the
recorded snapshots. (The published `v0.1.0-alpha.2` UI lists it under the
project's **Reviews** tab instead, without a comparison.) Without `jq`, copy the
lane id from `"$SORREL" lane list`.

After review, merge on `lane_main` and explicitly publish the result for other
checkouts to pull:

```bash
"$SORREL" merge "$LANE" && "$SORREL" push origin
```

## 6. Pull from the hub

On another machine (or a fresh directory with `sorrel init` + the same remote):

```bash
"$SORREL" remote add origin http://127.0.0.1:3000 --repo-id repo_<hex>
"$SORREL" pull
# Pulled origin/HEAD to <snapshot> (N object(s))
```

Current source refuses pull while a merge is pending or the worktree is dirty.
It downloads and verifies the snapshot closure, requires a fast-forward (or an
empty initial workspace), and restores files before publishing the new HEAD.
Diverged history is preserved and rejected; pull does not merge it automatically.
Ignored/untracked collisions and unsupported restore paths are rejected before
deletions, including collisions with empty untracked directories. Downloaded
immutable objects can remain after a rejected pull. Filesystem failures or
interruption during an otherwise valid checkout can still leave partially
restored files with the previous HEAD; checkout does not provide rollback.

The Rust `sorrel_cli::sync::pull` and `fetch` helpers download and validate only.
Callers must restore successfully before publishing the returned snapshot.

## Example session

```bash
mkdir /tmp/sorrel-sync-demo && cd /tmp/sorrel-sync-demo
SORREL=/path/to/sorrel/target/debug/sorrel   # absolute path into the monorepo build

# Terminal 1: hub (local demo identity and grants, loopback only)
# cd sorrel-hub && SORREL_HUB_LOCAL_DEMO=1 SORREL_HUB_BOOTSTRAP_GRANTS=1 npm start

"$SORREL" init
"$SORREL" remote add origin http://127.0.0.1:3000
echo "synced" > note.txt
"$SORREL" change create -m "add note.txt"
"$SORREL" push --json
"$SORREL" pull --json
```

Expected push JSON shape (stable fields):

```json
{
  "command": "push",
  "mocked": false,
  "status": "pushed",
  "remote": "origin",
  "ref": "HEAD",
  "snapshot": { "kind": "Snapshot", "id": "<64-hex>" },
  "uploaded": 3
}
```

## Manual verification against hub (R3)

1. Start sorrel-hub on `http://127.0.0.1:3000`
   (`SORREL_HUB_LOCAL_DEMO=1 SORREL_HUB_BOOTSTRAP_GRANTS=1 npm start`).
2. In a workspace: `sorrel init`, `sorrel remote add origin http://127.0.0.1:3000`.
3. Create a file, `sorrel change create -m "test"`, `sorrel push`.
4. Confirm hub reports the new snapshot id on `GET /{repoId}/refs`.
5. In a second workspace with the same remote: `sorrel pull` — HEAD matches and
   files materialize from the downloaded object closure.
6. Local grants created with `sorrel grant create` are not sent: the CLI always
   sends an empty `grantRefs` list, and the Hub authorizes from its own trusted
   Core grants (see [Push](#4-push-to-the-hub)).

## Out of scope (this milestone)

- `sorrel clone` (pull into an empty/uninitialized tree is follow-up).
- Force push (`force: true` is not exposed; pushes always send `force: false`).
