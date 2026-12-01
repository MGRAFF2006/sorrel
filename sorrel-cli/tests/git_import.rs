//! Integration tests for `sorrel git import`.

use assert_cmd::Command;
use serde_json::Value;
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::TempDir;

fn git(cwd: &Path, args: &[&str]) {
    let status = StdCommand::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Importer")
        .env("GIT_AUTHOR_EMAIL", "importer@example.com")
        .env("GIT_COMMITTER_NAME", "Importer")
        .env("GIT_COMMITTER_EMAIL", "importer@example.com")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

fn make_git_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    git(root, &["init"]);
    git(root, &["config", "user.email", "importer@example.com"]);
    git(root, &["config", "user.name", "Importer"]);

    std::fs::write(root.join("readme.txt"), b"hello\n").unwrap();
    git(root, &["add", "readme.txt"]);
    git(root, &["commit", "-m", "add readme"]);

    std::fs::write(root.join("readme.txt"), b"hello world\n").unwrap();
    std::fs::write(root.join("note.txt"), b"note\n").unwrap();
    git(root, &["add", "readme.txt", "note.txt"]);
    git(root, &["commit", "-m", "update readme"]);

    dir
}

fn command_json(cwd: &Path, args: &[&str]) -> Value {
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

#[test]
fn git_import_creates_workspace_and_log_history() {
    let git_dir = make_git_repo();
    let root = git_dir.path();

    let imported = command_json(root, &["git", "import", "--json"]);
    assert_eq!(imported["command"], "git import");
    assert_eq!(imported["status"], "imported");
    assert_eq!(imported["importedCommits"], 2);
    assert_eq!(imported["createdWorkspace"], true);
    assert!(root.join(".sorrel").is_dir());
    assert!(root.join(".sorrel/git-map.json").is_file());

    let log = command_json(root, &["log", "--json"]);
    let entries = log["entries"].as_array().expect("entries");
    assert!(entries.len() >= 2);

    let status = command_json(root, &["status", "--json"]);
    assert_eq!(status["worktree"]["dirty"], false);

    let readme = std::fs::read_to_string(root.join("readme.txt")).expect("readme");
    assert_eq!(readme, "hello world\n");
    assert!(root.join("note.txt").is_file());
}

#[test]
fn git_import_refuses_second_import_without_force() {
    let git_dir = make_git_repo();
    let root = git_dir.path();
    command_json(root, &["git", "import", "--json"]);

    Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(root)
        .args(["git", "import", "--json"])
        .assert()
        .failure();

    let again = command_json(root, &["git", "import", "--force", "--json"]);
    assert_eq!(again["status"], "imported");
}

#[test]
fn git_import_respects_limit() {
    let git_dir = make_git_repo();
    let root = git_dir.path();
    let imported = command_json(root, &["git", "import", "--limit", "1", "--json"]);
    assert_eq!(imported["importedCommits"], 1);
    assert_eq!(imported["commits"][0]["message"], "update readme");
}

#[test]
fn first_import_preserves_uncommitted_git_edits_and_can_retry() {
    let git_dir = make_git_repo();
    let root = git_dir.path();
    let path = root.join("readme.txt");
    std::fs::write(&path, b"uncommitted work\n").unwrap();
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "import"])
        .assert()
        .failure();
    assert_eq!(std::fs::read(&path).unwrap(), b"uncommitted work\n");
    // The refused import created the workspace, so it removes it again.
    assert!(!root.join(".sorrel").exists());
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "import"])
        .assert()
        .failure();
    assert!(!root.join(".sorrel").exists());
    assert_eq!(std::fs::read(&path).unwrap(), b"uncommitted work\n");
    git(root, &["add", "readme.txt"]);
    git(root, &["commit", "-m", "save work"]);
    command_json(root, &["git", "import", "--json"]);
    assert_eq!(std::fs::read(&path).unwrap(), b"uncommitted work\n");
}

#[test]
fn failed_first_import_leaves_no_workspace_behind() {
    // Not a Git repository: the error is reported and nothing is initialized.
    let plain = TempDir::new().unwrap();
    std::fs::write(plain.path().join("file.txt"), b"keep\n").unwrap();
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(plain.path())
        .args(["git", "import"])
        .assert()
        .failure();
    assert!(!plain.path().join(".sorrel").exists());
    assert_eq!(
        std::fs::read(plain.path().join("file.txt")).unwrap(),
        b"keep\n"
    );

    // An unknown ref fails the same way, and a corrected retry succeeds.
    let git_dir = make_git_repo();
    let root = git_dir.path();
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "import", "--ref", "does-not-exist"])
        .assert()
        .failure();
    assert!(!root.join(".sorrel").exists());
    let imported = command_json(root, &["git", "import", "--json"]);
    assert_eq!(imported["createdWorkspace"], true);
    assert_eq!(imported["importedCommits"], 2);
}

#[test]
fn failed_import_keeps_a_workspace_it_did_not_create() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    command_json(root, &["init", "--json"]);
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "import"])
        .assert()
        .failure();
    assert!(root.join(".sorrel/manifest.json").is_file());
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn import_fails(cwd: &Path, args: &[&str]) {
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(cwd)
        .args(args)
        .assert()
        .failure();
}

#[test]
fn failed_import_removes_only_metadata_that_holds_nothing_but_the_lock() {
    // Uninitialized metadata with other content is not this import's to remove.
    let foreign = TempDir::new().unwrap();
    std::fs::create_dir(foreign.path().join(".sorrel")).unwrap();
    std::fs::write(foreign.path().join(".sorrel/notes.txt"), b"keep\n").unwrap();
    import_fails(foreign.path(), &["git", "import"]);
    assert_eq!(
        std::fs::read(foreign.path().join(".sorrel/notes.txt")).unwrap(),
        b"keep\n"
    );

    // A directory holding only a stale lock file carries no state.
    let stale = TempDir::new().unwrap();
    std::fs::create_dir(stale.path().join(".sorrel")).unwrap();
    std::fs::write(stale.path().join(".sorrel/write.lock"), b"").unwrap();
    import_fails(stale.path(), &["git", "import"]);
    assert!(entries(stale.path()).is_empty());
}

#[test]
fn first_import_refused_before_restore_removes_workspace_and_can_retry() {
    let source = make_git_repo();
    let destination = TempDir::new().unwrap();
    let root = destination.path();
    let source_arg = source.path().to_str().unwrap();
    std::fs::write(root.join("readme.txt"), b"mine\n").unwrap();

    // Restore refuses to overwrite the untracked file before changing anything.
    import_fails(root, &["git", "import", source_arg]);
    assert_eq!(entries(root), ["readme.txt"]);
    assert_eq!(std::fs::read(root.join("readme.txt")).unwrap(), b"mine\n");

    std::fs::remove_file(root.join("readme.txt")).unwrap();
    let imported = command_json(root, &["git", "import", source_arg, "--json"]);
    assert_eq!(imported["createdWorkspace"], true);
    assert_eq!(imported["importedCommits"], 2);
}

#[cfg(unix)]
#[test]
fn first_import_keeps_workspace_once_restore_changed_files() {
    use std::os::unix::fs::PermissionsExt;

    let source = make_git_repo();
    std::fs::create_dir(source.path().join("zlocked")).unwrap();
    std::fs::write(source.path().join("zlocked/inner.txt"), b"inner\n").unwrap();
    git(source.path(), &["add", "zlocked/inner.txt"]);
    git(source.path(), &["commit", "-m", "add locked file"]);
    let source_arg = source.path().to_str().unwrap();

    let destination = TempDir::new().unwrap();
    let root = destination.path();
    let locked = root.join("zlocked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(locked.join("probe"), b"").is_ok() {
        eprintln!("skipping: directory permissions are not enforced for this user");
        return;
    }

    // Restore writes readme.txt and note.txt, then cannot write zlocked/inner.txt.
    import_fails(root, &["git", "import", source_arg]);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        std::fs::read(root.join("readme.txt")).unwrap(),
        b"hello world\n"
    );
    // The workspace that describes those restored files stays for recovery.
    assert!(root.join(".sorrel/manifest.json").is_file());
    assert!(!root.join(".sorrel/git-map.json").exists());

    // Restored files are untracked against the still-empty HEAD, so restore
    // refuses to overwrite them until they are moved aside.
    import_fails(root, &["git", "import", source_arg, "--force"]);
    std::fs::remove_file(root.join("readme.txt")).unwrap();
    std::fs::remove_file(root.join("note.txt")).unwrap();
    let imported = command_json(root, &["git", "import", source_arg, "--force", "--json"]);
    assert_eq!(imported["createdWorkspace"], false);
    assert_eq!(
        std::fs::read(root.join("zlocked/inner.txt")).unwrap(),
        b"inner\n"
    );
}

#[test]
fn first_import_requires_explicit_force_to_discard_work() {
    let git_dir = make_git_repo();
    let root = git_dir.path();
    std::fs::write(root.join("readme.txt"), b"uncommitted work\n").unwrap();
    command_json(root, &["git", "import", "--force", "--json"]);
    assert_eq!(
        std::fs::read(root.join("readme.txt")).unwrap(),
        b"hello world\n"
    );
}

#[test]
fn failed_import_restore_preserves_map_index_and_both_heads() {
    let source = make_git_repo();
    let destination = TempDir::new().unwrap();
    let root = destination.path();
    command_json(root, &["init", "--json"]);
    std::fs::create_dir(root.join("readme.txt")).unwrap();
    let metadata = ["HEAD", "heads/lane_main", "changes.index", "git-map.json"];
    let before: Vec<_> = metadata
        .iter()
        .map(|path| std::fs::read(root.join(".sorrel").join(path)).ok())
        .collect();
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "import", source.path().to_str().unwrap(), "--force"])
        .assert()
        .failure();
    let after: Vec<_> = metadata
        .iter()
        .map(|path| std::fs::read(root.join(".sorrel").join(path)).ok())
        .collect();
    assert_eq!(before, after);
    assert!(root.join("readme.txt").is_dir());
    assert!(!root.join("note.txt").exists());
}
