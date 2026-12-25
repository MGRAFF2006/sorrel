# sorrel-cli

Sorrel's command-line interface for persistent, agent-native version control.
The binary is named `sorrel`.

## Architecture

The CLI depends on in-tree [`sorrel-core`](../sorrel-core) via the root Cargo
workspace path dependency. Core provides the content-addressed object store,
snapshots, changes, lanes, stacks, merge primitives, Git import/export, and
policy object types. CLI-specific repository registries, Hub transport, line
diffs, policy compatibility, and workflow host adapters live here.

Workflow parsing and local execution use `sorrel-runners`; `cli_runner` contains
thin adapters preserving CLI JSON. Workflow authorization uses native Core
policy. Secret handles are listed via `sorrel secret`; host-side resolution goes
through SecretSpec and resolved values stay outside portable bundles.

Legacy top-level `jobs` files remain supported alongside named `workflows`.
Use `--workflow <name>` when a file has several workflows. Running a job first
runs its `needs` dependencies; a failed dependency stops execution. Literal
`env` entries are applied, and authorized secret references support environment
aliases. Legacy `shell` strings retain their `<shell> -c` invocation.

Workflow failures, invalid/missing files or jobs, and policy denials return
nonzero process status after printing JSON. A failed child preserves its exit
code. Human output includes redacted output and a `sorrel run logs <id>` hint;
Inherited process variables remain available to jobs. Values under secret-like
keys (`TOKEN`, `SECRET`, `PASSWORD`, or `KEY` by default) join the existing
runner masking terms, including for devenv output, before JSON or persisted
stream logs are returned. These terms are kept in memory only and follow the
bundle masking settings. JSON includes `runId` when persisted. Failure to save logs is reported as
`run_log_failed`, even when the child succeeded.

`tests/policy_conformance.rs` checks the CLI policy evaluator against the
vendored `sorrel-protocol` conformance manifest.

`diff` compares complete line segments, including LF/CRLF endings and an
unterminated final line. Human output marks missing final newlines and changed
CRLF lines. JSON hunk lines retain terminator-free `text` and include
`lineEnding: "crlf"` or `"none"` when applicable; omitted `lineEnding` means LF.
LCS reconstruction uses linear auxiliary memory while retaining the same edit
choices. CPU time remains quadratic in the old/new line counts; large files
can still take longer to compare.

## Merge status

`status --json` reports recorded pending merge conflicts in `worktree.conflicts`
and whether a merge awaits completion in `worktree.mergeInProgress`. The count
includes conflicts without text markers and stays pending after manual editing
until `merge --continue` or `merge --abort`. `status` still exits successfully
when it can report the state; `status` and `worktree.dirty` continue to describe
changes against HEAD. Human output lists every unrecorded path as added,
modified, or deleted, and includes a pending-merge hint. A path containing a
line break, another control character, `"` or `\` is shown double-quoted with
C-style escapes (for example `"a\nb"`), so each path stays on one row. So is a
path with invisible characters that reorder text, which could make one name look
like another. `--json` keeps the original path. If `.sorrel/MERGE_STATE` exists but is not a regular
file, writers still refuse, `status` reports it in `worktree.mergeStateError`
and counts no conflicts, and both merge exits refuse until the entry is
inspected and removed.

While a merge is pending, commands that would record, move HEAD or write
working files outside the merge refuse until the merge is continued or aborted:
`change create`, `lane switch`, `git import`, `git export`, `git sync` (even
when already up to date), `pull`, `init` over a leftover merge state, and
checkpoint creation, restore and undo. Read-only commands such as `status`,
`diff`, `log` and `checkpoint list` keep working.

### Paths a snapshot cannot hold

A snapshot holds files and directories whose names are valid UTF-8. `status`
and `diff` list everything else in the workspace, such as symbolic links,
sockets and names in another encoding, and still show all other changes. In JSON
they are in `worktree.unrecordable` (`status`) and `unrecordable` (`diff`), each
with a `path`, an `escapedPath` that also shows bytes which are not valid UTF-8
(`bad\xFF.txt`), and a `reason`: `invalid-name`, `symbolic-link` or
`special-file`.
`change create` without `--path` refuses while such an entry exists. Select other
paths, rename or remove the entry, or ignore it in `.sorrelignore`.

### Recovering an interrupted merge

If `merge --continue` recorded the merge but was stopped before it cleared the
merge state, running it again finishes that step and reports
`alreadyRecorded: true` in JSON. A secrets provider file as the merge left it,
with conflict markers, does not block `merge --abort`. One that was edited since
must be readable or removed first, because it could name a secret file that
aborting would delete.

## Workspace file selection

`status`, `diff`, and `change create` honor nested `.gitignore` and
`.sorrelignore` rules. Ordinary files already tracked at HEAD remain tracked even
when ignored later. `.env`, `.env.*`, and configured local dotenv-provider paths
are protected before contents enter the object store; `.env.example` remains an
ordinary file. Ignore negation cannot reinclude protected secret files.

Record literal paths with repeatable `--path` selectors:

```sh
sorrel change create -m "Update parser" --path src/parser.rs --path tests/parser
sorrel change create -m "Remove obsolete file" --path src/obsolete.rs
sorrel change create -m "Record remaining work"
```

Each selector names an exact file or a directory subtree at path-component
boundaries (`src` does not select `src-old`). Paths are relative to the workspace
root; `./` and trailing separators are normalized. Quote filenames containing
shell metacharacters: selectors are literal, with no glob matching. `--path .` selects the visible workspace. Omitting both
`--path` and `--hunk` records the full workspace.

To record only some changes within a file, name them with repeatable `--hunk`
selectors. `diff` shows the id of each hunk after its line numbers, and as `id`
in JSON:

```sh
sorrel diff                 # @@ -18,7 +18,7 @@ 3f9a1c0b77de
sorrel change create -m "Fix the parser" --hunk 3f9a1c0b77de --path tests/parser
```

An id names exactly that change at that place. If the file was edited since, or
an earlier hunk was recorded, look at `diff` again; an id that is no longer in it
stops the command and nothing is recorded. Selecting all hunks of a file is the
same as selecting its path, except that this also works for a recorded file that a
newer ignore rule matches. Selecting some leaves a mode change for later. Binary
files have no hunks, so select their path.

Selected additions, modifications, deletions, and executable-mode changes are
overlaid on HEAD. Every unselected recorded entry is preserved; working files
are untouched, and unselected edits remain visible in `status`/`diff` for a later
ordinary change. File/directory replacements require selecting the replaced
path, rather than only a new descendant that would discard an unselected file.
A missing selector must name a tracked deletion (including a deleted subtree).
Absolute paths, parent traversal, root `.sorrel`/`.git` metadata, unknown paths,
explicit ignored paths (even if previously tracked), protected secrets, and
symlinks or symlink ancestors are rejected before publication. Selecting a
containing directory still applies normal ignore and secret filtering; existing
ordinary tracked descendants retain the usual tracked-file behavior.
An unchanged selection reports `no changes to record since HEAD`.

Selective recording uses the normal durable `change create` operation, change
objects, active lane head, and JSON response shape; it reports only selected
changes. It is unavailable during a pending merge: finish with
`merge --continue` or abort first. Checkpoint and undo commands keep their dirty
workspace guard, so record remaining work before using recovery commands.
Lanes continue to share the working directory.

Use `sorrel path explain <workspace-relative-path>` (or add `--json`) to inspect
`included`, `tracked`, `ignored`, `protected`, and `metadata` flags without
reading the target's contents or creating snapshots, blobs, or cache entries.
Tracked ordinary files can be both ignored and included; protected files remain
excluded. `included` means selection eligibility, including for missing paths;
`exists`, `isDirectory`, and `supportedType` describe filesystem metadata.
Reserved `.git` and `.sorrel` paths are classified without traversal; these three
fields are `null` (`unknown` in human output) because their type and existence
are not inspected, including when `.git` is a worktree pointer file.
The command also works before `init`, without creating `.sorrel/`.

Explanation reads current ignore/provider configuration and immutable HEAD
snapshot/tree metadata. Standalone explanation does not acquire the writer
lock or replay pending metadata transactions; its result is a moment-in-time
observation. In explicitly enabled shared repositories, explanation acquires the
common command lock and completes pending metadata recovery before reading HEAD.
It can therefore finish an interrupted publication in another registered
directory. Concurrent file edits remain outside the lock. Parent components and
absolute paths are rejected, symlink ancestors are not traversed, and unsupported leaf types
are reported as excluded. No rule editing or preset configuration is included.

For legacy workspaces that already track secrets, see the
[workspace selection and recovery contract](../docs/ARCHITECTURE.md#change-lane-and-merge-flow).

`status` compares against temporary preview objects under `.sorrel/tmp`, then
removes them without adding objects to `.sorrel/objects`. It saves cache entries
for unchanged committed files; changed files are hashed again until recorded.
Existing unreferenced objects are retained. An abruptly terminated status can
leave a temporary preview directory, but does not publish its objects or HEAD.

Workspace commands acquire an advisory operating-system lock before reading
or changing metadata. If another command is using the same workspace, retry
after its busy error; the lock releases automatically when that process exits.
Use explicitly enabled isolated lane directories for concurrent edits (see above). Workflow child processes run
outside the lock so they can invoke Sorrel. Head and change-index publication
is journaled and an interrupted commit finishes on the next locked command.

On Unix, metadata staging flushes contents and directory entries before the
journal is published; target renames are flushed before journal removal, whose
directory entry is then flushed as well. A failure after publication reports
uncertain durability and preserves the journal and staged data while target
publication is incomplete. Recovery retries barriers even for targets already
renamed. If the final journal-removal flush fails, the targets are already
flushed; the next locked command retries the root barrier, and a journal that
reappears after restart can be replayed safely.

HEAD and lane-head publication flush their validated snapshot closure, including
terminal blobs and ancestor history. Change-index publication and journal recovery
also flush referenced changes, their parent changes, and linked base/result
snapshot closures. This can add work proportional to the closure and history.
Recovery rechecks all changes present in a staged changes index, including history.
A failed closure check publishes no further pointers and leaves pending recovery data intact.
Directory-entry flushing is a Unix contract; Windows retains file flushes and
atomic replacement without the same directory guarantee. Device-level power-loss
behavior has not been verified.

## Checking a repository

```sh
sorrel doctor
```

`doctor` reads everything the repository refers to: HEAD, lanes, stacks, the
changes index, operations, checkpoints, a pending merge and imported Git commits,
in every linked directory. It reports each object that is missing or whose
content does not match its id, with what needs it, and metadata it cannot read.
It exits with status 1 if there is a problem. An intact copy of an object from
any other copy of the repository can be put back in `.sorrel/objects/`.

It also shows how much space objects and other metadata take, and how much of it
nothing recorded needs, such as contents only `diff` has looked at. It repairs
and deletes nothing. If a command was interrupted, run `sorrel status` first,
which finishes or undoes it. JSON has `status` (`ok` or `problems`), `problems` with
`kind`, `object`, `neededBy` and `message`, and `storage` with `count` and
`bytes` for `objects`, `unreferencedObjects` and `otherMetadata`.

## Features

- Persistent repositories: `init`, `status`, `diff`, `log`, and
  `change create` / `change list`.
- Parallel work and integration: `lane create` / `list` / `switch` / `submit`,
  stacked lanes (`stack status` / `restack` / `submit`), and three-way `merge` with
  `--continue` / `--abort`. Conflicted merges apply clean changes alongside
  conflict markers; continuing preserves those changes, and aborting restores
  the original tracked files and removes paths the merge added, while keeping
  files you created during resolution (if HEAD moved since the merge started,
  abort only clears the pending merge). For a merge started by an older Sorrel
  that did not record its tentative tree, abort restores tracked files but
  leaves incoming added paths in place and lists them, and refuses while a
  changed file sits at a path the incoming lane deleted until you move it
  aside. Incoming tracked files remain included even when the receiving lane's
  ignore rules exclude them.
- Git bridge: history `git import`, `git export`, and bidirectional,
  fast-forward-oriented `git sync` for colocated or separate mirrors. See
  [`GIT.md`](GIT.md).
- Hub sync: `remote add` / `list`, `push`, and `pull`; lane submission can push
  and open a Hub collaboration proposal. See [`SYNC.md`](SYNC.md).
- Persisted slice manifests, grants, and secret-reference handles.
- Policy evaluation and policy-change checks.
- Workflow validation and policy-gated local job execution from
  `sorrel.workflow.yml`.

Before `merge --continue`, resolve text markers and explicitly acknowledge every
binary or modify/delete conflict with repeated workspace-relative `--resolved`
paths, for example `sorrel merge --continue --resolved image.png --resolved old.txt`.
Choose the desired contents or delete the file first; keeping the default bytes
is also an explicit choice when acknowledged. Unknown paths are rejected,
acknowledgments apply only to that continuation attempt, and text markers still
block continuation even when their paths are acknowledged. Use `merge --abort`
to discard the tentative merge.

`diff` includes each changed entry's `oldMode` and `newMode` in JSON:
`normal`, `executable`, or `directory`, with `null` on the missing side of an
addition or deletion. Human output shows mode transitions before content hunks.
Executable-only and empty-directory changes remain visible with no text hunks;
an unchanged binary file's mode change does not report a content change.

Every command accepts the global `--json` flag and emits structured JSON.
Repository state is real and persisted under `.sorrel/`; commands do not return
fabricated domain data. Empty changes are rejected. See [`DEMO.md`](DEMO.md)
for an end-to-end local walkthrough.

### On-disk layout

A workspace lives in a `.sorrel/` directory next to the working tree:

```text
.sorrel/
  objects/        content-addressed object store (BLAKE3 ids, two-char fanout)
  lanes/          persisted lane records
  heads/          per-lane snapshot pointers
  stacks/         persisted stack records
  handoffs/       descriptions of recorded work for whoever continues it
  grants/         persisted permission grants
  secrets/        persisted secret-reference handles
  slices/         persisted slice manifests
  manifest.json   repo identity + creation metadata + default lane
  HEAD            current lane + head snapshot pointer (atomically written)
  changes.index   snapshot-to-change index
  remotes.json    configured Hub remotes
```

`manifest.json`:

```json
{
  "schemaVersion": "sorrel.protocol.v0",
  "kind": "Workspace",
  "repoId": "repo_<hex>",
  "createdAt": "2026-06-26T12:00:00Z",
  "defaultLane": { "id": "lane_main", "name": "main" }
}
```

Standalone manifests use `schemaVersion: "sorrel.protocol.v0"`; explicitly enabled
shared/link manifests use the workspace-only versions described above. Missing,
malformed or unknown versions fail before command execution or metadata recovery;
ordinary commands never convert formats. Use a version-compatible Sorrel release to inspect
such a repository. Optional fields in supported v0 manifests remain intact.

`HEAD`:

```json
{ "lane": "lane_main", "snapshot": "<64-hex object id>" }
```

## Handing work over

```sh
sorrel handoff create --task "Parser done, error messages missing" --question "Keep the old flag?"
sorrel handoff list
sorrel handoff show handoff_3f9a1c0b77de4a21
```

A handoff is for whoever continues the active lane. To your text it adds what is
recorded: the snapshots where the lane began (or `--since <snapshot>`) and ended,
its changes and paths, and for each workflow job the latest run on exactly these
files, see `tested` below. It refuses while there are unrecorded changes, because
nobody else would get them. `show` says when the lane has moved on since.

Handoffs are plain records in `.sorrel/handoffs`, which linked directories share.
They are not uploaded, so do not put secrets in them and send the text yourself
if someone needs it elsewhere.

## Work that builds on other work

A lane that needs work still in review can be stacked on the lane with that work:

```sh
sorrel lane switch api
sorrel lane create --stacked --name client   # remembers that it builds on `api`
sorrel lane switch client
# … record changes …
sorrel stack submit                          # a proposal for `api` and one for `client`
```

`lane submit` and `stack submit` compare a stacked lane with the lane it builds on,
so its review shows only what is new. Once `lane_main` has all work of the lane
below, the next one goes to `lane_main`.

When the lane below changes, `sorrel stack status` shows which lanes need it, and
with `--remote origin` which of their proposals are outdated. Switch to each,
lowest first, and run `sorrel stack restack`. It merges the lane below, with the
same `--dry-run`, conflicts, `--continue` and `undo` as `sorrel merge`; no recorded
change is rewritten. Submitting a lane that lacks work from the lane below is
refused, since its review would show that work as removed. `--target-lane`
compares with any lane, given by its id. For a lane with several open proposals, `status`
shows the one that fits best; close the others on the Hub. The lowest lane is treated the same way with
`lane_main`, if it was also created with `--stacked`.

The relation is kept in this repository only. The Hub shows the proposals side by
side and does not integrate them in order: integrate the lowest first.
`stack create`, `stack list` and `stack show` work on named points in history and
have nothing to do with stacked lanes.

## Combining lanes before a review

```sh
sorrel lane conflicts
```

```text
These lanes will conflict
parser and renderer:
  src/format.rs  (content)
```

When several agents work at once, this shows early which lanes will not merge
cleanly, and in which files. It merges every pair of lanes with work that is not in
`lane_main`, and each of them with `lane_main`, and throws the results away: no
lane, file or pending merge changes. With `--json`, `clean` tells whether there are
none and `pairs` lists them.

It compares what is recorded, so edits that an agent has not recorded yet do not
show up. Three lanes that merge in pairs can still conflict together, and lanes that
merge cleanly can still break each other's code. To find out:

```sh
sorrel lane test check                              # all lanes with open work
sorrel lane test check --lane parser --lane renderer
```

This merges the lanes one after the other into `lane_main`, writes the result to a
temporary directory outside of the workspace, runs the job `check` of the
`sorrel.workflow.yml` found there and removes the directory again. Nothing is merged,
recorded or changed in the workspace. The exit code is that of the job, or 1 with
the status `conflict` if the lanes do not merge. `combined` in the JSON names the
lanes and their snapshots. If the directory cannot be removed, `leftDirectory` says
where it is.

The directory has only recorded files: the job has to install what it needs, such as
`node_modules`. The policy of the workspace applies, and jobs that declare
secret references are refused, because the code has not been reviewed yet. So is a
combination with files that are protected as secrets, also if they were recorded
before that. This is no sandbox; the job runs
with your rights and sees your environment variables, like `workflow run`. Its output
is shown but not kept as a run.

## A slice as context

An agent that works on one part of a TypeScript or JavaScript project may need no
more than the files this part imports. `sorrel-slices` finds them, and
`slice materialize` copies them out of a recorded snapshot:

```sh
node sorrel-slices/src/index.js --project-root packages/app \
  --entrypoint src/index.ts --out ../app-slice.json
sorrel slice materialize ../app-slice.json ../app-context --project-root packages/app
```

The new directory holds the files at their paths in the workspace, and
`sorrel-slice.json` with the snapshot, the files, the imports that were not
resolved and what the patterns left out. A manifest made for other contents than
the snapshot has is refused, because these could import other files. Manifests of
older versions do not say for which contents they are; `checkedDigests` is `false`
then. `--snapshot` takes another snapshot than the last recorded one. Files that are
protected as secrets are refused, also if they were recorded before that. The
directory is no workspace, so work done there is recorded from outside:

```sh
sorrel slice record ../app-context -m "Handle empty input"   # makes the lane `app-context`
sorrel merge app-context --dry-run
```

The new lane starts at the snapshot of the slice and differs from it only in what
was changed, added or removed in the directory. It can be merged or submitted like
any other, and the files of the workspace stay as they are until then. New files
that the workspace ignores, and secrets that it or the directory protects, are left
out; a file of the slice that has become a secret is refused. So is a new file if
the snapshot has one with that name which the slice did not have, and a directory
that was moved or whose `sorrel-slice.json` is not the one it was made with. Recording again needs another `--name` and
makes a lane with all changes since the directory was made.

## Tools for agents (MCP)

`sorrel mcp` offers everyday commands as tools of the
[Model Context Protocol](https://modelcontextprotocol.io) over standard input and
output. Start it in the workspace. For a client that reads `.mcp.json`:

```json
{"mcpServers": {"sorrel": {"command": "sorrel", "args": ["mcp"]}}}
```

| Tools | Command |
| --- | --- |
| `status`, `diff`, `log` | the same |
| `change_create` | `change create`, also for selected paths and hunks |
| `lane_list`, `lane_conflicts`, `lane_test`, `lane_create`, `lane_switch` | `lane …` |
| `merge`, `merge_continue`, `merge_abort` | `merge` |
| `undo`, `checkpoint_create`, `checkpoint_list`, `checkpoint_restore` | `undo`, `checkpoint …` |
| `lane_submit` | `lane submit`, with the sign-in of `sorrel login` |
| `stack_status`, `stack_restack`, `stack_submit` | `stack …` |
| `handoff_create`, `handoff_list`, `handoff_show` | `handoff …` |
| `proposal_list`, `proposal_show` | `proposal …` |
| `workflow_run`, `run_list`, `run_logs`, `run_cancel` | `workflow run`, `run …` |

Each call runs the command itself, so it refuses the same things, reports the same
JSON and leaves the same operation log. `lane_switch`, `merge`, `stack_restack`, `undo` and
`checkpoint_restore` accept `dryRun`. `sorrel mcp --read-only` offers only tools
that show something. As on the command line, `status` and the like still finish or
undo a command that was interrupted, and keep caches in `.sorrel`. There are no tools for secrets, grants, sign-in, Git or
`--force`; a workflow that needs a secret still needs its grant.

Calls that use the workspace wait for each other; a running workflow does not
block them. While `lane_test` still merges the lanes, other calls can fail with
"workspace is busy", and so can `lane_test` itself while another call works; repeat
the call then. A client that cancels a call gets no answer, but the command
finishes; `run_cancel` stops a workflow. The server speaks protocol revision 2026-07-28, and 2025-11-25 and
2025-06-18 for clients that open with `initialize`.

## Workflow file

Create `sorrel.workflow.yml` in the repository root (or pass `--file`):

```yaml
version: 1
id: workflow_validate_protocol

jobs:
  test:
    command: echo workflow-ok
    shell: sh
    secrets:
      - secret_npm_token_dev
    env:
      NPM_TOKEN: "secret:secret_npm_token_dev"
```

Validate the file:

```bash
sorrel workflow validate
sorrel workflow validate --file ./sorrel.workflow.yml --json
```

Run a named job locally:

```bash
sorrel workflow run test
sorrel workflow run test --json
```

A run also says which files it tested (`tested` in JSON, kept in `.sorrel/runs`):

| Field | Meaning |
| --- | --- |
| `snapshot` | The recorded snapshot whose files these were, or null if they were not all recorded |
| `tree` | The content of all files a snapshot would include; equal content has an equal id |
| `changedDuringRun` | Files were different at the end, so the result belongs to no single state |
| `complete` | False if there was something no snapshot can include, such as a symbolic link |

The files are compared before and after the job. If it changes some of them and
puts them back, the run still counts for the files it began with.

`sorrel run list` marks runs on exactly the files HEAD records with `HEAD`
(`testedHead`). That includes runs from just before the files were recorded.
Ignored files such as dependencies and build output are not compared.

A run is recorded while it goes on, so others can watch and stop it:

```bash
sorrel run logs --follow          # the latest run, or name one from `run list`
sorrel run cancel <run-id>
```

`--follow` ends with the run; with `--json` it prints one event per line. Output is
redacted before it is written and appears in whole lines. Text that may be the
beginning of a secret with several lines waits until that is clear.

`run cancel` asks the job and everything started by it and the jobs before it to
stop, and kills what is left after five seconds. Only what began a process group
or session of its own, like a daemon, goes on. On Windows it ends them at once, but
misses what outlives the first process of the job. On Linux and macOS, Ctrl-C, a
termination signal and closing the terminal do the same, and a second Ctrl-C kills
without waiting. The run then has the status `cancelled`, `workflow run` returns 130
and the result counts for no files. A run whose process was killed is shown as
`interrupted`. A job has no input and cannot ask questions in the terminal, for
example for a password.

Policy gates still apply to workflow execution. A run is denied when the CLI
agent principal lacks grants for `workflow.run`, `runner.use`, or any declared
secret permissions. Workflow parsing only records `secretRefs`; it does not
resolve values while parsing. At execution time, the CLI resolves authorized
references through SecretSpec, injects them into the local process, and redacts
the persisted run output. Workflow grant scopes enforce exact `ref`/`path`
identifiers (or `*`) and the selected `environment`. Unsupported scope fields or
patterns are rejected; narrow existing grants to these supported constraints.
Core deny decisions take precedence over allow grants.

When a secret is denied, the message lists the stored grants for that secret with
the reason each does not apply, such as another workflow or environment, and the
`sorrel grant create --request-only` command that prepares the missing approval
for an operator (`decision.explanation` in JSON). Explaining grants nothing.

## Examples

```bash
sorrel init
sorrel init --json
```

```json
{
  "command": "init",
  "mocked": false,
  "repoId": "repo_a834b552a41b9e09",
  "sorrelDir": ".sorrel",
  "initialized": true,
  "status": "initialized",
  "createdAt": "2026-06-26T12:00:00Z",
  "defaultLane": { "id": "lane_main", "name": "main" },
  "headSnapshot": {
    "kind": "Snapshot",
    "id": "9c20ff158056dea97c3855573c471e7ebcaf828a9224292869a158a86c4b5d41"
  }
}
```

```bash
sorrel status --json
```

```json
{
  "command": "status",
  "mocked": false,
  "repoId": "repo_a834b552a41b9e09",
  "sorrelDir": ".sorrel",
  "initialized": true,
  "status": "ready",
  "currentLane": { "kind": "Lane", "id": "lane_main" },
  "headSnapshot": {
    "kind": "Snapshot",
    "id": "9c20ff158056dea97c3855573c471e7ebcaf828a9224292869a158a86c4b5d41"
  }
}
```

```bash
sorrel change create -m "Document Sorrel" --json
sorrel change list --json
sorrel lane create --name agent/docs --json
sorrel slice create --name auth-lib --source-path packages/auth --entrypoint packages/auth/src/index.ts --json
sorrel workflow validate --json
sorrel workflow run test --json
```

## Local/headless policy usage

Policy evaluation works without Sorrel Hub and is suitable for local agents,
scripts, and tests.

Evaluate a path write for an agent:

```bash
sorrel policy evaluate \
  --principal agent:docs \
  --action path.write \
  --resource path:docs/README.md \
  --json
```

Evaluate a workflow run:

```bash
sorrel policy evaluate \
  --principal agent:docs \
  --action workflow.run \
  --resource workflow:workflow_validate_protocol \
  --json
```

Check a secret injection request. Core returns `needs_grant`, which lets a
headless caller prompt for or create a scoped grant before materializing any
value:

```bash
sorrel policy evaluate \
  --principal agent:docs \
  --action secret.inject \
  --resource secret:secret_database_url_dev \
  --environment dev \
  --json
```

Evaluate a signed policy change before it would be applied:

```bash
sorrel policy change apply \
  --actor agent:agent_17 \
  --target-principal agent:agent_17 \
  --capability secret.inject \
  --capability policy.grant \
  --signature sig_agent_17 \
  --json
```

Core denies self-grants when the actor lacks delegated `policy.grant` authority
under the previous effective policy.

Create a value-free request for an operator to approve:

```bash
sorrel grant create --request-only \
  --action secret.inject --agent agent_mock_cli \
  --workflow workflow_validate_vault --runner runner_local_process \
  --secret secret_database_url_dev --environment dev --json > grant-request.json
```

`--request-only` emits a canonical `scope`, its full BLAKE3 `grantId`, and native
Core `proposedGrants` templates. It never persists a grant. Without approval
inputs, ordinary `grant create` reports `needs_grant` and also does not persist.
Repeat `--agent`, `--workflow`, or `--runner` for multiple allowed identities;
values are sorted and deduplicated. SecretRef IDs are literal and cannot contain `*`. Omitting workflow or runner restrictions
permits any workflow or runner, including direct CLI use; a workflow-restricted
grant cannot authorize a direct `secret get`, `check`, `set`, or `run` invocation.
Direct CLI operations identify their runner as `runner_local_process`.

The operator provides two external JSON inputs:

- `--authority-context`: an operator-trusted object with `authorityRoot`
  (native `AuthorityRoot`), `previousGrants` (native `Grant` array), and `context`
  (native `PolicyChangeContext`). Keep signing material outside the workspace
  in protected local configuration. This input is never persisted or printed.
- `--policy-change`: a signed native `PolicyChange` with action `grant`, the
  expected previous/current policy root, and exactly the request's
  `proposedGrants`. The actor needs `policy.grant` or `authority.admin` under the
  previous effective policy; possessing a signing key alone is insufficient.

Use the native Core signing API to sign the complete change. Each proposal ID
is `<grantId>_<recipient-index>`; the signed ID binds all recipients, the secret,
capabilities, environment, and workflow/runner restrictions. Do not edit the
proposal IDs or substitute scope fields after approval. `secret.inject`
explicitly includes `secret.read` in its approved capabilities. Scope hashing
uses compact UTF-8 JSON in the field order `action`, `agents`, `workflows`,
`runners`, `secret`, `environment`; consume the CLI's generated templates to
avoid reproducing serialization conventions.

```bash
sorrel grant create \
  --action secret.inject --agent agent_mock_cli \
  --workflow workflow_validate_vault --runner runner_local_process \
  --secret secret_database_url_dev --environment dev \
  --authority-context "$OPERATOR_AUTHORITY_CONTEXT" \
  --policy-change "$SIGNED_POLICY_CHANGE" --json
sorrel grant list --json

# Reverify native approval against explicit operator input on each use.
SORREL_AUTHORITY_CONTEXT="$OPERATOR_AUTHORITY_CONTEXT" sorrel workflow run test
```

Stored grants contain only the value-free scope and signed change, never signing
keys or an automatically trusted context path. Each use rechecks signatures,
actor authority, the expected policy root, and exact scope binding against
`SORREL_AUTHORITY_CONTEXT`. Consumption also evaluates each actual recipient's
secret capability through native Core with previous grants plus approved issued
grants; Deny, Redact, and Review effects block use even when issuance is approved. Missing/invalid approval, changed authority context,
legacy decision-only grants, and environment/workflow/runner mismatches fail
closed. Reissue grants when the trusted policy context changes. The workflow
adapter currently identifies its environment as `dev` and its runner as
`runner_local_process`; these are the dimensions enforced here. SecretRef provider
environments must match the workflow execution environment before resolution. The native
Core signing API remains the project's headless authority implementation; this
flow does not introduce a production public-key trust service.

For an explicitly mocked local demo, use a separate opt-in:

```bash
sorrel grant create --local-demo --secret secret_database_url_dev --json
SORREL_LOCAL_DEMO=1 sorrel secret run --provider dotenv:.env -- your-command
```

Demo records report `mocked: true` and are ignored without
`SORREL_LOCAL_DEMO=1`. Do not enable this opt-in in an authoritative workflow.

Resolve and inject secrets via SecretSpec after an approved grant for the actual operation.
For the direct commands below, approve a separate request without `--workflow`;
the earlier workflow-restricted grant only covers `workflow_validate_vault`:

```bash
sorrel secret sync
SORREL_AUTHORITY_CONTEXT="$OPERATOR_AUTHORITY_CONTEXT" sorrel secret set secret_database_url_dev
SORREL_AUTHORITY_CONTEXT="$OPERATOR_AUTHORITY_CONTEXT" sorrel secret run --provider dotenv:.env -- your-command
SORREL_AUTHORITY_CONTEXT="$OPERATOR_AUTHORITY_CONTEXT" sorrel workflow run test
sorrel run list
sorrel env ensure
```

Sorrel supplies an operation-specific SecretSpec access reason by default.
Set `SECRETSPEC_REASON` to a more specific non-empty reason when your audit
policy requires caller context.

Secret resolution and checks use only the selected handles, grouped by provider
and environment profile. Missing unselected secrets do not block a selected
handle. Mixed selections report `"mixed"` in the provider or profile string;
check reports retain each secret's provider attribution. An explicit provider
override applies to every selected profile. Selecting distinct handles with
the same environment-variable name fails before reading values. Composed
secrets must include their dependencies in the same selected provider/profile
group; an excluded dependency is rejected before provider access.

List secret handles without resolving values:

```bash
sorrel secret list --json
```

## Development

```bash
cargo test --workspace
cargo clippy --bin sorrel -- -D warnings
cargo fmt --all -- --check
```

## Isolated lane directories

Two agents can edit ordinary independent directories on different fixed lanes,
sharing one repository identity, immutable object store and authoritative lane
heads. This is filesystem separation for cooperative clients, not a security
sandbox.

```sh
# In an existing standalone workspace; create the inactive lane first.
sorrel lane create --name agent-b
sorrel workspace enable           # compatibility/backup preview; no conversion
sorrel workspace enable --apply   # explicit preflight, backup, then format opt-in
sorrel workspace add <lane-id> ../agent-b  # destination must not exist
sorrel workspace list
# Each agent now runs status/change/merge/checkpoint/undo in its own directory.
```

Enabling is never automatic. Preflight rejects pending merges/journals, malformed
metadata, inconsistent heads and unavailable/corrupt referenced objects. Recover
any pending journal with another command first. Before changing the manifest,
Sorrel durably backs up original mutable metadata to
`.sorrel/workspace-backups/<id>/metadata/`, with file digests and restoration
instructions in `backup.json`. Objects are shared immutable data and are not
copied; temporary files and the lock are excluded. Failed preflight or backup
keeps the original format and metadata. A failed directory creation does not
register ownership; interruption can leave an incomplete, unregistered destination
for operator inspection. It is never silently adopted or overwritten.

The enabled common manifest uses `sorrel.workspace.shared.v1`; linked manifests
use `sorrel.workspace.link.v1`. These are local workspace formats, not protocol or
object versions. CLIs from `v0.1.0-alpha.4` on reject versions they do not know
before command side effects or recovery. **`v0.1.0-alpha.2` does not check the
version and can write to an enabled repository: update every client first.** Standalone repositories keep `sorrel.protocol.v0` and existing behavior.
To restore the pre-enable backup, stop all clients, preserve linked work
separately, verify its file digests, and restore `metadata/` over the original
`.sorrel/` while retaining immutable objects. This restores pre-enable refs and
history, not work recorded after enabling. Do not resume linked clients against a
restored standalone repository.

Each registered directory owns one lane, including the default directory's active
lane when enabled. Switching, duplicate attachment and foreign lane-head
publication are refused. Use `merge <other-lane-id>` to integrate recorded work
into your own lane; the other checkout and unfinished edits remain untouched.
The common repository shares objects, lane/stack registries and heads, change
index, grants, secret references, slices and remotes. Each directory keeps its
own `HEAD`, merge state, stat cache, operation/checkpoint registries, run logs and
preview files. Shared provider paths protect full/selected recording and path
explanation in every directory. Incoming merges, restores and ref publication also
validate provider paths in the receiving directory before writing files or refs;
no provider values or unrecorded files are copied.

Remove or move a linked directory from another directory of the repository. Name
it by id, lane or path:

```sh
sorrel workspace remove agent-b                    # frees the lane
sorrel workspace move agent-b ../agent-b-review
```

`remove` refuses while the directory has unrecorded changes or an unfinished
merge. It deletes the recorded files and lists what it left in place, such as
ignored build output and local secrets; `--delete-ignored` deletes that as well,
except files that appear or change while it runs. On Linux, nothing is removed
while something is mounted in the directory. Elsewhere unmount it yourself first:
`--delete-ignored` leaves other filesystems alone, but recorded files are deleted
wherever they are. The lane is freed before the first file is deleted. If the
command stops after that, delete the rest of the directory yourself; commands that
name it or run in it say so. Recorded work stays on the lane, and the directory's operation log and
checkpoints are kept under `.sorrel/workspace-backups/`. If the directory is
already gone, `remove` only unregisters it. To hand a lane to a new directory,
remove the old one and `workspace add` the lane again.

`move` keeps unrecorded work. If you already moved the directory yourself, for
example to another disk, the same command registers its new place. It refuses a
place inside another Sorrel workspace, which would record the files as its own,
and one where a secrets provider's absolute path would no longer protect the file
it names. The default directory cannot be moved or removed.

One common command lock serializes metadata operations. A typed common journal
stages each file beside its destination and validates workspace registration,
link identity, operation history, exact before/after refs and object closure
before replay. Missing/moved roots, stale links or invalid refs fail closed; they
are not recreated. Recovery completes before the next locked command publishes.
An interrupted change of working files is undone by the next command in the same
directory. Concurrent editing is not an atomic snapshot. Git import/export/sync remain available in the default
directory; linked Git commands are refused before side effects. Changing the lane
of an existing directory, linked Git parity and SDK linkage are not supported.

## Local operations, checkpoints, and undo

```sh
sorrel operation log --json
sorrel checkpoint create before-refactor
sorrel checkpoint list --json
sorrel checkpoint restore before-refactor
sorrel undo
```

HEAD and lane-pointer publications append immutable, digest-verified records in
`.sorrel/operations/`, using the same durable metadata transaction as the refs.
Records contain a version, sequence, previous operation id, UTC timestamp, actual
command action, and before/after active HEAD and affected lane pointers. The log
lists newest first; JSON contains `command`, `mocked`, `repoId`, `count`, and
`operations` entries with `id` and `operation`. Old repositories start with an
empty operation history; existing snapshots and refs need no format migration.

Checkpoints in `.sorrel/checkpoints/` name the current **recorded** HEAD snapshot.
Names contain 1–80 ASCII letters, digits, `.`, `_`, or `-`, excluding `.` and
`..`; a collision is an error. Creation requires a clean working tree and no
pending merge. It does not snapshot unfinished work or save ignored files.
Checkpoint JSON returns `checkpoint` on creation and `checkpoints` plus `count`
on listing. Each checkpoint has `version`, `name`, `head`, and `createdAt`.

Restore puts the checkpoint's snapshot onto the **currently active lane**.
Undo reverses the latest operation that changed active HEAD, including a lane
switch. It refuses initialization and any transition whose saved after-state no
longer matches the affected local refs. Later publications on unrelated lanes
remain intact. Undo itself is a new operation, so a second undo reverses that
undo. Recovery JSON includes `status: "restored"`, `operationId`, `before`,
`after`, and `checkpoint` (the name for restore, otherwise `null`).

Restore and undo require a clean working tree and no pending merge. They validate
the complete graph, recorded paths, and publication destinations before restore,
protect ignored/untracked collisions, and compare current refs before publishing
HEAD. Each recovery appends history and keeps both prior and target snapshots
reachable; it never rewrites the change index or other lane heads. Errors retain
the existing CLI contract: nonzero exit with a diagnostic on stderr.

This is recovery of recorded local snapshot/ref transitions. It does not undo
remote Hub/Git state, grants, external processes, or arbitrary filesystem actions,
and does not back up secrets, ignored, or untracked files. There is no
checkpoint overwrite, deletion, or automatic history pruning in this version.

### Looking before changing something

`lane switch`, `merge <lane>`, `undo` and `checkpoint restore` accept `--dry-run`:

```sh
sorrel merge agent-b --dry-run
```

It makes all checks of the real command, fails where that would, and otherwise
lists the paths that would change. For a merge it also says how it would end. JSON
has `status: "preview"`, `changedPaths` and `diff` as usual, and for a merge
`outcome` (`fastForward`, `merged` or `conflicts`) with the paths in `conflicts`.
Working files, HEAD, lanes and the operation log stay as they are, so it refuses
while an interrupted command has to be undone, which `sorrel status` does. Like
`diff`, a preview can add objects to the store.

### If a command stops while it changes files

Lane switch, pull, merge and its abort, Git import and sync, checkpoint restore
and undo all change working files first and publish HEAD, or the start or end of a
merge, last. If writing a file or publishing fails, the command puts back what
was there before it reports the error. That includes unrecorded work which
`--force` or an abort would have given up, and Unix file permissions.

If the process is killed, the next command does this and says so on stderr.
Commands that only show something, such as `status`, `diff` and `log`, then go
on. All others stop there with an error and do nothing else, because they were
given for other files. Look at `sorrel status` and run them again.

Each file is replaced in one step, so it has either its old or its new content.
There are two exceptions, which are written in place: files on another
filesystem than `.sorrel`, and files with an owner, group, access list or other
extended attributes that a replacement would lose. On macOS and Windows, all
files are written in place. If the process is killed while it writes one of these,
the file is incomplete and treated like one that someone changed.

A file or directory that has to be created or written again comes back for its
owner only if its group or access list would now be another, or if a directory
above it lets in more people than before. The message names it. Access lists are
only noticed on Linux: on macOS and Windows a deleted file comes back with the
one a new file gets, as it does when you switch to another lane and back.

A path with any other content was changed by someone else since: it is left alone
and named in the message. If it had unrecorded contents before, these are copied
to a new directory in `.sorrel/recovered/`, also named there; delete it when you
no longer need it. `.sorrel/RESTORE_STATE` holds what is needed for this,
with copies of unrecorded contents in the private `.sorrel/restore-saved/`; both
are removed when the command is through. If undoing keeps failing, the message
says what to fix; deleting `RESTORE_STATE` keeps the working files exactly as
they are. Copy what you need from `restore-saved` first, because the next command
removes it then.

On a filesystem that ignores case, a snapshot with two paths that differ only in
case is refused before anything changes.

This covers failed writes and killed processes. After a power loss or a crash of
the operating system, file contents that had not reached the disk can be missing.
