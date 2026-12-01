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
    // The refusal happens before the workspace is created.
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

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Every file below `dir` with its contents, for before/after comparisons.
fn tree_contents(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let contents = std::fs::read(&path).unwrap();
                files.push((path.strip_prefix(dir).unwrap().to_path_buf(), contents));
            }
        }
    }
    files.sort();
    files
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
fn failed_first_import_outside_git_creates_no_workspace() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(root.join("file.txt"), b"keep\n").unwrap();
    import_fails(root, &["git", "import"]);
    assert_eq!(entries(root), ["file.txt"]);
    assert_eq!(std::fs::read(root.join("file.txt")).unwrap(), b"keep\n");

    git(root, &["init"]);
    git(root, &["add", "file.txt"]);
    git(root, &["commit", "-m", "add file"]);
    let imported = command_json(root, &["git", "import", "--json"]);
    assert_eq!(imported["createdWorkspace"], true);
    assert_eq!(imported["importedCommits"], 1);
}

#[test]
fn failed_first_import_with_unknown_ref_creates_no_workspace() {
    let git_dir = make_git_repo();
    let root = git_dir.path();
    import_fails(root, &["git", "import", "--ref", "does-not-exist"]);
    assert!(!root.join(".sorrel").exists());
    let imported = command_json(root, &["git", "import", "--json"]);
    assert_eq!(imported["createdWorkspace"], true);
    assert_eq!(imported["importedCommits"], 2);
}

#[cfg(unix)]
#[test]
fn failed_first_import_with_symlink_in_history_creates_no_workspace() {
    let git_dir = make_git_repo();
    let root = git_dir.path();
    std::os::unix::fs::symlink("readme.txt", root.join("link")).unwrap();
    git(root, &["add", "link"]);
    git(root, &["commit", "-m", "add link"]);
    git(root, &["rm", "-q", "link"]);
    git(root, &["commit", "-m", "remove link"]);

    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["git", "import"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unsupported git entry at link: symlink"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!root.join(".sorrel").exists());

    // Importing only history without the symlink works, and later commands run.
    let imported = command_json(root, &["git", "import", "--limit", "1", "--json"]);
    assert_eq!(imported["createdWorkspace"], true);
    let status = command_json(root, &["status", "--json"]);
    assert_eq!(status["worktree"]["dirty"], false);
}

#[test]
fn failed_import_leaves_existing_metadata_untouched() {
    // An initialized workspace: the import fails under the lock, as before.
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    command_json(root, &["init", "--json"]);
    let before = tree_contents(&root.join(".sorrel"));
    import_fails(root, &["git", "import"]);
    assert_eq!(tree_contents(&root.join(".sorrel")), before);

    // An uninitialized `.sorrel/` the user made: the refusal happens before
    // the import takes the lock, so not even `write.lock` is added.
    let foreign = TempDir::new().unwrap();
    std::fs::create_dir(foreign.path().join(".sorrel")).unwrap();
    std::fs::write(foreign.path().join(".sorrel/notes.txt"), b"keep\n").unwrap();
    import_fails(foreign.path(), &["git", "import"]);
    assert_eq!(entries(&foreign.path().join(".sorrel")), ["notes.txt"]);
}

#[test]
fn first_import_refused_by_restore_keeps_workspace_and_can_retry() {
    let source = make_git_repo();
    let destination = TempDir::new().unwrap();
    let root = destination.path();
    let source_arg = source.path().to_str().unwrap();
    std::fs::write(root.join("readme.txt"), b"mine\n").unwrap();

    // Restore refuses to overwrite the untracked file. That check runs after
    // initialization, so the new workspace stays, and the file is unchanged.
    import_fails(root, &["git", "import", source_arg]);
    assert!(root.join(".sorrel/manifest.json").is_file());
    assert_eq!(std::fs::read(root.join("readme.txt")).unwrap(), b"mine\n");

    std::fs::remove_file(root.join("readme.txt")).unwrap();
    let imported = command_json(root, &["git", "import", source_arg, "--json"]);
    assert_eq!(imported["createdWorkspace"], false);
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
