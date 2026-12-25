//! Leaving or finishing a merge when an earlier step got in the way, and
//! refusing lane ids that are not lane ids.

use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> std::process::Output {
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn sorrel_ok(root: &Path, args: &[&str]) -> String {
    let output = sorrel(root, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    String::from_utf8(output.stdout).unwrap()
}

fn sorrel_error(root: &Path, args: &[&str]) -> String {
    let output = sorrel(root, args);
    assert!(!output.status.success(), "{args:?} should fail");
    String::from_utf8(output.stderr).unwrap()
}

fn record(root: &Path, file: &str, content: &str) {
    std::fs::write(root.join(file), content).unwrap();
    sorrel_ok(root, &["change", "create", "-m", content.trim()]);
}

/// A workspace with a pending merge that conflicts in `file`.
fn conflicted(file: &str, base: &str, ours: &str, theirs: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    sorrel_ok(root, &["init"]);
    record(root, file, base);
    sorrel_ok(root, &["lane", "create", "--name", "other"]);
    sorrel_ok(root, &["lane", "switch", "other"]);
    record(root, file, theirs);
    sorrel_ok(root, &["lane", "switch", "lane_main"]);
    record(root, file, ours);
    sorrel_error(root, &["merge", "other"]);
    assert!(std::fs::read_to_string(root.join(file))
        .unwrap()
        .contains("<<<<<<< ours"));
    dir
}

#[test]
fn abort_leaves_a_merge_that_conflicts_in_provider_configuration() {
    let yaml = |name: &str| {
        format!(
            "secretRefs:\n  - id: secret_{name}\n    name: TOKEN\n    provider: dotenv:.{name}\n"
        )
    };
    let toml = |name: &str| format!("[project]\nname = \"{name}\"\n");
    let versions =
        |render: &dyn Fn(&str) -> String| [render("base"), render("ours"), render("theirs")];
    for (file, [base, ours, theirs]) in [
        ("sorrel.secrets.yml", versions(&yaml)),
        ("secretspec.toml", versions(&toml)),
    ] {
        let dir = conflicted(file, &base, &ours, &theirs);
        let root = dir.path();
        std::fs::write(root.join("notes.txt"), "mine\n").unwrap();

        sorrel_ok(root, &["merge", "--abort"]);

        assert_eq!(std::fs::read_to_string(root.join(file)).unwrap(), ours);
        assert_eq!(
            std::fs::read_to_string(root.join("notes.txt")).unwrap(),
            "mine\n"
        );
        assert!(!root.join(".sorrel/MERGE_STATE").exists());
    }
}

#[test]
fn abort_keeps_a_provider_file_that_only_the_recorded_configuration_names() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let config =
        |id: &str| format!("secretRefs:\n  - id: {id}\n    provider: dotenv:local-secrets\n");
    sorrel_ok(root, &["init"]);
    record(root, "sorrel.secrets.yml", "secretRefs: []\n");
    sorrel_ok(root, &["lane", "create", "--name", "other"]);
    sorrel_ok(root, &["lane", "switch", "other"]);
    // Recorded before this lane's configuration declares any provider file.
    std::fs::write(root.join("local-secrets"), "not secret yet\n").unwrap();
    record(root, "sorrel.secrets.yml", "secretRefs:\n  - id: theirs\n");
    sorrel_ok(root, &["lane", "switch", "lane_main"]);
    record(root, "sorrel.secrets.yml", &config("ours"));

    sorrel_error(root, &["merge", "other"]);
    let conflicted = std::fs::read(root.join("sorrel.secrets.yml")).unwrap();
    assert!(String::from_utf8_lossy(&conflicted).contains("<<<<<<< ours"));
    std::fs::write(root.join("local-secrets"), "TOKEN=real\n").unwrap();
    for invalid in [
        "secretRefs:\n  - provider: \"dotenv:%FF\"\n  - provider: dotenv:x\n",
        // Not even YAML, with and without the merge's markers.
        "secretRefs: [\n  - provider: dotenv:local-secrets\n",
        "<<<<<<< ours\nsecretRefs:\n  - provider: dotenv:local-secrets\n",
    ] {
        std::fs::write(root.join("sorrel.secrets.yml"), invalid).unwrap();
        let error = sorrel_error(root, &["merge", "--abort"]);
        assert!(error.contains("invalid workspace configuration"), "{error}");
        assert!(root.join("local-secrets").exists());
    }
    // Still conflicted, resolved without the declaration, and removed.
    for config in [Some(&conflicted[..]), Some(b"secretRefs: []\n"), None] {
        match config {
            Some(config) => std::fs::write(root.join("sorrel.secrets.yml"), config).unwrap(),
            None => std::fs::remove_file(root.join("sorrel.secrets.yml")).unwrap(),
        }
        let error = sorrel_error(root, &["merge", "--abort"]);
        assert!(error.contains("move it out of the workspace"), "{error}");
        assert_eq!(
            std::fs::read_to_string(root.join("local-secrets")).unwrap(),
            "TOKEN=real\n"
        );
    }

    // The advice works.
    std::fs::remove_file(root.join("local-secrets")).unwrap();
    sorrel_ok(root, &["merge", "--abort"]);
    assert!(std::fs::read_to_string(root.join("sorrel.secrets.yml"))
        .unwrap()
        .contains("dotenv:local-secrets"));
}

#[test]
fn continue_finishes_a_merge_whose_state_was_left_behind() {
    let dir = conflicted("a.txt", "base\n", "ours\n", "theirs\n");
    let root = dir.path();
    let state = root.join(".sorrel/MERGE_STATE");
    let left_behind = std::fs::read(&state).unwrap();
    std::fs::write(root.join("a.txt"), "resolved\n").unwrap();
    let first: Value =
        serde_json::from_str(&sorrel_ok(root, &["merge", "--continue", "--json"])).unwrap();

    // Removing the state failed, and work went on.
    std::fs::write(&state, &left_behind).unwrap();
    std::fs::write(root.join("a.txt"), "later edit\n").unwrap();
    let again: Value =
        serde_json::from_str(&sorrel_ok(root, &["merge", "--continue", "--json"])).unwrap();

    assert_eq!(again["alreadyRecorded"], true);
    assert_eq!(again["headSnapshot"], first["headSnapshot"]);
    assert!(!state.exists());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "later edit\n"
    );

    // Any other HEAD is still a different history.
    record(root, "a.txt", "recorded later\n");
    std::fs::write(&state, &left_behind).unwrap();
    let error = sorrel_error(root, &["merge", "--continue"]);
    assert!(error.contains("HEAD moved"), "{error}");
}

#[test]
fn a_head_that_names_no_lane_id_is_refused() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    sorrel_ok(root, &["init"]);
    record(root, "a.txt", "one\n");
    let head_path = root.join(".sorrel/HEAD");
    let recorded = std::fs::read(&head_path).unwrap();
    let mut head: Value = serde_json::from_slice(&recorded).unwrap();
    let main_head = std::fs::read(root.join(".sorrel/heads/lane_main")).unwrap();

    let malformed: [Value; 6] = [
        "lane+main".into(),
        "LANE_MAIN".into(),
        "../heads/lane_main".into(),
        "".into(),
        Value::Null,
        1.into(),
    ];
    for lane in malformed {
        head["lane"] = lane.clone();
        std::fs::write(&head_path, serde_json::to_vec(&head).unwrap()).unwrap();
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        for args in [&["status"][..], &["change", "create", "-m", "x"]] {
            let error = sorrel_error(root, args);
            assert!(error.contains("not a lane id"), "{lane} {args:?}: {error}");
            assert!(error.contains("HEAD"), "{error}");
        }
        assert_eq!(
            std::fs::read(root.join(".sorrel/heads/lane_main")).unwrap(),
            main_head
        );
    }

    // The message's remedy works.
    std::fs::write(&head_path, recorded).unwrap();
    sorrel_ok(root, &["change", "create", "-m", "two"]);
}
