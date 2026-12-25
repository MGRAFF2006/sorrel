//! Recorded files of a slice in a directory of their own.

use std::{fs, path::Path, process::Command};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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

fn fail(root: &Path, args: &[&str], reason: &str) {
    let output = sorrel(root, args);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{args:?}");
    assert!(error.contains(reason), "{error}");
}

/// A workspace `repo` in a directory that has room for others.
fn workspace() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(root.join("app/src")).unwrap();
    ok(&root, &["init"]);
    fs::write(root.join("app/src/index.ts"), "import './dep';\n").unwrap();
    fs::write(root.join("app/src/dep.ts"), "export {};\n").unwrap();
    fs::write(root.join("app/src/other.ts"), "secret plans\n").unwrap();
    ok(&root, &["change", "create", "-m", "app"]);
    dir
}

fn manifest(files: &[(&str, &str)]) -> Value {
    let digests: Value = files
        .iter()
        .map(|(path, text)| {
            let digest = format!("{:x}", Sha256::digest(text));
            ((*path).to_owned(), json!(digest))
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    json!({
        "schemaVersion": "sorrel.slices.manifest.v0",
        "entrypoints": ["src/index.ts"],
        "includedFiles": files.iter().map(|(path, _)| path).collect::<Vec<_>>(),
        "fileDigests": digests,
        "excludedFiles": [],
        "unresolvedImports": [
            {"from": "src/index.ts", "specifier": "react", "reason": "external_package"}
        ],
    })
}

const INDEX: (&str, &str) = ("src/index.ts", "import './dep';\n");
const DEP: (&str, &str) = ("src/dep.ts", "export {};\n");

#[test]
fn a_slice_has_its_recorded_files_and_says_what_is_missing() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let path = dir.path().join("slice.json");
    fs::write(&path, manifest(&[INDEX, DEP]).to_string()).unwrap();
    // What is not recorded is not in the slice.
    fs::write(root.join("app/src/dep.ts"), "unrecorded\n").unwrap();
    let args = [
        "slice",
        "materialize",
        "../slice.json",
        "../context",
        "--project-root",
        "./app",
    ];
    let made = ok(root, &args);
    let context = dir.path().join("context");
    let read = |path: &str| fs::read_to_string(context.join(path)).unwrap();
    assert_eq!(read("app/src/dep.ts"), DEP.1);
    assert_eq!(read("app/src/index.ts"), INDEX.1);
    assert!(!context.join("app/src/other.ts").exists());
    let report: Value = serde_json::from_str(&read("sorrel-slice.json")).unwrap();
    assert_eq!(report, made["slice"]);
    assert_eq!(report["projectRoot"], "app");
    assert_eq!(report["unresolvedImports"][0]["specifier"], "react");
    let lanes = ok(root, &["lane", "list"]);
    assert_eq!(
        report["snapshot"],
        lanes["objects"][0]["headSnapshot"]["id"]
    );
    fail(root, &args, "exists already");
}

#[test]
fn a_manifest_that_does_not_fit_is_refused() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let path = dir.path().join("slice.json");
    let mut args = vec!["slice", "materialize", "../slice.json", "../context"];
    args.extend(["--project-root", "app"]);
    for (manifest, reason) in [
        (
            manifest(&[INDEX, ("src/dep.ts", "older")]),
            "another version",
        ),
        (manifest(&[INDEX, ("src/gone.ts", "")]), "app/src/gone.ts"),
        (manifest(&[INDEX, ("../../x", "")]), "not a path inside"),
        (manifest(&[INDEX, ("./src/index.ts", "")]), "twice"),
        (json!({"kind": "Slice"}), "no slice manifest"),
    ] {
        fs::write(&path, manifest.to_string()).unwrap();
        fail(root, &args, reason);
    }
    fs::write(&path, manifest(&[INDEX, DEP]).to_string()).unwrap();
    args[3] = "inside";
    fail(root, &args, "inside another Sorrel workspace");
    assert!(!dir.path().join("context").exists() && !root.join("inside").exists());
}

/// Recorded before it was named as a file with secrets.
#[test]
fn files_that_are_protected_now_are_refused() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    fs::write(
        dir.path().join("slice.json"),
        manifest(&[INDEX, DEP]).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("secretspec.toml"),
        "[project]\nname = \"app\"\nrevision = \"1.0\"\n\n[profiles.default]\nKEY = { description = \"key\", providers = [\"dotenv:app/src/dep.ts\"] }\n",
    )
    .unwrap();
    let args = [
        "slice",
        "materialize",
        "../slice.json",
        "../context",
        "--project-root",
        "app",
    ];
    fail(root, &args, "dep.ts");
    let left: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(left.len(), 2, "{left:?}");
}

/// `context`, a slice of the workspace in `dir`.
fn materialized(dir: &TempDir) -> std::path::PathBuf {
    fs::write(
        dir.path().join("slice.json"),
        manifest(&[INDEX, DEP]).to_string(),
    )
    .unwrap();
    ok(
        &dir.path().join("repo"),
        &[
            "slice",
            "materialize",
            "../slice.json",
            "../context",
            "--project-root",
            "app",
        ],
    );
    dir.path().join("context")
}

const RECORD: [&str; 5] = ["slice", "record", "../context", "-m", "from the slice"];

#[test]
fn changes_in_a_slice_come_back_as_a_lane() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fail(root, &RECORD, "no changes");

    fs::write(context.join("app/src/index.ts"), "import './new';\n").unwrap();
    fs::remove_file(context.join("app/src/dep.ts")).unwrap();
    fs::write(context.join("app/src/new.ts"), "export {};\n").unwrap();
    fs::create_dir(context.join("node_modules")).unwrap();
    fs::write(context.join("node_modules/a.js"), "").unwrap();
    fs::write(context.join(".env"), "TOKEN=1\n").unwrap();
    // The workspace has moved on, and knows what to ignore.
    fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
    fs::write(root.join("app/src/other.ts"), "new plans\n").unwrap();
    ok(root, &["change", "create", "-m", "meanwhile"]);

    let recorded = ok(root, &RECORD);
    assert_eq!(recorded["lane"]["name"], "context");
    assert_eq!(
        recorded["change"]["diff"],
        json!({
            "added": ["app/src/new.ts"],
            "modified": ["app/src/index.ts"],
            "deleted": ["app/src/dep.ts"],
        })
    );
    // Nothing in the workspace has changed so far.
    assert!(root.join("app/src/dep.ts").exists());
    fail(root, &RECORD, "a lane named context already");

    ok(root, &["merge", "context"]);
    let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
    assert_eq!(read("app/src/index.ts"), "import './new';\n");
    assert_eq!(read("app/src/other.ts"), "new plans\n");
    assert!(root.join("app/src/new.ts").exists());
    assert!(!root.join("app/src/dep.ts").exists());
    assert!(!root.join("sorrel-slice.json").exists());
}

#[test]
fn a_slice_does_not_replace_what_it_did_not_have() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fs::write(context.join("app/src/other.ts"), "mine\n").unwrap();
    fail(root, &RECORD, "app/src/other.ts");
    fs::remove_file(context.join("app/src/other.ts")).unwrap();

    // It would say that this file was removed.
    let path = context.join("sorrel-slice.json");
    let original = fs::read(&path).unwrap();
    let mut report: Value = serde_json::from_slice(&original).unwrap();
    let files = report["files"].as_array_mut().unwrap();
    files.push(json!("src/other.ts"));
    fs::write(&path, report.to_string()).unwrap();
    fail(root, &RECORD, "not the one it was made with");
    // Another layout says the same.
    let report: Value = serde_json::from_slice(&original).unwrap();
    fs::write(&path, report.to_string()).unwrap();
    fail(root, &RECORD, "no changes");
    let lanes = ok(root, &["lane", "list"]);
    assert_eq!(lanes["objects"].as_array().unwrap().len(), 1);
}

#[test]
fn secrets_that_a_slice_names_itself_are_not_recorded() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fs::create_dir(context.join("private")).unwrap();
    fs::write(context.join("private/one"), "ONE=first-secret\n").unwrap();
    fs::write(context.join("private/two"), "TWO=second-secret\n").unwrap();
    // As it will be called in the workspace.
    fs::write(context.join("private/three"), "THREE=third-secret\n").unwrap();
    let three = root.canonicalize().unwrap().join("private/three");
    let two = context.canonicalize().unwrap().join("private/two");
    fs::write(
        context.join("sorrel.secrets.yml"),
        format!(
            "secretRefs:\n  - id: one\n    provider: dotenv:private/one\n  - id: two\n    provider: dotenv:{}\n  - id: three\n    provider: dotenv:{}\n",
            two.display(),
            three.display()
        ),
    )
    .unwrap();
    let recorded = ok(root, &RECORD);
    assert_eq!(
        recorded["change"]["diff"]["added"],
        json!(["private", "sorrel.secrets.yml"])
    );
    let mut open = vec![root.join(".sorrel")];
    while let Some(path) = open.pop() {
        if path.is_dir() {
            open.extend(
                fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else {
            let bytes = fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("-secret"), "{}", path.display());
        }
    }
}

#[test]
fn a_file_of_a_slice_can_become_a_directory() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    let dep = context.join("app/src/dep.ts");
    fs::remove_file(&dep).unwrap();
    fs::create_dir(&dep).unwrap();
    fs::write(dep.join("index.ts"), "export {};\n").unwrap();
    let mut record = RECORD.to_vec();
    record.extend(["--name", "lane_main"]);
    fail(root, &record, "a lane named lane_main already");
    ok(root, &RECORD);
    ok(root, &["merge", "context"]);
    assert!(root.join("app/src/dep.ts/index.ts").is_file());
}

#[test]
fn the_report_of_another_slice_does_not_count() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fs::write(
        dir.path().join("slice.json"),
        manifest(&[INDEX, DEP, ("src/other.ts", "secret plans\n")]).to_string(),
    )
    .unwrap();
    let mut args = vec!["slice", "materialize", "../slice.json", "../larger"];
    args.extend(["--project-root", "app"]);
    ok(root, &args);
    fs::copy(
        dir.path().join("larger/sorrel-slice.json"),
        context.join("sorrel-slice.json"),
    )
    .unwrap();
    fail(root, &RECORD, "not the one it was made with");

    // Nor does the one of a slice that was there before.
    let larger = dir.path().join("larger");
    let report = fs::read(larger.join("sorrel-slice.json")).unwrap();
    fs::remove_dir_all(&larger).unwrap();
    fs::write(
        dir.path().join("slice.json"),
        manifest(&[INDEX, DEP]).to_string(),
    )
    .unwrap();
    ok(root, &args);
    let record = ["slice", "record", "../larger", "-m", "smaller"];
    fail(root, &record, "no changes");
    fs::write(larger.join("sorrel-slice.json"), report).unwrap();
    fail(root, &record, "not the one it was made with");
}

#[test]
fn secrets_that_the_workspace_keeps_in_a_slice_are_not_recorded() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fs::create_dir(context.join("private")).unwrap();
    fs::write(context.join("private/one"), "ONE=1\n").unwrap();
    fs::write(context.join("private/two"), "TWO=2\n").unwrap();
    fs::write(context.join("new.txt"), "").unwrap();
    let two = context.canonicalize().unwrap().join("private/two");
    fs::write(
        root.join("sorrel.secrets.yml"),
        format!(
            "localDev:\n  import:\n    envFiles:\n      - path: ../context/private/one\nsecretRefs:\n  - id: two\n    provider: dotenv:{}\n",
            two.display()
        ),
    )
    .unwrap();
    let recorded = ok(root, &RECORD);
    // The directory without its files, as for any change.
    assert_eq!(
        recorded["change"]["diff"]["added"],
        json!(["new.txt", "private"])
    );
}

/// The lane could not be used otherwise.
#[test]
fn a_slice_cannot_declare_a_recorded_file_secret() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fs::write(
        context.join("sorrel.secrets.yml"),
        "secretRefs:\n  - id: other\n    provider: dotenv:app/src/other.ts\n",
    )
    .unwrap();
    fail(root, &RECORD, "app/src/other.ts");
    // Neither can it be used with a name that cannot be restored.
    fs::remove_file(context.join("sorrel.secrets.yml")).unwrap();
    fs::write(context.join(".sorrel."), "").unwrap();
    fail(root, &RECORD, ".sorrel.");
    let lanes = ok(root, &["lane", "list"]);
    assert_eq!(lanes["objects"].as_array().unwrap().len(), 1);
}

#[test]
fn directories_of_a_slice_come_back_as_they_are() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    for path in [
        "app/lib/a.ts",
        "app/file/a.ts",
        "app/kept/a.ts",
        "app/kept/b.ts",
        "app/emptied/a.ts",
    ] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), "").unwrap();
    }
    ok(root, &["change", "create", "-m", "more"]);
    let files = [
        INDEX,
        ("lib/a.ts", ""),
        ("file/a.ts", ""),
        ("kept/a.ts", ""),
        ("emptied/a.ts", ""),
    ];
    fs::write(dir.path().join("slice.json"), manifest(&files).to_string()).unwrap();
    let mut args = vec!["slice", "materialize", "../slice.json", "../context"];
    args.extend(["--project-root", "app"]);
    ok(root, &args);
    let app = dir.path().join("context/app");
    fs::rename(app.join("lib"), app.join("library")).unwrap();
    fs::remove_dir_all(app.join("file")).unwrap();
    fs::write(app.join("file"), "").unwrap();
    // The slice did not have all of this one.
    fs::remove_dir_all(app.join("kept")).unwrap();
    fs::remove_file(app.join("emptied/a.ts")).unwrap();
    fs::create_dir_all(app.join("new/empty")).unwrap();
    ok(root, &RECORD);
    ok(root, &["merge", "context"]);
    let app = root.join("app");
    assert!(!app.join("lib").exists());
    assert!(app.join("library/a.ts").is_file() && app.join("file").is_file());
    assert!(!app.join("kept/a.ts").exists());
    assert!(app.join("kept/b.ts").is_file());
    assert!(app.join("emptied").is_dir() && !app.join("emptied/a.ts").exists());
    assert!(app.join("new/empty").is_dir());
}

#[test]
fn an_unchanged_slice_leaves_nothing_behind() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    materialized(&dir);
    let objects = || {
        let mut found = Vec::new();
        let mut open = vec![root.join(".sorrel/objects")];
        while let Some(path) = open.pop() {
            if path.is_dir() {
                open.extend(
                    fs::read_dir(path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            } else {
                found.push(path);
            }
        }
        found.sort();
        found
    };
    let before = objects();
    assert!(!before.is_empty());
    fail(root, &RECORD, "no changes");
    assert_eq!(objects(), before);
    fs::rename(dir.path().join("context"), dir.path().join("moved")).unwrap();
    fail(
        root,
        &["slice", "record", "../moved", "-m", "x"],
        "move it back",
    );
}

#[cfg(unix)]
#[test]
fn errors_do_not_quote_what_a_link_leads_to() {
    let dir = workspace();
    let root = &dir.path().join("repo");
    let context = materialized(&dir);
    fs::write(context.join(".env"), "TOKEN = hidden value\n").unwrap();
    std::os::unix::fs::symlink(".env", context.join("secretspec.toml")).unwrap();
    let refused = |reason: &str| {
        let output = sorrel(root, &RECORD);
        assert!(!output.status.success());
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        assert!(text.contains(reason), "{text}");
        assert!(!text.contains("hidden"), "{text}");
    };
    refused("must be a regular file");
    // Nor what somebody has put in the file itself.
    fs::rename(context.join(".env"), context.join("secretspec.toml")).unwrap();
    refused("secretspec.toml");
}
