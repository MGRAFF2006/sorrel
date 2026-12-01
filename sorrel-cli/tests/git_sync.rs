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
    assert_eq!(exported["branch"], "master");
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

/// A colocated Git checkout on `master` with one imported commit (`a.txt`).
fn imported_checkout(root: &Path) {
    git(root, &["init", "--quiet", "--initial-branch", "master"]);
    std::fs::write(root.join("a.txt"), b"one\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    sorrel_json(root, &["git", "import", "--json"]);
}

#[test]
fn explicit_branch_overrides_the_checked_out_branch() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    imported_checkout(root);

    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);
    let synced = sorrel_json(root, &["git", "sync", "--branch", "main", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(synced["branch"], "main");

    std::fs::write(root.join("a.txt"), b"three\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "third", "--json"]);
    let exported = sorrel_json(root, &["git", "export", "--branch", "main", "--json"]);
    assert_eq!(exported["branch"], "main");

    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", "refs/heads/main"]).trim(),
        "third"
    );
    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", "refs/heads/master"]).trim(),
        "first"
    );
}

#[test]
fn export_and_sync_into_a_bare_repository_follow_its_head() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let dest_temp = TempDir::new().expect("dest");
    git(
        dest_temp.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch",
            "trunk",
            "mirror.git",
        ],
    );
    let dest = dest_temp.path().join("mirror.git");
    let dest_arg = dest.to_str().unwrap();

    sorrel_json(source, &["init", "--json"]);
    std::fs::write(source.join("a.txt"), b"one\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "first", "--json"]);
    let exported = sorrel_json(source, &["git", "export", dest_arg, "--json"]);
    assert_eq!(exported["branch"], "trunk");

    std::fs::write(source.join("a.txt"), b"two\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "second", "--json"]);
    let synced = sorrel_json(source, &["git", "sync", dest_arg, "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(synced["branch"], "trunk");

    assert_eq!(
        git_stdout(&dest, &["log", "-1", "--format=%s", "refs/heads/trunk"]).trim(),
        "second"
    );
    assert_eq!(
        git_stdout(
            &dest,
            &["for-each-ref", "--format=%(refname)", "refs/heads"]
        )
        .trim(),
        "refs/heads/trunk"
    );
}

/// Git accepts branch names that are not valid UTF-8 on Unix; Sorrel cannot
/// name such a branch, so it must stop instead of updating `main`.
#[cfg(unix)]
#[test]
fn a_checked_out_branch_name_that_is_not_utf8_stops_before_writing() {
    use std::os::unix::ffi::OsStrExt;

    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    imported_checkout(root);
    let checkout = std::process::Command::new("git")
        .args(["checkout", "--quiet", "-b"])
        .arg(std::ffi::OsStr::from_bytes(b"topic-\xe4"))
        .current_dir(root)
        .status()
        .expect("spawn git");
    if !checkout.success() {
        eprintln!("skipping: this file system or Git rejects a non-UTF-8 branch name");
        return;
    }
    std::fs::write(root.join("a.txt"), b"two\n").unwrap();
    sorrel_json(root, &["change", "create", "-m", "second", "--json"]);

    let refs = || git_stdout(root, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let map = || std::fs::read(root.join(".sorrel").join("git-map.json")).expect("git map");
    let refs_before = refs();
    let map_before = map();
    for args in [
        &["git", "export", "--json"][..],
        &["git", "sync", "--json"][..],
    ] {
        let stderr = sorrel_failure(root, args);
        assert!(
            stderr.contains("not valid UTF-8") && stderr.contains("--branch"),
            "unexpected error for {args:?}: {stderr}"
        );
    }
    assert_eq!(refs(), refs_before);
    assert_eq!(map(), map_before);
    assert_eq!(git_stdout(root, &["branch", "--list", "main"]).trim(), "");
}

/// A separate Sorrel workspace with one change, plus a non-bare Git repository
/// at `dest` (checked out on `master`) holding that change exported.
fn exported_mirror(source: &Path, dest: &Path) {
    sorrel_json(source, &["init", "--json"]);
    std::fs::write(source.join("a.txt"), b"one\n").unwrap();
    sorrel_json(source, &["change", "create", "-m", "first", "--json"]);
    git(dest, &["init", "--quiet", "--initial-branch", "master"]);
    let dest_arg = dest.to_str().unwrap();
    let exported = sorrel_json(source, &["git", "export", dest_arg, "--json"]);
    assert_eq!(exported["branch"], "master");
}

fn record(source: &Path, content: &[u8], message: &str) {
    std::fs::write(source.join("a.txt"), content).unwrap();
    sorrel_json(source, &["change", "create", "-m", message, "--json"]);
}

#[test]
fn linked_worktree_and_its_admin_dir_default_to_that_worktrees_branch() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let dest_temp = TempDir::new().expect("dest");
    let main_checkout = dest_temp.path().join("main");
    std::fs::create_dir(&main_checkout).unwrap();
    exported_mirror(source, &main_checkout);
    git(
        &main_checkout,
        &["worktree", "add", "--quiet", "-b", "feature", "../linked"],
    );
    let linked = dest_temp.path().join("linked");
    let admin = main_checkout.join(".git").join("worktrees").join("linked");
    assert!(admin.join("commondir").is_file());

    record(source, b"two\n", "second");
    let synced = sorrel_json(source, &["git", "sync", linked.to_str().unwrap(), "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(synced["branch"], "feature");

    record(source, b"three\n", "third");
    let exported = sorrel_json(
        source,
        &["git", "export", admin.to_str().unwrap(), "--json"],
    );
    assert_eq!(exported["branch"], "feature");

    assert_eq!(
        git_stdout(
            &main_checkout,
            &["log", "-1", "--format=%s", "refs/heads/feature"]
        )
        .trim(),
        "third"
    );
    assert_eq!(
        git_stdout(
            &main_checkout,
            &["log", "-1", "--format=%s", "refs/heads/master"]
        )
        .trim(),
        "first"
    );
    assert_eq!(
        git_stdout(&main_checkout, &["branch", "--list", "main"]).trim(),
        ""
    );
}

#[test]
fn an_empty_git_dir_nested_in_a_checkout_does_not_inherit_the_parents_branch() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let parent_temp = TempDir::new().expect("parent");
    let parent = parent_temp.path();
    git(
        parent,
        &["init", "--quiet", "--initial-branch", "parentbranch"],
    );
    std::fs::write(parent.join("p.txt"), b"parent\n").unwrap();
    git(parent, &["add", "p.txt"]);
    git(parent, &["commit", "--quiet", "-m", "parent"]);
    let parent_refs = git_stdout(parent, &["for-each-ref"]);
    let nested = parent.join("nested");
    std::fs::create_dir_all(nested.join(".git")).unwrap();

    sorrel_json(source, &["init", "--json"]);
    record(source, b"one\n", "first");
    let exported = sorrel_json(
        source,
        &["git", "export", nested.to_str().unwrap(), "--json"],
    );
    assert_eq!(exported["branch"], "main");
    assert_eq!(git_stdout(parent, &["for-each-ref"]), parent_refs);
}

#[test]
fn a_bare_destination_is_read_even_with_safe_bare_repository_explicit() {
    let source_temp = TempDir::new().expect("source");
    let source = source_temp.path();
    let dest_temp = TempDir::new().expect("dest");
    git(
        dest_temp.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch",
            "trunk",
            "mirror.git",
        ],
    );
    let dest = dest_temp.path().join("mirror.git");
    let home = TempDir::new().expect("home");
    std::fs::write(
        home.path().join(".gitconfig"),
        b"[safe]\n\tbareRepository = explicit\n",
    )
    .unwrap();

    sorrel_json(source, &["init", "--json"]);
    record(source, b"one\n", "first");
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(source)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .args(["git", "export", dest.to_str().unwrap(), "--json"])
        .output()
        .expect("run sorrel");
    assert!(
        output.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let exported: Value = serde_json::from_slice(&output.stdout).expect("json stdout");
    assert_eq!(exported["branch"], "trunk");
    assert_eq!(
        git_stdout(
            &dest,
            &["for-each-ref", "--format=%(refname)", "refs/heads"]
        )
        .trim(),
        "refs/heads/trunk"
    );
}

/// Choosing the branch must not change how a push treats the checked-out
/// index: with a tag that shares the branch name, `git sync --branch main`
/// keeps index-only content exactly as before this option became optional.
#[test]
fn explicit_main_with_a_same_named_tag_keeps_the_index_as_before() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path();
    colocated_workspace(root);
    git(root, &["tag", "main"]);
    std::fs::write(root.join("staged.txt"), b"staged\n").unwrap();
    git(root, &["add", "staged.txt"]);
    std::fs::remove_file(root.join("staged.txt")).unwrap();

    record(root, b"two\n", "second");
    let synced = sorrel_json(root, &["git", "sync", "--branch", "main", "--json"]);
    assert_eq!(synced["status"], "pushed");
    assert_eq!(
        git_stdout(root, &["log", "-1", "--format=%s", "refs/heads/main"]).trim(),
        "second"
    );
    assert_eq!(
        git_stdout(root, &["ls-files", "--", "staged.txt"]).trim(),
        "staged.txt"
    );
}
