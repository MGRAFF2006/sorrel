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
3. Writes `.sorrel/git-map.json`, then moves the branch
4. Reuses mapped SHAs on subsequent exports (idempotent)

Flags:

| Flag | Meaning |
| --- | --- |
| `--branch <name>` | Branch to update (default: the branch checked out in the destination, or `main` for a new repository) |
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

### Updating a branch that is checked out

If the exported branch is checked out at the destination, its Git index moves
with it, so `git status` does not show the export reversed as staged changes.
Working-tree files are not changed. In a colocated checkout they already have
the exported contents; in a separate mirror they keep their previous contents
and show as modified until you update them in Git.

- Paths the export does not change keep whatever you staged. Staged content at
  a path the export changes must already equal the old or the exported version;
  otherwise the export stops and names the paths.
- The export holds Git's `index.lock` while it works. It stops if the lock
  already exists, during a merge, rebase or similar operation in that checkout,
  and in a sparse checkout.
- It also stops if another worktree has the branch checked out or is rebasing
  or bisecting it, as Git's own branch commands do.

If any of these stop the export, the branch and index stay unchanged. If the
process is killed part-way, run the export or sync again: it completes or
discards the unfinished step and keeps your staged work. Until then Git reports
that `index.lock` exists. A kill in the instant Git writes the branch itself can
also leave `.git/refs/heads/<branch>.lock`, as with any Git command; if the
retry reports it, delete that file once no Git process is running there.

### Which repository and branch

The destination is always the repository at the given path. Parent directories
and `GIT_DIR`-style environment variables are ignored, and a Git directory
whose checkout is elsewhere, or with damaged metadata, is refused.

Without `--branch`, export and sync use the branch checked out there. For a
bare repository that is the branch its `HEAD` names, and for a path without a
repository it is `main`. A detached `HEAD` has no default; pass `--branch`.

Exporting into another Sorrel workspace is refused while that workspace has a
pending merge.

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

If a lane with that name already holds other work, it stays as it is and the Git
tip is parked on `git/<branch>-<snapshot>` instead.

Notes:

- Sync is fast-forward only on each side; it never rewrites existing Git
  commits or Sorrel snapshots.
- Bootstrap cases work too: a missing Git branch is created from Sorrel
  history, and a fresh (empty) Sorrel workspace adopts the Git history.
- Pulling refuses to overwrite uncommitted working-tree changes unless
  `--force` is passed.
- A push follows the same rules as export for a
  [checked-out branch](#updating-a-branch-that-is-checked-out).

Flags:

| Flag | Meaning |
| --- | --- |
| `--branch <name>` | Git branch to keep in sync (default: the branch checked out in the mirror, or `main` for a new repository) |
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
