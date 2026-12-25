//! A command that stops while it changes the working tree leaves the old or the
//! new files, never a mixture, and never loses anyone else's.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use assert_cmd::cargo::CommandCargoExt;
use serde_json::{json, Value};
use sorrel_core::{parse_object_id_hex, record_originals, FileObjectStore};
use tempfile::TempDir;

fn command(root: &Path, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::cargo_bin("sorrel").unwrap();
    command.current_dir(root).args(args);
    command
}

fn sorrel(root: &Path, args: &[&str]) -> Output {
    command(root, args).output().unwrap()
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let output = sorrel(root, &[args, &["--json"]].concat());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fail(root: &Path, args: &[&str]) -> String {
    let output = sorrel(root, args);
    assert!(!output.status.success(), "{args:?} should fail");
    String::from_utf8(output.stderr).unwrap()
}

fn put(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

fn head(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join(".sorrel/HEAD")).unwrap()).unwrap()
}

/// Working files, without Sorrel's and Git's own.
fn files(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_owned();
            if relative == Path::new(".sorrel") || relative == Path::new(".git") {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                found.insert(relative, fs::read_to_string(&path).unwrap());
            }
        }
    }
    found
}

/// `lane_main` is active; lane `other` changes, removes and adds files, and
/// turns a file into a directory.
fn two_lanes() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    put(root, "same.txt", "same\n");
    put(root, "changed.txt", "main\n");
    put(root, "gone/file.txt", "main\n");
    put(root, "shape", "a file\n");
    ok(root, &["change", "create", "-m", "main"]);
    ok(root, &["lane", "create", "--name", "other"]);
    ok(root, &["lane", "switch", "other"]);
    put(root, "changed.txt", "other\n");
    fs::remove_dir_all(root.join("gone")).unwrap();
    fs::remove_file(root.join("shape")).unwrap();
    put(root, "shape/inner.txt", "other\n");
    put(root, "zz-new/file.txt", "other\n");
    ok(root, &["change", "create", "-m", "other"]);
    dir
}

fn operations(root: &Path) -> usize {
    fs::read_dir(root.join(".sorrel/operations"))
        .unwrap()
        .count()
}

/// The record a lane switch from `before` to `after` leaves when it is killed.
/// Call it before changing files the way the switch would.
fn leave_record(root: &Path, before: &Value, after: &Value) {
    leave_record_of(root, before, after, "never published");
}

fn leave_record_of(root: &Path, before: &Value, after: &Value, operation: &str) {
    let id = |head: &Value| parse_object_id_hex(head["snapshot"].as_str().unwrap()).unwrap();
    let store = FileObjectStore::open_existing(root.join(".sorrel")).unwrap();
    let saved = root.join(".sorrel/restore-saved");
    fs::create_dir_all(&saved).unwrap();
    let extra = BTreeMap::new();
    let originals = record_originals(
        &store,
        root,
        (&id(before), &id(before)),
        &id(after),
        &extra,
        &saved,
    )
    .unwrap();
    let record = json!({
        "version": 1, "command": "lane switch", "to": after["snapshot"],
        "head": before, "operations": operations(root), "end": {"operation": operation}, "files": {}, "originals": originals,
    });
    fs::write(root.join(".sorrel/RESTORE_STATE"), record.to_string()).unwrap();
}

#[test]
fn the_next_command_undoes_a_half_finished_switch_and_keeps_new_edits() {
    let dir = two_lanes();
    let root = dir.path();
    let other = head(root);
    ok(root, &["lane", "switch", "lane_main"]);
    let main = head(root);
    let before = files(root);

    leave_record(root, &main, &other);
    put(root, "changed.txt", "other\n");
    fs::remove_dir_all(root.join("gone")).unwrap();
    fs::remove_file(root.join("shape")).unwrap();
    put(root, "shape/inner.txt", "other\n");
    // Commands that promise to change nothing leave even this alone.
    let half_finished = files(root);
    for args in [&["lane", "conflicts"][..], &["lane", "test", "check"]] {
        assert!(fail(root, args).contains("interrupted"));
        assert_eq!(files(root), half_finished);
        assert!(root.join(".sorrel/RESTORE_STATE").exists());
    }
    let output = sorrel(root, &["status"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("interrupted `sorrel lane switch`"),
        "{stderr}"
    );
    assert!(!stderr.contains("left as they are"), "{stderr}");
    assert_eq!(files(root), before);
    assert_eq!(ok(root, &["status"])["status"], "clean");
    assert!(!root.join(".sorrel/RESTORE_STATE").exists());

    // Work done after the interruption is not the switch's to undo.
    leave_record(root, &main, &other);
    put(root, "changed.txt", "edited since\n");
    put(root, "zz-new/file.txt", "other\n");
    put(root, "zz-new/mine.txt", "mine\n");
    // A command that would record the files stops after the undo.
    let output = sorrel(root, &["change", "create", "-m", "surprise"]);
    assert!(!output.status.success());
    assert_eq!(head(root), main);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("left as they are: changed.txt"), "{stderr}");
    assert_eq!(read(root, "changed.txt"), "edited since\n");
    assert_eq!(read(root, "zz-new/mine.txt"), "mine\n");
    assert!(!root.join("zz-new/file.txt").exists());

    // What was not recorded and could not go back is kept elsewhere.
    put(root, "changed.txt", "never recorded\n");
    leave_record(root, &main, &other);
    put(root, "changed.txt", "edited since\n");
    let error = fail(root, &["change", "create", "-m", "surprise"]);
    let recovered = root.join(".sorrel/recovered");
    let kept: Vec<_> = fs::read_dir(&recovered).unwrap().collect();
    let [Ok(kept)] = &kept[..] else {
        panic!("{kept:?}")
    };
    let name = kept.file_name().into_string().unwrap();
    assert!(error.contains(&name), "{error}");
    assert_eq!(read(&kept.path(), "changed.txt"), "never recorded\n");
    assert_eq!(read(root, "changed.txt"), "edited since\n");
    assert!(!root.join(".sorrel/restore-saved").exists());

    // A command stopped before it wrote its record leaves nothing for long.
    put(root, ".sorrel/restore-saved/copy", "private\n");
    put(root, ".sorrel/restore-tmp/restore-1-1", "private\n");
    ok(root, &["status"]);
    assert!(!root.join(".sorrel/restore-saved").exists());
    assert!(!root.join(".sorrel/restore-tmp").exists());

    // An older Sorrel recorded what the interrupted command left.
    let saved = |root: &Path| {
        fs::read_dir(root.join(".sorrel/recovered"))
            .unwrap()
            .count()
    };
    let count = saved(root);
    put(root, "changed.txt", "never recorded\n");
    leave_record(root, &main, &other);
    put(root, "changed.txt", "other\n");
    let record = root.join(".sorrel/RESTORE_STATE");
    fs::rename(&record, root.join(".sorrel/aside")).unwrap();
    fs::rename(
        root.join(".sorrel/restore-saved"),
        root.join(".sorrel/saved-aside"),
    )
    .unwrap();
    ok(root, &["change", "create", "-m", "by an older version"]);
    fs::rename(root.join(".sorrel/aside"), &record).unwrap();
    fs::rename(
        root.join(".sorrel/saved-aside"),
        root.join(".sorrel/restore-saved"),
    )
    .unwrap();
    let output = sorrel(root, &["status"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not recorded"));
    assert_eq!(read(root, "changed.txt"), "other\n");
    assert_eq!(saved(root), count + 1);
    ok(root, &["undo"]);
    // The same, when it completed a merge that was about to be aborted.
    let count = saved(root);
    put(root, "changed.txt", "a resolution\n");
    leave_record(root, &main, &other);
    let mut state: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    state["end"] = json!("mergeEnded");
    state["head"] = other.clone();
    fs::write(&record, state.to_string()).unwrap();
    put(root, "changed.txt", "main\n");
    let output = sorrel(root, &["status"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not recorded"));
    assert_eq!(saved(root), count + 1);
    // Or completed it and undid that.
    put(root, "changed.txt", "a resolution\n");
    leave_record(root, &main, &other);
    state["end"] = json!("mergeEnded");
    state["head"] = head(root);
    state["operations"] = json!(operations(root) - 2);
    fs::write(&record, state.to_string()).unwrap();
    put(root, "changed.txt", "main\n");
    ok(root, &["status"]);
    assert_eq!(saved(root), count + 2);

    // Clearing up does not follow links.
    #[cfg(unix)]
    {
        let elsewhere = TempDir::new().unwrap();
        put(elsewhere.path(), "restore-notes.txt", "mine\n");
        for name in ["restore-saved", "restore-tmp"] {
            std::os::unix::fs::symlink(elsewhere.path(), root.join(".sorrel").join(name)).unwrap();
        }
        ok(root, &["status"]);
        assert_eq!(read(elsewhere.path(), "restore-notes.txt"), "mine\n");
    }

    // Commands that run without the workspace lock stop as well.
    put(root, "changed.txt", "main\n");
    for args in [
        &["secret", "run", "--", "true"][..],
        &["workflow", "run", "test"],
    ] {
        leave_record(root, &main, &other);
        put(root, "changed.txt", "other\n");
        let error = fail(root, args);
        assert!(error.contains("Nothing else was done"), "{error}");
        assert_eq!(read(root, "changed.txt"), "main\n");
    }
}

#[test]
fn a_finished_switch_only_drops_its_record() {
    let dir = two_lanes();
    let root = dir.path();
    let other = head(root);
    let main = json!({
        "lane": "lane_main",
        "snapshot": serde_json::from_slice::<Value>(
            &fs::read(root.join(".sorrel/heads/lane_main")).unwrap()
        ).unwrap()["snapshot"],
    });
    let log = ok(root, &["operation", "log"]);
    let operation = &log["operations"].as_array().unwrap()[0]["id"];
    leave_record_of(root, &main, &other, operation.as_str().unwrap());
    let before = files(root);
    assert_eq!(ok(root, &["status"])["status"], "clean");
    assert_eq!(files(root), before);
    assert!(!root.join(".sorrel/RESTORE_STATE").exists());

    fs::write(root.join(".sorrel/RESTORE_STATE"), "{").unwrap();
    let error = fail(root, &["status"]);
    assert!(
        error.contains("RESTORE_STATE") && error.contains("delete"),
        "{error}"
    );
}

// Elsewhere files are written in place, which the directory does not prevent.
#[cfg(target_os = "linux")]
#[test]
fn a_switch_that_cannot_write_a_file_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = two_lanes();
    let root = dir.path();
    put(root, "zz-new/file.txt", "other, later\n");
    ok(root, &["change", "create", "-m", "later"]);
    ok(root, &["lane", "create", "--name", "third"]);
    ok(root, &["lane", "switch", "third"]);
    for path in ["changed.txt", "zz-new/file.txt"] {
        put(root, path, "third\n");
    }
    ok(root, &["change", "create", "-m", "third"]);
    let (before, head_before) = (files(root), head(root));

    let locked = root.join("zz-new");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    // Permissions do not stop root.
    if fs::write(locked.join("probe"), "").is_ok() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let error = fail(root, &["lane", "switch", "other"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(error.contains("zz-new/file.txt"), "{error}");
    assert_eq!(files(root), before);
    assert_eq!(head(root), head_before);
    assert!(!root.join(".sorrel/RESTORE_STATE").exists());
    ok(root, &["lane", "switch", "other"]);
    assert_eq!(read(root, "changed.txt"), "other\n");
}

#[test]
fn an_import_that_cannot_save_its_map_puts_the_files_back() {
    let git_temp = TempDir::new().unwrap();
    let source = git_temp.path();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(source)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "--quiet", "-b", "main"]);
    put(source, "a.txt", "from git\n");
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "first"]);
    let dir = two_lanes();
    let root = dir.path();
    // Unrecorded work that --force gives up only if the import succeeds.
    put(root, "changed.txt", "not recorded\n");
    fs::remove_file(root.join("same.txt")).unwrap();
    #[cfg(unix)]
    let private = |mode| {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("changed.txt");
        if let Some(mode) = mode {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    };
    #[cfg(unix)]
    private(Some(0o600));
    let (before, head_before) = (files(root), head(root));
    put(root, ".sorrel/git-map.json/blocker", "");

    fail(
        root,
        &["git", "import", source.to_str().unwrap(), "--force"],
    );
    assert_eq!(files(root), before);
    assert_eq!(head(root), head_before);
    #[cfg(unix)]
    assert_eq!(private(None), 0o600);
    assert!(!root.join(".sorrel/restore-saved").exists());
    fs::remove_dir_all(root.join(".sorrel/git-map.json")).unwrap();

    // Associations with another mirror survive the import.
    let (sha, snapshot) = ("1".repeat(40), head_before["snapshot"].clone());
    let map = json!({"gitToSnapshot": {sha.as_str(): snapshot}});
    fs::write(root.join(".sorrel/git-map.json"), map.to_string()).unwrap();
    ok(
        root,
        &["git", "import", source.to_str().unwrap(), "--force"],
    );
    let map: Value =
        serde_json::from_slice(&fs::read(root.join(".sorrel/git-map.json")).unwrap()).unwrap();
    assert_eq!(map["gitToSnapshot"][&sha], snapshot);
}

#[cfg(unix)]
#[test]
fn an_abort_that_fails_keeps_the_resolution() {
    use std::os::unix::fs::PermissionsExt;
    let dir = two_lanes();
    let root = dir.path();
    fs::remove_dir_all(root.join("shape")).unwrap();
    put(root, "shape", "a file\n");
    ok(root, &["change", "create", "-m", "a file again"]);
    ok(root, &["lane", "switch", "lane_main"]);
    put(root, "changed.txt", "main again\n");
    ok(root, &["change", "create", "-m", "main again"]);
    let before = files(root);
    let error = fail(root, &["merge", "other"]);
    assert!(error.contains("merge conflicts in: changed.txt"), "{error}");
    assert!(!root.join("gone").exists());
    put(root, "changed.txt", "resolved\n");
    let merging = files(root);

    let locked = root.join("zz-new");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    // Permissions do not stop root.
    if fs::write(locked.join("probe"), "").is_ok() {
        return;
    }
    let error = fail(root, &["merge", "--abort"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(error.contains("ermission denied"), "{error}");
    assert_eq!(files(root), merging);
    assert!(root.join(".sorrel/MERGE_STATE").exists());

    ok(root, &["merge", "--abort"]);
    assert_eq!(files(root), before);
    assert_eq!(ok(root, &["status"])["status"], "clean");
}

/// Kills real commands at many points. Whatever is left, the next command must
/// find exactly the files of the active lane, or a complete pending merge.
#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "a killed write in place leaves an incomplete file"
)]
fn killed_commands_leave_no_mixture() {
    const FILES: usize = 80;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    let fill = |content: &str| {
        for index in 0..FILES {
            put(root, &format!("d{}/f{index}.txt", index % 7), content);
        }
    };
    fill("base\n");
    ok(root, &["change", "create", "-m", "base"]);
    ok(root, &["lane", "create", "--name", "other"]);
    fill("main\n");
    fs::remove_file(root.join("d0/f0.txt")).unwrap();
    ok(root, &["change", "create", "-m", "main"]);
    ok(root, &["lane", "switch", "other"]);
    for index in 0..FILES {
        put(root, &format!("d{}/f{index}.txt", index % 7), "base\n");
    }
    fs::remove_file(root.join("d1/f1.txt")).unwrap();
    put(root, "d2/f2.txt", "other\n");
    for index in 0..30 {
        put(root, &format!("new/f{index}.txt"), "other\n");
    }
    ok(root, &["change", "create", "-m", "other"]);
    let snapshot_of = |lane: &str| {
        ok(root, &["lane", "switch", lane]);
        files(root)
    };
    let expected = BTreeMap::from([
        ("other", snapshot_of("other")),
        ("lane_main", snapshot_of("lane_main")),
    ]);

    ok(root, &["lane", "switch", "other"]);
    let record = root.join(".sorrel/RESTORE_STATE");
    let mut undone = 0;
    for step in 0..9_u32 {
        let on_main = head(root)["lane"] == "lane_main";
        let args: &[&str] = match (step % 3, on_main) {
            (0, true) => &["merge", "other"],
            (_, true) => &["lane", "switch", "other"],
            (_, false) => &["lane", "switch", "lane_main"],
        };
        let mut child = command(root, args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Files change while the record exists. Stop at different points then.
        while !record.exists() && child.try_wait().unwrap().is_none() {
            std::hint::spin_loop();
        }
        std::thread::sleep(Duration::from_micros(500) * step);
        let _ = child.kill();
        child.wait().unwrap();

        let output = sorrel(root, &["status", "--json"]);
        assert!(output.status.success(), "{step}");
        undone += usize::from(String::from_utf8_lossy(&output.stderr).contains("interrupted"));
        if root.join(".sorrel/MERGE_STATE").exists() {
            assert_eq!(read(root, "new/f29.txt"), "other\n");
            assert!(read(root, "d2/f2.txt").contains(">>>>>>>"));
            ok(root, &["merge", "--abort"]);
        }
        let lane = if head(root)["lane"] == "lane_main" {
            "lane_main"
        } else {
            "other"
        };
        assert!(files(root) == expected[lane], "step {step}: {args:?}");
        assert_eq!(ok(root, &["status"])["status"], "clean", "step {step}");
    }
    // The first ones are stopped right after the record appeared.
    assert!(undone > 0, "no command was stopped while it changed files");
}
