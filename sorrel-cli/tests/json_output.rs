use assert_cmd::Command;
use serde_json::{json, Value};
use sorrel_core::{
    write_snapshot, write_tree, EntryMode, EntryType, FileObjectStore, ObjectKind, ObjectRef,
    ObjectStore, SnapshotOptions, TreeEntry,
};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const PROTOCOL_VERSION: &str = "sorrel.protocol.v0";
const MOCK_TIMESTAMP: &str = "2026-06-24T09:00:00Z";

#[test]
fn init_writes_real_persistent_workspace() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let value = command_json(temp_dir.path(), &["init", "--json"]);

    assert_eq!(value["command"], "init");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["sorrelDir"], ".sorrel");
    assert_eq!(value["initialized"], true);
    assert_eq!(value["status"], "initialized");
    assert_eq!(value["defaultLane"]["id"], "lane_main");
    assert_eq!(value["defaultLane"]["name"], "main");
    assert_nonempty_str(&value["repoId"]);
    assert!(value["repoId"]
        .as_str()
        .is_some_and(|id| id.starts_with("repo_")));
    assert_content_id(&value["headSnapshot"]["id"]);
    assert_nonempty_str(&value["createdAt"]);

    // Real on-disk state exists.
    assert!(temp_dir.path().join(".sorrel/manifest.json").is_file());
    assert!(temp_dir.path().join(".sorrel/HEAD").is_file());
    assert!(temp_dir.path().join(".sorrel/objects").is_dir());
}

#[test]
fn init_human_output_guides_the_first_change() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(temp_dir.path())
        .arg("init")
        .output()
        .expect("init runs");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("init output is utf-8");
    assert!(stdout.contains("Next steps:"));
    assert!(stdout.contains("sorrel status"));
    assert!(stdout.contains("sorrel diff"));
    assert!(stdout.contains("sorrel change create -m"));
}

#[test]
fn init_is_idempotent_and_does_not_clobber() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let first = command_json(temp_dir.path(), &["init", "--json"]);
    let second = command_json(temp_dir.path(), &["init", "--json"]);

    assert_eq!(second["status"], "already_initialized");
    // The repository identity is preserved across a redundant init.
    assert_eq!(second["repoId"], first["repoId"]);
}

#[test]
fn workspace_manifest_rejects_unsupported_or_missing_schema_versions() {
    let versions = [
        Some(json!("sorrel.protocol.v1")),
        Some(json!("private-version-marker")),
        Some(json!(null)),
        Some(json!(42)),
        None,
    ];
    let commands: &[&[&str]] = &[
        &["status", "--json"],
        &["init", "--json"],
        &["change", "create", "-m", "blocked", "--json"],
        &["grant", "list", "--json"],
        &["workflow", "validate", "--json"],
        &["secret", "run", "--", "command-that-must-not-run"],
    ];
    for version in versions {
        let dir = TempDir::new().unwrap();
        command_json(dir.path(), &["init", "--json"]);
        let path = dir.path().join(".sorrel/manifest.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        match version {
            Some(version) => {
                manifest["schemaVersion"] = version;
            }
            None => {
                manifest.as_object_mut().unwrap().remove("schemaVersion");
            }
        }
        let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let head = std::fs::read(dir.path().join(".sorrel/HEAD")).unwrap();
        std::fs::write(dir.path().join("tracked.txt"), b"must not snapshot").unwrap();
        for args in commands {
            let output = Command::cargo_bin("sorrel")
                .unwrap()
                .current_dir(dir.path())
                .args(*args)
                .output()
                .unwrap();
            assert!(
                !output.status.success(),
                "{args:?} must reject incompatible manifest"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("unsupported workspace schema version"),
                "{args:?}: {stderr}"
            );
            assert!(!stderr.contains("private-version-marker"));
            assert!(output.stdout.is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(
                std::fs::read(dir.path().join(".sorrel/HEAD")).unwrap(),
                head
            );
            assert!(!dir.path().join(".sorrel/stat-cache.json").exists());
        }
    }
}

#[test]
fn workspace_manifest_preserves_supported_optional_fields() {
    let dir = TempDir::new().unwrap();
    command_json(dir.path(), &["init", "--json"]);
    let path = dir.path().join(".sorrel/manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["extension"] = json!({"enabled": true});
    let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        command_json(dir.path(), &["init", "--json"])["status"],
        "already_initialized"
    );
    assert_eq!(
        command_json(dir.path(), &["status", "--json"])["status"],
        "clean"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn status_reports_real_persisted_state_for_initialized_workspace() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let init = command_json(temp_dir.path(), &["init", "--json"]);

    // A freshly initialized, empty working tree is clean.
    let value = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(value["command"], "status");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["initialized"], true);
    assert_eq!(value["status"], "clean");
    assert_eq!(value["worktree"]["dirty"], false);
    assert_eq!(value["worktree"]["conflicts"], 0);
    assert_eq!(value["worktree"]["mergeInProgress"], false);
    assert_eq!(value["currentLane"]["id"], "lane_main");
    // status must reflect the SAME repo + HEAD that init persisted.
    assert_eq!(value["repoId"], init["repoId"]);
    assert_eq!(value["headSnapshot"]["id"], init["headSnapshot"]["id"]);
}

#[test]
fn status_detects_dirty_working_tree() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"hello\n").expect("write file");

    let value = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(value["status"], "dirty");
    assert_eq!(value["worktree"]["dirty"], true);
    let added = value["worktree"]["changes"]["added"]
        .as_array()
        .expect("added is an array");
    assert!(added.iter().any(|path| path == "a.txt"));
}

#[test]
fn human_status_lists_each_unrecorded_path() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    std::fs::write(root.join("kept.txt"), b"one\n").unwrap();
    std::fs::write(root.join("removed.txt"), b"gone\n").unwrap();
    command_json(root, &["init", "--json"]);
    command_json(root, &["change", "create", "-m", "baseline", "--json"]);

    let clean = human_stdout(root, &["status"]);
    assert!(clean.contains(": clean"), "{clean}");
    assert!(!clean.contains("Unrecorded changes"), "{clean}");

    std::fs::write(root.join("kept.txt"), b"two\n").unwrap();
    std::fs::remove_file(root.join("removed.txt")).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/new.txt"), b"new\n").unwrap();

    let dirty = human_stdout(root, &["status"]);
    assert!(dirty.contains(": dirty"), "{dirty}");
    assert!(dirty.contains("added:    src/new.txt"), "{dirty}");
    assert!(dirty.contains("modified: kept.txt"), "{dirty}");
    assert!(dirty.contains("deleted:  removed.txt"), "{dirty}");
    assert!(dirty.contains("sorrel change create"), "{dirty}");
}

/// A filename may contain line breaks or terminal escapes on POSIX. Human
/// status must keep each path on one row, so a crafted name cannot fake extra
/// rows (such as a deletion) or color the terminal; JSON keeps the raw name.
#[cfg(unix)]
#[test]
fn human_status_escapes_control_characters_in_paths() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    std::fs::write(root.join("kept.txt"), b"one\n").unwrap();
    command_json(root, &["init", "--json"]);
    command_json(root, &["change", "create", "-m", "baseline", "--json"]);

    let forged = "x\n  deleted:  kept.txt";
    let escape = "red\u{1b}[31m\tname";
    std::fs::write(root.join(forged), b"a\n").unwrap();
    std::fs::write(root.join(escape), b"b\n").unwrap();
    std::fs::write(root.join("plain \"q\".txt"), b"c\n").unwrap();

    let human = human_stdout(root, &["status"]);
    assert!(
        !human.lines().any(|line| line.starts_with("  deleted:")),
        "{human}"
    );
    assert!(!human.contains('\u{1b}'), "{human}");
    assert!(
        human.contains("added:    \"x\\n  deleted:  kept.txt\""),
        "{human}"
    );
    assert!(
        human.contains("added:    \"red\\u{1b}[31m\\tname\""),
        "{human}"
    );
    assert!(
        human.contains("added:    \"plain \\\"q\\\".txt\""),
        "{human}"
    );
    let rows: Vec<_> = human
        .lines()
        .filter(|line| line.starts_with("  added:") || line.starts_with("  deleted:"))
        .collect();
    assert_eq!(rows.len(), 3, "{human}");

    let json = command_json(root, &["status", "--json"]);
    let added = json["worktree"]["changes"]["added"]
        .as_array()
        .expect("added is an array");
    assert!(added.iter().any(|path| path == forged), "{json}");
    assert!(added.iter().any(|path| path == escape), "{json}");
    assert!(json["worktree"]["changes"]["deleted"]
        .as_array()
        .expect("deleted is an array")
        .is_empty());
}

fn human_stdout(current_dir: &Path, args: &[&str]) -> String {
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(current_dir)
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    String::from_utf8(output).expect("stdout is UTF-8")
}

#[test]
fn status_saves_only_durable_stat_cache_entries() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("tracked.txt"), b"cached bytes\n").expect("write file");

    // A preview must save the cache without retaining temporary blob references.
    let first = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(first["status"], "dirty");
    let cache_path = temp_dir.path().join(".sorrel/stat-cache.json");
    assert!(
        cache_path.is_file(),
        "status must persist .sorrel/stat-cache.json"
    );

    // The new file is not committed, so its preview-only blob must not be cached.
    let cache: Value = serde_json::from_slice(&std::fs::read(&cache_path).expect("read cache"))
        .expect("cache json");
    assert_eq!(cache["schemaVersion"], PROTOCOL_VERSION);
    assert!(
        cache["entries"].get("tracked.txt").is_none(),
        "cache must not reference a deleted preview blob"
    );

    // Re-running status with an unchanged working tree must still succeed and
    // report the same dirty result. Newly written files may conservatively miss
    // until verified after their ctime second.
    let second = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(second["status"], "dirty");
    assert_eq!(
        second["headSnapshot"]["id"], first["headSnapshot"]["id"],
        "unchanged re-snapshot must not move HEAD"
    );
    let added = second["worktree"]["changes"]["added"]
        .as_array()
        .expect("added is an array");
    assert!(added.iter().any(|path| path == "tracked.txt"));

    // Recording the change persists the cache too, and a follow-up status is
    // clean, proving the cache stays consistent after a snapshot advance.
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add tracked", "--json"],
    );
    assert!(cache_path.is_file(), "change create must persist the cache");
    let after = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(after["status"], "clean");
    let cache: Value = serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
    assert!(cache["entries"].get("tracked.txt").is_some());
}

#[test]
fn stat_cache_detects_preserved_mtime_edits_and_replacements() {
    use std::fs::{File, FileTimes};

    for replace in [false, true] {
        let temp_dir = TempDir::new().expect("temp dir");
        let path = temp_dir.path().join("tracked.txt");
        std::fs::write(&path, b"old\n").expect("initial file");
        command_json(temp_dir.path(), &["init", "--json"]);
        // Verify an aged file so this exercises reusable Unix fingerprints,
        // rather than only the conservative current-second miss.
        #[cfg(unix)]
        std::thread::sleep(std::time::Duration::from_secs(1));
        command_json(
            temp_dir.path(),
            &["change", "create", "-m", "initial bytes", "--json"],
        );
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(
            command_json(temp_dir.path(), &["status", "--json"])["status"],
            "clean"
        );

        let cache_path = temp_dir.path().join(".sorrel/stat-cache.json");
        let initial_cache = std::fs::read(&cache_path).unwrap();

        let changed_path = if replace {
            temp_dir.path().join("replacement.tmp")
        } else {
            path.clone()
        };
        std::fs::write(&changed_path, b"new\n").expect("same-size edit");
        File::open(&changed_path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(mtime))
            .unwrap();
        if replace {
            std::fs::rename(&changed_path, &path).expect("replace tracked file");
        }
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
        let status = command_json(temp_dir.path(), &["status", "--json"]);
        assert_eq!(status["status"], "dirty", "replacement={replace}");
        assert_eq!(
            status["worktree"]["changes"]["modified"],
            json!(["tracked.txt"])
        );
        // Independently prove change create rejects the stale cached bytes,
        // without depending on status having refreshed the entry first.
        std::fs::write(&cache_path, initial_cache).unwrap();
        let recorded = command_json(
            temp_dir.path(),
            &["change", "create", "-m", "preserved mtime edit", "--json"],
        );
        let snapshot_id = recorded["object"]["resultingSnapshot"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let store = FileObjectStore::new(temp_dir.path().join(".sorrel")).unwrap();
        let files = sorrel_core::read_snapshot_files(&store, &snapshot_id).unwrap();
        assert_eq!(files[Path::new("tracked.txt")], b"new\n");
        assert_eq!(
            command_json(temp_dir.path(), &["status", "--json"])["status"],
            "clean"
        );
    }
}

#[test]
fn status_reports_uninitialized_workspace() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let value = command_json(temp_dir.path(), &["status", "--json"]);

    assert_eq!(value["command"], "status");
    assert_eq!(value["initialized"], false);
    assert_eq!(value["status"], "uninitialized");
    assert_eq!(value["currentLane"], Value::Null);
    assert_eq!(value["headSnapshot"], Value::Null);
}

#[test]
fn repo_state_persists_across_separate_processes() {
    let temp_dir = TempDir::new().expect("temp dir is available");

    // Process 1: init.
    let init = command_json(temp_dir.path(), &["init", "--json"]);
    let repo_id = init["repoId"].as_str().expect("repoId is a string");
    let head = init["headSnapshot"]["id"]
        .as_str()
        .expect("head id is a string");

    // Process 2 (fresh invocation): status reads persisted state from disk.
    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["repoId"], repo_id);
    assert_eq!(status["headSnapshot"]["id"], head);
}

#[test]
fn change_create_records_real_change_and_advances_head() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let init = command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"hello\n").expect("write file");

    let value = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a.txt", "--json"],
    );
    assert_eq!(value["command"], "change create");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["status"], "created");
    assert_content_id(&value["object"]["id"]);
    assert_eq!(value["object"]["message"], "add a.txt");
    assert_eq!(value["object"]["changedPaths"], 1);
    let added = value["object"]["diff"]["added"]
        .as_array()
        .expect("added is an array");
    assert!(added.iter().any(|path| path == "a.txt"));

    // HEAD advanced: base is the init snapshot, result is a new snapshot.
    assert_eq!(
        value["object"]["baseSnapshot"]["id"],
        init["headSnapshot"]["id"]
    );
    assert_ne!(
        value["object"]["resultingSnapshot"]["id"],
        init["headSnapshot"]["id"]
    );

    // After recording, the working tree is clean again.
    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(
        status["headSnapshot"]["id"],
        value["object"]["resultingSnapshot"]["id"]
    );
}

#[test]
fn selective_change_create_preserves_json_contract_and_reports_only_selected_paths() {
    let temp_dir = TempDir::new().unwrap();
    let root = temp_dir.path();
    let init = command_json(root, &["init", "--json"]);
    std::fs::write(root.join("selected.txt"), b"selected").unwrap();
    std::fs::write(root.join("later.txt"), b"later").unwrap();
    let value = command_json(
        root,
        &[
            "change",
            "create",
            "-m",
            "select one",
            "--description",
            "literal file",
            "--path",
            "selected.txt",
            "--json",
        ],
    );
    assert_eq!(value["command"], "change create");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["status"], "created");
    assert_content_id(&value["object"]["id"]);
    assert_content_id(&value["object"]["resultingSnapshot"]["id"]);
    assert_eq!(value["object"]["kind"], "Change");
    assert_eq!(value["object"]["message"], "select one");
    assert_eq!(value["object"]["description"], "literal file");
    assert_eq!(
        value["object"]["baseSnapshot"]["id"],
        init["headSnapshot"]["id"]
    );
    assert_eq!(value["object"]["changedPaths"], 1);
    assert_eq!(
        value["object"]["diff"],
        json!({"added": ["selected.txt"], "modified": [], "deleted": []})
    );
    assert_eq!(
        command_json(root, &["status", "--json"])["worktree"]["changes"]["added"],
        json!(["later.txt"])
    );
}

#[test]
fn change_create_rejects_empty_change() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    // No working-tree edits since HEAD -> nothing to record -> failure.
    Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["change", "create", "-m", "nothing", "--json"])
        .assert()
        .failure();
}

#[test]
fn diff_reports_line_level_hunks_for_modified_text() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    std::fs::write(temp_dir.path().join("a.txt"), b"line1\nline2\nline3\n").expect("write");
    command_json(temp_dir.path(), &["init", "--json"]);
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add", "--json"],
    );

    // Modify one line and add one line.
    std::fs::write(
        temp_dir.path().join("a.txt"),
        b"line1\nLINE2\nline3\nline4\n",
    )
    .expect("write");

    let value = command_json(temp_dir.path(), &["diff", "--json"]);
    assert_eq!(value["command"], "diff");
    assert_eq!(value["mocked"], false);
    let files = value["files"].as_array().expect("files is an array");
    let file = files
        .iter()
        .find(|file| file["path"] == "a.txt")
        .expect("a.txt is in the diff");
    assert_eq!(file["kind"], "modified");
    assert_eq!(file["binary"], false);
    let hunks = file["hunks"].as_array().expect("hunks is an array");
    assert!(!hunks.is_empty());
    let lines = hunks[0]["lines"].as_array().expect("lines is an array");
    assert!(lines
        .iter()
        .any(|line| line["kind"] == "removed" && line["text"] == "line2"));
    assert!(lines
        .iter()
        .any(|line| line["kind"] == "added" && line["text"] == "LINE2"));
    assert!(lines
        .iter()
        .any(|line| line["kind"] == "added" && line["text"] == "line4"));
}

#[test]
fn diff_reports_final_newline_and_crlf_changes() {
    for (old, new, removed_ending, added_ending, marker) in [
        ("a\n", "a", None, Some("none"), "No newline at end of file"),
        ("a", "a\n", Some("none"), None, "No newline at end of file"),
        ("a\r\n", "a\n", Some("crlf"), None, "CRLF line ending"),
        ("a\n", "a\r\n", None, Some("crlf"), "CRLF line ending"),
    ] {
        let temp = TempDir::new().unwrap();
        std::fs::write(temp.path().join("a.txt"), old).unwrap();
        command_json(temp.path(), &["init", "--json"]);
        command_json(temp.path(), &["change", "create", "-m", "base", "--json"]);
        std::fs::write(temp.path().join("a.txt"), new).unwrap();
        let diff = command_json(temp.path(), &["diff", "--json"]);
        let file = &diff["files"][0];
        assert_eq!(file["kind"], "modified");
        assert_eq!(file["binary"], false);
        let lines = file["hunks"][0]["lines"].as_array().unwrap();
        let removed = lines.iter().find(|line| line["kind"] == "removed").unwrap();
        let added = lines.iter().find(|line| line["kind"] == "added").unwrap();
        assert_eq!(removed["text"], "a");
        assert_eq!(added["text"], "a");
        assert_eq!(
            removed.get("lineEnding").and_then(Value::as_str),
            removed_ending
        );
        assert_eq!(
            added.get("lineEnding").and_then(Value::as_str),
            added_ending
        );
        let human = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(temp.path())
            .arg("diff")
            .output()
            .unwrap();
        assert!(human.status.success());
        let human = String::from_utf8(human.stdout).unwrap();
        assert!(human.contains(marker));
        assert!(human.contains("@@ -1,1 +1,1 @@"));
    }
}

#[test]
fn diff_reports_no_changes_when_clean() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    let value = command_json(temp_dir.path(), &["diff", "--json"]);
    assert_eq!(value["command"], "diff");
    assert_eq!(
        value["files"].as_array().expect("files is an array").len(),
        0
    );
}

#[test]
fn log_walks_change_history_from_head() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"a\n").expect("write");
    let first = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a", "--json"],
    );
    std::fs::write(temp_dir.path().join("b.txt"), b"b\n").expect("write");
    let second = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add b", "--json"],
    );

    let value = command_json(temp_dir.path(), &["log", "--json"]);
    assert_eq!(value["command"], "log");
    let entries = value["entries"].as_array().expect("entries is an array");
    // initial snapshot + two changes, most recent first.
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["message"], "add b");
    assert_eq!(entries[1]["message"], "add a");
    assert_eq!(entries[2]["message"], "initial snapshot");
    assert_eq!(entries[2]["root"], true);

    // Indexed changes expose change id, author, and timestamp from the Change object.
    assert_eq!(entries[0]["change"]["id"], second["object"]["id"]);
    assert_eq!(entries[1]["change"]["id"], first["object"]["id"]);
    assert_content_id(&entries[0]["change"]["id"]);
    assert_content_id(&entries[1]["change"]["id"]);
    assert_nonempty_str(&entries[0]["author"]);
    assert_nonempty_str(&entries[1]["author"]);
    assert_eq!(entries[0]["author"], entries[1]["author"]);
    assert_nonempty_str(&entries[0]["createdAt"]);
    assert_nonempty_str(&entries[1]["createdAt"]);
    assert_eq!(
        entries[0]["snapshot"]["id"],
        second["object"]["resultingSnapshot"]["id"]
    );
    assert_eq!(
        entries[1]["snapshot"]["id"],
        first["object"]["resultingSnapshot"]["id"]
    );

    // The initial snapshot has no index entry / Change object.
    assert_eq!(entries[2]["change"], Value::Null);
    assert_eq!(entries[2]["author"], Value::Null);
}

#[test]
fn log_survives_missing_changes_index() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"a\n").expect("write");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a", "--json"],
    );
    std::fs::write(temp_dir.path().join("b.txt"), b"b\n").expect("write");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add b", "--json"],
    );

    // Simulate a repo initialized before the index existed.
    let index_path = temp_dir.path().join(".sorrel/changes.index");
    assert!(
        index_path.is_file(),
        "change create must write changes.index"
    );
    std::fs::remove_file(&index_path).expect("delete changes.index");

    let value = command_json(temp_dir.path(), &["log", "--json"]);
    assert_eq!(value["command"], "log");
    let entries = value["entries"].as_array().expect("entries is an array");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["message"], "add b");
    assert_eq!(entries[1]["message"], "add a");
    assert_eq!(entries[2]["message"], "initial snapshot");
    // Without the index, change/author are null; log still succeeds.
    assert_eq!(entries[0]["change"], Value::Null);
    assert_eq!(entries[0]["author"], Value::Null);
    assert_eq!(entries[1]["change"], Value::Null);
    assert_eq!(entries[1]["author"], Value::Null);
}

#[test]
fn change_create_appends_changes_index() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"a\n").expect("write");
    let created = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a", "--json"],
    );

    let index_path = temp_dir.path().join(".sorrel/changes.index");
    assert!(index_path.is_file());
    let text = std::fs::read_to_string(&index_path).expect("read index");
    let line = text.lines().next().expect("one index line");
    let record: Value = serde_json::from_str(line).expect("index line is json");
    assert_eq!(
        record["snapshot"],
        created["object"]["resultingSnapshot"]["id"]
    );
    assert_eq!(record["change"], created["object"]["id"]);
}

#[test]
fn log_respects_limit() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"a\n").expect("write");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a", "--json"],
    );

    let value = command_json(temp_dir.path(), &["log", "--limit", "1", "--json"]);
    let entries = value["entries"].as_array().expect("entries is an array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["message"], "add a");
}

#[test]
fn change_list_walks_recorded_changes() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"hello\n").expect("write file");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a.txt", "--json"],
    );

    let value = command_json(temp_dir.path(), &["change", "list", "--json"]);
    assert_eq!(value["command"], "change list");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["count"], 1);
    let objects = value["objects"].as_array().expect("objects is an array");
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["kind"], "Change");
    assert_eq!(objects[0]["message"], "add a.txt");
    assert_content_id(&objects[0]["resultingSnapshot"]["id"]);
}

#[test]
fn change_list_is_empty_for_fresh_repo() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    let value = command_json(temp_dir.path(), &["change", "list", "--json"]);
    assert_eq!(value["count"], 0);
    assert!(value["objects"].as_array().expect("array").is_empty());
}

#[test]
fn lane_create_persists_real_lane() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let init = command_json(temp_dir.path(), &["init", "--json"]);

    let value = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/docs", "--json"],
    );
    assert_eq!(value["command"], "lane create");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["status"], "created");
    assert_eq!(value["object"]["kind"], "Lane");
    assert_eq!(value["object"]["name"], "agent/docs");
    assert_content_id(&value["object"]["id"]);
    assert_content_id(&value["object"]["baseSnapshot"]["id"]);

    // The lane is persisted on disk under .sorrel/lanes/.
    let lane_id = value["object"]["id"].as_str().expect("lane id");
    assert!(temp_dir
        .path()
        .join(format!(".sorrel/lanes/{lane_id}.json"))
        .is_file());
    // New lanes also get an initial per-lane head at the current HEAD snapshot.
    let head_path = temp_dir.path().join(format!(".sorrel/heads/{lane_id}"));
    assert!(head_path.is_file());
    let head_file: Value =
        serde_json::from_slice(&std::fs::read(&head_path).expect("read lane head"))
            .expect("lane head json");
    assert_eq!(head_file["snapshot"], init["headSnapshot"]["id"]);
}

#[test]
fn lane_list_shows_default_lane_after_init() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let init = command_json(temp_dir.path(), &["init", "--json"]);

    let value = command_json(temp_dir.path(), &["lane", "list", "--json"]);
    assert_eq!(value["command"], "lane list");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["count"], 1);
    assert_eq!(value["activeLane"]["id"], "lane_main");

    let objects = value["objects"].as_array().expect("objects array");
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["id"], "lane_main");
    assert_eq!(objects[0]["name"], "main");
    assert_eq!(objects[0]["active"], true);
    assert_eq!(objects[0]["headSnapshot"]["id"], init["headSnapshot"]["id"]);
    assert!(temp_dir.path().join(".sorrel/heads/lane_main").is_file());
}

#[test]
fn lane_create_and_list_shows_both_lanes() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    let value = command_json(temp_dir.path(), &["lane", "list", "--json"]);
    assert_eq!(value["count"], 2);
    assert_eq!(value["activeLane"]["id"], "lane_main");

    let objects = value["objects"].as_array().expect("objects array");
    let main = objects
        .iter()
        .find(|lane| lane["id"] == "lane_main")
        .expect("default lane present");
    let feature = objects
        .iter()
        .find(|lane| lane["id"] == feature_id)
        .expect("created lane present");
    assert_eq!(main["active"], true);
    assert_eq!(feature["active"], false);
    assert_eq!(feature["name"], "agent/feature");
    assert_content_id(&feature["headSnapshot"]["id"]);
}

#[test]
fn lane_switch_on_clean_tree_changes_head_and_restores_files() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    std::fs::write(temp_dir.path().join("main.txt"), b"on main\n").expect("write");
    let main_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add main.txt", "--json"],
    );
    let main_snapshot = main_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("main snapshot")
        .to_owned();

    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    let switched = command_json(temp_dir.path(), &["lane", "switch", &feature_id, "--json"]);
    assert_eq!(switched["command"], "lane switch");
    assert_eq!(switched["status"], "switched");
    assert_eq!(switched["lane"]["id"], feature_id);
    assert_eq!(switched["headSnapshot"]["id"], main_snapshot);

    // Edit only on the feature lane, then record.
    std::fs::write(temp_dir.path().join("feature.txt"), b"on feature\n").expect("write");
    let feature_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add feature.txt", "--json"],
    );
    let feature_snapshot = feature_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("feature snapshot")
        .to_owned();
    assert_ne!(feature_snapshot, main_snapshot);

    // Switch back to main: HEAD moves and feature.txt disappears.
    let back = command_json(temp_dir.path(), &["lane", "switch", "lane_main", "--json"]);
    assert_eq!(back["lane"]["id"], "lane_main");
    assert_eq!(back["headSnapshot"]["id"], main_snapshot);

    let head: Value = serde_json::from_slice(
        &std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD"),
    )
    .expect("HEAD json");
    assert_eq!(head["lane"], "lane_main");
    assert_eq!(head["snapshot"], main_snapshot);
    assert!(temp_dir.path().join("main.txt").is_file());
    assert!(!temp_dir.path().join("feature.txt").exists());

    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(status["currentLane"]["id"], "lane_main");
    assert_eq!(status["headSnapshot"]["id"], main_snapshot);
}

#[test]
fn lane_switch_with_dirty_tree_fails_without_modifying_state() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    std::fs::write(temp_dir.path().join("dirty.txt"), b"uncommitted\n").expect("write");
    let head_before = std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD");
    let main_head_before =
        std::fs::read(temp_dir.path().join(".sorrel/heads/lane_main")).expect("read main head");

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["lane", "switch", &feature_id, "--json"])
        .output()
        .expect("run lane switch");
    assert!(
        !output.status.success(),
        "dirty switch should fail: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("uncommitted"),
        "stderr should mention uncommitted changes: {stderr}"
    );

    let head_after = std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD");
    let main_head_after =
        std::fs::read(temp_dir.path().join(".sorrel/heads/lane_main")).expect("read main head");
    assert_eq!(
        head_before, head_after,
        "dirty switch must not rewrite HEAD"
    );
    assert_eq!(
        main_head_before, main_head_after,
        "dirty switch must not rewrite lane heads"
    );
    assert!(temp_dir.path().join("dirty.txt").is_file());

    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["currentLane"]["id"], "lane_main");
    assert_eq!(status["status"], "dirty");
}

#[test]
fn lane_switch_to_missing_lane_fails() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    let head_before = std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD");

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["lane", "switch", "lane_does_not_exist", "--json"])
        .output()
        .expect("run lane switch");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not exist"),
        "stderr should mention missing lane: {stderr}"
    );

    let head_after = std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD");
    assert_eq!(head_before, head_after);
}

#[test]
fn lane_switch_and_merge_accept_a_unique_lane_name() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let created = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    let switched = command_json(root, &["lane", "switch", "feature", "--json"]);
    assert_eq!(switched["lane"]["id"], feature_id);
    std::fs::write(root.join("feature.txt"), b"feature\n").expect("write");
    command_json(root, &["change", "create", "-m", "feature", "--json"]);

    // The default lane is addressable by its name too.
    let back = command_json(root, &["lane", "switch", "main", "--json"]);
    assert_eq!(back["lane"]["id"], "lane_main");
    assert!(!root.join("feature.txt").exists());

    let merged = command_json(root, &["merge", "feature", "--json"]);
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["lane"]["id"], feature_id);
    assert!(root.join("feature.txt").is_file());
}

#[test]
fn ambiguous_or_unknown_lane_names_are_rejected_with_guidance() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    let first = command_json(root, &["lane", "create", "--name", "dup", "--json"]);
    // Two lanes share the name but start from different snapshots.
    std::fs::write(root.join("a.txt"), b"a\n").expect("write");
    command_json(root, &["change", "create", "-m", "a", "--json"]);
    let second = command_json(root, &["lane", "create", "--name", "dup", "--json"]);
    assert_ne!(first["object"]["id"], second["object"]["id"]);
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    for args in [["lane", "switch", "dup"], ["merge", "dup", "--json"]] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("ambiguous"), "{stderr}");
        for lane in [&first, &second] {
            let id = lane["object"]["id"].as_str().unwrap();
            assert!(stderr.contains(id), "{stderr}");
        }
    }

    let unknown = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["lane", "switch", "nope"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("sorrel lane list"));
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
}

#[cfg(unix)]
#[test]
fn lane_name_lookup_fails_when_the_lane_registry_cannot_be_listed() {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    let created = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    // Search but not list permission: records open by id, names cannot be
    // checked for uniqueness.
    let lanes = root.join(".sorrel/lanes");
    std::fs::set_permissions(&lanes, std::fs::Permissions::from_mode(0o300)).expect("chmod");
    if std::fs::read_dir(&lanes).is_ok() {
        // Running with privileges that bypass directory permissions.
        std::fs::set_permissions(&lanes, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        return;
    }
    for args in [
        ["lane", "switch", "feature"],
        ["merge", "feature", "--json"],
    ] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("cannot list lane records"),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains(".sorrel/lanes"), "{args:?}: {stderr}");
    }
    let switched = command_json(root, &["lane", "switch", &feature_id, "--json"]);
    assert_eq!(switched["lane"]["id"], feature_id);
    std::fs::set_permissions(&lanes, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    command_json(root, &["lane", "switch", "lane_main", "--json"]);
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
}

#[test]
fn lane_name_differing_only_in_case_from_an_id_resolves_to_the_named_lane() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let created = command_json(root, &["lane", "create", "--name", "LANE_MAIN", "--json"]);
    let named_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();
    command_json(root, &["lane", "switch", &named_id, "--json"]);
    std::fs::write(root.join("named.txt"), b"named\n").expect("write");
    command_json(root, &["change", "create", "-m", "named", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);

    // `LANE_MAIN` is not id syntax (only `lane_main` and 64 lowercase hex
    // characters are), so it is a name and never probes `LANE_MAIN.json`,
    // which a case-insensitive volume would open as `lane_main.json`.
    let merged = command_json(root, &["merge", "LANE_MAIN", "--json"]);
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["lane"]["id"], named_id);
    assert!(root.join("named.txt").is_file());

    let switched = command_json(root, &["lane", "switch", "LANE_MAIN", "--json"]);
    assert_eq!(switched["lane"]["id"], named_id);
}

#[test]
fn lane_name_match_without_a_lane_id_is_rejected() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    let first = command_json(root, &["lane", "create", "--name", "dup", "--json"]);
    std::fs::write(root.join("a.txt"), b"a\n").expect("write");
    command_json(root, &["change", "create", "-m", "a", "--json"]);
    let second = command_json(root, &["lane", "create", "--name", "dup", "--json"]);
    let damaged_id = first["object"]["id"].as_str().expect("lane id");
    assert_ne!(Some(damaged_id), second["object"]["id"].as_str());
    let damaged = root.join(format!(".sorrel/lanes/{damaged_id}.json"));
    let mut record: Value =
        serde_json::from_slice(&std::fs::read(&damaged).expect("read")).expect("json");
    record.as_object_mut().expect("object").remove("id");
    std::fs::write(&damaged, serde_json::to_vec(&record).expect("json")).expect("write");
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    for args in [["lane", "switch", "dup"], ["merge", "dup", "--json"]] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("{damaged_id}.json")), "{stderr}");
        assert!(stderr.contains("has no lane id"), "{stderr}");
    }
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
}

#[test]
fn damaged_record_for_a_lane_id_selector_is_rejected_not_resolved_by_name() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    // Another lane is *named* like the default lane's id.
    let colliding = command_json(root, &["lane", "create", "--name", "lane_main", "--json"]);
    let colliding_id = colliding["object"]["id"].as_str().expect("lane id");
    assert_ne!(colliding_id, "lane_main");
    command_json(root, &["lane", "switch", colliding_id, "--json"]);
    std::fs::write(root.join("colliding.txt"), b"colliding\n").expect("write");
    command_json(root, &["change", "create", "-m", "colliding", "--json"]);
    command_json(root, &["lane", "switch", "main", "--json"]);
    std::fs::write(root.join("main.txt"), b"main\n").expect("write");
    command_json(root, &["change", "create", "-m", "main", "--json"]);
    command_json(root, &["lane", "switch", colliding_id, "--json"]);

    let lanes = root.join(".sorrel/lanes");
    let damaged = lanes.join("lane_main.json");
    let mut record: Value =
        serde_json::from_slice(&std::fs::read(&damaged).expect("read")).expect("json");
    record.as_object_mut().expect("object").remove("id");
    let without_id = serde_json::to_vec(&record).expect("json");
    // A record whose id was changed to the lane *named* `lane_main` must not
    // redirect `lane_main` there.
    record["id"] = json!(colliding_id);
    let foreign_id = serde_json::to_vec(&record).expect("json");
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    for contents in [without_id, b"{not json".to_vec(), foreign_id] {
        std::fs::write(&damaged, &contents).expect("write");
        for args in [
            ["lane", "switch", "lane_main"],
            ["merge", "lane_main", "--json"],
        ] {
            let output = Command::cargo_bin("sorrel")
                .unwrap()
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert!(!output.status.success(), "{args:?} succeeded");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("lane_main.json"), "{stderr}");
            assert!(
                stderr.contains("cannot resolve lane `lane_main`"),
                "{stderr}"
            );
        }
        assert_eq!(
            head_before,
            std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
        );
        assert!(!root.join("main.txt").exists());
    }
}

#[test]
fn long_lane_name_resolves_by_name_without_a_filename_probe() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    // `<name>.json` would exceed the usual 255-byte filename limit.
    let name = "a".repeat(251);
    let created = command_json(root, &["lane", "create", "--name", &name, "--json"]);
    let lane_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    let switched = command_json(root, &["lane", "switch", &name, "--json"]);
    assert_eq!(switched["lane"]["id"], lane_id);
    std::fs::write(root.join("long.txt"), b"long\n").expect("write");
    command_json(root, &["change", "create", "-m", "long", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);
    let merged = command_json(root, &["merge", &name, "--json"]);
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["lane"]["id"], lane_id);
}

#[test]
fn lane_name_match_whose_id_does_not_match_its_filename_is_rejected() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let feature = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let feature_id = feature["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();
    let other = command_json(root, &["lane", "create", "--name", "other", "--json"]);
    let other_id = other["object"]["id"].as_str().expect("lane id").to_owned();
    command_json(root, &["lane", "switch", &other_id, "--json"]);
    std::fs::write(root.join("other.txt"), b"other\n").expect("write");
    command_json(root, &["change", "create", "-m", "other", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);

    // `feature`'s record now claims to be `other`.
    let damaged = root.join(format!(".sorrel/lanes/{feature_id}.json"));
    let mut record: Value =
        serde_json::from_slice(&std::fs::read(&damaged).expect("read")).expect("json");
    record["id"] = json!(other_id);
    std::fs::write(&damaged, serde_json::to_vec(&record).expect("json")).expect("write");
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    for args in [
        ["lane", "switch", "feature"],
        ["merge", "feature", "--json"],
    ] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("{feature_id}.json")), "{stderr}");
        assert!(stderr.contains("does not match its filename"), "{stderr}");
    }
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
    assert!(!root.join("other.txt").exists());
}

#[test]
fn lane_name_match_with_noncanonical_id_is_rejected() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    std::fs::write(root.join("main.txt"), b"main\n").expect("write");
    command_json(root, &["change", "create", "-m", "main", "--json"]);
    command_json(root, &["lane", "switch", "feature", "--json"]);
    assert!(!root.join("main.txt").exists());

    // `lane+main` matches its filename stem, but it is not a lane id the CLI
    // writes; the head lookup would sanitize it to `lane_main`.
    let record = root.join(".sorrel/lanes/lane+main.json");
    std::fs::write(
        &record,
        serde_json::to_vec(&json!({ "kind": "Lane", "id": "lane+main", "name": "orphan" }))
            .expect("json"),
    )
    .expect("write");
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    for args in [["merge", "orphan", "--json"], ["lane", "switch", "orphan"]] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("lane+main.json"), "{stderr}");
        assert!(stderr.contains("not a valid lane id"), "{stderr}");
        assert_eq!(
            head_before,
            std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
        );
        assert!(!root.join("main.txt").exists());
        assert_eq!(
            std::fs::read(root.join("base.txt")).expect("read"),
            b"base\n"
        );
    }
}

#[cfg(unix)]
#[test]
fn fifo_lane_record_is_rejected_without_blocking() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    let created = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    // An id selector whose own record is a FIFO, and a name scan passing one.
    let lanes = root.join(".sorrel/lanes");
    let id_record = lanes.join(format!("{feature_id}.json"));
    let stray = lanes.join("zz_fifo.json");
    let id_record_bytes = std::fs::read(&id_record).expect("read record");
    for (fifo, selector) in [(&id_record, feature_id.as_str()), (&stray, "main")] {
        let _ = std::fs::remove_file(fifo);
        let made = std::process::Command::new("mkfifo")
            .arg(fifo)
            .status()
            .expect("run mkfifo");
        assert!(made.success());
        for args in [["lane", "switch", selector], ["merge", selector, "--json"]] {
            let output = Command::cargo_bin("sorrel")
                .unwrap()
                .current_dir(root)
                .args(args)
                .timeout(std::time::Duration::from_secs(30))
                .output()
                .unwrap();
            assert!(!output.status.success(), "{args:?} succeeded");
            let stderr = String::from_utf8_lossy(&output.stderr);
            let file_name = fifo.file_name().unwrap().to_string_lossy();
            assert!(stderr.contains(file_name.as_ref()), "{args:?}: {stderr}");
            assert!(stderr.contains("not a regular file"), "{args:?}: {stderr}");
        }
        std::fs::remove_file(fifo).expect("remove fifo");
    }
    std::fs::write(&id_record, id_record_bytes).expect("restore record");
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
}

#[cfg(unix)]
#[test]
fn dangling_symlink_for_a_lane_id_record_is_an_id_specific_error() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    command_json(root, &["lane", "switch", "feature", "--json"]);
    let record = root.join(".sorrel/lanes/lane_main.json");
    std::fs::remove_file(&record).expect("remove record");
    std::os::unix::fs::symlink("missing-target.json", &record).expect("symlink");
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");

    for args in [
        ["lane", "switch", "lane_main"],
        ["merge", "lane_main", "--json"],
    ] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        // The present-but-damaged record is reported with repair guidance,
        // not as an unknown lane name.
        assert!(
            stderr.contains("cannot resolve lane `lane_main`: lane record"),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains("lane_main.json"), "{args:?}: {stderr}");
        assert!(stderr.contains("symbolic link"), "{args:?}: {stderr}");
        assert!(!stderr.contains("does not exist"), "{args:?}: {stderr}");
    }
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
}

#[test]
fn malformed_unrelated_lane_record_does_not_break_id_selection() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let root = temp_dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("base.txt"), b"base\n").expect("write");
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let created = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();
    std::fs::write(root.join(".sorrel/lanes/zz_broken.json"), b"{not json").expect("write");

    let switched = command_json(root, &["lane", "switch", &feature_id, "--json"]);
    assert_eq!(switched["lane"]["id"], feature_id);
    std::fs::write(root.join("feature.txt"), b"feature\n").expect("write");
    command_json(root, &["change", "create", "-m", "feature", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);
    let merged = command_json(root, &["merge", &feature_id, "--json"]);
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["lane"]["id"], feature_id);

    // A name cannot be resolved safely past an unreadable record; the error
    // names that record and points at the id instead.
    let head_before = std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD");
    for args in [
        ["lane", "switch", "feature"],
        ["merge", "feature", "--json"],
    ] {
        let output = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("zz_broken.json"), "{stderr}");
        assert!(stderr.contains("lane id"), "{stderr}");
    }
    assert_eq!(
        head_before,
        std::fs::read(root.join(".sorrel/HEAD")).expect("read HEAD")
    );
}

#[test]
fn lane_create_requires_a_name() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(temp_dir.path())
        .args(["lane", "create"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--name"));
    let lanes = command_json(temp_dir.path(), &["lane", "list", "--json"]);
    assert_eq!(lanes["count"], 1, "no lane may be created without a name");
}

#[test]
fn lane_heads_advance_independently() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    std::fs::write(temp_dir.path().join("shared.txt"), b"base\n").expect("write");
    let base = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add shared", "--json"],
    );
    let base_snapshot = base["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("base snapshot")
        .to_owned();

    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    // Advance main after the branch point.
    std::fs::write(temp_dir.path().join("main-only.txt"), b"main\n").expect("write");
    let main_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "main advance", "--json"],
    );
    let main_snapshot = main_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("main snapshot")
        .to_owned();
    assert_ne!(main_snapshot, base_snapshot);

    // Switch to feature (still at base) and advance it separately.
    command_json(temp_dir.path(), &["lane", "switch", &feature_id, "--json"]);
    assert!(!temp_dir.path().join("main-only.txt").exists());
    std::fs::write(temp_dir.path().join("feature-only.txt"), b"feature\n").expect("write");
    let feature_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "feature advance", "--json"],
    );
    let feature_snapshot = feature_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("feature snapshot")
        .to_owned();
    assert_ne!(feature_snapshot, main_snapshot);
    assert_ne!(feature_snapshot, base_snapshot);

    let listed = command_json(temp_dir.path(), &["lane", "list", "--json"]);
    let objects = listed["objects"].as_array().expect("objects");
    let main = objects
        .iter()
        .find(|lane| lane["id"] == "lane_main")
        .expect("main");
    let feature = objects
        .iter()
        .find(|lane| lane["id"] == feature_id)
        .expect("feature");
    assert_eq!(main["headSnapshot"]["id"], main_snapshot);
    assert_eq!(feature["headSnapshot"]["id"], feature_snapshot);
    assert_eq!(feature["active"], true);
    assert_eq!(main["active"], false);

    // Returning to main restores main-only isolation.
    command_json(temp_dir.path(), &["lane", "switch", "lane_main", "--json"]);
    assert!(temp_dir.path().join("main-only.txt").is_file());
    assert!(!temp_dir.path().join("feature-only.txt").exists());
    assert!(temp_dir.path().join("shared.txt").is_file());
}

#[test]
fn merge_fast_forwards_when_active_lane_has_not_diverged() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    std::fs::write(temp_dir.path().join("base.txt"), b"base\n").expect("write");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add base", "--json"],
    );

    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    command_json(temp_dir.path(), &["lane", "switch", &feature_id, "--json"]);
    std::fs::write(temp_dir.path().join("feature.txt"), b"feature\n").expect("write");
    let feature_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "feature work", "--json"],
    );
    let feature_snapshot = feature_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("feature snapshot")
        .to_owned();

    command_json(temp_dir.path(), &["lane", "switch", "lane_main", "--json"]);
    assert!(!temp_dir.path().join("feature.txt").exists());

    let merged = command_json(temp_dir.path(), &["merge", &feature_id, "--json"]);
    assert_eq!(merged["command"], "merge");
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["fastForward"], true);
    assert_eq!(merged["lane"]["id"], feature_id);
    assert_eq!(merged["headSnapshot"]["id"], feature_snapshot);
    assert_eq!(merged["change"], Value::Null);

    let head: Value = serde_json::from_slice(
        &std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD"),
    )
    .expect("HEAD json");
    assert_eq!(head["lane"], "lane_main");
    assert_eq!(head["snapshot"], feature_snapshot);
    assert!(temp_dir.path().join("feature.txt").is_file());

    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(status["headSnapshot"]["id"], feature_snapshot);
}

#[test]
fn merge_clean_three_way_with_disjoint_edits() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    std::fs::write(temp_dir.path().join("shared.txt"), b"shared\n").expect("write");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add shared", "--json"],
    );

    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    // Disjoint edit on main.
    std::fs::write(temp_dir.path().join("a.txt"), b"main-a\n").expect("write");
    let main_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "main adds a", "--json"],
    );
    let main_before = main_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("main snapshot")
        .to_owned();

    // Disjoint edit on feature.
    command_json(temp_dir.path(), &["lane", "switch", &feature_id, "--json"]);
    std::fs::write(temp_dir.path().join("b.txt"), b"feature-b\n").expect("write");
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "feature adds b", "--json"],
    );

    command_json(temp_dir.path(), &["lane", "switch", "lane_main", "--json"]);
    let merged = command_json(temp_dir.path(), &["merge", &feature_id, "--json"]);
    assert_eq!(merged["command"], "merge");
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["fastForward"], false);
    assert_eq!(merged["lane"]["id"], feature_id);
    assert_content_id(&merged["headSnapshot"]["id"]);
    assert_content_id(&merged["change"]["id"]);
    assert_eq!(merged["change"]["message"], format!("merge {feature_id}"));
    assert_ne!(merged["headSnapshot"]["id"], main_before);

    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("a.txt")).expect("read a"),
        "main-a\n"
    );
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("b.txt")).expect("read b"),
        "feature-b\n"
    );
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("shared.txt")).expect("read shared"),
        "shared\n"
    );

    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(status["headSnapshot"]["id"], merged["headSnapshot"]["id"]);

    // changes.index gained a snapshot → change mapping for the merge.
    let index = std::fs::read_to_string(temp_dir.path().join(".sorrel/changes.index"))
        .expect("read changes.index");
    assert!(index.contains(merged["change"]["id"].as_str().expect("change id")));
    assert!(index.contains(merged["headSnapshot"]["id"].as_str().expect("head id")));
}

#[test]
fn merge_conflict_writes_markers_and_merge_state_abort_restores() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    std::fs::write(temp_dir.path().join("a.txt"), b"base\n").expect("write");
    std::fs::write(temp_dir.path().join("clean-edit.txt"), b"before\n").unwrap();
    std::fs::write(temp_dir.path().join("clean-delete.txt"), b"remove\n").unwrap();
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a", "--json"],
    );

    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    std::fs::write(temp_dir.path().join("a.txt"), b"main-edit\n").expect("write");
    // Incoming files stay tracked even when this lane's ignore rules exclude them.
    std::fs::write(temp_dir.path().join(".sorrelignore"), b"clean-add.txt\n").unwrap();
    let main_change = command_json(
        temp_dir.path(),
        &["change", "create", "-m", "main edits a", "--json"],
    );
    let main_snapshot = main_change["object"]["resultingSnapshot"]["id"]
        .as_str()
        .expect("main snapshot")
        .to_owned();

    command_json(temp_dir.path(), &["lane", "switch", &feature_id, "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"feature-edit\n").expect("write");
    std::fs::write(temp_dir.path().join("clean-edit.txt"), b"after\n").unwrap();
    std::fs::write(temp_dir.path().join("clean-add.txt"), b"added\n").unwrap();
    std::fs::remove_file(temp_dir.path().join("clean-delete.txt")).unwrap();
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "feature edits a", "--json"],
    );

    command_json(temp_dir.path(), &["lane", "switch", "lane_main", "--json"]);
    let head_before = std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD");

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["merge", &feature_id, "--json"])
        .output()
        .expect("run merge");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("merge conflicts") && stderr.contains("a.txt"),
        "stderr should list conflicted paths, got: {stderr}"
    );

    let markers = std::fs::read_to_string(temp_dir.path().join("a.txt")).expect("read a");
    assert!(
        markers.contains("<<<<<<< ours"),
        "missing ours marker: {markers}"
    );
    assert!(markers.contains("======="), "missing separator: {markers}");
    assert!(
        markers.contains(">>>>>>> theirs"),
        "missing theirs marker: {markers}"
    );
    assert!(markers.contains("main-edit"));
    assert!(markers.contains("feature-edit"));

    let merge_state_path = temp_dir.path().join(".sorrel/MERGE_STATE");
    assert!(merge_state_path.is_file(), "MERGE_STATE must be written");
    let merge_state: Value =
        serde_json::from_slice(&std::fs::read(&merge_state_path).expect("read MERGE_STATE"))
            .expect("MERGE_STATE json");
    assert_content_id(&merge_state["mergeResult"]);

    let head_after = std::fs::read(temp_dir.path().join(".sorrel/HEAD")).expect("read HEAD");
    assert_eq!(
        head_before, head_after,
        "conflicted merge must not advance HEAD"
    );

    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "dirty");
    assert_eq!(status["worktree"]["conflicts"], 1);
    assert_eq!(status["worktree"]["mergeInProgress"], true);
    let human_status = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(temp_dir.path())
        .arg("status")
        .output()
        .unwrap();
    assert!(human_status.status.success());
    let text = String::from_utf8(human_status.stdout).unwrap();
    assert!(text.contains("merge in progress") && text.contains("1 pending conflict"));
    // The conflicted file is listed, but recording is not offered: a pending
    // merge is finished with `merge --continue`, never `change create`.
    assert!(text.contains("modified: a.txt"), "{text}");
    assert!(!text.contains("change create"), "{text}");

    assert_eq!(status["headSnapshot"]["id"], main_snapshot);

    let aborted = command_json(temp_dir.path(), &["merge", "--abort", "--json"]);
    assert_eq!(aborted["command"], "merge");
    assert_eq!(aborted["status"], "aborted");
    assert_eq!(aborted["headSnapshot"]["id"], main_snapshot);
    assert!(!merge_state_path.exists(), "MERGE_STATE must be removed");

    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("a.txt")).expect("read a"),
        "main-edit\n"
    );
    assert_eq!(
        std::fs::read(temp_dir.path().join("clean-edit.txt")).unwrap(),
        b"before\n"
    );
    assert_eq!(
        std::fs::read(temp_dir.path().join("clean-delete.txt")).unwrap(),
        b"remove\n"
    );
    assert!(!temp_dir.path().join("clean-add.txt").exists());
    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(status["worktree"]["conflicts"], 0);
    assert_eq!(status["worktree"]["mergeInProgress"], false);

    assert_eq!(status["headSnapshot"]["id"], main_snapshot);
}

/// Leaves `root` in a conflicted merge: `a.txt` conflicts and the incoming
/// lane cleanly adds `incoming.txt`. Returns the incoming lane id.
fn conflicted_merge_adding_incoming(root: &Path) -> String {
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"base\n").unwrap();
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let lane = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let lane_id = lane["object"]["id"].as_str().unwrap().to_owned();
    std::fs::write(root.join("a.txt"), b"ours\n").unwrap();
    command_json(root, &["change", "create", "-m", "ours", "--json"]);
    command_json(root, &["lane", "switch", &lane_id, "--json"]);
    std::fs::write(root.join("a.txt"), b"theirs\n").unwrap();
    std::fs::write(root.join("incoming.txt"), b"incoming\n").unwrap();
    command_json(root, &["change", "create", "-m", "theirs", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);

    let merge = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["merge", &lane_id, "--json"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "a.txt must conflict");
    assert!(root.join("incoming.txt").is_file());
    lane_id
}

fn failed_abort_stderr(root: &Path) -> String {
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["merge", "--abort", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "abort must refuse");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn merge_abort_keeps_files_created_while_resolving() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    conflicted_merge_adding_incoming(root);

    // Unrecorded work created during resolution belongs to the user, not the merge.
    std::fs::write(root.join("notes.txt"), b"resolution notes\n").unwrap();
    std::fs::create_dir(root.join("drafts")).unwrap();
    std::fs::write(root.join("drafts/plan.md"), b"plan\n").unwrap();

    command_json(root, &["merge", "--abort", "--json"]);

    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"ours\n");
    assert!(
        !root.join("incoming.txt").exists(),
        "paths added by the merge are removed"
    );
    assert_eq!(
        std::fs::read(root.join("notes.txt")).unwrap(),
        b"resolution notes\n"
    );
    assert_eq!(
        std::fs::read(root.join("drafts/plan.md")).unwrap(),
        b"plan\n"
    );
    let status = command_json(root, &["status", "--json"]);
    assert_eq!(status["worktree"]["mergeInProgress"], false);
}

#[test]
fn merge_abort_ignores_current_lane_only_changes_for_records_without_tentative_snapshot() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"base\n").unwrap();
    std::fs::write(root.join("ours-deleted.txt"), b"base\n").unwrap();
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let lane = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let lane_id = lane["object"]["id"].as_str().unwrap().to_owned();
    // Changes made on the current lane only: the incoming lane neither
    // deleted `ours-only.txt` (absent from the base) nor added
    // `ours-deleted.txt` (unchanged from the base).
    std::fs::write(root.join("a.txt"), b"ours\n").unwrap();
    std::fs::write(root.join("ours-only.txt"), b"recorded\n").unwrap();
    std::fs::remove_file(root.join("ours-deleted.txt")).unwrap();
    command_json(root, &["change", "create", "-m", "ours", "--json"]);
    command_json(root, &["lane", "switch", &lane_id, "--json"]);
    std::fs::write(root.join("a.txt"), b"theirs\n").unwrap();
    command_json(root, &["change", "create", "-m", "theirs", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);
    let merge = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["merge", &lane_id, "--json"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "a.txt must conflict");
    let state_path = root.join(".sorrel/MERGE_STATE");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state
        .as_object_mut()
        .unwrap()
        .remove("workingSnapshot")
        .unwrap();
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    std::fs::write(root.join("ours-only.txt"), b"edited while resolving\n").unwrap();
    std::fs::write(root.join("ours-deleted.txt"), b"my draft\n").unwrap();

    let aborted = command_json(root, &["merge", "--abort", "--json"]);

    assert_eq!(aborted["workingTree"], "restored");
    assert_eq!(aborted["leftInPlace"], json!([]));
    assert_eq!(
        std::fs::read(root.join("ours-deleted.txt")).unwrap(),
        b"my draft\n"
    );
    assert_eq!(
        std::fs::read(root.join("ours-only.txt")).unwrap(),
        b"recorded\n"
    );
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"ours\n");
    assert!(!state_path.exists());
}

#[cfg(unix)]
#[test]
fn merge_abort_reports_an_incoming_mode_change_for_records_without_tentative_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"base\n").unwrap();
    std::fs::write(root.join("run.sh"), b"echo run\n").unwrap();
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let lane = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let lane_id = lane["object"]["id"].as_str().unwrap().to_owned();
    std::fs::remove_file(root.join("run.sh")).unwrap();
    command_json(root, &["change", "create", "-m", "ours deletes", "--json"]);
    command_json(root, &["lane", "switch", &lane_id, "--json"]);
    // The incoming lane changes only the executable bit, not the bytes.
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    command_json(root, &["change", "create", "-m", "theirs chmod", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);
    let merge = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["merge", &lane_id, "--json"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "run.sh must conflict");
    assert!(root.join("run.sh").is_file());
    let state_path = root.join(".sorrel/MERGE_STATE");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state
        .as_object_mut()
        .unwrap()
        .remove("workingSnapshot")
        .unwrap();
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let aborted = command_json(root, &["merge", "--abort", "--json"]);

    assert_eq!(aborted["leftInPlace"], json!(["run.sh"]));
    assert!(root.join("run.sh").is_file());
    assert!(!state_path.exists());
}

#[test]
fn merge_abort_keeps_and_reports_incoming_paths_for_records_without_tentative_snapshot() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    conflicted_merge_adding_incoming(root);
    // Records written by older CLIs have no `workingSnapshot`, and some of
    // those CLIs never applied clean incoming files, so a file at an incoming
    // path may be the user's own work.
    let state_path = root.join(".sorrel/MERGE_STATE");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state
        .as_object_mut()
        .unwrap()
        .remove("workingSnapshot")
        .unwrap();
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    std::fs::write(root.join("incoming.txt"), b"my draft\n").unwrap();

    let aborted = command_json(root, &["merge", "--abort", "--json"]);

    assert_eq!(aborted["workingTree"], "restored");
    assert_eq!(aborted["leftInPlace"], json!(["incoming.txt"]));
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"ours\n");
    assert_eq!(
        std::fs::read(root.join("incoming.txt")).unwrap(),
        b"my draft\n"
    );
    assert!(!state_path.exists());
}

#[test]
fn merge_abort_refuses_to_overwrite_a_recreated_file_for_records_without_tentative_snapshot() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join("a.txt"), b"base\n").unwrap();
    std::fs::write(root.join("deleted.txt"), b"original\n").unwrap();
    command_json(root, &["change", "create", "-m", "base", "--json"]);
    let lane = command_json(root, &["lane", "create", "--name", "feature", "--json"]);
    let lane_id = lane["object"]["id"].as_str().unwrap().to_owned();
    std::fs::write(root.join("a.txt"), b"ours\n").unwrap();
    command_json(root, &["change", "create", "-m", "ours", "--json"]);
    command_json(root, &["lane", "switch", &lane_id, "--json"]);
    std::fs::write(root.join("a.txt"), b"theirs\n").unwrap();
    std::fs::remove_file(root.join("deleted.txt")).unwrap();
    command_json(root, &["change", "create", "-m", "theirs", "--json"]);
    command_json(root, &["lane", "switch", "lane_main", "--json"]);
    let merge = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(["merge", &lane_id, "--json"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "a.txt must conflict");
    assert!(!root.join("deleted.txt").exists(), "clean deletion applied");

    // An older record cannot tell whether the merge deleted `deleted.txt`, so
    // a file there now may be the user's own and must not be overwritten.
    let state_path = root.join(".sorrel/MERGE_STATE");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state
        .as_object_mut()
        .unwrap()
        .remove("workingSnapshot")
        .unwrap();
    let legacy = serde_json::to_vec(&state).unwrap();
    std::fs::write(&state_path, &legacy).unwrap();
    std::fs::write(root.join("deleted.txt"), b"my draft\n").unwrap();
    let markers = std::fs::read(root.join("a.txt")).unwrap();

    let stderr = failed_abort_stderr(root);
    assert!(stderr.contains("deleted.txt"), "{stderr}");
    assert_eq!(
        std::fs::read(root.join("deleted.txt")).unwrap(),
        b"my draft\n"
    );
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), markers);
    assert_eq!(std::fs::read(&state_path).unwrap(), legacy);

    // Moving the file aside lets abort finish.
    std::fs::rename(root.join("deleted.txt"), root.join("draft.txt")).unwrap();
    command_json(root, &["merge", "--abort", "--json"]);
    assert_eq!(
        std::fs::read(root.join("deleted.txt")).unwrap(),
        b"original\n"
    );
    assert_eq!(
        std::fs::read(root.join("draft.txt")).unwrap(),
        b"my draft\n"
    );
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"ours\n");
    assert!(!state_path.exists());
}

#[test]
fn merge_abort_refuses_unreadable_state_and_keeps_it() {
    let corruptions: [fn(&mut Value) -> Vec<u8>; 7] = [
        |_| b"{\"mergeResult\": \"".to_vec(),
        |state| {
            state["workingSnapshot"] = json!("not-a-snapshot-id");
            serde_json::to_vec(state).unwrap()
        },
        |state| {
            state.as_object_mut().unwrap().remove("mergeResult");
            serde_json::to_vec(state).unwrap()
        },
        // Valid ids that point at the wrong objects.
        |state| {
            state["workingSnapshot"] = state["oursSnapshot"].clone();
            serde_json::to_vec(state).unwrap()
        },
        |state| {
            state["mergeResult"] = state["oursSnapshot"].clone();
            serde_json::to_vec(state).unwrap()
        },
        // Must not pass for a HEAD that moved after the merge started.
        |state| {
            state["oursSnapshot"] = state["theirsSnapshot"].clone();
            serde_json::to_vec(state).unwrap()
        },
        // Present but malformed is not the same as absent (older records).
        |state| {
            state["workingSnapshot"] = json!({ "id": state["workingSnapshot"].clone() });
            serde_json::to_vec(state).unwrap()
        },
    ];
    for corrupt in corruptions {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        conflicted_merge_adding_incoming(root);
        let state_path = root.join(".sorrel/MERGE_STATE");
        let mut state: Value =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        let corrupted = corrupt(&mut state);
        std::fs::write(&state_path, &corrupted).unwrap();
        let markers = std::fs::read(root.join("a.txt")).unwrap();

        let stderr = failed_abort_stderr(root);
        assert!(stderr.contains("MERGE_STATE"), "{stderr}");

        assert_eq!(std::fs::read(&state_path).unwrap(), corrupted);
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), markers);
        assert!(root.join("incoming.txt").is_file());
    }
}

#[test]
fn merge_abort_refuses_to_delete_a_protected_provider_file() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    conflicted_merge_adding_incoming(root);
    // The merge added `incoming.txt`; it then becomes a secret provider file.
    std::fs::create_dir_all(root.join(".sorrel/secrets")).unwrap();
    std::fs::write(
        root.join(".sorrel/secrets/provider.json"),
        serde_json::to_vec(&json!({"provider": "dotenv:incoming.txt"})).unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("incoming.txt"), b"SYNTHETIC_SECRET=keep\n").unwrap();

    let stderr = failed_abort_stderr(root);
    assert!(stderr.contains("protected"), "{stderr}");

    assert_eq!(
        std::fs::read(root.join("incoming.txt")).unwrap(),
        b"SYNTHETIC_SECRET=keep\n"
    );
    assert!(root.join(".sorrel/MERGE_STATE").is_file());
}

/// Runs a HEAD-moving command as older CLIs allowed during a pending merge.
/// Current CLIs refuse it while MERGE_STATE exists, so the record is set
/// aside for the command and then put back unchanged.
fn run_as_older_cli_during_merge(root: &Path, args: &[&str]) {
    let state_path = root.join(".sorrel/MERGE_STATE");
    let state = std::fs::read(&state_path).unwrap();
    std::fs::remove_file(&state_path).unwrap();
    command_json(root, args);
    std::fs::write(&state_path, state).unwrap();
}

#[test]
fn merge_abort_only_clears_state_after_head_moved_to_another_lane() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let feature = conflicted_merge_adding_incoming(root);
    // Make the tree match HEAD again so `lane switch` is allowed, then move
    // HEAD to the incoming lane while MERGE_STATE is still pending.
    std::fs::write(root.join("a.txt"), b"ours\n").unwrap();
    std::fs::remove_file(root.join("incoming.txt")).unwrap();
    run_as_older_cli_during_merge(root, &["lane", "switch", &feature, "--json"]);
    std::fs::write(root.join("incoming.txt"), b"new work on feature\n").unwrap();

    let aborted = command_json(root, &["merge", "--abort", "--json"]);

    assert_eq!(aborted["workingTree"], "unchanged");
    assert_eq!(
        std::fs::read(root.join("incoming.txt")).unwrap(),
        b"new work on feature\n"
    );
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"theirs\n");
    assert!(!root.join(".sorrel/MERGE_STATE").exists());
}

#[test]
fn merge_abort_keeps_a_resolution_recorded_during_the_merge() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    conflicted_merge_adding_incoming(root);
    std::fs::write(root.join("a.txt"), b"resolved\n").unwrap();
    // Older CLIs let a plain `change create` record during a pending merge,
    // which moves HEAD and leaves MERGE_STATE behind.
    run_as_older_cli_during_merge(
        root,
        &["change", "create", "-m", "record resolution", "--json"],
    );

    let aborted = command_json(root, &["merge", "--abort", "--json"]);

    assert_eq!(aborted["workingTree"], "unchanged");
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"resolved\n");
    assert!(root.join("incoming.txt").is_file());
    let status = command_json(root, &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(status["worktree"]["mergeInProgress"], false);
}

#[test]
fn merge_continue_after_manual_resolution() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    std::fs::write(temp_dir.path().join("a.txt"), b"base\n").expect("write");
    std::fs::write(temp_dir.path().join("clean-edit.txt"), b"before\n").unwrap();
    std::fs::write(temp_dir.path().join("clean-delete.txt"), b"remove\n").unwrap();
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "add a", "--json"],
    );

    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    std::fs::write(temp_dir.path().join("a.txt"), b"main-edit\n").expect("write");
    std::fs::write(temp_dir.path().join(".sorrelignore"), b"clean-add.txt\n").unwrap();
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "main edits a", "--json"],
    );

    command_json(temp_dir.path(), &["lane", "switch", &feature_id, "--json"]);
    std::fs::write(temp_dir.path().join("a.txt"), b"feature-edit\n").expect("write");
    std::fs::write(temp_dir.path().join("clean-edit.txt"), b"after\n").unwrap();
    std::fs::write(temp_dir.path().join("clean-add.txt"), b"added\n").unwrap();
    std::fs::remove_file(temp_dir.path().join("clean-delete.txt")).unwrap();
    command_json(
        temp_dir.path(),
        &["change", "create", "-m", "feature edits a", "--json"],
    );

    command_json(temp_dir.path(), &["lane", "switch", "lane_main", "--json"]);

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["merge", &feature_id, "--json"])
        .output()
        .expect("run merge");
    assert!(!output.status.success());

    assert_eq!(
        std::fs::read(temp_dir.path().join("clean-edit.txt")).unwrap(),
        b"after\n"
    );
    assert_eq!(
        std::fs::read(temp_dir.path().join("clean-add.txt")).unwrap(),
        b"added\n"
    );
    assert!(!temp_dir.path().join("clean-delete.txt").exists());

    let merge_state_path = temp_dir.path().join(".sorrel/MERGE_STATE");
    let merge_state: Value =
        serde_json::from_slice(&std::fs::read(&merge_state_path).expect("read MERGE_STATE"))
            .expect("MERGE_STATE json");
    assert_eq!(merge_state["lane"], feature_id);
    assert_content_id(&merge_state["oursSnapshot"]);
    assert_content_id(&merge_state["theirsSnapshot"]);

    // Markers still present → continue must fail.
    let blocked = Command::cargo_bin("sorrel")
        .expect("sorrel binary")
        .current_dir(temp_dir.path())
        .args(["merge", "--continue", "--json"])
        .output()
        .expect("continue with markers");
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("unresolved conflict markers"));

    std::fs::write(temp_dir.path().join("a.txt"), b"resolved\n").expect("resolve");
    let pending = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(pending["worktree"]["conflicts"], 1);
    assert_eq!(pending["worktree"]["mergeInProgress"], true);

    let continued = command_json(temp_dir.path(), &["merge", "--continue", "--json"]);
    assert_eq!(continued["command"], "merge");
    assert_eq!(continued["status"], "merged");
    assert_eq!(continued["continued"], true);
    assert_eq!(continued["fastForward"], false);
    assert!(!merge_state_path.exists());
    assert_eq!(
        std::fs::read_to_string(temp_dir.path().join("a.txt")).expect("read"),
        "resolved\n"
    );
    assert_eq!(
        std::fs::read(temp_dir.path().join("clean-edit.txt")).unwrap(),
        b"after\n"
    );
    assert_eq!(
        std::fs::read(temp_dir.path().join("clean-add.txt")).unwrap(),
        b"added\n"
    );
    assert!(!temp_dir.path().join("clean-delete.txt").exists());
    let status = command_json(temp_dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean");
    assert_eq!(status["worktree"]["conflicts"], 0);
    assert_eq!(status["worktree"]["mergeInProgress"], false);
}

#[test]
fn status_reports_binary_conflicts_without_text_markers() {
    let dir = TempDir::new().unwrap();
    command_json(dir.path(), &["init", "--json"]);
    let path = dir.path().join("binary.dat");
    std::fs::write(&path, b"base\xff").unwrap();
    command_json(dir.path(), &["change", "create", "-m", "base", "--json"]);
    let lane = command_json(
        dir.path(),
        &["lane", "create", "--name", "binary-feature", "--json"],
    );
    let lane_id = lane["object"]["id"].as_str().unwrap();
    std::fs::write(&path, b"ours\xff").unwrap();
    command_json(dir.path(), &["change", "create", "-m", "ours", "--json"]);
    command_json(dir.path(), &["lane", "switch", lane_id, "--json"]);
    std::fs::write(&path, b"theirs\xff").unwrap();
    command_json(dir.path(), &["change", "create", "-m", "theirs", "--json"]);
    command_json(dir.path(), &["lane", "switch", "lane_main", "--json"]);
    let merge = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(dir.path())
        .args(["merge", lane_id, "--json"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    assert_eq!(std::fs::read(&path).unwrap(), b"ours\xff");
    let status = command_json(dir.path(), &["status", "--json"]);
    assert_eq!(status["status"], "clean", "working bytes still match ours");
    assert_eq!(status["worktree"]["conflicts"], 1);
    assert_eq!(status["worktree"]["mergeInProgress"], true);
    command_json(dir.path(), &["merge", "--abort", "--json"]);
    let cleared = command_json(dir.path(), &["status", "--json"]);
    assert_eq!(cleared["worktree"]["conflicts"], 0);
    assert_eq!(cleared["worktree"]["mergeInProgress"], false);
}

#[test]
fn status_fails_for_unreadable_merge_result_state() {
    for state in [
        json!({}),
        json!({"mergeResult": "invalid"}),
        json!({"mergeResult": "a".repeat(64)}),
    ] {
        let dir = TempDir::new().unwrap();
        command_json(dir.path(), &["init", "--json"]);
        std::fs::write(
            dir.path().join(".sorrel/MERGE_STATE"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        let status = Command::cargo_bin("sorrel")
            .unwrap()
            .current_dir(dir.path())
            .args(["status", "--json"])
            .output()
            .unwrap();
        assert!(
            !status.status.success(),
            "corrupt merge state cannot report no conflicts"
        );
        assert!(status.stdout.is_empty());
    }
}

#[test]
fn merge_with_self_errors() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["merge", "lane_main", "--json"])
        .output()
        .expect("run merge");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("into itself"),
        "expected self-merge error, got: {stderr}"
    );
}

#[test]
fn merge_equal_heads_errors() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);
    let created = command_json(
        temp_dir.path(),
        &["lane", "create", "--name", "agent/feature", "--json"],
    );
    let feature_id = created["object"]["id"]
        .as_str()
        .expect("lane id")
        .to_owned();

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["merge", &feature_id, "--json"])
        .output()
        .expect("run merge");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("nothing to merge"),
        "expected equal-heads error, got: {stderr}"
    );
}

#[test]
fn merge_unrelated_histories_errors() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    // Build an orphan snapshot (no parents) that does not share ancestry with HEAD.
    let store = FileObjectStore::new(temp_dir.path().join(".sorrel")).expect("store");
    let blob = ObjectStore::write(&store, b"orphan\n").expect("write blob");
    let tree = write_tree(
        &store,
        vec![TreeEntry {
            name: "orphan.txt".to_owned(),
            path: PathBuf::from("orphan.txt"),
            entry_type: EntryType::File,
            object: ObjectRef::new(ObjectKind::Blob, blob),
            mode: EntryMode::Normal,
            size: Some(7),
            content_hash: None,
        }],
    )
    .expect("write tree");
    let mut options = SnapshotOptions::new("repo_orphan".to_owned());
    options.created_at = "2026-06-26T00:00:00Z".to_owned();
    options.message = Some("orphan root".to_owned());
    options.parents = Vec::new();
    let orphan = write_snapshot(&store, tree.id, options).expect("orphan snapshot");
    let orphan_hex = orphan.id.to_hex();

    // A hand-written lane record must use lane id syntax to be selectable.
    let orphan_lane = "0f".repeat(32);
    let lane_entry = json!({
        "kind": "Lane",
        "id": orphan_lane,
        "name": "orphan",
        "baseSnapshot": { "kind": "Snapshot", "id": orphan_hex },
        "headSnapshot": { "kind": "Snapshot", "id": orphan_hex },
        "createdAt": "2026-06-26T00:00:00Z",
    });
    std::fs::create_dir_all(temp_dir.path().join(".sorrel/lanes")).expect("lanes dir");
    std::fs::write(
        temp_dir
            .path()
            .join(format!(".sorrel/lanes/{orphan_lane}.json")),
        serde_json::to_vec_pretty(&lane_entry).expect("lane json"),
    )
    .expect("write lane");
    std::fs::write(
        temp_dir.path().join(format!(".sorrel/heads/{orphan_lane}")),
        serde_json::to_vec_pretty(&json!({ "snapshot": orphan_hex })).expect("head json"),
    )
    .expect("write lane head");

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["merge", "orphan", "--json"])
        .output()
        .expect("run merge");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unrelated histories") || stderr.contains("no merge base"),
        "expected unrelated-history error, got: {stderr}"
    );
}

#[test]
fn merge_missing_lane_errors() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(temp_dir.path())
        .args(["merge", "lane_does_not_exist", "--json"])
        .output()
        .expect("run merge");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not exist"),
        "expected missing-lane error, got: {stderr}"
    );
}

#[test]
fn slice_create_persists_real_manifest() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    let value = command_json(
        temp_dir.path(),
        &[
            "slice",
            "create",
            "--name",
            "auth-lib",
            "--source-path",
            "src",
            "--entrypoint",
            "src/main.rs",
            "--json",
        ],
    );
    assert_eq!(value["command"], "slice create");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["status"], "created");
    assert_eq!(value["persisted"], true);
    assert_eq!(value["object"]["kind"], "Slice");
    assert_eq!(value["object"]["name"], "auth-lib");
    // Non-JS sources are now a real "generic" slice, not a mock.
    assert_eq!(value["object"]["metadata"]["language"], "generic");
    assert_eq!(value["object"]["metadata"]["mocked"], false);
    assert!(value["object"]["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("slice_")));
}

#[test]
fn policy_evaluate_supports_agent_path_write_decision() {
    assert_json(
        &[
            "policy",
            "evaluate",
            "--action",
            "path.write",
            "--principal",
            "agent:docs",
            "--resource",
            "path:docs/README.md",
            "--json",
        ],
        json!({
            "command": "policy evaluate",
            "mocked": false,
            "status": "allow",
            "decision": mock_policy_decision(ExpectedDecision {
                action: "path.write",
                subject: "agent:docs",
                resource_type: "path",
                resource_ref: "docs/README.md",
                environment: "dev",
                result: "allow",
                effect: "allow",
                reason: "Headless Core policy allows agents to write declared paths.",
                required_grant: Value::Null,
            })
        }),
    );
}

#[test]
fn policy_evaluate_supports_workflow_run_decision() {
    assert_json(
        &[
            "policy",
            "evaluate",
            "--action",
            "workflow.run",
            "--principal",
            "agent:docs",
            "--resource",
            "workflow:workflow_validate_protocol",
            "--json",
        ],
        json!({
            "command": "policy evaluate",
            "mocked": false,
            "status": "allow",
            "decision": mock_policy_decision(ExpectedDecision {
                action: "workflow.run",
                subject: "agent:docs",
                resource_type: "workflow",
                resource_ref: "workflow_validate_protocol",
                environment: "dev",
                result: "allow",
                effect: "allow",
                reason: "Headless Core policy allows mocked workflow runs.",
                required_grant: Value::Null,
            })
        }),
    );
}

#[test]
fn policy_evaluate_supports_secret_inject_needs_grant_decision() {
    assert_json(
        &[
            "policy",
            "evaluate",
            "--action",
            "secret.inject",
            "--principal",
            "agent:docs",
            "--resource",
            "secret:secret_database_url_dev",
            "--environment",
            "dev",
            "--json",
        ],
        json!({
            "command": "policy evaluate",
            "mocked": false,
            "status": "needs_grant",
            "decision": mock_policy_decision(ExpectedDecision {
                action: "secret.inject",
                subject: "agent:docs",
                resource_type: "secret",
                resource_ref: "secret_database_url_dev",
                environment: "dev",
                result: "needs_grant",
                effect: "require",
                reason: "Secret injection requires an explicit grant before values are materialized.",
                required_grant: json!({
                    "kind": "Grant",
                    "action": "secret.inject",
                    "resource": {
                        "type": "secret",
                        "ref": "secret_database_url_dev"
                    },
                    "environment": "dev"
                }),
            })
        }),
    );
}

#[test]
fn policy_change_apply_denies_self_grant() {
    assert_json(
        &[
            "policy",
            "change",
            "apply",
            "--actor",
            "agent:agent_17",
            "--target-principal",
            "agent:agent_17",
            "--capability",
            "secret.inject",
            "--capability",
            "policy.grant",
            "--signature",
            "sig_agent_17",
            "--json",
        ],
        json!({
            "command": "policy change apply",
            "mocked": false,
            "status": "deny",
            "trusted": true,
            "evaluation": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChangeEvaluation",
                "actor": {
                    "type": "agent",
                    "ref": "agent:agent_17"
                },
                "operation": "grant",
                "decision": "deny",
                "reason": "actor lacks policy.grant on repo_mock_local under the previous effective policy",
                "trusted": true,
                "evaluatedAt": MOCK_TIMESTAMP,
                "metadata": {
                    "mocked": false,
                    "backend": "sorrel-core"
                }
            },
            "change": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChange",
                "actor": {
                    "type": "agent",
                    "ref": "agent:agent_17"
                },
                "operation": "grant",
                "grant": {
                    "principal": {
                        "type": "agent",
                        "ref": "agent:agent_17"
                    },
                    "capabilities": [
                        "secret.inject",
                        "policy.grant"
                    ],
                    "resources": [
                        {
                            "scope": "repo",
                            "ref": "repo_mock_local"
                        }
                    ]
                },
                "signatures": [
                    "sig_agent_17"
                ]
            }
        }),
    );
}

#[test]
fn policy_change_apply_allows_delegated_grant() {
    assert_json(
        &[
            "policy",
            "change",
            "apply",
            "--actor",
            "user:alice",
            "--target-principal",
            "agent:agent_17",
            "--capability",
            "path.write",
            "--signature",
            "sig_alice",
            "--json",
        ],
        json!({
            "command": "policy change apply",
            "mocked": false,
            "status": "allow",
            "trusted": true,
            "evaluation": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChangeEvaluation",
                "actor": {
                    "type": "user",
                    "ref": "user:alice"
                },
                "operation": "grant",
                "decision": "allow",
                "reason": "Actor user:alice may grant [\"path.write\"] to agent:agent_17 under the previous effective policy.",
                "trusted": true,
                "evaluatedAt": MOCK_TIMESTAMP,
                "metadata": {
                    "mocked": false,
                    "backend": "sorrel-core"
                }
            },
            "change": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChange",
                "actor": {
                    "type": "user",
                    "ref": "user:alice"
                },
                "operation": "grant",
                "grant": {
                    "principal": {
                        "type": "agent",
                        "ref": "agent:agent_17"
                    },
                    "capabilities": [
                        "path.write"
                    ],
                    "resources": [
                        {
                            "scope": "repo",
                            "ref": "repo_mock_local"
                        }
                    ]
                },
                "signatures": [
                    "sig_alice"
                ]
            }
        }),
    );
}

#[test]
fn policy_change_apply_denies_unsigned_change() {
    assert_json(
        &[
            "policy",
            "change",
            "apply",
            "--actor",
            "agent:agent_17",
            "--target-principal",
            "agent:agent_17",
            "--capability",
            "path.write",
            "--json",
        ],
        json!({
            "command": "policy change apply",
            "mocked": false,
            "status": "deny",
            "trusted": false,
            "evaluation": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChangeEvaluation",
                "actor": {
                    "type": "agent",
                    "ref": "agent:agent_17"
                },
                "operation": "grant",
                "decision": "deny",
                "reason": "PolicyChange is unsigned or explicitly marked untrusted.",
                "trusted": false,
                "evaluatedAt": MOCK_TIMESTAMP,
                "metadata": {
                    "mocked": false,
                    "backend": "sorrel-core"
                }
            },
            "change": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChange",
                "actor": {
                    "type": "agent",
                    "ref": "agent:agent_17"
                },
                "operation": "grant",
                "grant": {
                    "principal": {
                        "type": "agent",
                        "ref": "agent:agent_17"
                    },
                    "capabilities": [
                        "path.write"
                    ],
                    "resources": [
                        {
                            "scope": "repo",
                            "ref": "repo_mock_local"
                        }
                    ]
                },
                "signatures": []
            }
        }),
    );
}

#[test]
fn grant_create_evaluates_and_persists_real_grant() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    let value = command_json(
        temp_dir.path(),
        &["grant", "create", "--local-demo", "--json"],
    );
    assert_eq!(value["command"], "grant create");
    assert_eq!(value["mocked"], true);
    assert_eq!(value["persisted"], true);
    // The explicitly mocked grant carries the real Core decision (allow/deny/needs_grant).
    let status = value["status"].as_str().expect("status is a string");
    assert!(
        matches!(status, "allow" | "deny" | "needs_grant"),
        "unexpected decision: {status}"
    );
    assert_eq!(value["object"]["kind"], "Grant");
    assert_eq!(value["object"]["metadata"]["mocked"], true);
    let grant_id = value["object"]["id"].as_str().expect("grant id");
    assert!(grant_id.starts_with("grant_"));
    assert!(temp_dir
        .path()
        .join(format!(".sorrel/grants/{grant_id}.json"))
        .is_file());
}

#[test]
fn grant_list_reads_persisted_grants() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    // Empty before any grant.
    let empty = command_json(temp_dir.path(), &["grant", "list", "--json"]);
    assert_eq!(empty["count"], 0);

    command_json(
        temp_dir.path(),
        &["grant", "create", "--local-demo", "--json"],
    );
    let value = command_json(temp_dir.path(), &["grant", "list", "--json"]);
    assert_eq!(value["command"], "grant list");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["count"], 1);
    assert_eq!(value["objects"][0]["kind"], "Grant");
}

#[test]
fn remote_list_reports_configured_remotes() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    let init = command_json(temp_dir.path(), &["init", "--json"]);
    let repo_id = init["repoId"].as_str().expect("repoId");

    let empty = command_json(temp_dir.path(), &["remote", "list", "--json"]);
    assert_eq!(empty["command"], "remote list");
    assert_eq!(empty["mocked"], false);
    assert_eq!(empty["count"], 0);
    assert!(empty["remotes"]
        .as_object()
        .expect("remotes map")
        .is_empty());

    command_json(
        temp_dir.path(),
        &[
            "remote",
            "add",
            "origin",
            "http://127.0.0.1:8787",
            "--repo-id",
            repo_id,
            "--json",
        ],
    );

    let value = command_json(temp_dir.path(), &["remote", "list", "--json"]);
    assert_eq!(value["command"], "remote list");
    assert_eq!(value["mocked"], false);
    assert_eq!(value["count"], 1);
    assert_eq!(value["remotes"]["origin"]["url"], "http://127.0.0.1:8787");
    assert_eq!(value["remotes"]["origin"]["repoId"], repo_id);
    assert!(temp_dir.path().join(".sorrel/remotes.json").is_file());
}

#[test]
fn secret_refs_lists_declared_handles() {
    let temp_dir = TempDir::new().expect("temp dir is available");
    command_json(temp_dir.path(), &["init", "--json"]);

    let value = command_json(temp_dir.path(), &["secret", "refs", "--json"]);
    assert_eq!(value["command"], "secret refs");
    assert_eq!(value["mocked"], false);
    // No SecretRefs are declared by default; values never appear in the CLI.
    assert_eq!(value["count"], 0);
    assert!(value["objects"].as_array().expect("array").is_empty());
}

#[test]
fn secret_check_json_reports_mixed_providers_and_profiles_without_values() {
    let directory = TempDir::new().unwrap();
    let root = directory.path();
    command_json(root, &["init", "--json"]);
    std::fs::write(root.join(".gitignore"), ".first\n.test-config/\n").unwrap();
    std::fs::write(
        root.join(".first"),
        "SORREL_TEST_RESOLUTION_ALPHA=synthetic-dotenv\n",
    )
    .unwrap();
    std::fs::write(
        root.join("sorrel.secrets.yml"),
        r#"
secretRefs:
  - id: secret_alpha
    name: SORREL_TEST_RESOLUTION_ALPHA
    provider: dotenv:.first
    environment: dev
    required: true
  - id: secret_beta
    name: SORREL_TEST_RESOLUTION_BETA
    provider: env
    environment: prod
    required: true
"#,
    )
    .unwrap();
    for (id, environment) in [("secret_alpha", "dev"), ("secret_beta", "prod")] {
        command_json(
            root,
            &[
                "grant",
                "create",
                "--local-demo",
                "--action",
                "secret.read",
                "--secret",
                id,
                "--environment",
                environment,
                "--json",
            ],
        );
    }
    let config = root.join(".test-config");
    std::fs::create_dir_all(config.join("secretspec")).unwrap();
    std::fs::write(
        config.join("secretspec/config.toml"),
        "[audit]\nenabled = false\n",
    )
    .unwrap();
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .env("XDG_CONFIG_HOME", config)
        .env("SORREL_LOCAL_DEMO", "1")
        .env("SORREL_TEST_RESOLUTION_BETA", "synthetic-env")
        .env("SECRETSPEC_SCOPE", "unselected-scope")
        .args(["secret", "check", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("synthetic-dotenv"));
    assert!(!text.contains("synthetic-env"));
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["command"], "secret check");
    assert_eq!(value["provider"], "mixed");
    assert_eq!(value["report"]["provider"], "mixed");
    assert_eq!(value["report"]["profile"], "mixed");
    let secrets = value["report"]["secrets"].as_array().unwrap();
    assert_eq!(secrets.len(), 2);
    assert!(secrets.iter().all(|secret| secret["status"] == "resolved"));
    assert!(secrets
        .iter()
        .all(|secret| secret["source_provider"].is_string()));
    assert!(secrets.iter().all(|secret| secret.get("value").is_none()));
}

fn assert_json(args: &[&str], expected: Value) {
    let temp_dir = TempDir::new().expect("temp dir is available");
    assert_json_in_dir(temp_dir.path(), args, expected);
}

fn assert_nonempty_str(value: &Value) {
    assert!(
        value.as_str().is_some_and(|text| !text.is_empty()),
        "expected a non-empty string, got {value:?}"
    );
}

fn assert_content_id(value: &Value) {
    let text = value.as_str().expect("content id is a string");
    assert_eq!(text.len(), 64, "content id should be 64 hex chars: {text}");
    assert!(
        text.chars().all(|character| character.is_ascii_hexdigit()),
        "content id should be hex: {text}"
    );
}

fn assert_json_in_dir(current_dir: &Path, args: &[&str], expected: Value) {
    let actual = command_json(current_dir, args);
    assert_eq!(actual, expected);
}

fn command_json(current_dir: &Path, args: &[&str]) -> Value {
    let output = Command::cargo_bin("sorrel")
        .expect("sorrel binary is available")
        .current_dir(current_dir)
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    serde_json::from_slice::<Value>(&output).expect("stdout is valid JSON")
}

struct ExpectedDecision<'a> {
    action: &'a str,
    subject: &'a str,
    resource_type: &'a str,
    resource_ref: &'a str,
    environment: &'a str,
    result: &'a str,
    effect: &'a str,
    reason: &'a str,
    required_grant: Value,
}

fn mock_policy_decision(expected: ExpectedDecision<'_>) -> Value {
    json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "PolicyDecision",
        "id": format!("decision_{}", expected.action.replace('.', "_")),
        "action": expected.action,
        "subject": {
            "type": "agent",
            "ref": expected.subject
        },
        "resource": {
            "type": expected.resource_type,
            "ref": expected.resource_ref
        },
        "environment": expected.environment,
        "result": expected.result,
        "effect": expected.effect,
        "policy": {
            "kind": "Policy",
            "id": "policy_headless_core"
        },
        "matchedRule": {
            "effect": expected.effect,
            "action": expected.action,
            "subjects": [
                expected.subject
            ],
            "resources": [
                {
                    "type": expected.resource_type,
                    "ref": expected.resource_ref
                }
            ],
            "reason": expected.reason
        },
        "requiredGrant": expected.required_grant,
        "evaluatedAt": MOCK_TIMESTAMP,
        "metadata": {
            "mocked": false,
            "backend": "sorrel-core"
        }
    })
}

#[test]
fn local_operation_checkpoint_and_recovery_json_contracts() {
    let workspace = TempDir::new().unwrap();
    let root = workspace.path();
    command_json(root, &["init", "--json"]);
    let log = command_json(root, &["operation", "log", "--json"]);
    assert_eq!(log["command"], "operation log");
    assert_eq!(log["mocked"], false);
    assert_eq!(log["count"], 1);
    assert_content_id(&log["operations"][0]["id"]);
    let operation = &log["operations"][0]["operation"];
    assert_eq!(operation["version"], 1);
    assert_eq!(operation["sequence"], 1);
    assert_eq!(operation["action"], "init");
    assert_eq!(operation["previous"], Value::Null);
    assert_eq!(operation["before"]["head"], Value::Null);
    assert_nonempty_str(&operation["createdAt"]);
    assert_content_id(&operation["after"]["head"]["snapshot"]);
    let created = command_json(root, &["checkpoint", "create", "empty", "--json"]);
    assert_eq!(created["command"], "checkpoint create");
    assert_eq!(created["status"], "created");
    assert_eq!(created["checkpoint"]["name"], "empty");
    assert_eq!(created["checkpoint"]["version"], 1);
    assert_nonempty_str(&created["checkpoint"]["createdAt"]);
    std::fs::write(root.join("recorded.txt"), "recorded").unwrap();
    command_json(root, &["change", "create", "-m", "recorded", "--json"]);
    let restored = command_json(root, &["checkpoint", "restore", "empty", "--json"]);
    assert_eq!(restored["command"], "checkpoint restore");
    assert_eq!(restored["status"], "restored");
    assert_eq!(restored["checkpoint"], "empty");
    assert_content_id(&restored["operationId"]);
    assert_eq!(restored["after"], created["checkpoint"]["head"]);
    let undo = command_json(root, &["undo", "--json"]);
    assert_eq!(undo["command"], "undo");
    assert_eq!(undo["checkpoint"], Value::Null);
    assert_eq!(undo["before"], restored["after"]);
    assert_eq!(undo["after"], restored["before"]);
    assert_content_id(&undo["operationId"]);
}

#[test]
fn fixed_lane_workspace_commands_report_explicit_optin_and_shared_identity() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("default");
    std::fs::create_dir(&root).unwrap();
    let init = command_json(&root, &["init", "--json"]);
    let lane = command_json(&root, &["lane", "create", "--name", "linked", "--json"]);
    let preview = command_json(&root, &["workspace", "enable", "--json"]);
    assert_eq!(preview["command"], "workspace enable");
    assert_eq!(preview["mocked"], false);
    assert_eq!(preview["status"], "preview");
    assert_nonempty_str(&preview["compatibility"]["olderClients"]);
    let enabled = command_json(&root, &["workspace", "enable", "--apply", "--json"]);
    assert_eq!(enabled["status"], "enabled");
    assert!(Path::new(enabled["backup"].as_str().unwrap())
        .join("backup.json")
        .is_file());
    let linked = temp.path().join("linked");
    let added = command_json(
        &root,
        &[
            "workspace",
            "add",
            lane["object"]["id"].as_str().unwrap(),
            linked.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(added["command"], "workspace add");
    assert_eq!(added["mocked"], false);
    assert_eq!(added["status"], "created");
    assert_nonempty_str(&added["workspaceId"]);
    let list = command_json(&linked, &["workspace", "list", "--json"]);
    assert_eq!(list["command"], "workspace list");
    assert_eq!(list["mocked"], false);
    assert_eq!(list["repoId"], init["repoId"]);
    assert_eq!(list["currentWorkspace"], added["workspaceId"]);
    assert_eq!(list["workspaces"].as_object().unwrap().len(), 2);
}
