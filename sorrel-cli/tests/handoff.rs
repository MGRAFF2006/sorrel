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
