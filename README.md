<p align="center">
  <img src="assets/logo.svg" alt="Sorrel" width="112" height="112">
</p>

<h1 align="center">Sorrel</h1>

<p align="center">
  <strong>Version control and review for teams working with coding agents.</strong>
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

Sorrel gives each coding agent its own lane, records exactly what it changed,
lets you review that recorded state, and undoes it when something goes wrong. It
is for developers and small teams who hand work to agents and want every change
isolated and reviewed before it reaches the main line. It works alongside Git.

![A review in Sorrel Hub: the file before and after an agent's change, and a note that integration needs another person's approval and trusted test reports](docs/images/screenshot.png)

*An agent's lane in Sorrel Hub, compared with the recorded state it started from.*

> **Developer preview.** The latest release is
> [`v0.1.0-alpha.4`](https://github.com/MGRAFF2006/sorrel/releases/tag/v0.1.0-alpha.4)
> (2026-12-25). Use disposable repositories, and do not expose a Hub to an
> untrusted network.

## Quick start

The published alpha needs no Rust, Node.js or source checkout. These commands
are run on Linux x64.

**1. Install the CLI**

```sh
# Linux and macOS
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.4/sorrel-cli-installer.sh | sh
```

```powershell
# Windows (PowerShell)
powershell -ExecutionPolicy Bypass -c "irm https://github.com/MGRAFF2006/sorrel/releases/download/v0.1.0-alpha.4/sorrel-cli-installer.ps1 | iex"
```

**2. Record work and hand a task to an agent lane**

Lane commands take a lane id or a name that matches exactly one lane. A selector
that matches an existing lane id, such as `lane_main`, always selects that lane,
so a lane whose name equals another lane's id must be selected by its own id.
The block is one `&&` chain: if any step fails (for
example because `sorrel-demo` already exists), nothing after it runs, so nothing
is written or recorded in the wrong place. If the block stops, fix the cause and
start again from the top rather than running the remaining lines by hand.

```sh
mkdir sorrel-demo && cd ./sorrel-demo &&
sorrel init &&
echo "hello" > notes.txt &&
sorrel change create -m "Add notes" &&

# Give the agent its own lane
sorrel lane create --name agent/docs &&
sorrel lane switch agent/docs &&
echo "agent edit" >> notes.txt &&
sorrel diff &&
sorrel change create -m "Agent: extend notes" &&

# Back on main, the agent's edit is not there until you merge it
sorrel lane switch lane_main &&
sorrel merge agent/docs &&
sorrel log
```

If a step fails, the rest of the block does not run. Fix the cause, go back to
the parent directory and start again with a new directory name. Lane commands take a lane's name or its id.

**3. Go on**

- [Review a lane in the Hub](docs/DEMO.md#review-in-sorrel-hub) on your own machine, with Docker.
- [Undo, checkpoints and a separate directory per agent](docs/DEMO.md#undo-selected-recording-and-separate-directories).
- **Already on Git?** `sorrel git import` brings a Git checkout's history into
  Sorrel, `sorrel git sync` keeps both sides aligned. Commit or stash first. The
  import does not detect credentials in old commits, so check before you upload.
  See the [Git bridge guide](sorrel-cli/GIT.md).

## The loop

Sorrel is built around one workflow, from handing out work to undoing a mistake:

| Step | What Sorrel does | Main commands |
| --- | --- | --- |
| **Delegate** | Each task gets its own lane with an independent head. A lane can also get its own working directory. | `sorrel lane create`, `sorrel workspace add` |
| **Verify** | Run declared workflow jobs locally; results and redacted logs are recorded per run. Secrets resolve through declared references and grants. | `sorrel workflow run`, `sorrel run show` |
| **Review** | Submit a lane to Sorrel Hub as a proposal and discuss it there. Hub compares the recorded before/after snapshots. | `sorrel lane submit` |
| **Integrate** | Merge locally with three-way merge and explicit conflicts. Hub can publish a proposal only after a non-author approval and passing trusted test reports for that exact candidate. | `sorrel merge` |
| **Recover** | Every HEAD move is logged. Name checkpoints and undo the last transition without touching other lanes. | `sorrel checkpoint`, `sorrel undo` |

[Git worktrees](https://git-scm.com/docs/git-worktree), [Jujutsu](https://docs.jj-vcs.dev/latest/git-compatibility/) and
[GitButler](https://docs.gitbutler.com/ai-agents/parallel-agents) already give
agents parallel Git checkouts or branches. Sorrel's aim is to connect that
parallel work to recorded review, gated integration, and recovery in one tool.
That complete loop has not yet been validated with outside teams; the
[roadmap](ROADMAP.md) describes the pilot plan.

[docs/STATUS.md](docs/STATUS.md) lists everything the release contains.

## Limitations

- **No public service.** There is no hosted Hub to sign up for. Desktop
  installers are unsigned and were not run on Windows or macOS; the mobile app
  exists only as source.
- Pre-1.0 formats. Repository objects, protocol records and Hub data are `v0`
  (opt-in lane directories add `v1` local workspace manifests) with no general
  migration path; keep backups and expect breaking changes.
- Lanes share one working directory unless you opt into separate lane
  directories. These separate files; they are not a security sandbox.
- Recovery covers recorded history. The next command also undoes a switch, merge
  or restore that was interrupted while it changed files. After a power loss a
  partial working tree can remain.
- The Hub offers development auth for loopback demos, OIDC bearer-token
  verification, and WorkOS browser sign-in with `sorrel login` for an
  operator-provisioned, invite-only Hub. `main` adds personal invitation links,
  which need no identity provider. That hosted setup is not verified with
  real teams yet. Do not expose any Hub to an untrusted network.
- Hub "Mark as merged" only records a decision; it does not merge files.
- Git import does not detect arbitrary credentials in history. Audit before
  uploading anything.
- No performance claims: benchmarks on real pilot repositories are pending.

[`SECURITY.md`](SECURITY.md) covers the security scope and how to report a
vulnerability.

## Documentation

| Doc | Purpose |
| --- | --- |
| [Getting started](docs/GETTING_STARTED.md) | Install, run the Hub, build from source, host a server |
| [Demo](docs/DEMO.md) | Hub review, undo and lane directories step by step |
| [Status](docs/STATUS.md) | What works, what is missing |
| [Architecture](docs/ARCHITECTURE.md) | Packages, boundaries and data flow |
| [CLI reference](sorrel-cli/README.md) | Every command |
| [Changelog](CHANGELOG.md) | Shipped changes |
| [Design report](AGENT_NATIVE_VERSION_CONTROL_REPORT.md) | The original idea in full |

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
