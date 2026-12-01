//! Integration tests for `sorrel git sync` (colocated Git mirror).

use assert_cmd::Command;
use serde_json::Value;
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

#[test]
fn sync_and_export_default_to_the_checked_out_branch() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    sorrel_json(root, &["git", "import", "--json"]);

    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(synced["branch"], "master");

    // The checked-out branch advanced; no unrelated `main` branch appeared,
    // and Git sees the recorded file as committed rather than modified.
    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", "master"]).trim(),
        "second"
    );
    assert_eq!(git_stdout(root, &["branch", "--list", "main"]).trim(), "");
    assert_eq!(
        git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
        ""
    );

    std::fs::write(root.join("a.txt"), b"three\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "third", "--json"]);
    let exported = sorrel_json(root, &["git", "export", "--json"]);
    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", "master"]).trim(),
        "third"
    );
    assert_eq!(git_stdout(root, &["branch", "--list", "main"]).trim(), "");
    assert_eq!(exported["command"], "git export");
    // Moving the checked-out branch refreshes the Git index too: no staged
    // reversal of the exported change is left for a plain `git commit`.
    assert_eq!(
        git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
        ""
    );
}

/// Runs `sorrel` expecting failure and returns its stderr.
fn sorrel_failure(cwd: &Path, args: &[&str]) -> String {
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run sorrel");
    assert!(
        !output.status.success(),
        "sorrel {args:?} unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn default_branch_ignores_a_tag_with_the_same_name() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(
        root,
        &["init", "--quiet", "--initial-branch", "topic/slash"],
    );
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    git(root, &["tag", "topic/slash"]);
    sorrel_json(root, &["git", "import", "--json"]);

    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["branch"], "topic/slash");

    std::fs::write(root.join("a.txt"), b"three\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "third", "--json"]);
    let exported = sorrel_json(root, &["git", "export", "--json"]);
    assert_eq!(exported["branch"], "topic/slash");

    assert_eq!(
        git_stdout(
            root,
            &["log", "-1", "--format=%s", "refs/heads/topic/slash"]
        )
        .trim(),
        "third"
    );
    assert_eq!(
        git_stdout(root, &["for-each-ref", "refs/heads/heads"]).trim(),
        ""
    );
}

#[test]
fn default_branch_comes_from_the_destination_not_an_inherited_git_dir() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let dest_temp = TempDir::new().expect("dest");
    let dest = dest_temp.path();
    let other_temp = TempDir::new().expect("other");
    let other = other_temp.path();
    git(dest, &["init", "--quiet", "--initial-branch", "trunk"]);
    git(other, &["init", "--quiet", "--initial-branch", "elsewhere"]);

    sorrel_json(source, &["init", "--json"]);
    std::fs::write(source.join("a.txt"), b"one\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "first", "--json"]);

    let run = |args: &[&str]| -> Value {
        let output = Command::cargo_bin("sorrel")
            .expect("sorrel binary")
            .current_dir(source)
            .env("GIT_DIR", other.join(".git"))
            .args(args)
            .output()
            .expect("run sorrel");
        assert!(
            output.status.success(),
            "sorrel {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("json stdout")
    };
    let dest_arg = dest.to_str().unwrap();
    let exported = run(&["git", "export", dest_arg, "--json"]);
    assert_eq!(exported["branch"], "trunk");

    std::fs::write(source.join("a.txt"), b"two\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "second", "--json"]);
    let synced = run(&["git", "sync", dest_arg, "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(synced["branch"], "trunk");

    assert_eq!(
        git_stdout(dest, &["log", "-1", "--format=%s", "refs/heads/trunk"]).trim(),
        "second"
    );
    assert_eq!(
        git_stdout(dest, &["for-each-ref", "--format=%(refname)", "refs/heads"]).trim(),
        "refs/heads/trunk"
    );
    assert_eq!(git_stdout(other, &["for-each-ref"]).trim(), "");
}

#[test]
fn sync_and_export_refuse_to_move_a_checked_out_branch_over_staged_changes() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    sorrel_json(root, &["git", "import", "--json"]);

    // Staged-only Git content that differs from both the old and the new tip.
    std::fs::write(root.join("a.txt"), b"staged\n").unwrap();
    git(root, &["add", "a.txt"]);
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/master"]);

    for args in [
        &["git", "sync", "--json"][..],
        &["git", "export", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("staged changes"),
            "unexpected error: {stderr}"
        );
        assert_eq!(
            git_stdout(root, &["rev-parse", "refs/heads/master"]),
            before
        );
        assert_eq!(git_stdout(root, &["show", ":a.txt"]), "staged\n");
    }

    // Once Git's staging is cleared, sync moves the branch and the index.
    git(root, &["reset", "--quiet"]);
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(
        git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
        ""
    );
}

#[test]
fn sync_and_export_see_staged_gitlinks_despite_ignore_submodules_config() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    sorrel_json(root, &["git", "import", "--json"]);

    // A staged new gitlink that `diff.ignoreSubmodules=all` hides from a
    // plain `git diff --cached`.
    git(root, &["config", "diff.ignoreSubmodules", "all"]);
    let tip = git_stdout(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},sub", tip.trim()),
        ],
    );
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);

    for args in [
        &["git", "sync", "--json"][..],
        &["git", "export", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("staged changes"),
            "unexpected error: {stderr}"
        );
        assert_eq!(git_stdout(root, &["rev-parse", "refs/heads/master"]), tip);
        assert!(
            git_stdout(root, &["ls-files", "--stage", "--", "sub"]).starts_with("160000 "),
            "the staged gitlink is kept"
        );
    }
}

#[test]
fn sync_and_export_refuse_to_move_a_branch_during_a_git_merge() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    git(root, &["switch", "--quiet", "-c", "side"]);
    git(
        root,
        &["commit", "--quiet", "--allow-empty", "-m", "side work"],
    );
    git(root, &["switch", "--quiet", "master"]);
    sorrel_json(root, &["git", "import", "--json"]);

    // A merge whose index still matches the branch tip.
    git(
        root,
        &[
            "merge",
            "--quiet",
            "-s",
            "ours",
            "--no-ff",
            "--no-commit",
            "side",
        ],
    );
    assert!(root.join(".git/MERGE_HEAD").is_file());
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/master"]);

    for args in [
        &["git", "sync", "--json"][..],
        &["git", "export", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("merge is in progress"),
            "unexpected error: {stderr}"
        );
        assert_eq!(
            git_stdout(root, &["rev-parse", "refs/heads/master"]),
            before
        );
        assert!(root.join(".git/MERGE_HEAD").is_file(), "the merge is kept");
    }
}

#[test]
fn export_refuses_a_branch_checked_out_in_a_linked_worktree() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let bare_temp = TempDir::new().expect("bare");
    let bare = bare_temp.path();
    let linked_temp = TempDir::new().expect("linked");
    let linked = linked_temp.path().join("checkout");
    git(
        bare,
        &["init", "--quiet", "--bare", "--initial-branch", "trunk"],
    );

    sorrel_json(source, &["init", "--json"]);
    std::fs::write(source.join("a.txt"), b"one\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "first", "--json"]);
    let bare_arg = bare.to_str().unwrap();
    let exported = sorrel_json(source, &["git", "export", bare_arg, "--json"]);
    assert_eq!(exported["branch"], "trunk");
    git(
        bare,
        &[
            "worktree",
            "add",
            "--quiet",
            linked.to_str().unwrap(),
            "trunk",
        ],
    );

    std::fs::write(source.join("a.txt"), b"two\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(bare, &["rev-parse", "refs/heads/trunk"]);
    for args in [
        &["git", "export", bare_arg, "--json"][..],
        &["git", "sync", bare_arg, "--json"][..],
    ] {
        let stderr = sorrel_failure(source, args);
        assert!(
            stderr.contains("is checked out in the worktree"),
            "unexpected error: {stderr}"
        );
        assert_eq!(git_stdout(bare, &["rev-parse", "refs/heads/trunk"]), before);
        assert_eq!(git_stdout(&linked, &["status", "--porcelain"]).trim(), "");
    }

    // With the worktree on another branch, the export goes through.
    git(&linked, &["switch", "--quiet", "--detach"]);
    let exported = sorrel_json(source, &["git", "export", bare_arg, "--json"]);
    assert_eq!(exported["branch"], "trunk");
    assert_eq!(
        git_stdout(bare, &["log", "-1", "--format=%s", "trunk"]).trim(),
        "second"
    );
}

#[test]
fn export_into_an_existing_repository_requires_the_git_executable() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let empty_path = TempDir::new().expect("empty PATH");
    colocated_workspace(root);
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/main"]);

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(root)
        .env("PATH", empty_path.path())
        .args(["git", "export", "--json"])
        .output()
        .expect("run sorrel");
    assert!(!output.status.success(), "export must not skip the guard");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("could not run git"),
        "unexpected error: {stderr}"
    );
    assert_eq!(git_stdout(root, &["rev-parse", "refs/heads/main"]), before);
}

/// A colocated Git checkout on `master` with one imported commit (`a.txt`).
fn imported_checkout(root: &Path) {
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    sorrel_json(root, &["git", "import", "--json"]);
}

#[test]
fn export_refuses_a_branch_that_a_detached_worktree_is_rebasing() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let linked_temp = TempDir::new().expect("linked");
    let linked = linked_temp.path().join("checkout");
    imported_checkout(root);
    git(root, &["branch", "topic"]);
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            linked.to_str().unwrap(),
            "topic",
        ],
    );
    // An interactive rebase of `topic` stopped at a `break`: Git lists the
    // worktree as detached, but `git rebase --abort` would reset `topic`.
    let status = std::process::Command::new("git")
        .args(["rebase", "--quiet", "-i", "HEAD"])
        .current_dir(&linked)
        .env("GIT_SEQUENCE_EDITOR", "echo break >")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git rebase stopped at the break");
    assert_eq!(
        git_stdout(&linked, &["branch", "--show-current"]).trim(),
        ""
    );

    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/topic"]);
    for args in [
        &["git", "export", "--branch", "topic", "--json"][..],
        &["git", "sync", "--branch", "topic", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("rebase is in progress"),
            "unexpected error: {stderr}"
        );
        assert_eq!(git_stdout(root, &["rev-parse", "refs/heads/topic"]), before);
    }

    // The state directory alone refuses: nothing in it is parsed.
    std::fs::remove_file(root.join(".git/worktrees/checkout/rebase-merge/head-name")).unwrap();
    let stderr = sorrel_failure(root, &["git", "export", "--branch", "topic", "--json"]);
    assert!(
        stderr.contains("rebase is in progress"),
        "unexpected error: {stderr}"
    );
    assert_eq!(git_stdout(root, &["rev-parse", "refs/heads/topic"]), before);
}

/// Runs `git` expecting it to fail (for example a conflicting cherry-pick).
fn git_failing(cwd: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Mirror")
        .env("GIT_AUTHOR_EMAIL", "mirror@example.com")
        .env("GIT_COMMITTER_NAME", "Mirror")
        .env("GIT_COMMITTER_EMAIL", "mirror@example.com")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("spawn git");
    assert!(!status.success(), "git {args:?} unexpectedly succeeded");
}

#[test]
fn export_and_sync_refuse_a_branch_checked_out_unborn_in_a_linked_worktree() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let linked_temp = TempDir::new().expect("linked");
    let linked = linked_temp.path().join("checkout");
    imported_checkout(root);
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            "--orphan",
            "-b",
            "topic",
            linked.to_str().unwrap(),
        ],
    );
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);

    for args in [
        &["git", "export", "--branch", "topic", "--json"][..],
        &["git", "sync", "--branch", "topic", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("'topic' is checked out in the worktree"),
            "unexpected error: {stderr}"
        );
        assert_eq!(
            git_stdout(root, &["for-each-ref", "refs/heads/topic"]).trim(),
            "",
            "the unborn branch stays unborn"
        );
        assert_eq!(git_stdout(&linked, &["status", "--porcelain"]).trim(), "");
    }
}

#[test]
fn export_refuses_worktree_metadata_without_a_gitdir_backlink() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let linked_temp = TempDir::new().expect("linked");
    let linked = linked_temp.path().join("checkout");
    imported_checkout(root);
    git(root, &["branch", "topic"]);
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            linked.to_str().unwrap(),
            "topic",
        ],
    );
    // Git still serves the checkout without its backlink.
    std::fs::remove_file(root.join(".git/worktrees/checkout/gitdir")).unwrap();
    assert_eq!(
        git_stdout(&linked, &["branch", "--show-current"]).trim(),
        "topic"
    );
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/topic"]);

    for args in [
        &["git", "export", "--branch", "topic", "--json"][..],
        &["git", "sync", "--branch", "topic", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("no valid `gitdir` file"),
            "unexpected error: {stderr}"
        );
        assert_eq!(git_stdout(root, &["rev-parse", "refs/heads/topic"]), before);
        assert_eq!(git_stdout(&linked, &["status", "--porcelain"]).trim(), "");
    }
}

#[test]
fn export_refuses_a_git_administrative_directory_as_destination() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let linked_temp = TempDir::new().expect("linked");
    let linked = linked_temp.path().join("checkout");
    imported_checkout(root);
    git(root, &["branch", "topic"]);
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            linked.to_str().unwrap(),
            "topic",
        ],
    );
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["for-each-ref"]);

    for dest in [".git/worktrees/checkout", ".git", ".git/refs"] {
        let dest = root.join(dest);
        let dest_arg = dest.to_str().unwrap();
        for args in [
            &["git", "export", dest_arg, "--json"][..],
            &["git", "sync", dest_arg, "--json"][..],
        ] {
            let stderr = sorrel_failure(root, args);
            assert!(
                stderr.contains("not a Git work tree or bare repository"),
                "unexpected error for {dest_arg}: {stderr}"
            );
            assert_eq!(git_stdout(root, &["for-each-ref"]), before);
            assert_eq!(git_stdout(&linked, &["status", "--porcelain"]).trim(), "");
        }
    }
}

#[test]
fn export_and_sync_refuse_a_paused_cherry_pick_sequence() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    git(root, &["switch", "--quiet", "-c", "side"]);
    std::fs::write(root.join("a.txt"), b"side\n").unwrap();
    git(root, &["commit", "--quiet", "-am", "side edit"]);
    std::fs::write(root.join("d.txt"), b"dee\n").unwrap();
    git(root, &["add", "d.txt"]);
    git(root, &["commit", "--quiet", "-m", "side add"]);
    git(root, &["switch", "--quiet", "master"]);
    std::fs::write(root.join("a.txt"), b"master\n").unwrap();
    git(root, &["commit", "--quiet", "-am", "master edit"]);
    sorrel_json(root, &["git", "import", "--json"]);

    // The first pick conflicts; dropping it leaves a clean index and no
    // CHERRY_PICK_HEAD, but `git cherry-pick --continue/--abort` still acts.
    git_failing(root, &["cherry-pick", "side~1", "side"]);
    git(root, &["reset", "--quiet", "--merge"]);
    assert!(root.join(".git/sequencer").is_dir());
    assert!(!root.join(".git/CHERRY_PICK_HEAD").exists());
    assert_eq!(
        git_stdout(root, &["status", "--porcelain", "--untracked-files=no"]).trim(),
        ""
    );

    std::fs::write(root.join("b.txt"), b"bee\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/master"]);
    for args in [
        &["git", "export", "--json"][..],
        &["git", "sync", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("cherry-pick or revert sequence is in progress"),
            "unexpected error: {stderr}"
        );
        assert_eq!(
            git_stdout(root, &["rev-parse", "refs/heads/master"]),
            before
        );
    }
}

#[test]
fn sync_refuses_a_locked_index_before_moving_the_branch() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/main"]);
    let map_before = std::fs::read(root.join(".sorrel/git-map.json")).unwrap();
    std::fs::write(root.join(".git/index.lock"), b"").unwrap();

    for args in [
        &["git", "sync", "--json"][..],
        &["git", "export", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(stderr.contains("is locked"), "unexpected error: {stderr}");
        assert_eq!(git_stdout(root, &["rev-parse", "refs/heads/main"]), before);
        assert_eq!(
            std::fs::read(root.join(".sorrel/git-map.json")).unwrap(),
            map_before
        );
    }

    std::fs::remove_file(root.join(".git/index.lock")).unwrap();
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(
        git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
        ""
    );
}

/// The index refresh after the branch moved is not retried or recovered: when
/// it fails, sync and export exit non-zero, naming the moved branch and the
/// index left at the previous tip, and the documented repair cleans it up.
#[cfg(unix)]
#[test]
fn sync_and_export_report_an_index_refresh_that_fails_after_the_move() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    let bin_temp = TempDir::new().expect("bin");
    let real_git = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("locate git")
            .stdout,
    )
    .unwrap();
    // Every guard check runs the real Git; only the post-move refresh fails.
    let wrapper = bin_temp.path().join("git");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in *\" read-tree -m -i \"*) \
             echo 'fatal: simulated refresh failure' >&2; exit 128;; esac\n\
             exec '{}' \"$@\"\n",
            real_git.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin_temp.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();

    for (args, content) in [
        (&["git", "sync", "--json"][..], &b"two\n"[..]),
        (&["git", "export", "--json"][..], &b"three\n"[..]),
    ] {
        let previous = git_stdout(root, &["rev-parse", "refs/heads/main"]);
        let previous = previous.trim();
        std::fs::write(root.join("a.txt"), content).unwrap();
        sorrel_json(root, &["change", "create", "-m", "next", "--json"]);

        let output = Command::cargo_bin("sorrel")
            .expect("sorrel binary")
            .current_dir(root)
            .env("PATH", &path)
            .args(args)
            .output()
            .expect("run sorrel");
        assert!(!output.status.success(), "sorrel {args:?} succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);

        let new = git_stdout(root, &["rev-parse", "refs/heads/main"]);
        let new = new.trim();
        assert_ne!(new, previous, "the branch moved before the refresh");
        for expected in [
            format!("Git branch 'main' now points at {new}"),
            "simulated refresh failure".to_owned(),
            format!("still matches the previous tip {previous}"),
            format!("`git read-tree {new}`"),
        ] {
            assert!(stderr.contains(&expected), "missing {expected:?}: {stderr}");
        }
        let map = std::fs::read_to_string(root.join(".sorrel/git-map.json")).unwrap();
        assert!(map.contains(new), "the map records the moved branch: {map}");
        assert!(!root.join(".sorrel/git-index-refresh.json").exists());
        assert_eq!(
            git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
            "MM a.txt"
        );

        git(root, &["read-tree", new]);
        assert_eq!(
            git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
            ""
        );
    }
    let synced = sorrel_json(root, &["git", "sync", "--json"]);
    assert_eq!(synced["status"], "up-to-date");
}

#[test]
fn sync_and_export_refuse_intent_to_add_entries() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    imported_checkout(root);

    // `git add -N` of a file the export adds with the same (empty) content:
    // a plain cached diff ignores it, and a refreshed index would keep the
    // intent-to-add flag, turning the exported file into a staged deletion.
    std::fs::write(root.join("newfile"), b"").unwrap();
    git(root, &["add", "-N", "newfile"]);
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(root, &["rev-parse", "refs/heads/master"]);

    for args in [
        &["git", "sync", "--json"][..],
        &["git", "export", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("intent-to-add"),
            "unexpected error: {stderr}"
        );
        assert_eq!(
            git_stdout(root, &["rev-parse", "refs/heads/master"]),
            before
        );
    }
}

#[test]
fn export_refuses_a_sparse_checkout() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let dest_temp = TempDir::new().expect("dest");
    let dest = dest_temp.path();
    git(dest, &["init", "--quiet", "--initial-branch", "main"]);

    sorrel_json(source, &["init", "--json"]);
    std::fs::create_dir_all(source.join("inside")).unwrap();
    std::fs::create_dir_all(source.join("outside")).unwrap();
    std::fs::write(source.join("inside/a.txt"), b"one\n").unwrap();
    std::fs::write(source.join("outside/b.txt"), b"one\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "first", "--json"]);
    let dest_arg = dest.to_str().unwrap();
    sorrel_json(source, &["git", "export", dest_arg, "--json"]);
    git(dest, &["reset", "--quiet", "--hard"]);
    git(
        dest,
        &["sparse-checkout", "set", "--no-sparse-index", "inside"],
    );
    assert_eq!(git_stdout(dest, &["status", "--porcelain"]).trim(), "");

    // Refreshing the index would add `outside/added` without its
    // skip-worktree bit, so Git would report it as deleted.
    std::fs::write(source.join("outside/added"), b"new\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "second", "--json"]);
    let before = git_stdout(dest, &["rev-parse", "refs/heads/main"]);
    for args in [
        &["git", "export", dest_arg, "--json"][..],
        &["git", "sync", dest_arg, "--json"][..],
    ] {
        let stderr = sorrel_failure(source, args);
        assert!(stderr.contains("sparse"), "unexpected error: {stderr}");
        assert_eq!(git_stdout(dest, &["rev-parse", "refs/heads/main"]), before);
        assert_eq!(git_stdout(dest, &["status", "--porcelain"]).trim(), "");
    }
}

/// Git before 2.36 rejects `git worktree list -z` (Ubuntu 22.04 ships 2.34).
#[cfg(unix)]
#[test]
fn export_works_with_a_git_without_worktree_list_nul_output() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    let bin_temp = TempDir::new().expect("bin");
    let real_git = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("locate git")
            .stdout,
    )
    .unwrap();
    let wrapper = bin_temp.path().join("git");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in *\" worktree \"*\" -z \"*) \
             echo \"error: unknown switch \\`z'\" >&2; exit 129;; esac\n\
             exec '{}' \"$@\"\n",
            real_git.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    imported_checkout(root);
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);

    let path = std::env::join_paths(
        std::iter::once(bin_temp.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    for args in [
        &["git", "export", "--json"][..],
        &["git", "sync", "--json"][..],
    ] {
        let output = Command::cargo_bin("sorrel")
            .expect("sorrel binary")
            .current_dir(root)
            .env("PATH", &path)
            .args(args)
            .output()
            .expect("run sorrel");
        assert!(
            output.status.success(),
            "sorrel {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", "master"]).trim(),
        "second"
    );
    assert_eq!(
        git_stdout(root, &["status", "--porcelain", "--", "a.txt"]).trim(),
        ""
    );
}

#[test]
fn export_into_a_separate_git_dir_checkout_refreshes_its_index() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path().join("checkout");
    let meta = temp.path().join("meta");
    std::fs::create_dir_all(&root).unwrap();
    git(
        &root,
        &[
            "init",
            "--quiet",
            "--initial-branch",
            "master",
            "--separate-git-dir",
            meta.to_str().unwrap(),
        ],
    );
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "--quiet", "-m", "first"]);
    sorrel_json(&root, &["git", "import", "--json"]);
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(&root, &["change", "create", "-m", "second", "--json"]);

    sorrel_json(&root, &["git", "export", "--json"]);
    assert_eq!(
        git_stdout(&root, &["log", "-1", "--format=%s", "master"]).trim(),
        "second"
    );
    assert_eq!(
        git_stdout(&root, &["status", "--porcelain", "--", "a.txt"]).trim(),
        ""
    );
}
