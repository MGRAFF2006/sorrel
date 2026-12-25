//! `--dry-run` reports what a command would do, refuses what it would refuse
//! and changes neither files nor metadata.

use std::{collections::BTreeMap, fs, path::Path, path::PathBuf, process::Output};

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> Output {
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let output = sorrel(root, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fail(root: &Path, args: &[&str]) -> String {
    let output = sorrel(root, args);
    assert!(!output.status.success(), "{args:?} should fail");
    String::from_utf8(output.stderr).unwrap()
}

fn record(root: &Path, files: &[(&str, &str)]) {
    for (path, content) in files {
        fs::write(root.join(path), content).unwrap();
    }
    ok(root, &["change", "create", "-m", "work"]);
}

/// All files except stored objects, which a preview may add.
fn everything(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path == root.join(".sorrel/objects") {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                found.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    found
}

fn preview(root: &Path, args: &[&str]) -> Value {
    let before = everything(root);
    let result = ok(root, &[args, &["--dry-run"]].concat());
    assert!(everything(root) == before, "{args:?} changed something");
    assert_eq!(result["status"], "preview");
    result
}

/// `lane_main` is active. `ahead` only adds to it, `clean` and `clash` diverged.
fn lanes() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    record(root, &[("a.txt", "base\n"), ("b.txt", "base\n")]);
    for lane in ["clean", "clash"] {
        ok(root, &["lane", "create", "--name", lane]);
    }
    ok(root, &["lane", "switch", "clean"]);
    record(root, &[("b.txt", "clean\n")]);
    ok(root, &["lane", "switch", "clash"]);
    record(root, &[("a.txt", "clash\n"), ("c.txt", "clash\n")]);
    ok(root, &["lane", "switch", "lane_main"]);
    record(root, &[("a.txt", "main\n")]);
    ok(root, &["lane", "create", "--name", "ahead"]);
    ok(root, &["lane", "switch", "ahead"]);
    record(root, &[("new.txt", "ahead\n")]);
    ok(root, &["lane", "switch", "lane_main"]);
    dir
}

#[test]
fn a_merge_preview_tells_how_it_would_end() {
    let dir = lanes();
    let root = dir.path();
    let ahead = preview(root, &["merge", "ahead"]);
    assert_eq!(ahead["outcome"], "fastForward");
    assert_eq!(ahead["diff"]["added"], json!(["new.txt"]));
    let clean = preview(root, &["merge", "clean"]);
    assert_eq!(clean["outcome"], "merged");
    assert_eq!(clean["diff"]["modified"], json!(["b.txt"]));
    let clash = preview(root, &["merge", "clash"]);
    assert_eq!(clash["outcome"], "conflicts");
    assert_eq!(clash["conflicts"], json!(["a.txt"]));
    assert_eq!(clash["diff"]["added"], json!(["c.txt"]));
    // It would get markers.
    assert_eq!(clash["diff"]["modified"], json!(["a.txt"]));
    assert_eq!(clash["changedPaths"], 2);

    // The real ones do that.
    let merged = ok(root, &["merge", "clean"]);
    assert_eq!(merged["change"]["diff"], clean["diff"]);
    assert!(fail(root, &["merge", "clash"]).contains("merge conflicts in: a.txt"));
}

#[test]
fn switch_undo_and_restore_previews_match_what_happens() {
    let dir = lanes();
    let root = dir.path();
    ok(root, &["checkpoint", "create", "main"]);
    let switch = preview(root, &["lane", "switch", "clash"]);
    assert_eq!(switch["diff"]["modified"], json!(["a.txt"]));
    assert_eq!(switch["diff"]["added"], json!(["c.txt"]));
    ok(root, &["lane", "switch", "clash"]);
    let undo = preview(root, &["undo"]);
    assert_eq!(undo["diff"]["deleted"], json!(["c.txt"]));
    let restore = preview(root, &["checkpoint", "restore", "main"]);
    assert_eq!(restore["diff"], undo["diff"]);
    assert_eq!(restore["checkpoint"], "main");
    ok(root, &["undo"]);
    assert!(!root.join("c.txt").exists());
}

#[test]
fn a_preview_refuses_what_the_command_would_refuse() {
    let dir = lanes();
    let root = dir.path();
    // An ignored file stands where the other lane has a recorded one.
    record(root, &[(".gitignore", "c.txt\n")]);
    fs::write(root.join("c.txt"), "mine\n").unwrap();
    for args in [&["lane", "switch", "clash"][..], &["merge", "clash"]] {
        let error = fail(root, args);
        assert!(error.contains("c.txt"), "{error}");
        assert_eq!(fail(root, &[args, &["--dry-run"]].concat()), error);
    }
    fs::write(root.join("a.txt"), "not recorded\n").unwrap();
    assert!(fail(root, &["undo", "--dry-run"]).contains("uncommitted"));
    assert!(fail(root, &["merge", "--abort", "--dry-run"]).contains("cannot be used"));
}

#[test]
fn a_preview_refuses_when_the_result_could_not_be_published() {
    let dir = lanes();
    let root = dir.path();
    let log = root.join(".sorrel/operations");
    let last = fs::read_dir(log)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let last = last.max().unwrap();
    let saved = fs::read(&last).unwrap();
    fs::write(&last, "{}").unwrap();
    for lane in ["ahead", "clean", "clash"] {
        let error = fail(root, &["merge", lane]);
        assert_eq!(fail(root, &["merge", lane, "--dry-run"]), error);
    }
    fs::write(&last, saved).unwrap();
    let index = root.join(".sorrel/changes.index");
    fs::remove_file(&index).unwrap();
    fs::create_dir(&index).unwrap();
    let error = fail(root, &["merge", "clean"]);
    assert_eq!(fail(root, &["merge", "clean", "--dry-run"]), error);
}

#[test]
fn a_preview_does_not_repair_missing_lane_heads() {
    let dir = lanes();
    let root = dir.path();
    ok(root, &["checkpoint", "create", "main"]);
    let listed = ok(root, &["lane", "list"]);
    fs::rename(root.join(".sorrel/heads"), root.join(".sorrel/saved")).unwrap();
    // Left by a command that was stopped before it changed anything.
    fs::create_dir(root.join(".sorrel/restore-saved")).unwrap();
    fs::write(root.join(".sorrel/restore-saved/a.txt"), "x").unwrap();
    let before = everything(root);
    for args in [
        &["lane", "switch", "clash"][..],
        &["merge", "clean"],
        &["checkpoint", "restore", "main"],
        &["undo"],
    ] {
        let error = fail(root, &[args, &["--dry-run"]].concat());
        assert!(error.contains(".sorrel/heads"), "{error}");
    }
    assert!(!sorrel(root, &["doctor"]).status.success());
    assert!(everything(root) == before);
    // Showing lanes does not either.
    let active = |lanes: &Value| {
        let lanes = lanes["objects"].as_array().unwrap();
        lanes.iter().find(|lane| lane["active"] == true).cloned()
    };
    assert_eq!(active(&ok(root, &["lane", "list"])), active(&listed));
    assert!(!root.join(".sorrel/heads").exists());
}

/// Snapshots have empty directories, so these come and go with them.
#[test]
fn empty_directories_are_switched_too() {
    let dir = lanes();
    let root = dir.path();
    fs::create_dir_all(root.join("empty/inner")).unwrap();
    fs::create_dir(root.join("kept")).unwrap();
    record(root, &[(".gitignore", "ignored\n")]);
    fs::write(root.join("kept/ignored"), "x").unwrap();
    let switch = preview(root, &["lane", "switch", "clean"]);
    assert_eq!(
        switch["diff"]["deleted"],
        json!([".gitignore", "empty", "empty/inner", "kept"])
    );
    ok(root, &["lane", "switch", "clean"]);
    assert!(!root.join("empty").exists());
    assert!(root.join("kept/ignored").exists());
    fs::remove_dir_all(root.join("kept")).unwrap();
    // Refused if anything were left.
    ok(root, &["lane", "switch", "lane_main"]);
    assert!(root.join("empty/inner").is_dir());
}

#[test]
fn merges_keep_empty_directories_that_nobody_removed() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    for name in ["kept", "ours", "theirs", "both"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    record(
        root,
        &[
            ("a.txt", "base\n"),
            ("both/a", "1"),
            ("both/b", "2"),
            ("replaced", "file"),
        ],
    );
    ok(root, &["lane", "create", "--name", "other"]);
    fs::remove_dir(root.join("ours")).unwrap();
    fs::remove_file(root.join("both/a")).unwrap();
    record(root, &[("main.txt", "main\n")]);
    ok(root, &["lane", "switch", "other"]);
    assert!(root.join("ours").is_dir());
    fs::remove_dir(root.join("theirs")).unwrap();
    fs::remove_file(root.join("both/b")).unwrap();
    fs::create_dir_all(root.join("new/inner")).unwrap();
    fs::remove_file(root.join("replaced")).unwrap();
    fs::create_dir(root.join("replaced")).unwrap();
    record(root, &[("other.txt", "other\n")]);
    ok(root, &["lane", "switch", "lane_main"]);
    ok(root, &["merge", "other"]);
    assert!(root.join("kept").is_dir());
    assert!(root.join("new/inner").is_dir());
    assert!(root.join("replaced").is_dir());
    for gone in ["ours", "theirs", "both"] {
        assert!(!root.join(gone).exists(), "{gone}");
    }
    // Refused if the merge had left anything that is not recorded.
    ok(root, &["lane", "switch", "other"]);
}
