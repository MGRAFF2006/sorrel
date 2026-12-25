//! Lanes that build on other lanes.

use std::{fs, path::Path, process::Command};

use serde_json::{json, Value};
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let output = sorrel(root, args);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {error}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fail(root: &Path, args: &[&str]) -> String {
    let output = sorrel(root, args);
    assert!(!output.status.success(), "{args:?}");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn record(root: &Path, path: &str, text: &str) {
    fs::write(root.join(path), text).unwrap();
    ok(root, &["change", "create", "-m", path]);
}

/// `lane_main` with `one`, which `two` builds on; `two` is active.
fn stack() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    record(root, "main.txt", "main\n");
    for name in ["one", "two"] {
        ok(root, &["lane", "create", "--stacked", "--name", name]);
        ok(root, &["lane", "switch", name]);
        record(root, &format!("{name}.txt"), "1\n");
    }
    dir
}

/// Names, targets and what needs a restack.
fn status(root: &Path) -> Value {
    let status = ok(root, &["stack", "status"]);
    let lanes = status["lanes"].as_array().unwrap();
    let name = |id: &Value| {
        let lane = lanes.iter().find(|lane| lane["id"] == *id);
        lane.map_or(id.clone(), |lane| lane["name"].clone())
    };
    lanes
        .iter()
        .map(|lane| json!([lane["name"], name(&lane["target"]), lane["needsRestack"]]))
        .collect()
}

#[test]
fn a_change_below_is_brought_up_lane_by_lane() {
    let dir = stack();
    let root = dir.path();
    ok(root, &["lane", "create", "--stacked", "--name", "three"]);
    assert_eq!(
        status(root),
        json!([
            ["one", "lane_main", false],
            ["two", "one", false],
            ["three", "two", false]
        ])
    );
    assert_eq!(ok(root, &["stack", "restack"])["status"], "current");

    ok(root, &["lane", "switch", "one"]);
    record(root, "one.txt", "2\n");
    assert_eq!(ok(root, &["stack", "restack"])["next"], json!(["two"]));
    assert_eq!(
        status(root),
        json!([
            ["one", "lane_main", false],
            ["two", "one", true],
            ["three", "two", false]
        ])
    );

    ok(root, &["lane", "switch", "two"]);
    // It would show the new work of `one` as removed.
    let error = fail(root, &["stack", "submit"]);
    assert!(error.contains("sorrel stack restack"), "{error}");
    let preview = ok(root, &["stack", "restack", "--dry-run"]);
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["diff"]["modified"], json!(["one.txt"]));
    assert_eq!(fs::read_to_string(root.join("one.txt")).unwrap(), "1\n");
    let restacked = ok(root, &["stack", "restack"]);
    assert_eq!(restacked["status"], "merged");
    assert_eq!(restacked["next"], json!(["three"]));
    assert_eq!(fs::read_to_string(root.join("one.txt")).unwrap(), "2\n");
    assert_eq!(fs::read_to_string(root.join("two.txt")).unwrap(), "1\n");
}

#[test]
fn a_lane_goes_to_main_once_the_one_below_is_there() {
    let dir = stack();
    let root = dir.path();
    ok(root, &["lane", "switch", "lane_main"]);
    ok(root, &["merge", "one"]);
    record(root, "main.txt", "more\n");
    ok(root, &["lane", "switch", "two"]);
    assert_eq!(
        status(root),
        json!([["one", "lane_main", false], ["two", "lane_main", true]])
    );
    ok(root, &["stack", "restack"]);
    assert_eq!(fs::read_to_string(root.join("main.txt")).unwrap(), "more\n");
    // Work that is added below afterwards counts again.
    ok(root, &["lane", "switch", "one"]);
    record(root, "one.txt", "2\n");
    assert_eq!(
        status(root),
        json!([["one", "lane_main", true], ["two", "one", true]])
    );
}

#[test]
fn lanes_are_only_stacked_on_request_and_never_in_a_circle() {
    let dir = stack();
    let root = dir.path();
    ok(root, &["lane", "create", "--name", "alone"]);
    ok(root, &["lane", "switch", "alone"]);
    assert_eq!(status(root), json!([["alone", "lane_main", false]]));

    let lanes = ok(root, &["lane", "list"]);
    let id = |name: &str| {
        let lanes = lanes["objects"].as_array().unwrap();
        let lane = lanes.iter().find(|lane| lane["name"] == name).unwrap();
        lane["id"].as_str().unwrap().to_owned()
    };
    let path = root.join(format!(".sorrel/lanes/{}.json", id("one")));
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["parent"] = json!(id("two"));
    fs::write(&path, record.to_string()).unwrap();
    ok(root, &["lane", "switch", "two"]);
    assert_eq!(status(root).as_array().unwrap().len(), 2);
}

#[test]
fn an_integrated_lane_does_not_hold_up_new_work_below() {
    let dir = stack();
    let root = dir.path();
    ok(root, &["lane", "switch", "lane_main"]);
    ok(root, &["merge", "two"]);
    ok(root, &["lane", "switch", "one"]);
    record(root, "one.txt", "2\n");
    ok(root, &["stack", "restack"]);
    // It gets as far as looking for the Hub.
    let error = fail(root, &["stack", "submit"]);
    assert!(!error.contains("restack"), "{error}");
    assert!(error.contains("remote"), "{error}");
}

#[test]
fn a_lane_does_not_fall_back_to_lanes_further_down() {
    let dir = stack();
    let root = dir.path();
    ok(root, &["lane", "create", "--stacked", "--name", "three"]);
    ok(root, &["lane", "switch", "three"]);
    record(root, "three.txt", "1\n");
    ok(root, &["lane", "switch", "lane_main"]);
    ok(root, &["merge", "two"]);
    ok(root, &["lane", "switch", "one"]);
    record(root, "one.txt", "2\n");
    // `lane_main` has all of `two`; the new work of `one` is none of its business.
    assert_eq!(
        status(root),
        json!([
            ["one", "lane_main", true],
            ["two", "one", false],
            ["three", "lane_main", false]
        ])
    );
    // `two` needs nothing more, although `one` has moved.
    assert_eq!(ok(root, &["stack", "restack"])["next"], json!([]));
}

#[test]
fn the_lowest_lane_is_compared_with_the_latest_main() {
    let dir = stack();
    let root = dir.path();
    ok(root, &["lane", "switch", "lane_main"]);
    // Every stack stands on it, but it is part of none.
    assert_eq!(status(root).as_array().unwrap().len(), 1);
    record(root, "main.txt", "more\n");
    ok(root, &["lane", "switch", "one"]);
    assert_eq!(status(root)[0], json!(["one", "lane_main", true]));
    let error = fail(root, &["stack", "submit"]);
    assert!(error.contains("sorrel stack restack"), "{error}");
}

#[test]
fn a_lane_whose_parent_is_lost_is_not_sent_to_main() {
    let dir = stack();
    let root = dir.path();
    let parent = ok(root, &["stack", "status"])["lanes"][0]["id"].clone();
    let record = format!(".sorrel/lanes/{}.json", parent.as_str().unwrap());
    fs::remove_file(root.join(record)).unwrap();
    for command in [
        &["stack", "submit"][..],
        &["stack", "restack"],
        &["lane", "submit"],
    ] {
        let error = fail(root, command);
        assert!(error.contains("no usable record or head"), "{error}");
    }
    let lane = ok(root, &["stack", "status"])["lanes"][0].clone();
    assert_eq!(lane["target"], Value::Null);
    assert!(lane["problem"].as_str().unwrap().contains("doctor"));
}

#[test]
fn a_lane_with_a_damaged_record_is_not_sent_to_main() {
    let dir = stack();
    let root = dir.path();
    let head: Value =
        serde_json::from_slice(&fs::read(root.join(".sorrel/HEAD")).unwrap()).unwrap();
    let path = format!(".sorrel/lanes/{}.json", head["lane"].as_str().unwrap());
    fs::write(root.join(path), "{").unwrap();
    let error = fail(root, &["lane", "submit"]);
    assert!(error.contains("on which lane it builds"), "{error}");
}

/// The id of a lane follows from name, contents and time.
#[test]
fn a_lane_is_not_replaced_by_one_that_builds_on_it() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    record(root, "main.txt", "main\n");
    let mut refused = false;
    // Both have to happen in the same second.
    for name in ["one", "two", "three", "four", "five"] {
        let create = ["lane", "create", "--stacked", "--name", name];
        let lane = ok(root, &create)["object"]["id"].clone();
        ok(root, &["lane", "switch", lane.as_str().unwrap()]);
        let again = sorrel(root, &create);
        refused |= String::from_utf8_lossy(&again.stderr).contains("a moment ago");
        assert_eq!(status(root)[0], json!([name, "lane_main", false]));
        if refused {
            break;
        }
        ok(root, &["lane", "switch", "lane_main"]);
    }
    assert!(refused);
}

#[test]
fn a_parent_that_is_no_id_counts_as_lost() {
    let dir = stack();
    let root = dir.path();
    let head: Value =
        serde_json::from_slice(&fs::read(root.join(".sorrel/HEAD")).unwrap()).unwrap();
    let path = root.join(format!(
        ".sorrel/lanes/{}.json",
        head["lane"].as_str().unwrap()
    ));
    let mut lane: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    lane["parent"] = json!(42);
    fs::write(&path, lane.to_string()).unwrap();
    let error = fail(root, &["lane", "submit"]);
    assert!(error.contains("builds on lane `42`"), "{error}");
}

#[test]
fn a_copy_of_a_lane_record_does_not_replace_it() {
    let dir = stack();
    let root = dir.path();
    let head: Value =
        serde_json::from_slice(&fs::read(root.join(".sorrel/HEAD")).unwrap()).unwrap();
    let lanes = root.join(".sorrel/lanes");
    let path = lanes.join(format!("{}.json", head["lane"].as_str().unwrap()));
    let mut lane: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    lane.as_object_mut().unwrap().remove("parent");
    fs::write(lanes.join("z-backup.json"), lane.to_string()).unwrap();
    let error = fail(root, &["lane", "submit"]);
    assert!(error.contains("two records"), "{error}");
}
