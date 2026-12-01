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
            stderr.contains(&root.display().to_string()),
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
