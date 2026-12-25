//! Whether lanes merge cleanly and work together, before anybody merges them.

use std::{fs, path::Path, process::Command};

use serde_json::{json, Value};
use tempfile::TempDir;

fn run(root: &Path, args: &[&str]) -> std::process::Output {
    let output = Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {error}");
    output
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let args = [args, &["--json"]].concat();
    serde_json::from_slice(&run(root, &args).stdout).unwrap()
}

/// Starts a lane from `lane_main`, changes files there and goes back.
fn lane(root: &Path, name: &str, files: &[(&str, Option<&str>)]) {
    ok(root, &["lane", "create", "--name", name]);
    ok(root, &["lane", "switch", name]);
    change(root, name, files);
    ok(root, &["lane", "switch", "lane_main"]);
}

fn change(root: &Path, message: &str, files: &[(&str, Option<&str>)]) {
    for (path, text) in files {
        match text {
            Some(text) => fs::write(root.join(path), text).unwrap(),
            None => fs::remove_file(root.join(path)).unwrap(),
        }
    }
    ok(root, &["change", "create", "-m", message]);
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    ok(dir.path(), &["init"]);
    let files = [("a.txt", Some("1\n2\n3\n4\n5\n")), ("b.txt", Some("b\n"))];
    change(dir.path(), "base", &files);
    dir
}

/// Names of the lanes and what they conflict in.
fn pairs(root: &Path) -> Value {
    let found = ok(root, &["lane", "conflicts"]);
    let pairs = found["pairs"].as_array().unwrap();
    assert_eq!(found["clean"], pairs.is_empty());
    pairs
        .iter()
        .map(|pair| {
            let mut names = [&pair["lanes"][0]["name"], &pair["lanes"][1]["name"]];
            names.sort_by_key(|name| name.as_str().unwrap());
            let conflicts = pair["conflicts"].as_array().unwrap();
            let paths = conflicts.iter().map(|c| json!([c["path"], c["type"]]));
            json!([names, paths.collect::<Vec<_>>()])
        })
        .collect()
}

/// Every file with its contents, also those of Sorrel.
fn everything(root: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(directory) = open.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path);
            } else {
                found.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn names_lanes_and_files_and_changes_nothing() {
    let dir = repository();
    let root = dir.path();
    assert_eq!(ok(root, &["lane", "conflicts"])["openLanes"], json!([]));

    lane(root, "one", &[("a.txt", Some("ONE\n2\n3\n4\n5\n"))]);
    lane(root, "end", &[("a.txt", Some("1\n2\n3\n4\nEND\n"))]);
    // Other lines of the same file are no conflict.
    assert_eq!(pairs(root), json!([]));

    lane(
        root,
        "two",
        &[("a.txt", Some("TWO\n2\n3\n4\n5\n")), ("b.txt", None)],
    );
    lane(root, "three", &[("b.txt", Some("other\n"))]);
    // Unfinished work is left alone.
    fs::write(root.join("b.txt"), "unfinished\n").unwrap();
    let before = everything(root);
    let expected = json!([
        [["one", "two"], [["a.txt", "content"]]],
        [["three", "two"], [["b.txt", "modify_delete"]]],
    ]);
    let mut found = pairs(root);
    found.as_array_mut().unwrap().sort_by_key(Value::to_string);
    assert_eq!(found, expected);
    let human = String::from_utf8(run(root, &["lane", "conflicts"]).stdout).unwrap();
    assert!(human.contains("  a.txt  (content)\n"), "{human}");
    assert_eq!(everything(root), before);
}

#[test]
fn compares_with_the_default_lane_and_forgets_merged_work() {
    let dir = repository();
    let root = dir.path();
    lane(root, "one", &[("b.txt", Some("one\n"))]);
    lane(root, "same", &[("a.txt", Some("same\n"))]);
    ok(root, &["merge", "same"]);
    assert_eq!(pairs(root), json!([]));
    assert_eq!(
        ok(root, &["lane", "conflicts"])["openLanes"][0]["name"],
        "one"
    );

    change(root, "main", &[("b.txt", Some("main\n"))]);
    let name = &ok(root, &["lane", "list"])["objects"];
    let main = name
        .as_array()
        .unwrap()
        .iter()
        .find(|lane| lane["id"] == "lane_main");
    let main = main.unwrap()["name"].as_str().unwrap().to_owned();
    assert_eq!(
        pairs(root),
        json!([[[main, "one"], [["b.txt", "content"]]]])
    );
}

#[test]
fn a_lane_does_not_conflict_with_the_one_it_builds_on() {
    let dir = repository();
    let root = dir.path();
    ok(root, &["lane", "create", "--name", "below"]);
    ok(root, &["lane", "switch", "below"]);
    change(root, "below", &[("a.txt", Some("below\n"))]);
    ok(root, &["lane", "create", "--stacked", "--name", "above"]);
    ok(root, &["lane", "switch", "above"]);
    change(root, "above", &[("a.txt", Some("above\n"))]);
    assert_eq!(pairs(root), json!([]));

    // Once the lane below goes on in the same place, it does.
    ok(root, &["lane", "switch", "below"]);
    change(root, "more", &[("a.txt", Some("more\n"))]);
    assert_eq!(
        pairs(root),
        json!([[["above", "below"], [["a.txt", "content"]]]])
    );
}

/// `lane test`, with its exit code.
fn test_lanes(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .current_dir(root)
        .args([&["lane", "test"], args, &["--json"]].concat())
        .output()
        .unwrap();
    let json = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    (output.status.code().unwrap(), json)
}

/// Lanes that merge cleanly and pass alone, but not together.
fn incompatible() -> TempDir {
    let dir = repository();
    let root = dir.path();
    let jobs = "jobs:\n  test:\n    command: test ! -f x.txt || test ! -f y.txt\n  \
                both:\n    command: cat x.txt y.txt && pwd && touch left\n  \
                secret:\n    command: echo ran\n    secrets: [secret_demo]\n";
    change(root, "jobs", &[("sorrel.workflow.yml", Some(jobs))]);
    lane(root, "x", &[("x.txt", Some("from x\n"))]);
    lane(root, "y", &[("y.txt", Some("from y\n"))]);
    dir
}

#[test]
fn lanes_are_tested_together_without_changing_anything() {
    let dir = incompatible();
    let root = dir.path();
    // Not recorded, so not tested.
    fs::write(root.join("x.txt"), "unfinished\n").unwrap();
    let before = everything(root);

    assert_eq!(test_lanes(root, &["test", "--lane", "x"]).0, 0);
    assert_eq!(test_lanes(root, &["test", "--lane", "y"]).0, 0);
    let (code, failed) = test_lanes(root, &["test"]);
    assert_eq!((code, &failed["status"]), (1, &json!("failed")));

    let (code, both) = test_lanes(root, &["both", "--lane", "y", "--lane", "x", "--lane", "y"]);
    assert_eq!((code, &both["status"]), (0, &json!("completed")));
    let lanes = both["combined"].as_array().unwrap().iter().skip(1);
    let names: Vec<_> = lanes.map(|lane| lane["name"].clone()).collect();
    assert_eq!(names, ["y", "x"]);
    let printed = both["job"]["stdout"].as_str().unwrap();
    let place = printed.strip_prefix("from x\nfrom y\n").unwrap().trim();
    assert!(!Path::new(place).exists(), "{place} is removed");
    assert_eq!(everything(root), before);
}

#[test]
fn lanes_that_conflict_are_not_tested() {
    let dir = incompatible();
    let root = dir.path();
    lane(root, "z", &[("x.txt", Some("from z\n"))]);
    let (code, output) = test_lanes(root, &["both"]);
    assert_eq!((code, &output["status"]), (1, &json!("conflict")));
    assert_eq!(output["lane"]["name"], "z");
    assert_eq!(output["conflicts"][0]["path"], "x.txt");
    assert!(output.get("job").is_none());
}

#[test]
fn combined_lanes_get_no_secrets_and_no_way_around_the_policy() {
    let dir = incompatible();
    let root = dir.path();
    let (code, output) = test_lanes(root, &["secret"]);
    assert_eq!(
        (code, &output["error"]["kind"]),
        (1, &json!("secrets_unavailable"))
    );
    let output = Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .current_dir(root)
        .env("SORREL_WORKFLOW_POLICY", "restrictive")
        .args(["lane", "test", "test"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(printed.contains("Policy denied"), "{printed}");
}
