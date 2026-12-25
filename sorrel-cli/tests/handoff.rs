//! A handoff names exactly what is recorded and what was tested.

use std::{fs, path::Path, process::Output};

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> Output {
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let output = sorrel(root, &[args, &["--json"]].concat());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fail(root: &Path, args: &[&str], reason: &str) {
    let output = sorrel(root, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains(reason),
        "{stderr}"
    );
}

#[test]
fn a_handoff_is_pinned_to_the_recorded_and_tested_work() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    fs::write(root.join("a.txt"), "one\n").unwrap();
    fs::write(
        root.join("sorrel.workflow.yml"),
        "jobs:\n  test:\n    command: grep -q two a.txt\n",
    )
    .unwrap();
    ok(root, &["change", "create", "-m", "base"]);
    let base = ok(root, &["status"])["headSnapshot"]["id"].clone();
    ok(root, &["lane", "create", "--name", "agent"]);
    ok(root, &["lane", "switch", "agent"]);
    sorrel(root, &["workflow", "run", "test"]);

    fs::write(root.join("a.txt"), "two\n").unwrap();
    let create = [
        "handoff",
        "create",
        "--task",
        "Finish it",
        "--question",
        "Why?",
    ];
    fail(root, &create, "unrecorded changes");
    ok(root, &["change", "create", "-m", "two"]);
    let untested = ok(root, &create)["handoff"].clone();
    // The run before saw other files.
    assert_eq!(untested["verification"], json!([]));
    let run = ok(root, &["workflow", "run", "test"])["runId"].clone();

    let handoff = ok(root, &create)["handoff"].clone();
    assert_eq!(handoff["lane"]["name"], "agent");
    assert_eq!(handoff["baseSnapshot"], base);
    assert_eq!(handoff["questions"], json!(["Why?"]));
    assert_eq!(handoff["changes"].as_array().unwrap().len(), 1);
    assert_eq!(handoff["changes"][0]["message"], "two");
    assert_eq!(
        handoff["paths"],
        json!([{"path": "a.txt", "kind": "modified"}])
    );
    assert_eq!(handoff["verification"][0]["run"], run);
    assert_eq!(handoff["verification"][0]["status"], "completed");

    let id = handoff["id"].as_str().unwrap();
    assert_eq!(ok(root, &["handoff", "show", id])["laneMoved"], false);
    fs::write(root.join("a.txt"), "three\n").unwrap();
    ok(root, &["change", "create", "-m", "three"]);
    let shown = ok(root, &["handoff", "show", id]);
    assert_eq!(shown["laneMoved"], true);
    assert_eq!(shown["handoff"], handoff);
    let text = sorrel(root, &["handoff", "show", id]);
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.starts_with("Finish it\n") && text.contains("moved on"),
        "{text}"
    );
    assert_eq!(ok(root, &["handoff", "list"])["count"], 2);
    fail(root, &["handoff", "show", "nobody"], "not found");
    let since = ["handoff", "create", "--task", "x", "--since"];
    let other = "0".repeat(64);
    fail(root, &[&since[..], &[&other]].concat(), "does not descend");
}

/// Imported history begins with its own first commit, not where the lane did.
#[test]
fn an_imported_lane_can_be_handed_over() {
    let source = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(source.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stdout(std::process::Stdio::null())
            .status();
        assert!(status.unwrap().success());
    };
    git(&["init", "-q"]);
    fs::write(source.path().join("a.txt"), "one\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "first"]);
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["git", "import", source.path().to_str().unwrap()]);
    ok(root, &["doctor"]);
    let map = root.join(".sorrel/git-map.json");
    let saved = fs::read(&map).unwrap();
    let mut damaged: Value = serde_json::from_slice(&saved).unwrap();
    damaged["commits"][0]["snapshot"] = "0".repeat(64).into();
    fs::write(&map, damaged.to_string()).unwrap();
    assert!(!sorrel(root, &["doctor"]).status.success());
    fs::write(&map, saved).unwrap();
    let made = ok(root, &["handoff", "create", "--task", "x"]);
    let handoff = &made["handoff"];
    assert_eq!(handoff["changes"].as_array().unwrap().len(), 1);
    assert_eq!(
        handoff["paths"],
        json!([{"path": "a.txt", "kind": "added"}])
    );
}

/// What a snapshot cannot include may have decided the result.
#[cfg(unix)]
#[test]
fn a_run_that_saw_a_link_is_no_evidence() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    fs::write(
        root.join("sorrel.workflow.yml"),
        "jobs:\n  test:\n    command: test -L link\n",
    )
    .unwrap();
    ok(root, &["change", "create", "-m", "base"]);
    std::os::unix::fs::symlink("nowhere", root.join("link")).unwrap();
    let run = ok(root, &["workflow", "run", "test"]);
    assert_eq!(run["tested"]["complete"], false);
    assert_eq!(run["tested"]["snapshot"], Value::Null);
    fs::remove_file(root.join("link")).unwrap();
    assert_eq!(ok(root, &["run", "list"])["runs"][0]["testedHead"], false);
    let made = ok(root, &["handoff", "create", "--task", "x"]);
    assert_eq!(made["handoff"]["verification"], json!([]));
}

#[test]
fn work_can_be_described_since_a_merged_lane() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    let record = |file: &str| {
        fs::write(root.join(file), "x\n").unwrap();
        ok(root, &["change", "create", "-m", file]);
        let status = ok(root, &["status"]);
        status["headSnapshot"]["id"].as_str().unwrap().to_owned()
    };
    record("base");
    ok(root, &["lane", "create", "--name", "other"]);
    ok(root, &["lane", "switch", "other"]);
    let other = record("theirs");
    ok(root, &["lane", "switch", "lane_main"]);
    record("ours");
    ok(root, &["merge", "other"]);
    let made = ok(
        root,
        &["handoff", "create", "--task", "x", "--since", &other],
    );
    let handoff = &made["handoff"];
    // The merge and `ours`, not `base`, which the other lane had too.
    assert_eq!(handoff["changes"].as_array().unwrap().len(), 2);
    assert_eq!(handoff["paths"], json!([{"path": "ours", "kind": "added"}]));
}

/// Jobs can have the same name in several files.
#[test]
fn another_job_does_not_replace_a_failed_one() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    let workflow = |file: &str, command: &str| {
        let text = format!("jobs:\n  test:\n    command: {command}\n");
        fs::write(root.join(file), text).unwrap();
    };
    workflow("sorrel.workflow.yml", "exit 1");
    workflow("other.yml", "echo ok");
    ok(root, &["change", "create", "-m", "base"]);
    assert!(!sorrel(root, &["workflow", "run", "test"]).status.success());
    for _ in 0..2 {
        ok(root, &["workflow", "run", "test", "--file", "other.yml"]);
    }
    let made = ok(root, &["handoff", "create", "--task", "x"]);
    let runs = made["handoff"]["verification"].as_array().unwrap();
    let results: Vec<_> = runs
        .iter()
        .map(|run| (&run["file"], &run["status"]))
        .collect();
    assert_eq!(
        results,
        [
            (&json!("other.yml"), &json!("completed")),
            (&json!("sorrel.workflow.yml"), &json!("failed")),
        ]
    );
}
