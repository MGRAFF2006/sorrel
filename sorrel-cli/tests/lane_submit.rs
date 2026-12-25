//! Integration test: `sorrel lane submit` against a live Hub (no mocks).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use assert_cmd::Command as AssertCommand;
use serde_json::Value;
use tempfile::TempDir;

static HUB_LOCK: Mutex<()> = Mutex::new(());

struct HubChild(Child);

impl Drop for HubChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct LiveHub {
    url: String,
    _child: HubChild,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl LiveHub {
    fn start(authenticated: bool) -> Self {
        let lock = HUB_LOCK.lock().expect("hub lock");
        let hub_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../sorrel-hub");
        let listen = hub_dir.join("scripts/listen.mjs");
        assert!(listen.is_file(), "missing {}", listen.display());

        let mut command = Command::new("node");
        if authenticated {
            command.args(["--input-type=module", "-e", r#"
                import http from 'node:http';
                import { createApp } from './src/app.js';
                import { resolveTrustedGrants } from './src/bootstrap-grants.js';
                const authAdapter = {
                    mode: 'oidc',
                    async resolveSession(request) {
                        if (request.headers.authorization !== 'Bearer fixture-access-token') return null;
                        return { principal: { type: 'user', id: 'local' }, sessionId: 'fixture', authMode: 'oidc' };
                    },
                };
                const app = createApp({ authAdapter, trustedGrantsById: resolveTrustedGrants() });
                const server = http.createServer((request, response) => {
                    if (request.headers.authorization !== 'Bearer fixture-access-token') {
                        response.writeHead(401, { 'content-type': 'application/json' });
                        response.end('{"error":{"message":"Bearer authentication required"}}');
                        return;
                    }
                    return app.handleRequest(request, response);
                });
                server.listen(0, '127.0.0.1', () => {
                    console.log(JSON.stringify({ url: `http://127.0.0.1:${server.address().port}` }));
                });
            "#]);
        } else {
            command.arg(&listen);
        }
        let mut child = HubChild(
            command
                .current_dir(&hub_dir)
                .env("SORREL_HUB_SYNC_STORE", "memory")
                .env("SORREL_HUB_BOOTSTRAP_GRANTS", "1")
                .env("SORREL_HUB_LOCAL_DEMO", "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn hub"),
        );

        let stdout = child.0.stdout.take().expect("stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "hub ready timeout");
            line.clear();
            let n = reader.read_line(&mut line).expect("read");
            if n == 0 {
                panic!("hub exited early");
            }
            if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
                if let Some(url) = value.get("url").and_then(Value::as_str) {
                    return Self {
                        url: url.to_owned(),
                        _child: child,
                        _lock: lock,
                    };
                }
            }
        }
    }

    fn url(&self) -> &str {
        &self.url
    }
}

#[test]
fn lane_submit_creates_hub_proposal_via_live_api() {
    run_lane_submit(false);
}

#[test]
fn lane_submit_authenticates_discovery_creation_sync_and_collaboration() {
    run_lane_submit(true);
}

/// A FIFO in place of the active lane's record must not block the default
/// title lookup (the workspace lock is held); the title falls back to the id.
#[cfg(unix)]
#[test]
fn lane_submit_title_falls_back_to_lane_id_when_record_is_a_fifo() {
    let hub = LiveHub::start(false);
    let dir = TempDir::new().unwrap();
    let path = dir.path();
    sorrel(path, false).arg("init").assert().success();
    std::fs::write(path.join("README.md"), b"main\n").unwrap();
    sorrel(path, false)
        .args(["change", "create", "-m", "main"])
        .assert()
        .success();
    let status: Value = serde_json::from_slice(
        &sorrel(path, false)
            .args(["status", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let repo_id = status["repoId"].as_str().unwrap();
    sorrel(path, false)
        .args(["remote", "add", "origin", hub.url(), "--repo-id", repo_id])
        .assert()
        .success();

    let record = path.join(".sorrel/lanes/lane_main.json");
    std::fs::remove_file(&record).unwrap();
    let made = Command::new("mkfifo").arg(&record).status().unwrap();
    assert!(made.success());

    let output = sorrel(path, false)
        .args(["lane", "submit", "--json"])
        .timeout(Duration::from_secs(60))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "lane submit failed or timed out: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let submit: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(submit["status"], "submitted");
    assert_eq!(submit["proposal"]["title"], "Submit lane_main");
}

/// A registry file whose record belongs to another lane must not supply the
/// default title: the record's id has to match the submitted lane id.
#[test]
fn lane_submit_title_ignores_record_with_mismatched_id() {
    let hub = LiveHub::start(false);
    let dir = TempDir::new().unwrap();
    let path = dir.path();
    init_with_remote(path, hub.url());
    let feature: Value = serde_json::from_slice(
        &sorrel(path, false)
            .args(["lane", "create", "--name", "feature", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let feature_id = feature["object"]["id"].as_str().unwrap();
    let lanes = path.join(".sorrel/lanes");
    std::fs::copy(
        lanes.join(format!("{feature_id}.json")),
        lanes.join("lane_main.json"),
    )
    .unwrap();

    let submit = submit_json(path);
    assert_eq!(submit["proposal"]["sourceLane"], "lane_main");
    assert_eq!(submit["proposal"]["title"], "Submit lane_main");
}

/// Initializes a repository with one change on `lane_main` and adds `hub` as
/// its `origin` remote.
fn init_with_remote(path: &Path, hub_url: &str) -> String {
    sorrel(path, false).arg("init").assert().success();
    std::fs::write(path.join("README.md"), b"main\n").unwrap();
    sorrel(path, false)
        .args(["change", "create", "-m", "main"])
        .assert()
        .success();
    let status: Value = serde_json::from_slice(
        &sorrel(path, false)
            .args(["status", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let repo_id = status["repoId"].as_str().unwrap();
    sorrel(path, false)
        .args(["remote", "add", "origin", hub_url, "--repo-id", repo_id])
        .assert()
        .success();
    repo_id.to_owned()
}

#[test]
fn default_pull_stays_on_published_snapshot_until_merged_work_is_pushed() {
    let hub = LiveHub::start(false);
    let author = TempDir::new().unwrap();
    let reader = TempDir::new().unwrap();
    let repo_id = init_with_remote(author.path(), hub.url());
    let run = |path: &Path, args: &[&str]| -> Value {
        let output = sorrel(path, false)
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    let published = run(author.path(), &["push", "origin"]);
    run(reader.path(), &["init"]);
    run(
        reader.path(),
        &["remote", "add", "origin", hub.url(), "--repo-id", &repo_id],
    );
    let pull = || run(reader.path(), &["pull", "origin"])["snapshot"].clone();
    let readme = || std::fs::read_to_string(reader.path().join("README.md")).unwrap();
    assert_eq!(pull(), published["snapshot"]);
    assert_eq!(readme(), "main\n");

    // Work in a checkout belongs to the repository it was pulled from.
    assert_eq!(run(reader.path(), &["status"])["repoId"], repo_id.as_str());

    let feature = run(author.path(), &["lane", "create", "--name", "feature"]);
    let lane = feature["object"]["id"].as_str().unwrap();
    run(author.path(), &["lane", "switch", lane]);
    std::fs::write(author.path().join("README.md"), "feature\n").unwrap();
    run(author.path(), &["change", "create", "-m", "edit README"]);

    // A rejection after object upload must not publish the proposed tip either.
    let rejected = sorrel(author.path(), false)
        .args(["lane", "submit", "--project-id", "missing_project"])
        .assert()
        .failure();
    let error = String::from_utf8_lossy(&rejected.get_output().stderr);
    assert!(
        error.contains("/collaboration/lane-submit: hub HTTP 404"),
        "{error}"
    );
    assert_eq!(pull(), published["snapshot"]);
    assert_eq!(readme(), "main\n");

    let submit = submit_json(author.path());
    assert_eq!(submit["proposal"]["status"], "open");
    assert_eq!(
        submit["proposal"]["targetSnapshot"],
        published["snapshot"]["id"]
    );
    assert_ne!(submit["snapshot"], published["snapshot"]);
    assert_eq!(pull(), published["snapshot"]);
    assert_eq!(readme(), "main\n");

    run(author.path(), &["lane", "switch", "lane_main"]);
    run(author.path(), &["merge", lane]);
    assert_eq!(pull(), published["snapshot"]);
    let merged = run(author.path(), &["push", "origin"]);
    assert_eq!(pull(), merged["snapshot"]);
    assert_eq!(readme(), "feature\n");
}

/// Runs `lane submit --json`, asserting success, and returns its output.
fn submit_json(path: &Path) -> Value {
    let output = sorrel(path, false)
        .args(["lane", "submit", "--json"])
        .timeout(Duration::from_secs(60))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "lane submit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let submit: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(submit["status"], "submitted");
    submit
}

fn sorrel(path: &Path, authenticated: bool) -> AssertCommand {
    let mut command = AssertCommand::cargo_bin("sorrel").unwrap();
    command.current_dir(path).env_remove("SORREL_HUB_TOKEN");
    if authenticated {
        command.env("SORREL_HUB_TOKEN", "  fixture-access-token  ");
    }
    command
}

fn run_lane_submit(authenticated: bool) {
    let hub = LiveHub::start(authenticated);
    let dir = TempDir::new().unwrap();
    let path = dir.path();

    sorrel(path, authenticated).arg("init").assert().success();

    std::fs::write(path.join("README.md"), b"main baseline\n").unwrap();
    sorrel(path, authenticated)
        .args(["change", "create", "-m", "main baseline"])
        .assert()
        .success();
    let feature_lane: Value = serde_json::from_slice(
        &sorrel(path, authenticated)
            .args(["lane", "create", "--name", "feature", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let feature_lane_id = feature_lane["object"]["id"].as_str().unwrap();
    sorrel(path, authenticated)
        .args(["lane", "switch", feature_lane_id])
        .assert()
        .success();

    std::fs::write(path.join("feature.txt"), b"submit-me\n").unwrap();
    sorrel(path, authenticated)
        .args(["change", "create", "-m", "add feature"])
        .assert()
        .success();

    // Main advances after the feature fork, so its tip is outside the source closure.
    sorrel(path, authenticated)
        .args(["lane", "switch", "lane_main"])
        .assert()
        .success();
    std::fs::write(path.join("README.md"), b"main advanced\n").unwrap();
    sorrel(path, authenticated)
        .args(["change", "create", "-m", "advance main after fork"])
        .assert()
        .success();
    sorrel(path, authenticated)
        .args(["lane", "switch", feature_lane_id])
        .assert()
        .success();

    let status: Value = serde_json::from_slice(
        &sorrel(path, authenticated)
            .args(["status", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let repo_id = status["repoId"].as_str().unwrap();

    sorrel(path, authenticated)
        .args(["remote", "add", "origin", hub.url(), "--repo-id", repo_id])
        .assert()
        .success();

    let submit: Value = serde_json::from_slice(
        &sorrel(path, authenticated)
            .args(["lane", "submit", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();

    assert_eq!(submit["command"], "lane submit");
    assert_eq!(submit["status"], "submitted");
    assert_eq!(submit["reused"], false);
    assert!(submit["proposal"]["id"]
        .as_str()
        .unwrap()
        .starts_with("prop_"));
    assert_eq!(submit["proposal"]["status"], "open");
    // The default title names the lane, not its 64-character id.
    assert_eq!(submit["proposal"]["title"], "Submit feature");
    assert_eq!(submit["proposal"]["syncRepoId"], repo_id);
    assert!(submit["uploaded"].as_u64().unwrap() > 0);
    assert!(submit["proposal"]["targetSnapshot"].is_string());
    assert_ne!(
        submit["proposal"]["targetSnapshot"],
        submit["proposal"]["sourceSnapshot"]
    );
    let proposal_id = submit["proposal"]["id"].as_str().unwrap();
    let hub_get = |path: &str| {
        let request = ureq::get(&format!("{}{path}", hub.url()));
        if authenticated {
            request.set("Authorization", "Bearer fixture-access-token")
        } else {
            request
        }
    };
    let projects: Value = hub_get("/projects").call().unwrap().into_json().unwrap();
    let project = &projects["data"][0];
    assert_eq!(project["id"], submit["projectId"]);
    assert_eq!(project["repositoryIds"], serde_json::json!([repo_id]));
    let comparison: Value = hub_get(&format!("/admin/proposals/{proposal_id}/changes"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let changes = comparison["data"]["changes"].as_array().unwrap();
    let feature = changes
        .iter()
        .find(|change| change["path"] == "feature.txt")
        .unwrap();
    assert_eq!(feature["status"], "added");
    let readme = changes
        .iter()
        .find(|change| change["path"] == "README.md")
        .unwrap();
    assert_eq!(readme["before"]["content"], "main advanced\n");
    assert_eq!(readme["after"]["content"], "main baseline\n");
    let refs: Value = hub_get(&format!("/{repo_id}/refs"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let refs = refs["refs"].as_array().unwrap();
    assert!(
        refs.is_empty(),
        "submitting to a fresh Hub must not create refs"
    );

    let again: Value = serde_json::from_slice(
        &sorrel(path, authenticated)
            .args(["lane", "submit", "--json", "--no-push"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(again["status"], "reused");
    assert_eq!(again["pushed"], false);
    assert_eq!(again["uploaded"], 0);
    assert_eq!(again["proposal"]["id"], submit["proposal"]["id"]);
}

#[test]
fn proposal_shows_review_state_and_work_that_is_not_submitted() {
    let hub = LiveHub::start(true);
    let dir = TempDir::new().unwrap();
    let path = dir.path();
    let run = |args: &[&str]| -> Value {
        let output = sorrel(path, true)
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    init_with_remote(path, hub.url());
    assert_eq!(run(&["proposal", "list"])["count"], 0);
    let submit = run(&["lane", "submit", "--title", "Two\nlines"]);
    let id = submit["proposal"]["id"].as_str().unwrap();

    let listed = run(&["proposal", "list", "--lane", "main"]);
    assert_eq!(listed["proposals"][0]["id"], id);
    let post = |path: &str, body: Value| {
        ureq::post(&format!("{}{path}", hub.url()))
            .set("Authorization", "Bearer fixture-access-token")
            .send_json(body)
            .unwrap();
    };
    post(
        "/admin/review-comments",
        serde_json::json!({
            "proposalId": id, "body": "Why?\nClosed", "path": "README.md", "line": 1,
            "authorPrincipal": {"type": "user", "id": "local"},
        }),
    );
    let shown = run(&["proposal", "show", id]);
    assert_eq!(shown["proposal"]["comments"][0]["body"], "Why?\nClosed");
    assert_eq!(shown["laneMoved"], false);
    // This Hub keeps everything in memory, where it cannot integrate.
    assert_eq!(shown["integration"]["state"], "unavailable");
    assert!(shown["integration"]["message"].is_string());

    std::fs::write(path.join("README.md"), "more\n").unwrap();
    run(&["change", "create", "-m", "more"]);
    assert_eq!(run(&["proposal", "show", id])["laneMoved"], true);
    let human = sorrel(path, true)
        .args(["proposal", "show", id])
        .assert()
        .success();
    let human = String::from_utf8_lossy(&human.get_output().stdout).into_owned();
    assert!(human.contains("Two lines"), "{human}");
    assert!(human.contains("README.md:1"), "{human}");
    assert!(human.contains("Why? Closed"), "{human}");
    assert!(human.contains("not what was submitted"), "{human}");
    // Another spelling of the same id.
    let encoded = run(&["status"])["repoId"]
        .as_str()
        .unwrap()
        .replace('_', "%5F");
    run(&["remote", "add", "encoded", hub.url(), "--repo-id", &encoded]);
    let submitted = run(&["lane", "submit", "--remote", "encoded"]);
    let listed = run(&["proposal", "list", "--remote", "encoded"]);
    let listed = listed["proposals"].as_array().unwrap();
    assert!(listed
        .iter()
        .any(|proposal| proposal["id"] == submitted["proposal"]["id"]));
    // Not the proposals of all repositories.
    sorrel(path, true)
        .args(["remote", "add", "nowhere", hub.url(), "--repo-id", ""])
        .assert()
        .success();
    let refused = sorrel(path, true)
        .args(["proposal", "list", "--remote", "nowhere"])
        .assert()
        .failure();
    let error = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(error.contains("must name one repository"), "{error}");

    for (id, reason) in [
        ("prop_none", "404"),
        ("..", "id is needed"),
        ("a/../b", "404"),
    ] {
        let failed = sorrel(path, true)
            .args(["proposal", "show", id])
            .assert()
            .failure();
        let error = String::from_utf8_lossy(&failed.get_output().stderr).into_owned();
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("fixture-access-token"), "{error}");
    }
    // Another repository of the same Hub does not see it.
    let other = TempDir::new().unwrap();
    init_with_remote(other.path(), hub.url());
    let failed = sorrel(other.path(), true)
        .args(["proposal", "show", id])
        .assert()
        .failure();
    let error = String::from_utf8_lossy(&failed.get_output().stderr).into_owned();
    assert!(error.contains("no proposal"), "{error}");
}

#[test]
fn every_lane_of_a_stack_is_reviewed_against_the_one_below() {
    let hub = LiveHub::start(false);
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    init_with_remote(root, hub.url());
    let run = |args: &[&str]| -> Value {
        let output = sorrel(root, false)
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    let work = |path: &str| {
        std::fs::write(root.join(path), path).unwrap();
        run(&["change", "create", "-m", path]);
    };
    let mut ids = Vec::new();
    for name in ["one", "two"] {
        let lane = run(&["lane", "create", "--stacked", "--name", name]);
        ids.push(lane["object"]["id"].clone());
        run(&["lane", "switch", name]);
        work(name);
    }
    let submitted = run(&["stack", "submit"]);
    assert_eq!(submitted["count"], 2);
    let proposals: Vec<_> = submitted["submissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|submission| submission["proposal"].clone())
        .collect();
    assert_eq!(proposals[0]["targetLane"], "lane_main");
    assert_eq!(proposals[1]["targetLane"], ids[0]);
    assert_eq!(proposals[1]["title"], "Submit two");
    let paths = |proposal: &Value| -> Vec<String> {
        let id = proposal["id"].as_str().unwrap();
        let url = format!("{}/admin/proposals/{id}/changes", hub.url());
        let changes: Value = ureq::get(&url).call().unwrap().into_json().unwrap();
        let changes = changes["data"]["changes"].as_array().unwrap();
        let path = |change: &Value| change["path"].as_str().unwrap().to_owned();
        changes.iter().map(path).collect()
    };
    assert_eq!(paths(&proposals[1]), ["two"]);

    let outdated = || {
        let status = run(&["stack", "status", "--remote", "origin"]);
        let lanes = status["lanes"].as_array().unwrap();
        lanes
            .iter()
            .map(|lane| lane["proposal"]["outdated"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(outdated(), [false, false]);
    assert_eq!(run(&["lane", "submit"])["reused"], true);
    // Nothing of its own changes, but it goes elsewhere once `one` is in main.
    run(&["lane", "switch", "lane_main"]);
    run(&["merge", "one"]);
    run(&["lane", "switch", "two"]);
    let again = run(&["lane", "submit"]);
    assert_eq!(again["reused"], false);
    assert_eq!(again["proposal"]["targetLane"], "lane_main");
    // The review would show new work there as removed.
    run(&["lane", "switch", "lane_main"]);
    work("more");
    run(&["lane", "switch", "two"]);
    for command in ["lane", "stack"] {
        let refused = sorrel(root, false)
            .args([command, "submit"])
            .assert()
            .failure();
        let error = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        assert!(error.contains("sorrel stack restack"), "{error}");
    }
    run(&["stack", "restack"]);
    let restacked = run(&["lane", "submit"]);
    assert_eq!(paths(&restacked["proposal"]), ["two"]);
    assert_eq!(outdated(), [false, false]);
}

/// A proposal against a state of the lane below that is gone is not current.
#[test]
fn a_restored_lane_below_makes_the_proposal_outdated() {
    let hub = LiveHub::start(false);
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    init_with_remote(root, hub.url());
    let run = |args: &[&str]| -> Value {
        let output = sorrel(root, false)
            .args(args)
            .arg("--json")
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    let work = |path: &str| {
        std::fs::write(root.join(path), path).unwrap();
        run(&["change", "create", "-m", path]);
    };
    run(&["checkpoint", "create", "main"]);
    run(&["lane", "create", "--name", "one"]);
    run(&["lane", "switch", "one"]);
    work("first");
    run(&["checkpoint", "create", "first"]);
    work("second");
    run(&["checkpoint", "create", "second"]);
    run(&["lane", "create", "--stacked", "--name", "two"]);
    run(&["lane", "switch", "two"]);
    work("two");
    run(&["lane", "submit"]);
    let outdated = || {
        let status = run(&["stack", "status", "--remote", "origin"]);
        status["lanes"][1]["proposal"]["outdated"].clone()
    };
    assert_eq!(outdated(), false);
    run(&["lane", "switch", "one"]);
    run(&["checkpoint", "restore", "first"]);
    assert_eq!(outdated(), true);
    run(&["lane", "switch", "two"]);
    assert_eq!(run(&["lane", "submit"])["reused"], false);
    assert_eq!(outdated(), false);
    // Back at the state of the first proposal, that one is current again.
    run(&["lane", "switch", "one"]);
    run(&["checkpoint", "restore", "second"]);
    run(&["lane", "switch", "two"]);
    assert_eq!(outdated(), false);
    assert_eq!(run(&["lane", "submit"])["reused"], true);

    // Without its work, the lane has nothing that `lane_main` lacks, but its
    // proposal still shows that work.
    run(&["checkpoint", "create", "submitted"]);
    run(&["checkpoint", "restore", "main"]);
    let status = run(&["stack", "status", "--remote", "origin"]);
    assert_eq!(status["lanes"][1]["integrated"], true);
    assert_eq!(status["lanes"][1]["proposal"]["outdated"], true);
    run(&["checkpoint", "restore", "submitted"]);
    assert_eq!(outdated(), false);

    // The same holds for `lane_main` once the lane goes there.
    run(&["lane", "switch", "lane_main"]);
    run(&["merge", "one"]);
    run(&["checkpoint", "create", "merged"]);
    work("more");
    run(&["lane", "switch", "two"]);
    run(&["stack", "restack"]);
    assert_eq!(run(&["lane", "submit"])["reused"], false);
    assert_eq!(outdated(), false);
    run(&["lane", "switch", "lane_main"]);
    run(&["checkpoint", "restore", "merged"]);
    run(&["lane", "switch", "two"]);
    assert_eq!(outdated(), true);
    assert_eq!(run(&["lane", "submit"])["reused"], false);
    assert_eq!(outdated(), false);
}
