//! Integration tests for `sorrel git sync` (colocated Git mirror).

use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::Path;
use tempfile::TempDir;

fn sorrel_json(cwd: &Path, args: &[&str]) -> Value {
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run sorrel");
    assert!(
        output.status.success(),
        "sorrel {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("json stdout")
}

fn git(cwd: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Mirror")
        .env("GIT_AUTHOR_EMAIL", "mirror@example.com")
        .env("GIT_COMMITTER_NAME", "Mirror")
        .env("GIT_COMMITTER_EMAIL", "mirror@example.com")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Sets up a colocated workspace: one Sorrel change exported into `./.git`.
fn colocated_workspace(root: &Path) {
    sorrel_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "first", "--json"]);
    sorrel_json(root, &["git", "export", ".", "--branch", "main", "--json"]);
}

#[test]
fn sync_pulls_new_git_commits_and_fast_forwards() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);

    std::fs::write(root.join("b.txt"), b"bee\n").unwrap();
    git(root, &["add", "b.txt"]);
    git(root, &["commit", "-m", "git side"]);

    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["command"], "git sync");
    assert_eq!(synced["status"], "pulled");
    assert_eq!(synced["importedCommits"], 1);
    assert_eq!(synced["commits"][0]["message"], "git side");

    // HEAD advanced to the imported snapshot and the worktree kept both files.
    let status = sorrel_json(root, &["status", "--json"]);
    assert_eq!(status["worktree"]["dirty"], false);
    assert!(root.join("a.txt").is_file());
    assert!(root.join("b.txt").is_file());

    // A second sync is a no-op.
    let again = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(again["status"], "up-to-date");
}

#[test]
fn sync_deletes_an_ignored_file_that_git_no_longer_has() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path().join("workspace");
    let mirror = temp.path().join("mirror");
    std::fs::create_dir(&root).unwrap();
    sorrel_json(&root, &["init", "--json"]);
    std::fs::write(root.join("kept.log"), b"kept\n").unwrap();
    sorrel_json(&root, &["change", "create", "-m", "log", "--json"]);
    std::fs::write(root.join(".gitignore"), b"*.log\n").unwrap();
    sorrel_json(&root, &["change", "create", "-m", "ignore", "--json"]);
    let mirror_path = mirror.to_str().unwrap();
    sorrel_json(
        &root,
        &["git", "export", mirror_path, "--branch", "main", "--json"],
    );
    git(&mirror, &["rm", "-q", "-f", "--ignore-unmatch", "kept.log"]);
    git(&mirror, &["commit", "-m", "remove it"]);

    let synced = sorrel_json(&root, &["git", "sync", mirror_path, "--json"]);
    assert_eq!(synced["status"], "pulled");
    assert!(!root.join("kept.log").exists());
}

/// `--force` gives up edits, but a secret would not come back.
#[test]
fn force_does_not_delete_a_secret_that_git_names() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init", "-b", "main"]);
    std::fs::write(
        root.join("secretspec.toml"),
        "provider = 'dotenv:.env.dev.example'\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "names a secret"]);
    std::fs::write(root.join(".env.dev.example"), "TOKEN=REAL_SECRET\n").unwrap();
    std::fs::remove_file(root.join("secretspec.toml")).unwrap();
    let id = sorrel_core::ObjectId::for_bytes(b"sorrel.blob.v0\nTOKEN=REAL_SECRET\n");
    let kept = |command: &[&str]| {
        let error = sorrel_error(root, command);
        assert!(error.contains(".env.dev.example is a secret"), "{error}");
        assert!(root.join(".env.dev.example").is_file());
        let store = sorrel_core::FileObjectStore::new(root.join(".sorrel")).unwrap();
        assert!(!sorrel_core::ObjectStore::has(&store, &id).unwrap());
    };
    kept(&["git", "import", ".", "--force"]);
    kept(&["git", "sync", ".", "--force"]);
}

/// The same if the file was recorded before it became a secret.
#[test]
fn force_does_not_delete_a_recorded_file_that_became_a_secret() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    sorrel_json(root, &["init", "--json"]);
    std::fs::write(root.join(".env.dev.example"), "TOKEN=\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "template", "--json"]);
    std::fs::write(
        root.join("secretspec.toml"),
        "provider = 'dotenv:.env.dev.example'\n",
    )
    .unwrap();
    std::fs::write(root.join(".env.dev.example"), "TOKEN=REAL_SECRET\n").unwrap();
    git(root, &["init", "-b", "main"]);
    git(root, &["add", "secretspec.toml"]);
    git(root, &["commit", "-m", "names a secret"]);
    let error = sorrel_error(root, &["git", "import", ".", "--force"]);
    assert!(error.contains(".env.dev.example is a secret"), "{error}");
    // The two histories are unrelated, so this only sets the one of Git aside.
    let synced = sorrel_json(root, &["git", "sync", ".", "--force", "--json"]);
    assert_eq!(synced["status"], "diverged");
    let kept = std::fs::read_to_string(root.join(".env.dev.example")).unwrap();
    assert_eq!(kept, "TOKEN=REAL_SECRET\n");
}

#[test]
fn sync_pushes_new_snapshots_to_git() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);

    std::fs::write(root.join("c.txt"), b"sea\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "sorrel side", "--json"]);

    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert!(synced["createdCommits"].as_u64().unwrap() >= 1);

    let log = git_stdout(root, &["log", "--oneline", "main"]);
    assert!(log.contains("sorrel side"), "git log missing commit: {log}");

    // The colocated index was refreshed: nothing tracked is modified/staged.
    let porcelain = git_stdout(root, &["status", "--porcelain"]);
    let tracked_changes: Vec<&str> = porcelain
        .lines()
        .filter(|line| !line.starts_with("??"))
        .collect();
    assert!(
        tracked_changes.is_empty(),
        "unexpected tracked changes after push: {tracked_changes:?}"
    );

    let again = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(again["status"], "up-to-date");
}

#[test]
fn sync_pulls_into_fresh_workspace() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "-m", "seeded in git"]);
    // `git init` may pick a non-main default branch; normalize.
    git(root, &["branch", "-M", "main"]);

    sorrel_json(root, &["init", "--json"]);
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["status"], "pulled");
    assert_eq!(synced["importedCommits"], 1);
    assert!(root.join("a.txt").is_file());

    let status = sorrel_json(root, &["status", "--json"]);
    assert_eq!(status["worktree"]["dirty"], false);
}

#[test]
fn sync_diverged_parks_lane_then_merge_and_push() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    sorrel_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "first", "--json"]);

    // Mirror lives outside the workspace so snapshots do not capture it.
    let mirror_temp = TempDir::new().expect("mirror temp");
    let mirror = mirror_temp.path().join("mirror");
    sorrel_json(
        root,
        &[
            "git",
            "export",
            mirror.to_str().unwrap(),
            "--branch",
            "main",
            "--json",
        ],
    );

    // Git side gains a commit…
    std::fs::write(mirror.join("b.txt"), b"bee\n").unwrap();
    git(&mirror, &["add", "b.txt"]);
    git(&mirror, &["commit", "-m", "git side"]);

    // …and the Sorrel side gains an independent change.
    std::fs::write(root.join("c.txt"), b"sea\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "sorrel side", "--json"]);

    let synced = sorrel_json(root, &["git", "sync", mirror.to_str().unwrap(), "--json"]);
    assert_eq!(synced["status"], "diverged");
    assert_eq!(synced["importedCommits"], 1);
    assert_eq!(synced["lane"]["name"], "git/main");
    let lane_id = synced["lane"]["id"].as_str().expect("lane id").to_owned();

    // The parked lane merges like any other lane (paths do not conflict).
    let merged = sorrel_json(root, &["merge", &lane_id, "--json"]);
    assert_eq!(merged["status"], "merged");
    assert!(root.join("b.txt").is_file());
    assert!(root.join("c.txt").is_file());

    // The next sync pushes the merge result back to Git.
    let pushed = sorrel_json(root, &["git", "sync", mirror.to_str().unwrap(), "--json"]);
    assert_eq!(pushed["status"], "pushed");
    let log = git_stdout(&mirror, &["log", "--oneline", "main"]);
    assert!(log.contains("sorrel side"), "git log missing commit: {log}");
    assert!(log.contains("git side"), "git log missing commit: {log}");
}

#[test]
fn sync_refuses_dirty_worktree_on_pull() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    sorrel_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "first", "--json"]);

    let mirror_temp = TempDir::new().expect("mirror temp");
    let mirror = mirror_temp.path().join("mirror");
    sorrel_json(
        root,
        &[
            "git",
            "export",
            mirror.to_str().unwrap(),
            "--branch",
            "main",
            "--json",
        ],
    );

    std::fs::write(mirror.join("b.txt"), b"bee\n").unwrap();
    git(&mirror, &["add", "b.txt"]);
    git(&mirror, &["commit", "-m", "git side"]);

    // Uncommitted local edit → pull must refuse without --force.
    std::fs::write(root.join("a.txt"), b"edited\n").unwrap();
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(root)
        .args(["git", "sync", mirror.to_str().unwrap(), "--json"])
        .output()
        .expect("run sorrel");
    assert!(
        !output.status.success(),
        "sync should refuse a dirty worktree"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("uncommitted changes"),
        "unexpected error: {stderr}"
    );
}

/// Runs `sorrel`, asserting failure, and returns its stderr.
fn sorrel_error(cwd: &Path, args: &[&str]) -> String {
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run sorrel");
    assert!(!output.status.success(), "sorrel {args:?} should fail");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn tracked_status(root: &Path) -> Vec<String> {
    git_stdout(root, &["status", "--porcelain", "--untracked-files=no"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn record(root: &Path, path: &str, content: &str, message: &str) {
    std::fs::write(root.join(path), content).unwrap();
    sorrel_json(root, &["change", "create", "-m", message, "--json"]);
}

/// A Sorrel workspace with one change, without Git.
fn plain_workspace(root: &Path) {
    sorrel_json(root, &["init", "--json"]);
    record(root, "a.txt", "one\n", "first");
}

#[test]
fn export_and_sync_leave_a_colocated_checkout_clean() {
    for command in ["export", "sync"] {
        let temp = TempDir::new().expect("temp");
        let root = temp.path();
        colocated_workspace(root);
        // No index refresh by `git status` in between: the export itself must
        // record the files, or `git diff-files` lists every one of them.
        #[cfg(unix)]
        assert_eq!(git_stdout(root, &["diff-files"]), "", "{command}");

        std::fs::create_dir(root.join("dir")).unwrap();
        std::fs::write(root.join("dir/new.txt"), "new\n").unwrap();
        record(root, "a.txt", "two\n", "second");
        sorrel_json(root, &["git", command, "--json"]);

        #[cfg(unix)]
        assert_eq!(git_stdout(root, &["diff-files"]), "", "{command}");
        assert_eq!(tracked_status(root), Vec::<String>::new(), "{command}");
        assert_eq!(git_stdout(root, &["show", ":dir/new.txt"]), "new\n");
        git(root, &["fsck", "--strict"]);
    }
}

#[test]
fn push_keeps_unrelated_staged_work() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    plain_workspace(root);
    let mirror_temp = TempDir::new().expect("mirror temp");
    let mirror = mirror_temp.path();
    let target = mirror.to_str().unwrap();
    sorrel_json(root, &["git", "export", target, "--json"]);

    std::fs::write(mirror.join("staged.txt"), "staged\n").unwrap();
    std::fs::write(mirror.join("later.txt"), "later\n").unwrap();
    git(mirror, &["add", "staged.txt"]);
    git(mirror, &["add", "-N", "later.txt"]);
    record(root, "b.txt", "bee\n", "second");
    sorrel_json(root, &["git", "sync", target, "--json"]);

    assert_eq!(git_stdout(mirror, &["show", ":staged.txt"]), "staged\n");
    assert_eq!(git_stdout(mirror, &["show", ":b.txt"]), "bee\n");
    assert_eq!(
        git_stdout(mirror, &["diff", "--cached", "--name-only"]),
        "staged.txt\n",
        "only the user's own staged file differs from the new commit"
    );
    assert!(git_stdout(mirror, &["status", "--porcelain"]).contains(" A later.txt"));
}

#[test]
fn push_refuses_staged_content_it_would_replace_then_succeeds() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let before = git_stdout(root, &["rev-parse", "main"]);
    std::fs::write(root.join("a.txt"), "staged only\n").unwrap();
    git(root, &["add", "a.txt"]);
    record(root, "a.txt", "two\n", "second");

    for command in ["export", "sync"] {
        let error = sorrel_error(root, &["git", command]);
        assert!(
            error.contains("staged content") && error.contains("a.txt"),
            "{error}"
        );
        assert_eq!(git_stdout(root, &["rev-parse", "main"]), before);
        assert_eq!(git_stdout(root, &["show", ":a.txt"]), "staged only\n");
        assert!(!root.join(".git/index.lock").exists());
    }

    // Staging exactly what was recorded is not a conflict.
    git(root, &["add", "a.txt"]);
    assert_eq!(
        sorrel_json(root, &["git", "sync", "--json"])["status"],
        "pushed"
    );
    assert_eq!(tracked_status(root), Vec::<String>::new());
}

#[test]
fn push_refuses_a_staged_file_where_it_needs_a_directory() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    plain_workspace(root);
    let mirror_temp = TempDir::new().expect("mirror temp");
    let mirror = mirror_temp.path();
    let target = mirror.to_str().unwrap();
    sorrel_json(root, &["git", "export", target, "--json"]);
    std::fs::write(mirror.join("dir"), "a file\n").unwrap();
    git(mirror, &["add", "dir"]);

    std::fs::create_dir(root.join("dir")).unwrap();
    record(root, "dir/inner.txt", "inner\n", "second");
    let error = sorrel_error(root, &["git", "sync", target]);

    assert!(error.contains("staged content"), "{error}");
    assert_eq!(git_stdout(mirror, &["show", ":dir"]), "a file\n");
}

#[test]
fn push_refuses_a_locked_index_and_retries_cleanly() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let before = git_stdout(root, &["rev-parse", "main"]);
    record(root, "a.txt", "two\n", "second");
    std::fs::write(root.join(".git/index.lock"), "").unwrap();

    let error = sorrel_error(root, &["git", "sync"]);
    assert!(error.contains("index.lock"), "{error}");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), before);
    assert!(root.join(".git/index.lock").exists(), "not ours to remove");

    std::fs::remove_file(root.join(".git/index.lock")).unwrap();
    assert_eq!(
        sorrel_json(root, &["git", "sync", "--json"])["status"],
        "pushed"
    );
    assert_eq!(tracked_status(root), Vec::<String>::new());
}

#[test]
fn interrupted_push_is_finished_by_the_next_sync() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let before = git_stdout(root, &["rev-parse", "main"]);
    record(root, "a.txt", "two\n", "second");

    // The commit map cannot be replaced: nothing may have moved.
    let map = root.join(".sorrel/git-map.json");
    let saved = std::fs::read(&map).unwrap();
    std::fs::remove_file(&map).unwrap();
    std::fs::create_dir(&map).unwrap();
    std::fs::write(map.join("blocker"), "").unwrap();
    sorrel_error(root, &["git", "export"]);
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), before);
    std::fs::remove_dir_all(&map).unwrap();
    std::fs::write(&map, &saved).unwrap();

    // Stopped after the map was written but before the branch moved.
    sorrel_json(root, &["git", "sync", "--json"]);
    let pushed = git_stdout(root, &["rev-parse", "main"]);
    git(root, &["reset", "--quiet", "--soft", before.trim()]);
    git(root, &["reset", "--quiet"]);
    let retried = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(retried["status"], "pushed");
    assert_eq!(retried["createdCommits"], 0);
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), pushed);
    assert_eq!(tracked_status(root), Vec::<String>::new());
}

#[test]
fn push_refuses_a_branch_another_worktree_uses() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let linked_temp = TempDir::new().expect("linked temp");
    let linked = linked_temp.path().join("linked");
    git(root, &["checkout", "--quiet", "-b", "other"]);
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            linked.to_str().unwrap(),
            "main",
        ],
    );
    record(root, "a.txt", "two\n", "second");
    let before = git_stdout(root, &["rev-parse", "main"]);

    let error = sorrel_error(root, &["git", "export", "--branch", "main"]);
    assert!(
        error.contains("checked out") && error.contains("linked"),
        "{error}"
    );
    git(&linked, &["checkout", "--quiet", "--detach"]);
    std::fs::create_dir(root.join(".git/worktrees/linked/rebase-merge")).unwrap();
    std::fs::write(
        root.join(".git/worktrees/linked/rebase-merge/head-name"),
        "refs/heads/main\n",
    )
    .unwrap();
    let error = sorrel_error(root, &["git", "export", "--branch", "main"]);
    assert!(error.contains("being rebased"), "{error}");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), before);

    std::fs::remove_dir_all(root.join(".git/worktrees/linked/rebase-merge")).unwrap();
    sorrel_json(root, &["git", "export", "--branch", "main", "--json"]);
    assert_ne!(git_stdout(root, &["rev-parse", "main"]), before);
}

#[test]
fn a_linked_worktree_destination_gets_its_own_index_updated() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    plain_workspace(root);
    let repo_temp = TempDir::new().expect("repo temp");
    let main_checkout = repo_temp.path().join("main");
    let linked = repo_temp.path().join("linked");
    let target = linked.to_str().unwrap();
    sorrel_json(
        root,
        &["git", "export", main_checkout.to_str().unwrap(), "--json"],
    );
    git(
        &main_checkout,
        &["worktree", "add", "--quiet", "-b", "feature", target],
    );
    record(root, "b.txt", "bee\n", "second");

    let pushed = sorrel_json(root, &["git", "sync", target, "--json"]);

    assert_eq!(pushed["branch"], "feature");
    assert_eq!(
        git_stdout(&linked, &["diff", "--cached", "--name-only"]),
        ""
    );
    assert_eq!(git_stdout(&linked, &["show", ":b.txt"]), "bee\n");
    assert_eq!(tracked_status(&main_checkout), Vec::<String>::new());
}

#[test]
fn the_default_branch_is_the_one_checked_out_at_the_destination() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    plain_workspace(root);
    let repos = TempDir::new().expect("repos");

    let checkout = repos.path().join("checkout");
    git(
        repos.path(),
        &["init", "--quiet", "--initial-branch=trunk", "checkout"],
    );
    let exported = sorrel_json(
        root,
        &["git", "export", checkout.to_str().unwrap(), "--json"],
    );
    assert_eq!(exported["branch"], "trunk");
    let bare = repos.path().join("bare.git");
    git(
        repos.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=release",
            "bare.git",
        ],
    );
    let exported = sorrel_json(root, &["git", "export", bare.to_str().unwrap(), "--json"]);
    assert_eq!(exported["branch"], "release");

    // HEAD -> alias -> trunk is a checkout of trunk.
    git(
        &checkout,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/trunk"],
    );
    git(&checkout, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    record(root, "b.txt", "bee\n", "second");
    let synced = sorrel_json(root, &["git", "sync", checkout.to_str().unwrap(), "--json"]);
    assert_eq!(synced["branch"], "trunk");
    assert_eq!(
        git_stdout(&checkout, &["diff", "--cached", "--name-only"]),
        ""
    );

    git(&checkout, &["checkout", "--quiet", "--detach"]);
    let map = std::fs::read(root.join(".sorrel/git-map.json")).unwrap();
    for command in ["export", "sync"] {
        let error = sorrel_error(root, &["git", command, checkout.to_str().unwrap()]);
        assert!(
            error.contains("detached") && error.contains("--branch"),
            "{error}"
        );
    }
    assert_eq!(
        std::fs::read(root.join(".sorrel/git-map.json")).unwrap(),
        map
    );
}

#[test]
fn sync_uses_only_the_destination_itself() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let parent_tip = git_stdout(root, &["rev-parse", "main"]);

    // An empty directory inside a checkout is a new mirror, not that checkout.
    let nested = root.join("empty-mirror");
    std::fs::create_dir(&nested).unwrap();
    let synced = sorrel_json(root, &["git", "sync", "empty-mirror", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert!(nested.join(".git").is_dir());
    std::fs::remove_dir_all(&nested).unwrap();

    // Inherited GIT_* variables (for example inside a hook) do not redirect it.
    let other = TempDir::new().expect("other");
    git(other.path(), &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(other.path().join("other.txt"), "other\n").unwrap();
    git(other.path(), &["add", "."]);
    git(other.path(), &["commit", "--quiet", "-m", "other"]);
    let other_tip = git_stdout(other.path(), &["rev-parse", "HEAD"]);
    record(root, "a.txt", "two\n", "second");
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .env("GIT_DIR", other.path().join(".git"))
        .env("GIT_WORK_TREE", other.path())
        .env("GIT_INDEX_FILE", other.path().join(".git/index"))
        .args(["git", "sync", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(git_stdout(root, &["rev-parse", "main"]), parent_tip);
    assert_eq!(tracked_status(root), Vec::<String>::new());
    assert_eq!(git_stdout(other.path(), &["rev-parse", "HEAD"]), other_tip);
    assert_eq!(git_stdout(other.path(), &["ls-files"]), "other.txt\n");
}

#[test]
fn export_refuses_a_destination_workspace_with_a_pending_merge() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    plain_workspace(root);
    for with_git in [true, false] {
        let other = TempDir::new().expect("other");
        if with_git {
            git(other.path(), &["init", "--quiet"]);
        }
        std::fs::create_dir(other.path().join(".sorrel")).unwrap();
        std::fs::write(other.path().join(".sorrel/MERGE_STATE"), "{}").unwrap();

        for command in ["export", "sync"] {
            let error = sorrel_error(root, &["git", command, other.path().to_str().unwrap()]);
            assert!(error.contains("a merge is in progress in"), "{error}");
            assert!(!other.path().join("a.txt").exists());
            assert_eq!(other.path().join(".git").exists(), with_git);
        }
    }
}

#[test]
fn exporting_elsewhere_keeps_the_first_mirror_in_sync() {
    let source_temp = TempDir::new().expect("source temp");
    let source = source_temp.path();
    git(source, &["init", "--quiet", "-b", "main"]);
    std::fs::write(source.join("a.txt"), "one\n").unwrap();
    git(source, &["add", "a.txt"]);
    // The body is not part of a snapshot, so a new export gets another SHA.
    git(source, &["commit", "--quiet", "-m", "first", "-m", "body"]);
    let original = git_stdout(source, &["rev-parse", "main"]);

    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let from = source.to_str().unwrap();
    sorrel_json(root, &["init", "--json"]);
    sorrel_json(root, &["git", "sync", from, "--json"]);
    record(root, "a.txt", "two\n", "second");

    // A failed export and a successful one, both to another repository.
    let other_temp = TempDir::new().expect("other temp");
    let other = other_temp.path();
    let to = other.to_str().unwrap();
    git(other, &["init", "--quiet", "-b", "main"]);
    let lock = other.join(".git/refs/heads/main.lock");
    std::fs::write(&lock, "").unwrap();
    sorrel_error(root, &["git", "export", to, "--branch", "main"]);
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(
        sorrel_json(root, &["git", "sync", from, "--json"])["status"],
        "pushed"
    );
    assert_eq!(
        git_stdout(source, &["rev-parse", "main~1"]),
        original,
        "the mirror's own history continues"
    );
    sorrel_json(root, &["git", "export", to, "--branch", "main", "--json"]);

    // Both repositories keep advancing from their own commits, even once the
    // second one also holds the first one's.
    git(other, &["fetch", "--quiet", from, "main:refs/heads/theirs"]);
    record(root, "a.txt", "three\n", "third");
    for mirror in [to, from, to] {
        let status = &sorrel_json(root, &["git", "sync", mirror, "--json"])["status"];
        assert!(status == "pushed" || status == "up-to-date", "{status}");
    }
    assert_eq!(git_stdout(other, &["rev-list", "--count", "main"]), "3\n");
    assert_eq!(git_stdout(source, &["rev-list", "--count", "main"]), "3\n");
}

#[test]
fn a_mirror_that_fetched_another_ones_commits_still_fast_forwards() {
    let source_temp = TempDir::new().expect("source temp");
    let source = source_temp.path();
    git(source, &["init", "--quiet", "-b", "main"]);
    std::fs::write(source.join("a.txt"), "one\n").unwrap();
    git(source, &["add", "a.txt"]);
    git(source, &["commit", "--quiet", "-m", "first", "-m", "body"]);
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let from = source.to_str().unwrap();
    sorrel_json(root, &["init", "--json"]);
    sorrel_json(root, &["git", "sync", from, "--json"]);
    let other_temp = TempDir::new().expect("other temp");
    let other = other_temp.path();
    let to = other.to_str().unwrap();
    sorrel_json(root, &["git", "export", to, "--branch", "main", "--json"]);
    let first = git_stdout(other, &["rev-parse", "main"]);

    // The second commit reaches `other` as an object before its own sync.
    record(root, "a.txt", "two\n", "second");
    sorrel_json(root, &["git", "sync", from, "--json"]);
    git(other, &["fetch", "--quiet", from, "main:refs/heads/theirs"]);
    let synced = sorrel_json(root, &["git", "sync", to, "--json"]);

    assert_eq!(synced["status"], "pushed");
    assert_eq!(git_stdout(other, &["rev-parse", "main~1"]), first);
    assert_eq!(git_stdout(other, &["show", "main:a.txt"]), "two\n");
    assert_eq!(
        sorrel_json(root, &["git", "sync", from, "--json"])["status"],
        "up-to-date"
    );
}

#[test]
fn parking_a_diverged_tip_keeps_a_lane_that_holds_other_work() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let lane = sorrel_json(root, &["lane", "create", "--name", "git/main", "--json"]);
    let lane = lane["lane"]["id"]
        .as_str()
        .or_else(|| lane["object"]["id"].as_str())
        .expect("lane id")
        .to_owned();
    sorrel_json(root, &["lane", "switch", &lane, "--json"]);
    record(root, "mine.txt", "mine\n", "work on that lane");
    let head = root.join(".sorrel/heads").join(&lane);
    let mine = std::fs::read(&head).unwrap();
    sorrel_json(root, &["lane", "switch", "lane_main", "--json"]);

    record(root, "ours.txt", "ours\n", "ours");
    std::fs::remove_file(root.join("ours.txt")).unwrap();
    std::fs::write(root.join("b.txt"), "git\n").unwrap();
    git(root, &["add", "b.txt"]);
    git(root, &["commit", "--quiet", "-m", "git side"]);
    std::fs::remove_file(root.join("b.txt")).unwrap();
    std::fs::write(root.join("ours.txt"), "ours\n").unwrap();
    for _ in 0..2 {
        let synced = sorrel_json(root, &["git", "sync", "--json"]);
        assert_eq!(synced["status"], "diverged");
        assert_ne!(synced["lane"]["id"], lane.as_str());
        let name = synced["lane"]["name"].as_str().unwrap();
        assert!(name.starts_with("git/main-"), "{name}");
        assert_eq!(std::fs::read(&head).unwrap(), mine);
    }

    // A stray copy of the parked lane's id under another name is not used.
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    let parked = synced["lane"]["id"].as_str().unwrap();
    let stray = json!({"kind": "Lane", "id": parked, "name": "stray"});
    let stray_path = root.join(".sorrel/lanes/00.json");
    std::fs::write(&stray_path, stray.to_string()).unwrap();
    sorrel_json(root, &["git", "sync", "--json"]);
    let parked_path = root.join(format!(".sorrel/lanes/{parked}.json"));
    let kept: Value = serde_json::from_slice(&std::fs::read(parked_path).unwrap()).unwrap();
    assert_eq!(kept["name"], synced["lane"]["name"]);
    std::fs::remove_file(stray_path).unwrap();

    // A damaged record that names another lane must not redirect the tip there.
    let record_path = root.join(format!(".sorrel/lanes/{lane}.json"));
    let mut entry: Value = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    entry["id"] = "lane_main".into();
    std::fs::write(&record_path, entry.to_string()).unwrap();
    let main = std::fs::read(root.join(".sorrel/heads/lane_main")).unwrap();
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "sync"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("does not match its filename"), "{error}");
    let unchanged = std::fs::read(root.join(".sorrel/heads/lane_main")).unwrap();
    assert_eq!(unchanged, main);
}
