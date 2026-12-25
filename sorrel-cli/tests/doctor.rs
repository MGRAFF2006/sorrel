//! `sorrel doctor` finds missing and damaged data and changes nothing.

use std::{fs, path::Path};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// Whether the command succeeded, and its JSON output.
fn sorrel(root: &Path, args: &[&str]) -> (bool, Value) {
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{args:?}: {error}: {stderr}"));
    (output.status.success(), value)
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let (success, value) = sorrel(root, args);
    assert!(success, "{args:?}: {value}");
    value
}

fn record(root: &Path, file: &str, content: &str) -> String {
    fs::write(root.join(file), content).unwrap();
    ok(root, &["change", "create", "-m", content.trim()]);
    let head: Value =
        serde_json::from_slice(&fs::read(root.join(".sorrel/HEAD")).unwrap()).unwrap();
    head["snapshot"].as_str().unwrap().to_owned()
}

fn object(root: &Path, id: &str) -> std::path::PathBuf {
    root.join(".sorrel/objects").join(&id[..2]).join(&id[2..])
}

/// A workspace with a merge, a pending conflict, a checkpoint and a stack.
fn busy_workspace() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    let first = record(root, "a.txt", "first\n");
    ok(root, &["checkpoint", "create", "start"]);
    ok(root, &["lane", "create", "--name", "other"]);
    ok(root, &["lane", "switch", "other"]);
    record(root, "a.txt", "theirs\n");
    ok(root, &["lane", "switch", "lane_main"]);
    record(root, "a.txt", "ours\n");
    ok(root, &["stack", "create", "--name", "tip"]);
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["merge", "other"])
        .assert()
        .failure();
    (dir, first)
}

#[test]
fn a_sound_workspace_has_no_problems_and_counts_what_is_not_needed() {
    let (dir, _) = busy_workspace();
    let root = dir.path();
    let before = ok(root, &["doctor"]);
    assert_eq!(before["status"], "ok");
    let objects = before["storage"]["objects"]["count"].as_u64().unwrap();
    assert!(objects > 10, "{before}");

    // Stored, but not part of anything recorded.
    let stray = sorrel_core::FileObjectStore::new(root.join(".sorrel")).unwrap();
    sorrel_core::write_blob(&stray, b"not recorded").unwrap();
    let after = ok(root, &["doctor"]);
    assert_eq!(after["storage"]["objects"]["count"], objects + 1);
    let count = |report: &Value| {
        report["storage"]["unreferencedObjects"]["count"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(count(&after), count(&before) + 1);
}

#[test]
fn missing_and_damaged_objects_are_named_with_what_needs_them() {
    let (dir, first) = busy_workspace();
    let root = dir.path();
    let saved = fs::read(object(root, &first)).unwrap();
    fs::remove_file(object(root, &first)).unwrap();
    let (success, report) = sorrel(root, &["doctor"]);
    assert!(!success);
    let problems = report["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{report}");
    assert_eq!(problems[0]["kind"], "missing-object");
    assert_eq!(problems[0]["object"], first.as_str());
    assert!(!problems[0]["neededBy"].as_str().unwrap().is_empty());

    fs::write(object(root, &first), b"something else").unwrap();
    let (success, report) = sorrel(root, &["doctor"]);
    assert!(!success);
    assert_eq!(report["problems"][0]["kind"], "damaged-object");

    // The advice works.
    fs::write(object(root, &first), saved).unwrap();
    ok(root, &["doctor"]);
}

#[test]
fn unreadable_metadata_does_not_hide_other_problems() {
    let (dir, first) = busy_workspace();
    let root = dir.path();
    fs::write(root.join(".sorrel/checkpoints/start.json"), "{").unwrap();
    let mut index = fs::read_to_string(root.join(".sorrel/changes.index")).unwrap();
    index.push_str("not json\n");
    fs::write(root.join(".sorrel/changes.index"), index).unwrap();
    fs::remove_file(object(root, &first)).unwrap();
    fs::write(root.join(".sorrel/objects/stray"), "").unwrap();
    let (success, report) = sorrel(root, &["doctor"]);
    assert!(!success);
    let text = report["problems"].to_string();
    for part in [
        "checkpoints",
        "changes index line",
        "missing-object",
        "stray",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn all_directories_of_a_repository_are_checked() {
    let parent = TempDir::new().unwrap();
    let root = &parent.path().join("main");
    fs::create_dir(root).unwrap();
    ok(root, &["init"]);
    record(root, "a.txt", "one\n");
    let lane = ok(root, &["lane", "create", "--name", "second"]);
    let lane = lane["object"]["id"].as_str().unwrap().to_owned();
    ok(root, &["workspace", "enable", "--apply"]);
    ok(root, &["workspace", "add", &lane, "../second"]);
    let second = parent.path().join("second");
    ok(&second, &["checkpoint", "create", "there"]);
    ok(root, &["doctor"]);
    ok(&second, &["doctor"]);

    let interrupted = second.join(".sorrel/RESTORE_STATE");
    fs::write(&interrupted, "{}").unwrap();
    let (success, report) = sorrel(root, &["doctor"]);
    assert!(!success);
    let text = report["problems"].to_string();
    assert!(text.contains("interrupted"), "{text}");
    fs::remove_file(interrupted).unwrap();

    fs::write(second.join(".sorrel/checkpoints/there.json"), "{").unwrap();
    let (success, report) = sorrel(root, &["doctor"]);
    assert!(!success);
    assert!(report["problems"]
        .to_string()
        .contains("checkpoints of workspace"));
}

#[test]
fn missing_references_are_reported_and_not_made_up() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    record(root, "a.txt", "one\n");
    let meta = root.join(".sorrel");
    let problem = |part: &str| {
        let (success, report) = sorrel(root, &["doctor"]);
        assert!(!success, "{part}: {report}");
        assert!(report["problems"].to_string().contains(part), "{report}");
    };

    fs::rename(meta.join("heads"), root.join("saved")).unwrap();
    problem("heads");
    assert!(!meta.join("heads").exists());
    fs::rename(root.join("saved"), meta.join("heads")).unwrap();

    let head = fs::read(meta.join("HEAD")).unwrap();
    fs::remove_file(meta.join("HEAD")).unwrap();
    problem("HEAD: is missing");
    fs::write(meta.join("HEAD"), head).unwrap();

    let other = ok(root, &["lane", "create", "--name", "other"]);
    let id = other["object"]["id"].as_str().unwrap();
    let lane = meta.join(format!("lanes/{id}.json"));
    fs::rename(&lane, root.join("saved")).unwrap();
    problem("has a head, but no record");
    fs::rename(root.join("saved"), &lane).unwrap();

    let lane = meta.join("lanes/lane_main.json");
    fs::rename(&lane, root.join("saved")).unwrap();
    problem("HEAD: names lane lane_main, which has no record");
    fs::rename(root.join("saved"), &lane).unwrap();

    fs::write(meta.join("MERGE_STATE"), "{}").unwrap();
    problem("pending merge: has no mergeResult");
    fs::remove_file(meta.join("MERGE_STATE")).unwrap();
    ok(root, &["doctor"]);

    // Recovering would change files, so it is left to other commands.
    fs::write(meta.join("RESTORE_STATE"), "{}").unwrap();
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .arg("doctor")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("interrupted"));
    assert!(meta.join("RESTORE_STATE").exists());
}
