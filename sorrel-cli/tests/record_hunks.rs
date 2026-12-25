//! `change create --hunk` records single changes of a file by the ids that
//! `sorrel diff` shows.

use std::{fs, path::Path, process::Output};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> Output {
    Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn json(root: &Path, args: &[&str]) -> Value {
    let output = sorrel(root, &[args, &["--json"]].concat());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn error(root: &Path, args: &[&str]) -> String {
    let output = sorrel(root, args);
    assert!(!output.status.success(), "{args:?} should fail");
    String::from_utf8(output.stderr).unwrap()
}

/// Path, id and added lines of every hunk in the diff.
fn hunks(root: &Path) -> Vec<(String, String, String)> {
    let diff = json(root, &["diff"]);
    let mut found = Vec::new();
    for file in diff["files"].as_array().unwrap() {
        for hunk in file["hunks"].as_array().unwrap() {
            found.push((
                file["path"].as_str().unwrap().to_owned(),
                hunk["id"].as_str().unwrap().to_owned(),
                hunk["lines"].to_string(),
            ));
        }
    }
    found
}

fn id_of(root: &Path, path: &str, text: &str) -> String {
    let found = hunks(root)
        .into_iter()
        .find(|hunk| hunk.0 == path && hunk.2.contains(text));
    found.unwrap_or_else(|| panic!("no hunk with {text}")).1
}

fn numbered(replace: &[(usize, &str)]) -> String {
    (0..40)
        .map(|n| match replace.iter().find(|(line, _)| *line == n) {
            Some((_, text)) => format!("{text}\n"),
            None => format!("line {n}\n"),
        })
        .collect()
}

/// Three separate edits in `a.txt`, one in `b.txt` and a new `c.txt`.
fn edited() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    json(root, &["init"]);
    fs::write(root.join("a.txt"), numbered(&[])).unwrap();
    fs::write(root.join("b.txt"), "b\n").unwrap();
    json(root, &["change", "create", "-m", "base"]);
    let edits = [(2, "early"), (20, "middle"), (38, "late")];
    fs::write(root.join("a.txt"), numbered(&edits)).unwrap();
    fs::write(root.join("b.txt"), "changed\n").unwrap();
    fs::write(root.join("c.txt"), "new\n").unwrap();
    dir
}

/// Reads back what is recorded, through a diff without the working files.
fn recorded(root: &Path) -> impl Fn(&str) -> Option<String> {
    let keep = TempDir::new().unwrap();
    for file in ["a.txt", "b.txt", "c.txt"] {
        let _ = fs::rename(root.join(file), keep.path().join(file));
    }
    // Everything recorded now shows as deleted.
    let diff = json(root, &["diff"]);
    for file in ["a.txt", "b.txt", "c.txt"] {
        let _ = fs::rename(keep.path().join(file), root.join(file));
    }
    move |path| {
        let files = diff["files"].as_array().unwrap();
        let file = files.iter().find(|file| file["path"] == path)?;
        let hunks = file["hunks"].as_array().unwrap();
        let lines = hunks
            .iter()
            .flat_map(|hunk| hunk["lines"].as_array().unwrap());
        Some(
            lines
                .map(|line| format!("{}\n", line["text"].as_str().unwrap()))
                .collect(),
        )
    }
}

#[test]
fn records_the_selected_hunks_and_leaves_the_rest() {
    let dir = edited();
    let root = dir.path();
    let working = fs::read(root.join("a.txt")).unwrap();
    let text = String::from_utf8(sorrel(root, &["diff"]).stdout).unwrap();
    let (middle, b) = (
        id_of(root, "a.txt", "middle"),
        id_of(root, "b.txt", "changed"),
    );
    assert!(text.contains(&format!("@@ {middle}\n")), "{text}");

    json(
        root,
        &[
            "change", "create", "-m", "part", "--hunk", &middle, "--hunk", &b,
        ],
    );
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), working);
    let recorded_now = recorded(root);
    assert_eq!(recorded_now("a.txt").unwrap(), numbered(&[(20, "middle")]));
    assert_eq!(recorded_now("b.txt").unwrap(), "changed\n");
    assert_eq!(recorded_now("c.txt"), None);

    let left = hunks(root);
    let left: Vec<_> = left.iter().map(|hunk| hunk.0.as_str()).collect();
    assert_eq!(left, ["a.txt", "a.txt", "c.txt"]);
    // An id names a change that is still there, so this one is spent.
    let message = error(root, &["change", "create", "-m", "x", "--hunk", &middle]);
    assert!(message.contains("not in the current diff"), "{message}");

    // Hunks and whole paths combine; a whole path includes its hunks.
    let early = id_of(root, "a.txt", "early");
    let args = [
        "change", "create", "-m", "rest", "--hunk", &early, "--path", "c.txt",
    ];
    json(root, &args);
    let left = hunks(root);
    assert_eq!(left.len(), 1);
    assert!(left[0].2.contains("late"));
    let args = [
        "change", "create", "-m", "all", "--hunk", &left[0].1, "--path", "a.txt",
    ];
    json(root, &args);
    assert_eq!(json(root, &["status"])["worktree"]["dirty"], false);
}

#[test]
fn an_unknown_hunk_records_nothing() {
    let dir = edited();
    let root = dir.path();
    let head = fs::read(root.join(".sorrel/HEAD")).unwrap();
    let middle = id_of(root, "a.txt", "middle");
    // Another edit at the same place makes it a different change.
    let content = fs::read_to_string(root.join("a.txt")).unwrap();
    fs::write(root.join("a.txt"), content.replace("middle", "other")).unwrap();
    let b = id_of(root, "b.txt", "changed");
    let args = [
        "change", "create", "-m", "x", "--hunk", &b, "--hunk", &middle,
    ];
    let message = error(root, &args);
    assert!(
        message.contains(&middle) && !message.contains(&b),
        "{message}"
    );
    assert_eq!(fs::read(root.join(".sorrel/HEAD")).unwrap(), head);
}

#[cfg(unix)]
#[test]
fn a_part_of_a_file_leaves_its_mode_change_for_later() {
    use std::os::unix::fs::PermissionsExt;
    let dir = edited();
    let root = dir.path();
    fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    let middle = id_of(root, "a.txt", "middle");
    json(root, &["change", "create", "-m", "part", "--hunk", &middle]);
    json(root, &["change", "create", "-m", "rest"]);
    assert_eq!(json(root, &["status"])["worktree"]["dirty"], false);
}

#[test]
fn a_file_that_became_a_directory_is_not_recorded_by_hunk() {
    let dir = edited();
    let root = dir.path();
    fs::remove_file(root.join("b.txt")).unwrap();
    fs::create_dir(root.join("b.txt")).unwrap();
    let deletion = id_of(root, "b.txt", "\"b\"");
    let message = error(root, &["change", "create", "-m", "x", "--hunk", &deletion]);
    assert!(message.contains("--path"), "{message}");
    for file in ["b.txt/one", "b.txt/two"] {
        fs::write(root.join(file), "inner\n").unwrap();
    }
    let head = fs::read(root.join(".sorrel/HEAD")).unwrap();
    for (path, text) in [("b.txt", "\"b\""), ("b.txt/one", "inner")] {
        let hunk = id_of(root, path, text);
        let message = error(root, &["change", "create", "-m", "x", "--hunk", &hunk]);
        assert!(message.contains("--path"), "{message}");
    }
    assert_eq!(fs::read(root.join(".sorrel/HEAD")).unwrap(), head);
}

#[test]
fn a_path_spelled_differently_still_includes_its_hunks() {
    for spelling in ["./a.txt", "."] {
        let dir = edited();
        let root = dir.path();
        let middle = id_of(root, "a.txt", "middle");
        let args = [
            "change", "create", "-m", "x", "--hunk", &middle, "--path", spelling,
        ];
        json(root, &args);
        assert!(hunks(root).iter().all(|hunk| hunk.0 != "a.txt"));
    }
}

#[test]
fn whole_files_are_recorded_by_hunk_wherever_they_are() {
    let dir = edited();
    let root = dir.path();
    fs::create_dir_all(root.join("new/deep")).unwrap();
    fs::write(root.join("new/deep/one"), "one\n").unwrap();
    fs::write(root.join("new/deep/two"), "two\n").unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    let (one, deletion) = (
        id_of(root, "new/deep/one", "one"),
        id_of(root, "b.txt", "\"b\""),
    );
    let args = [
        "change", "create", "-m", "x", "--hunk", &one, "--hunk", &deletion,
    ];
    // The two files and the two new directories.
    assert_eq!(json(root, &args)["object"]["changedPaths"], 4);
    let left: Vec<_> = hunks(root).into_iter().map(|hunk| hunk.0).collect();
    assert_eq!(left, ["a.txt", "a.txt", "a.txt", "c.txt", "new/deep/two"]);
    json(root, &["change", "create", "-m", "rest"]);
    assert_eq!(json(root, &["status"])["worktree"]["dirty"], false);
}

#[cfg(unix)]
#[test]
fn a_deletion_is_not_mistaken_for_something_else() {
    let dir = edited();
    let root = dir.path();
    let file = root.join("b.txt");
    let refused = |hunk: &str, reason: &str| {
        let message = error(root, &["change", "create", "-m", "x", "--hunk", hunk]);
        assert!(message.contains(reason), "{message}");
    };
    // Both show the same removed line.
    fs::write(&file, "").unwrap();
    let emptied = id_of(root, "b.txt", "\"b\"");
    fs::remove_file(&file).unwrap();
    let deleted = id_of(root, "b.txt", "\"b\"");
    refused(&emptied, "not in the current diff");
    fs::write(&file, "").unwrap();
    refused(&deleted, "not in the current diff");
    // A link cannot be recorded, and is no deletion.
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("a.txt", &file).unwrap();
    refused(&deleted, "cannot hold it");
    fs::remove_file(&file).unwrap();

    // Neither is an ignored link in place of its directory.
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/inner"), "inner\n").unwrap();
    json(root, &["change", "create", "-m", "dir"]);
    fs::write(root.join(".gitignore"), "dir\n").unwrap();
    fs::rename(root.join("dir"), root.join(".sorrel/elsewhere")).unwrap();
    let deleted = id_of(root, "dir/inner", "inner");
    std::os::unix::fs::symlink(".sorrel/elsewhere", root.join("dir")).unwrap();
    refused(&deleted, "cannot hold it");
    fs::remove_file(root.join("dir")).unwrap();
    json(root, &["change", "create", "-m", "x", "--hunk", &deleted]);
}

/// The configuration that names a secret is removed, but only the secret is
/// selected. Its name alone does not protect it.
#[test]
fn a_secret_of_the_recorded_configuration_is_not_recorded_without_it() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    json(root, &["init"]);
    fs::write(
        root.join("secretspec.toml"),
        "provider = 'dotenv:src/.env.dev.example'\n",
    )
    .unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.txt"), "a\n").unwrap();
    fs::write(root.join("src/.env.dev.example"), "TOKEN=REAL_SECRET\n").unwrap();
    json(root, &["change", "create", "-m", "base"]);
    fs::remove_file(root.join("secretspec.toml")).unwrap();
    fs::write(root.join("src/a.txt"), "b\n").unwrap();
    let store = sorrel_core::FileObjectStore::new(root.join(".sorrel")).unwrap();
    let id = sorrel_core::ObjectId::for_bytes(b"sorrel.blob.v0\nTOKEN=REAL_SECRET\n");
    let is_stored = || sorrel_core::ObjectStore::has(&store, &id).unwrap();

    // Refused because of the changes, which are only looked at.
    let lane = json(root, &["lane", "create", "--name", "other"]);
    error(
        root,
        &["lane", "switch", lane["object"]["id"].as_str().unwrap()],
    );
    assert!(!is_stored());
    json(root, &["change", "create", "-m", "x", "--path", "src"]);
    assert!(!is_stored());
    let left: Vec<_> = hunks(root).into_iter().map(|hunk| hunk.0).collect();
    assert_eq!(left, ["secretspec.toml", "src/.env.dev.example"]);
    let hunk = id_of(root, "src/.env.dev.example", "REAL_SECRET");
    let message = error(root, &["change", "create", "-m", "x", "--hunk", &hunk]);
    assert!(
        message.contains("src/.env.dev.example is a secret"),
        "{message}"
    );
    assert!(!is_stored());

    // With the configuration it is an ordinary file.
    json(root, &["change", "create", "-m", "x", "--path", "."]);
    assert!(hunks(root).is_empty());
}

/// A part of a change can make the recorded configuration name a secret that
/// the complete change does not name.
#[test]
fn a_part_of_the_configuration_is_checked_with_the_files_it_names() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    json(root, &["init"]);
    let config = |section: &str, file: &str| {
        let between = "# unchanged\n".repeat(12);
        let text = format!("{section}:\n  import:\n{between}    envFiles:\n      - path: {file}\n");
        fs::write(root.join("sorrel.secrets.yml"), text).unwrap();
    };
    config("localDev", ".env.old.example");
    json(root, &["change", "create", "-m", "base"]);
    config("disabled", ".env.dev.example");
    fs::write(root.join(".env.dev.example"), "TOKEN=REAL_SECRET\n").unwrap();

    let path = id_of(root, "sorrel.secrets.yml", ".env.dev.example");
    let secret = id_of(root, ".env.dev.example", "REAL_SECRET");
    for (selector, value) in [("--hunk", secret.as_str()), ("--path", ".env.dev.example")] {
        let message = error(
            root,
            &[
                "change", "create", "-m", "x", "--hunk", &path, selector, value,
            ],
        );
        assert!(
            message.contains(".env.dev.example is a secret"),
            "{message}"
        );
    }
    let store = sorrel_core::FileObjectStore::new(root.join(".sorrel")).unwrap();
    let id = sorrel_core::ObjectId::for_bytes(b"sorrel.blob.v0\nTOKEN=REAL_SECRET\n");
    assert!(!sorrel_core::ObjectStore::has(&store, &id).unwrap());
    json(root, &["change", "create", "-m", "x", "--hunk", &path]);
}

#[test]
fn the_whole_configuration_selected_by_hunk_decides_like_its_path() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    json(root, &["init"]);
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/settings.txt"), "SECRET\n").unwrap();
    fs::write(
        root.join("secretspec.toml"),
        "provider = 'dotenv:src/settings.txt'\n",
    )
    .unwrap();
    json(root, &["change", "create", "-m", "base"]);
    fs::remove_file(root.join("secretspec.toml")).unwrap();
    fs::write(root.join("src/settings.txt"), "template\n").unwrap();
    let removal = id_of(root, "secretspec.toml", "provider");
    json(
        root,
        &[
            "change", "create", "-m", "x", "--hunk", &removal, "--path", "src",
        ],
    );
    assert!(hunks(root).is_empty());
}
