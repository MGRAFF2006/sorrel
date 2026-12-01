//! Commands resolve `.sorrel` relative to the current directory. Inside a
//! workspace subdirectory they must point at the workspace root instead of
//! reporting "not initialized" or nesting a second workspace that the outer one
//! would record as ordinary files.

use assert_cmd::Command;
use serde_json::Value;
use std::{fs, path::Path};
use tempfile::TempDir;

fn sorrel(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap()
}

fn json(cwd: &Path, args: &[&str]) -> Value {
    let output = sorrel(cwd, &[args, &["--json"]].concat());
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The form the CLI prints for a path: Windows drops the extended-length
/// prefix that `fs::canonicalize` adds to plain drive paths (`\\?\C:\...`).
fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                return rest.to_owned();
            }
        }
    }
    text
}

#[test]
fn subdirectory_commands_name_the_workspace_root_and_never_nest() {
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    json(&root, &["init"]);
    fs::write(root.join("a.txt"), "a\n").unwrap();
    json(&root, &["change", "create", "-m", "baseline"]);
    let log_before = json(&root, &["log"]);
    let sub = root.join("src/deep");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("b.txt"), "b\n").unwrap();

    for args in [
        &["init"][..],
        &["status"],
        &["log"],
        &["change", "create", "-m", "from subdir"],
        &["git", "import"],
    ] {
        let output = sorrel(&sub, args);
        assert!(!output.status.success(), "{args:?} must fail in a subdir");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&shown(&root)),
            "{args:?} should name the workspace root: {stderr}"
        );
        assert!(!stderr.contains("run `sorrel init`"), "{stderr}");
    }
    assert!(
        !root.join("src/deep/.sorrel").exists(),
        "no nested workspace may be created"
    );

    // The root workspace is untouched and still sees the subdirectory file.
    let status = json(&root, &["status"]);
    let added = status["worktree"]["changes"]["added"].as_array().unwrap();
    assert!(
        added.iter().any(|path| path == "src/deep/b.txt"),
        "{added:?}"
    );
    assert_eq!(json(&root, &["log"])["count"], log_before["count"]);
}

#[test]
fn a_directory_with_its_own_workspace_keeps_working_inside_another() {
    let temp = TempDir::new().unwrap();
    let inner = temp.path().join("fixtures/inner");
    fs::create_dir_all(&inner).unwrap();
    json(&inner, &["init"]);
    json(temp.path(), &["init"]);

    fs::write(inner.join("x.txt"), "x\n").unwrap();
    let status = json(&inner, &["status"]);
    assert_eq!(
        status["worktree"]["changes"]["added"],
        serde_json::json!(["x.txt"])
    );
}

/// Asserts a command run in `cwd` fails, names `root`, and does not suggest init.
fn assert_names_root(cwd: &Path, args: &[&str], root: &Path) {
    let output = sorrel(cwd, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{args:?} must fail: {stderr}");
    assert!(
        stderr.contains(&format!("inside the Sorrel workspace at {}", shown(root))),
        "{args:?} should name the workspace root: {stderr}"
    );
}

#[test]
fn an_empty_or_file_sorrel_entry_does_not_hide_the_enclosing_workspace() {
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    json(&root, &["init"]);

    let empty_dir = root.join("empty");
    fs::create_dir_all(empty_dir.join(".sorrel")).unwrap();
    for args in [&["status"][..], &["init"]] {
        assert_names_root(&empty_dir, args, &root);
    }
    assert!(!empty_dir.join(".sorrel/manifest.json").exists());

    let file_entry = root.join("file");
    fs::create_dir_all(&file_entry).unwrap();
    fs::write(file_entry.join(".sorrel"), "not a workspace\n").unwrap();
    for args in [&["status"][..], &["init"]] {
        assert_names_root(&file_entry, args, &root);
    }

    let status = json(&root, &["status"]);
    let added = status["worktree"]["changes"]["added"].as_array().unwrap();
    assert!(
        !added
            .iter()
            .any(|path| path == "empty/.sorrel/manifest.json"),
        "{added:?}"
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_ancestor_workspace_is_reported_not_treated_as_absent() {
    use std::os::unix::fs::PermissionsExt;

    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    json(&root, &["init"]);
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();

    let metadata = root.join(".sorrel");
    fs::set_permissions(&metadata, fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = Restore(metadata.clone());
    if fs::metadata(metadata.join("manifest.json")).is_ok() {
        eprintln!("skipping: permissions are not enforced for this user");
        return;
    }

    for args in [&["status"][..], &["init"]] {
        let output = sorrel(&sub, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?} must fail: {stderr}");
        assert!(
            stderr.contains(&format!(
                "cannot check for a Sorrel workspace at {}",
                metadata.join("manifest.json").display()
            )),
            "{args:?} should report the unreadable workspace: {stderr}"
        );
        assert!(!stderr.contains("sorrel init"), "{stderr}");
    }
    assert!(!sub.join(".sorrel").exists(), "no nested workspace");
}

/// A workspace root must stay usable when an ancestor directory cannot be
/// searched (the current directory is still reachable), and a subdirectory
/// there must still be refused rather than allowed to nest a workspace. The
/// lookup fails closed when the current directory cannot be resolved; how
/// that surfaces differs by platform (macOS `getcwd` itself fails there), so
/// only Linux checks the exact message.
#[cfg(unix)]
#[test]
fn an_unsearchable_ancestor_does_not_block_a_workspace_root() {
    use std::os::unix::fs::PermissionsExt;

    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    let temp = TempDir::new().unwrap();
    let outer = fs::canonicalize(temp.path()).unwrap().join("outer");
    let root = outer.join("work");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    json(&root, &["init"]);
    fs::write(
        root.join("sorrel.workflow.yml"),
        include_str!("fixtures/sorrel.workflow.yml"),
    )
    .unwrap();
    let _restore = Restore(outer.clone());

    fs::set_permissions(&outer, fs::Permissions::from_mode(0o600)).unwrap();
    let enforced = fs::metadata(root.join(".sorrel/manifest.json")).is_err();
    fs::set_permissions(&outer, fs::Permissions::from_mode(0o755)).unwrap();
    if !enforced {
        eprintln!("skipping: permissions are not enforced for this user");
        return;
    }

    // Enter the directory first, then revoke search permission on `outer`:
    // the shell's working directory stays reachable by relative path.
    let run = |cwd: &Path, args: &[&str]| {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(r#"cd "$1" && chmod 600 "$2" && shift 2 && exec "$@""#)
            .arg("sh")
            .arg(cwd)
            .arg(&outer)
            .arg(env!("CARGO_BIN_EXE_sorrel"))
            .args(args)
            .output()
            .unwrap()
    };

    let output = run(
        &root,
        &[
            "workflow",
            "validate",
            "--file",
            "./sorrel.workflow.yml",
            "--json",
        ],
    );
    fs::set_permissions(&outer, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        output.status.success(),
        "a workspace root must not be blocked by its ancestors: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let validated: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(validated["status"], "valid");

    for args in [&["status"][..], &["init"]] {
        let output = run(&sub, args);
        fs::set_permissions(&outer, fs::Permissions::from_mode(0o755)).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?} must fail: {stderr}");
        #[cfg(target_os = "linux")]
        assert!(
            stderr.contains(&format!(
                "cannot resolve the current directory {} to look for an enclosing Sorrel workspace",
                sub.display()
            )),
            "{args:?} should report the unresolvable directory: {stderr}"
        );
        assert!(!stderr.contains("sorrel init"), "{stderr}");
    }
    assert!(!sub.join(".sorrel").exists(), "no nested workspace");
}

/// Paths in these messages come from directory names. They are escaped like
/// `sorrel status` paths, so a name cannot add lines or terminal controls.
#[cfg(unix)]
#[test]
fn workspace_root_messages_escape_control_characters_in_paths() {
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path())
        .unwrap()
        .join("work\nsorrel: forged line\u{1b}[31m");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    json(&root, &["init"]);

    let quoted = format!(
        "\"{}\"",
        root.display()
            .to_string()
            .replace('\n', "\\n")
            .replace('\u{1b}', "\\u{1b}")
    );
    for args in [&["status"][..], &["init"]] {
        let output = sorrel(&sub, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?} must fail: {stderr}");
        assert!(
            stderr.contains(&format!("inside the Sorrel workspace at {quoted}")),
            "{args:?} should name the escaped workspace root: {stderr:?}"
        );
        assert!(
            !stderr.contains('\u{1b}'),
            "{args:?} leaked ESC: {stderr:?}"
        );
        assert_eq!(stderr.lines().count(), 1, "{args:?}: {stderr:?}");
    }
    assert!(!sub.join(".sorrel").exists(), "no nested workspace");
}

#[test]
fn hub_sign_in_commands_still_run_in_a_workspace_subdirectory() {
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    json(&root, &["init"]);
    let config = temp.path().join("config");
    let run = |args: &[&str]| {
        Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(&sub)
            .env("SORREL_CONFIG_DIR", &config)
            .env_remove("SORREL_HUB_TOKEN")
            .args(args)
            .output()
            .unwrap()
    };

    let status = run(&["auth", "status", "--json"]);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["hubs"], serde_json::json!([]));

    let logout = run(&["logout"]);
    assert!(String::from_utf8_lossy(&logout.stderr).contains("not signed in to any Hub"));
    let login = run(&["login", "http://hub.example.com/api"]);
    assert!(String::from_utf8_lossy(&login.stderr).contains("plain HTTP"));
}
