# Git bridge — import, export, and colocated sync

Move history between a normal Git repository and a Sorrel workspace, and keep
a colocated mirror in sync with `sorrel git sync`.

## Prerequisites

- A Git checkout (or bare repo) on disk
- `sorrel` built against a `sorrel-core` rev that includes `git_import` / `git_export`

```bash
cargo build
SORREL=target/debug/sorrel
```

## Import

From inside a Git working tree (or pass an explicit path):

```bash
cd /path/to/git-repo
$SORREL git import
# or: $SORREL git import /path/to/git-repo --ref HEAD --limit 10
```

What happens:

1. Creates `.sorrel/` if missing (`sorrel init`)
2. Walks commits reachable from `--ref` (default `HEAD`) via libgit2
3. Writes Sorrel blobs/trees/snapshots and Change objects
4. Preflights and restores the working tree
5. Appends `.sorrel/changes.index` and writes `.sorrel/git-map.json`
6. Advances HEAD to the imported tip after restoration succeeds

Flags:

| Flag | Meaning |
| --- | --- |
| `--ref <name>` | Git ref to import (default `HEAD`) |
| `--limit <n>` | Import at most N newest commits |
| `--force` | Allow dirty worktree or overwrite existing `git-map.json` |
| `--json` | Structured output |

Refuse without `--force` when the working tree is dirty relative to HEAD, or when
`.sorrel/git-map.json` already exists.

Current source also checks a first colocated import against the selected Git
commit, so creating Sorrel metadata does not authorize overwriting Git edits.
An empty workspace left after rejection can be retried after recording those
edits. Protected `.env` paths and provider files configured in the source
checkout or in each selected commit are rejected before any blobs are copied,
including when importing a bare repository or an older ref.
This is not a credential scanner; audit other committed files before uploading.

## Export

Export the current HEAD (or `--snapshot`) into a Git repository:

```bash
$SORREL git export ./mirror.git --branch main
# or: $SORREL git export . --force   # update a colocated .git
```

What happens:

1. Walks Sorrel snapshot ancestors of the tip (parents before children)
2. Writes Git trees/commits for snapshots not already in `git-map.json`
3. Updates the named branch and refreshes `.sorrel/git-map.json`
4. Reuses mapped SHAs on subsequent exports (idempotent)

Flags:

| Flag | Meaning |
| --- | --- |
| `--branch <name>` | Branch to update (default: the branch checked out in the destination repository, else `main`) |
| `--snapshot <id>` | Snapshot tip (default HEAD) |
| `--force` | Allow a non-fast-forward update of the destination branch |
| `--json` | Structured output |

An existing branch must be an ancestor of the actual exported Git commit (or
already equal to it), regardless of whether a mapping exists. If Git gained
commits independently, import or sync them before exporting, or explicitly use
`--force` to discard that branch history. A stale map or a map from another
destination does not authorize an overwrite. Failed ancestry checks leave the
destination branch and Sorrel mapping unchanged; newly generated Git objects
may remain unreachable in the destination object database.

When the destination is a non-bare repository with no commits yet (for example
right after `git init`), export, and the first `git sync` push, also check out
the exported commit. Existing files at exported paths must already have the
exported contents: otherwise the export stops before creating the branch and
lists those paths, so unrecorded edits in a colocated checkout or files in a
fresh mirror are never overwritten. Record, move or remove them, then export
again. The export also stops if the Git index already has staged entries;
commit them in Git, or keep a copy of any staged content you still need before
unstaging it with `git rm -r --cached .`.
Only missing files are written, with the exported bytes and no Git checkout
filters; existing identical files and files outside the exported tree are left
untouched. Exported paths that are unsafe as file names (such as `..` or an
alias of `.git`), and Git symlinks or submodules, are refused. Files are written
before the branch, HEAD and index change: if a write fails, for example because
a file appeared at that path meanwhile or the disk is full, the destination
stays without commits, the complete files already written stay in place, and
the file being written is removed. Fix the cause and export again to finish the
checkout. One incomplete file can remain if the export process is killed while
writing, or if removing it fails (the error then names the file); move it aside
before exporting again.

When the updated branch is checked out in the destination itself, export also
updates that checkout's Git index to the new commit, leaving its working tree
and every other ref untouched, so Git does not present the previous tree as
staged changes. Unstaged working-tree differences from the new commit still
show in `git status`. To keep staged Git content and in-progress Git work safe,
export checks the destination before it moves any ref and refuses:

- when the destination is a Git administrative directory (`.git`, a directory
  inside it, or a linked worktree's `.git/worktrees/<id>`) instead of a work
  tree or bare repository; export to the checkout itself;
- while any worktree of the repository, detached ones and ones on unrelated
  branches included, has a Git operation in progress (rebase, `git am`,
  merge, cherry-pick or revert, including a paused cherry-pick or revert
  sequence, or bisect) or a locked index (`index.lock`), because finishing or
  aborting the operation may rewrite or restore any branch and a locked index
  cannot be updated; finish or abort it, or wait for the Git command holding
  the lock, first. Export only checks that this state exists and does not
  read it, so `--branch` does not avoid this refusal;
- while a linked worktree's metadata has no usable `gitdir` backlink; run
  `git worktree repair` in that checkout, or `git worktree prune`;
- while the branch is checked out in a different worktree (for example of a
  bare destination), even if it is still unborn there, because export does
  not update that worktree's index; switch that worktree to another branch
  first;
- while the branch is checked out in the destination and its index has
  staged changes against the branch tip, including gitlinks (whatever
  `diff.ignoreSubmodules` says) and `git add -N` intent-to-add entries; commit
  or unstage them in Git first;
- while the branch is checked out in the destination in a sparse checkout, or
  its index has entries marked skip-worktree, assume-unchanged or unmerged,
  which the index update cannot keep; restore a full checkout first
  (`git sparse-checkout disable`).

The last three refusals do not apply to a branch that is not checked out, so
`--branch` can update such a branch instead. The index update keeps anything
staged while the export ran.

The index update runs after the branch and `.sorrel/git-map.json` have
moved. If it fails (for example because an entry staged meanwhile conflicts
with the exported change), or is skipped because the destination switched
away from the branch while export ran, export and sync exit with an error and
nothing is rolled back or retried. The error names the branch and its new
commit, says that the destination's index was not updated (it still matches
the previous tip plus anything staged since), and includes Git's message.
Check `git status` and `git diff --cached` in the destination. If the branch is
still checked out and nothing else is staged, `git read-tree <new commit>`
updates only the index; `git reset` does the same but also unstages anything
else staged, keeping working-tree files. Do not switch branches in the
destination while export runs: the index update only checks that the branch
is still checked out just before it runs, so a switch at that moment can
leave the newly checked-out branch with the exported commit's index.

To inspect an existing destination, export and sync run the `git` executable,
which must be Git 2.13 or newer (for `git rev-parse --absolute-git-dir`), and
stop if it is not available.

## Colocated sync

Once a mapping exists (created by `git import` or `git export`), `sorrel git
sync` keeps the two histories aligned in either direction:

```bash
# colocated: .sorrel/ and .git/ share one working tree
$SORREL git sync
# or a mirror in another directory
$SORREL git sync /path/to/mirror --branch main
```

What happens, depending on which side moved:

| State | Result |
| --- | --- |
| Neither side moved | `up-to-date`, nothing written |
| Git gained commits | Incremental import (only new commits), HEAD fast-forwards, `pulled` |
| Sorrel gained snapshots | Incremental export, branch advances, `pushed` |
| Both moved | New Git commits are imported and parked on lane `git/<branch>`; `diverged` |

On `diverged`, resolve with a normal merge and sync again:

```bash
$SORREL merge <laneId>   # lane id from the sync output (`git/<branch>`)
$SORREL git sync
```

Notes:

- Sync is fast-forward only on each side; it never rewrites existing Git
  commits or Sorrel snapshots.
- Bootstrap cases work too: a missing Git branch is created from Sorrel
  history, and a fresh (empty) Sorrel workspace adopts the Git history.
- Pulling refuses to overwrite uncommitted working-tree changes unless
  `--force` is passed.
- When the synced branch is checked out, a push updates the Git index to the
  new commit so Git shows no staged reversal of it. A push applies the same
  safeguards as export (see above): for example, it refuses while any
  worktree has a Git operation in progress or a locked index, while another
  worktree has the branch checked out, or while the checked-out branch's index
  has staged changes or the checkout is sparse. It also finishes an index
  update an earlier export or sync left pending before comparing the two
  sides.

Flags:

| Flag | Meaning |
| --- | --- |
| `--branch <name>` | Git branch to keep in sync (default: the branch checked out in that repository, else `main`) |
| `--force` | Restore the working tree even when it has uncommitted changes |
| `--json` | Structured output (`status`: `up-to-date` / `pulled` / `pushed` / `diverged`) |

## Verify

```bash
$SORREL log
$SORREL status
$SORREL git export ./out.git --json
git -C ./out.git log --oneline
```

## Notes

- Symlinks and submodule gitlinks are rejected on import
- When `.sorrel/` is not yet initialized, `git import` first checks, without
  creating anything, that the path is a Git repository, the ref exists, the
  selected history holds no entries the import cannot represent, and (in a
  colocated checkout, without `--force`) the files match the imported ref. If
  one of these fails, no `.sorrel/` is created, so fix the cause and run the
  import again. A failure after the workspace is created (for example restore
  refusing to overwrite an untracked file, or a file that cannot be written)
  keeps the new workspace and any recovery state; resolve the reported problem
  and import again. If restore stopped partway, before the import published a
  Sorrel HEAD, the files it had written are untracked in that workspace: move
  them aside, then run `git import --force`. If the failure came later (for
  example a durability error while publishing HEAD), the files may already be
  tracked, or become tracked when the next command recovers the interrupted
  metadata commit; run `sorrel status` before moving anything.
- Merge commits are imported/exported; Change base uses the first parent on import
- Mapping under `.sorrel/git-map.json` links Git SHAs ↔ Sorrel snapshot ids
- Export keeps one flat current mapping rather than embedding earlier map files.
  Existing nested `previous` archives are ignored when loading export/sync maps;
  the next export drops the archive while preserving the current mapping.
