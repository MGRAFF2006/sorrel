//! Paths no snapshot can hold are named, not fatal, and file names cannot
//! disguise themselves in terminal output.
#![cfg(unix)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{json, Value};
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::cargo_bin("sorrel")
        .unwrap()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn ok(root: &Path, args: &[&str]) -> String {
    let (success, stdout, stderr) = sorrel(root, args);
    assert!(success, "{args:?}: {stderr}");
    stdout
}

fn json_of(root: &Path, command: &str) -> Value {
    serde_json::from_str(&ok(root, &[command, "--json"])).unwrap()
}

/// A workspace with one recorded file.
fn workspace() -> TempDir {
    let dir = TempDir::new().unwrap();
    ok(dir.path(), &["init"]);
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    ok(dir.path(), &["change", "create", "-m", "one"]);
    dir
}

/// Not every filesystem accepts names that are not UTF-8 (APFS does not).
fn write_invalid_name(root: &Path) -> bool {
    std::fs::write(root.join(OsStr::from_bytes(b"bad\xff.txt")), "x").is_ok()
}

#[test]
fn status_and_diff_name_paths_that_cannot_be_recorded() {
    let dir = workspace();
    let root = dir.path();
    std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
    let mut expected =
        vec![json!({ "path": "link", "escapedPath": "link", "reason": "symbolic-link" })];
    let invalid = write_invalid_name(root);
    if invalid {
        expected.insert(
            0,
            json!({ "path": "bad\u{fffd}.txt", "escapedPath": r"bad\xFF.txt", "reason": "invalid-name" }),
        );
    }

    for command in ["status", "diff"] {
        let text = ok(root, &[command]);
        assert!(text.contains("\"link\" (symbolic link)"), "{text}");
        assert!(text.contains(".sorrelignore"), "{text}");
        assert!(!text.contains("No changes"), "{text}");
        assert_eq!(text.contains(r#""bad\xFF.txt""#), invalid, "{text}");
    }
    assert!(!ok(root, &["status"]).contains("Unrecorded changes"));
    let status = json_of(root, "status");
    assert_eq!(status["worktree"]["dirty"], true);
    assert_eq!(status["worktree"]["unrecordable"], json!(expected));
    assert_eq!(json_of(root, "diff")["unrecordable"], json!(expected));

    // Other changes still show.
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert!(ok(root, &["status"]).contains("modified: a.txt"));
    assert!(ok(root, &["diff"]).contains("+two"));

    // Recording everything would leave them out, so it names all of them.
    let (success, _, error) = sorrel(root, &["change", "create", "-m", "two"]);
    assert!(!success);
    assert!(error.contains("\"link\" (symbolic link)"), "{error}");
    assert_eq!(error.contains(r#""bad\xFF.txt""#), invalid, "{error}");

    // A selection without them, or ignoring them, works.
    ok(root, &["change", "create", "-m", "two", "--path", "a.txt"]);
    std::fs::write(root.join(".sorrelignore"), "link\nbad*\n").unwrap();
    ok(root, &["change", "create", "-m", "ignore"]);
    let status = json_of(root, "status");
    assert_eq!(status["worktree"]["dirty"], false);
    assert_eq!(status["worktree"]["unrecordable"], json!([]));
}

#[test]
fn a_recorded_file_replaced_by_a_symlink_is_shown_as_both() {
    let dir = workspace();
    let root = dir.path();
    std::fs::remove_file(root.join("a.txt")).unwrap();
    std::os::unix::fs::symlink("elsewhere", root.join("a.txt")).unwrap();
    let text = ok(root, &["status"]);
    assert!(text.contains("deleted:  a.txt"), "{text}");
    assert!(text.contains("\"a.txt\" (symbolic link)"), "{text}");
}

#[test]
fn terminal_output_escapes_text_that_reorders_a_file_name() {
    let dir = workspace();
    let root = dir.path();
    let name = "photo\u{202e}gpj.exe";
    std::fs::write(root.join(name), "ours\n").unwrap();
    for command in ["status", "diff"] {
        let text = ok(root, &[command]);
        assert!(text.contains(r#""photo\u{202e}gpj.exe""#), "{text}");
        assert!(!text.contains('\u{202e}'), "{text}");
    }
    assert_eq!(json_of(root, "diff")["files"][0]["path"], name);

    // Conflict messages and other errors too.
    ok(root, &["lane", "create", "--name", "other"]);
    ok(root, &["change", "create", "-m", "ours"]);
    ok(root, &["lane", "switch", "other"]);
    std::fs::write(root.join(name), "theirs\n").unwrap();
    ok(root, &["change", "create", "-m", "theirs"]);
    for args in [&["merge", "lane_main"][..], &["merge", "--continue"]] {
        let (success, _, error) = sorrel(root, args);
        assert!(!success);
        assert!(error.contains(r#""photo\u{202e}gpj.exe""#), "{error}");
        assert!(!error.contains('\u{202e}'), "{error}");
    }
    let config = "secretRefs:\n  - id: \"db\u{202e}x\"\n    name: DB\n    provider: env\n    environment: dev\n";
    std::fs::write(root.join("sorrel.secrets.yml"), config).unwrap();
    let listed = ok(root, &["secret", "list"]);
    assert!(
        listed.contains(r"db\u{202e}x") && !listed.contains('\u{202e}'),
        "{listed}"
    );
    ok(root, &["lane", "create", "--name", "a\u{202e}b"]);
    assert!(!ok(root, &["lane", "list"]).contains('\u{202e}'));
    let (_, _, error) = sorrel(root, &["lane", "switch", "no\u{202e}lane"]);
    assert!(!error.contains('\u{202e}'), "{error}");
}

#[test]
fn a_fifo_in_place_of_an_ignore_file_is_reported() {
    let dir = workspace();
    let root = dir.path();
    let made = std::process::Command::new("mkfifo")
        .arg(root.join(".sorrelignore"))
        .status()
        .unwrap();
    assert!(made.success());
    let (success, _, error) = sorrel(root, &["status"]);
    assert!(!success);
    assert!(error.contains("must be a regular file"), "{error}");
    std::fs::remove_file(root.join(".sorrelignore")).unwrap();

    // Also while the merge looks for conflict markers.
    std::fs::write(root.join("a.txt"), "base\n").unwrap();
    ok(root, &["change", "create", "-m", "base"]);
    ok(root, &["lane", "create", "--name", "other"]);
    std::fs::write(root.join("a.txt"), "ours\n").unwrap();
    ok(root, &["change", "create", "-m", "ours"]);
    ok(root, &["lane", "switch", "other"]);
    std::fs::write(root.join("a.txt"), "theirs\n").unwrap();
    ok(root, &["change", "create", "-m", "theirs"]);
    assert!(!sorrel(root, &["merge", "lane_main"]).0);
    std::fs::write(root.join("a.txt"), "resolved\n").unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(root.join(".sorrelignore"))
        .status()
        .unwrap();
    assert!(made.success());
    let (success, _, error) = sorrel(root, &["merge", "--continue"]);
    assert!(!success);
    assert!(error.contains("must be a regular file"), "{error}");
}
