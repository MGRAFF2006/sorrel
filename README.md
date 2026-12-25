<p align="center">
  <img src="assets/logo.svg" alt="Sorrel" width="112" height="112">
</p>

<h1 align="center">Sorrel</h1>

<p align="center">
  <strong>Version control and review for teams working with coding agents.</strong>
</p>

<p align="center">
  <a href="https://github.com/MGRAFF2006/sorrel/releases"><img alt="Release" src="https://img.shields.io/github/v/release/MGRAFF2006/sorrel?include_prereleases&amp;style=flat-square&amp;color=5E81AC"></a>
  <a href="LICENSE-MIT"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-A3BE8C?style=flat-square"></a>
  <a href="LICENSE-APACHE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache%202.0-81A1C1?style=flat-square"></a>
  <a href="sorrel-web/"><img alt="Landing" src="https://img.shields.io/badge/landing-sorrel--web-88C0D0?style=flat-square"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a>
  ·
  <a href="docs/GETTING_STARTED.md">Guide</a>
  ·
  <a href="docs/STATUS.md">Status</a>
  ·
  <a href="https://github.com/MGRAFF2006/sorrel/releases">Releases</a>
  ·
  <a href="ROADMAP.md">Roadmap</a>
</p>

---

Sorrel is an open-source version-control system and review hub: give each
coding agent its own lane, record exactly what it changed, review the recorded
snapshot, and recover when something goes wrong. It works alongside Git through
import, export, and colocated sync.

**Who it is for:** developers and small teams who hand work to coding agents
and want every agent change to be isolated, reviewable, and reversible before
it reaches the main line.

> **Developer preview.** The latest release is
> [`v0.1.0-alpha.2`](https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.2)
> (2026-09-01). Several recovery and integration features exist only on `main`
> and need a source build; [Availability](#availability) lists which. Use
> disposable repositories, and do not expose a Hub to an untrusted network.

## The loop

Sorrel is built around one workflow, from handing out work to undoing a mistake:

| Step | What Sorrel does | Main commands |
| --- | --- | --- |
| **Delegate** | Each task gets its own lane with an independent head. From source, a lane can also get its own working directory. | `sorrel lane create`, `sorrel workspace add` |
| **Verify** | Run declared workflow jobs locally; results and redacted logs are recorded per run. Secrets resolve through declared references and grants. | `sorrel workflow run`, `sorrel run show` |
| **Review** | Submit a lane to Sorrel Hub as a proposal and discuss it there. From source, Hub compares the recorded before/after snapshots. | `sorrel lane submit` |
| **Integrate** | Merge locally with three-way merge and explicit conflicts. From source, Hub can publish a proposal only after a non-author approval and passing trusted test reports for that exact candidate. | `sorrel merge` |
| **Recover** | From source, every HEAD move is logged. Name checkpoints and undo the last transition without touching other lanes. | `sorrel checkpoint`, `sorrel undo` |

[Git worktrees](https://git-scm.com/docs/git-worktree), [Jujutsu](https://docs.jj-vcs.dev/latest/git-compatibility/) and
[GitButler](https://docs.gitbutler.com/ai-agents/parallel-agents) already give
agents parallel Git checkouts or branches. Sorrel's aim is to connect that
parallel work to recorded review, gated integration, and recovery in one tool.
That complete loop has not yet been validated with outside teams; the
[roadmap](ROADMAP.md) describes the pilot plan.

## Quick start

These commands use the published alpha and were run on Linux x64. No Rust,
Node.js, or source checkout is needed.

**1. Install the CLI**

```sh
# Linux and macOS
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.2/sorrel-cli-installer.sh | sh
```

```powershell
# Windows x64 (PowerShell)
powershell -ExecutionPolicy Bypass -c "irm https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.2/sorrel-cli-installer.ps1 | iex"
```

**2. Record work and hand a task to an agent lane**

The published alpha's lane commands take the lane id, so these examples read it
with [`jq`](https://jqlang.org/). (Source builds also accept a lane name that
matches exactly one lane, as in `sorrel lane switch agent/docs`. A selector that
matches an existing lane id, such as `lane_main`, always selects that lane, so a
lane whose name equals another lane's id must be selected by its own id.)
The block is one `&&` chain: if any step fails (for
example because `sorrel-demo` already exists), nothing after it runs, so nothing
is written or recorded in the wrong place. If the block stops, fix the cause and
start again from the top rather than running the remaining lines by hand.

Without `jq`, run the first four lines, check that `pwd` ends in `sorrel-demo`,
then run `sorrel lane create --name agent/docs` and `sorrel lane list`, set
`LANE=<id>`, and continue from `sorrel lane switch "$LANE"`.

```sh
mkdir sorrel-demo && cd ./sorrel-demo &&
sorrel init &&
echo "hello" > notes.txt &&
sorrel change create -m "Add notes" &&

# Give the agent its own lane
LANE=$(sorrel lane create --name agent/docs --json | jq -r .object.id) &&
sorrel lane switch "$LANE" &&
echo "agent edit" >> notes.txt &&
sorrel diff &&
sorrel change create -m "Agent: extend notes" &&

# Back on main, the agent's edit is not there until you merge it
sorrel lane switch lane_main &&
sorrel merge "$LANE" &&
sorrel log
```

**3. Review in Sorrel Hub (optional, needs Docker)**

The `v0.1.0-alpha.2` release includes a Compose file for the Hub API and web
UI. The flags below turn on development authentication with broad demo grants,
so the example pins both ports to `127.0.0.1`: use it only on your own machine.
Run Compose from a directory next to `sorrel-demo`, not inside it, so the
download does not dirty the checkout. The separate project name
`sorrel-demo-hub` keeps this demo from reconfiguring or stopping another Sorrel
stack on the same machine.

```sh
mkdir ../sorrel-hub && cd ../sorrel-hub &&
curl --proto '=https' --tlsv1.2 -fLO \
  https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.2/sorrel-server.compose.yml &&
SORREL_VERSION=0.1.0-alpha.2 \
SORREL_BIND_ADDRESS=127.0.0.1 \
SORREL_HUB_PORT=3000 \
SORREL_HUB_WEB_PORT=5180 \
SORREL_HUB_AUTH=dev \
SORREL_HUB_BOOTSTRAP_GRANTS=1 \
SORREL_HUB_ALLOW_INSECURE_DEV_AUTH=1 \
docker compose -p sorrel-demo-hub -f sorrel-server.compose.yml up -d --wait
```

The ports are pinned so that values inherited from your shell cannot move the
demo away from the addresses used below. Continue only if that reports both
containers healthy. If ports 3000 or 5180 are already taken, startup fails;
stop here rather than pushing to whatever is listening.

Use a disposable repository. The alpha CLI moves remote `HEAD` to the proposed
snapshot before opening the review, so another checkout can pull unreviewed
work. The [current source CLI](sorrel-cli/SYNC.md) leaves remote refs unchanged
on submission.

```sh
# Back in sorrel-demo: push, then submit a lane as a review proposal
cd ../sorrel-demo &&
sorrel remote add origin http://127.0.0.1:3000 &&
sorrel push origin &&
LANE=$(sorrel lane create --name agent/tests --json | jq -r .object.id) &&
sorrel lane switch "$LANE" &&
echo "test plan" > tests.txt &&
sorrel change create -m "Agent: add test plan" &&
sorrel lane submit --title "Add test plan" &&
sorrel lane switch lane_main
```

Open <http://127.0.0.1:5180> to see the project and its open review. To stop
the stack, run
`SORREL_VERSION=0.1.0-alpha.2 docker compose -p sorrel-demo-hub -f sorrel-server.compose.yml down`
in `../sorrel-hub`. For anything beyond a local demo, read the
[deployment guide](docs/GETTING_STARTED.md#host-a-release-server).

**Already on Git?** Run `sorrel git import` in a Git checkout to bring its
history into Sorrel, and `sorrel git sync` to keep both sides aligned. Commit or
stash your edits first: the alpha's first import can overwrite uncommitted
changes to tracked files (source builds refuse unless you pass `--force`). Git
import does not detect credentials committed in history, so audit it before
uploading. See the [Git bridge guide](sorrel-cli/GIT.md).

### Try the source-only features

Recovery, isolated lane directories and selective recording are on `main` but
not in a release yet. Build the CLI with Rust 1.92+:

```sh
git clone https://github.com/MGRAFF2006/sorrel.git
cd sorrel
cargo build -p sorrel-cli
export PATH="$PWD/target/debug:$PATH"
```

Then, back in `sorrel-demo` (clean working tree, on `lane_main`):

```sh
sorrel checkpoint create before-agent      # name the current recorded state
echo "bad idea" >> notes.txt
sorrel change create -m "Agent: bad idea"
sorrel undo                                # reverse the latest HEAD transition
sorrel operation log                       # every HEAD transition, newest first
sorrel checkpoint restore before-agent     # or return to a named state

mkdir docs && echo "draft" > docs/guide.md && echo "wip" > scratch.txt
sorrel change create -m "Docs only" --path docs   # scratch.txt stays unrecorded

# Give another agent its own directory on its own lane
LANE=$(sorrel lane create --name agent/review --json | jq -r .object.id)
sorrel workspace enable --apply            # one-time, backed-up format opt-in
sorrel workspace add "$LANE" ../agent-review
```

Checkpoints and undo cover recorded snapshots and lane pointers. They do not
save unfinished edits, ignored files, or remote state. Details:
[local recovery](sorrel-cli/README.md#local-operations-checkpoints-and-undo),
[isolated lane directories](sorrel-cli/README.md#isolated-lane-directories-source-builds-only),
[selective recording](sorrel-cli/README.md#workspace-file-selection).

## Availability

| Capability | `v0.1.0-alpha.2` | `main` (source build) |
| --- | :---: | :---: |
| Local history: init, status, diff, change, log | ✓ | ✓ |
| Lanes, stacks, three-way merge with explicit conflicts | ✓ | ✓ |
| Git import, export, and colocated sync | ✓ | ✓ first import without `--force` protects unfinished work |
| Push/pull to a Hub; submit a lane for review | ✓ | ✓ |
| Hub web UI with projects and review proposals | ✓ | ✓ with recorded before/after comparison |
| Secret references (SecretSpec), local workflows, redacted run logs | ✓ | ✓ |
| Hub server images and release Compose file | ✓ | ✓ |
| Operation log, checkpoints, guarded undo | — | ✓ |
| Record selected paths and hunks (`change create --path`, `--hunk`) | — | ✓ |
| MCP tools for agents (`sorrel mcp`) | — | ✓ |
| Select lanes by unique name in `lane switch` and `merge` | — | ✓ |
| Opt-in separate working directory per lane | — | ✓ |
| Advisory agent path claims with leases | — | ✓ |
| Hub integration gated by non-author approval and trusted tests | — | ✓ |
| WorkOS browser sign-in for an invite-only hosted Hub | — | ✓ |
| CLI device login (`sorrel login`, approved in the browser) | — | ✓ |
| Desktop (Windows, macOS, Linux) and mobile Hub companions | — | ✓ build from source; not packaged or signed |

**Not available yet:** a public hosted service or sign-up, a stable
embedding API, Windows ARM64 binaries, and signed desktop installers.

## Limitations

- Pre-1.0 formats. Repository objects, protocol records and Hub data are `v0`
  (opt-in lane directories add `v1` local workspace manifests) with no general
  migration path; keep backups and expect breaking changes.
- Lanes share one working directory unless you opt into separate lane
  directories (source only). These separate files; they are not a security
  sandbox.
- Recovery covers recorded history. On `main`, the next command also undoes a
  switch, merge or restore that was interrupted while it changed files. In the
  published release, and after a power loss, a partial working tree can remain.
- The alpha Hub offers development auth for loopback demos and OIDC bearer-token
  verification, but no browser sign-in or sealed sessions. Browser sign-in and
  `sorrel login` exist only on `main`, for the operator-provisioned WorkOS pilot. Do not expose any
  Hub to an untrusted network.
- Hub "Mark as merged" only records a decision; it does not merge files.
- Git import does not detect arbitrary credentials in history. Audit before
  uploading anything.
- No performance claims: benchmarks on real pilot repositories are pending.

Full detail: [`docs/STATUS.md`](docs/STATUS.md) and [`SECURITY.md`](SECURITY.md).

## Documentation

| Doc | Purpose |
| --- | --- |
| [`docs/GETTING_STARTED.md`](docs/GETTING_STARTED.md) | Install, run the Hub, build from source, host a server |
| [`docs/STATUS.md`](docs/STATUS.md) | What works, what is missing |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | System boundaries and data flow |
| [`sorrel-cli/README.md`](sorrel-cli/README.md) | CLI reference |
| [`ROADMAP.md`](ROADMAP.md) | Planned work |
| [Releases](https://github.com/MGRAFF2006/sorrel/releases) / [`CHANGELOG.md`](CHANGELOG.md) | Shipped changes |
| [`SECURITY.md`](SECURITY.md) | Security scope and vulnerability reporting |
| [`AGENT_NATIVE_VERSION_CONTROL_REPORT.md`](AGENT_NATIVE_VERSION_CONTROL_REPORT.md) | Original design report |

The public guides are also published on the landing site (`sorrel-web`) under
`/docs/`.

## Repository layout

One monorepo; Rust crates form a single Cargo workspace.

| Package | Role |
| --- | --- |
| `sorrel-core` | Rust engine: objects, snapshots, changes, lanes, merge, policy |
| `sorrel-cli` | The `sorrel` command-line tool |
| `sorrel-protocol` | Schemas, examples, policy conformance |
| `sorrel-hub` | Hub API server (sync, projects, reviews, integration) |
| `sorrel-hub-ui` | Shared Hub product UI (SolidJS) |
| `sorrel-hub-web` / `sorrel-hub-desktop` / `sorrel-hub-mobile` | Browser, desktop (Tauri), and phone/tablet hosts for Hub |
| `sorrel-runners` | Workflow file parser and local runner |
| `sorrel-vault` | Secret references and providers |
| `sorrel-agents` | Agent registration and advisory claims |
| `sorrel-slices` | TS/JS context slice manifests (prototype) |
| `sorrel-sdk-js` / `sorrel-sdk-rust` | Hub HTTP client / Rust SDK over Core |
| `sorrel-web` | Public landing site (not the Hub UI) |

## Contributing

Requirements: Rust 1.92+ with clippy and rustfmt, Node.js 22.11+ (the Hub UI
tests need 22.x from 22.22.2, 24.x from 24.15.0, or 26 and later), and Docker
only for container work.

```sh
npm run setup         # install locked dependencies, prefetch Cargo
npm run check:quick   # fast consistency checks
npm run test:module -- sorrel-cli   # one package (see --list)
npm run check         # full gate: Rust lint/format, every package, E2E
```

Start with [`CONTRIBUTING.md`](CONTRIBUTING.md) and
[`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md). Bugs and feedback go to
[GitHub issues](https://github.com/MGRAFF2006/sorrel/issues/new/choose).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option.
