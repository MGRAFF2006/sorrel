//! Integration test: `sorrel login`/`logout`/`auth status` against a real Hub
//! whose browser sign-in is stubbed (`tests/e2e/cli-login-hub.mjs`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use assert_cmd::Command as AssertCommand;
use serde_json::Value;
use sorrel_cli::repo::Remote;
use sorrel_cli::sync::SyncClient;
use sorrel_core::ObjectId;
use tempfile::TempDir;

const REPO_ID: &str = "repo_cli_login_rust";

struct HubChild(Child);

impl Drop for HubChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct LoginHub {
    url: String,
    cookie: String,
    _child: HubChild,
}

impl LoginHub {
    fn start() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut child = HubChild(
            Command::new("node")
                .arg(root.join("tests/e2e/cli-login-hub.mjs"))
                .args(["--repo", REPO_ID])
                .current_dir(&root)
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn hub"),
        );
        let mut reader = BufReader::new(child.0.stdout.take().expect("stdout"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("hub ready line");
        let ready: Value = serde_json::from_str(line.trim()).expect("hub ready json");
        // Keep draining audit output so the Hub never blocks on a full pipe.
        std::thread::spawn(move || std::io::copy(&mut reader, &mut std::io::sink()));
        Self {
            url: ready["url"].as_str().unwrap().to_owned(),
            cookie: ready["cookie"].as_str().unwrap().to_owned(),
            _child: child,
        }
    }

    fn approve(&self, user_code: &str) {
        let response = ureq::post(&format!("{}/auth/cli/approve", self.url))
            .set("cookie", &self.cookie)
            .set("origin", &self.url)
            .send_json(serde_json::json!({ "user_code": user_code, "decision": "approve" }))
            .expect("approve");
        assert_eq!(response.status(), 200);
    }

    fn session_for(&self, token: &str) -> Value {
        let response: Value = ureq::get(&format!("{}/session", self.url))
            .set("Authorization", &format!("Bearer {token}"))
            .call()
            .expect("session")
            .into_json()
            .expect("session json");
        response["data"]["session"].clone()
    }
}

fn sorrel(cwd: &Path, config: &Path) -> AssertCommand {
    let mut command = AssertCommand::cargo_bin("sorrel").unwrap();
    command
        .current_dir(cwd)
        .env("SORREL_CONFIG_DIR", config)
        .env_remove("SORREL_HUB_TOKEN");
    command
}

fn json_of(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("json stdout")
}

/// A `sorrel login` process that printed its code and waits for approval.
struct PendingLogin {
    child: Child,
    stderr: BufReader<std::process::ChildStderr>,
    transcript: String,
    code: String,
}

impl PendingLogin {
    /// Wait for the login to finish after its code was approved.
    fn finish(mut self) -> (Value, String) {
        let mut rest = String::new();
        self.stderr.read_to_string(&mut rest).unwrap();
        self.transcript.push_str(&rest);
        let output = self.child.wait_with_output().unwrap();
        assert!(output.status.success(), "login failed: {}", self.transcript);
        (json_of(&output), self.transcript)
    }
}

/// Start `sorrel login` and wait until it prints the approval code.
fn start_login(hub: &LoginHub, cwd: &Path, config: &Path) -> PendingLogin {
    let mut child = Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .args(["login", &hub.url, "--label", "rust test", "--json"])
        .current_dir(cwd)
        .env("SORREL_CONFIG_DIR", config)
        .env_remove("SORREL_HUB_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn login");
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut transcript = String::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    let code = loop {
        assert!(Instant::now() < deadline, "no login code printed");
        let mut line = String::new();
        assert!(
            stderr.read_line(&mut line).unwrap() > 0,
            "login exited: {transcript}"
        );
        transcript.push_str(&line);
        if let Some(code) = line.trim().strip_prefix("and confirm the code ") {
            break code.to_owned();
        }
    };
    PendingLogin {
        child,
        stderr,
        transcript,
        code,
    }
}

/// Run `sorrel login`, approving the printed code in the stubbed browser.
fn login(hub: &LoginHub, cwd: &Path, config: &Path) -> (Value, String) {
    let pending = start_login(hub, cwd, config);
    hub.approve(&pending.code);
    pending.finish()
}

fn stored_hubs(config: &Path) -> Vec<String> {
    let file: Value =
        serde_json::from_slice(&std::fs::read(config.join("credentials.json")).unwrap()).unwrap();
    file["hubs"].as_object().unwrap().keys().cloned().collect()
}

/// Write a credentials file the way `sorrel login` would have.
fn seed_credentials(config: &Path, hubs: &[(&str, &str)]) {
    std::fs::create_dir_all(config).unwrap();
    let hubs: serde_json::Map<String, Value> = hubs
        .iter()
        .map(|(hub, token)| {
            (
                (*hub).to_owned(),
                serde_json::json!({
                    "token": token,
                    "tokenId": format!("id_{token}"),
                    "principal": {"type": "user", "id": "u"},
                    "label": "fixture",
                    "expiresAt": "2099-01-01T00:00:00.000Z",
                }),
            )
        })
        .collect();
    let path = config.join("credentials.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({ "version": 1, "hubs": hubs })).unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(config, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn stored_token(config: &Path, hub: &str) -> String {
    let file: Value =
        serde_json::from_slice(&std::fs::read(config.join("credentials.json")).unwrap()).unwrap();
    file["hubs"][hub]["token"].as_str().unwrap().to_owned()
}

/// A plain HTTP listener that records request heads and answers 401.
fn recording_server() -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut head = Vec::new();
            let mut byte = [0_u8; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let _ = sender.send(String::from_utf8_lossy(&head).to_lowercase());
            let body = br#"{"error":{"code":"authentication_required","message":"no"}}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
        }
    });
    (url, receiver)
}

#[test]
fn login_stores_a_private_hub_scoped_token_used_only_for_that_hub() {
    let hub = LoginHub::start();
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();

    let (login_json, transcript) = login(&hub, &work, &config);
    let token = stored_token(&config, &hub.url);
    assert!(token.starts_with("srl_cli_"));
    assert_eq!(login_json["hub"], hub.url);
    assert_eq!(login_json["label"], "rust test");
    assert_eq!(login_json["principal"]["id"], "workos:user_cli_login");
    assert!(!login_json.to_string().contains(&token));
    assert!(!transcript.contains(&token), "login never prints the token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&config), 0o700);
        assert_eq!(mode(&config.join("credentials.json")), 0o600);
    }

    // auth status shows the Hub, principal, label and expiry, never the token.
    let status = sorrel(&work, &config)
        .args(["auth", "status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status_json = json_of(&status);
    assert_eq!(status_json["hubs"][0]["hub"], hub.url);
    assert_eq!(status_json["hubs"][0]["label"], "rust test");
    assert!(status_json["hubs"][0]["expiresAt"].is_string());
    assert_eq!(status_json["envTokenOverride"], false);
    assert!(!String::from_utf8_lossy(&status.stdout).contains(&token));

    // The stored token authenticates push for exactly this Hub URL…
    sorrel(&work, &config).arg("init").assert().success();
    std::fs::write(work.join("a.txt"), "one\n").unwrap();
    sorrel(&work, &config)
        .args(["change", "create", "-m", "one"])
        .assert()
        .success();
    // A trailing slash normalizes to the same Hub.
    let origin = format!("{}/", hub.url);
    sorrel(&work, &config)
        .args(["remote", "add", "origin", &origin, "--repo-id", REPO_ID])
        .assert()
        .success();
    let push = sorrel(&work, &config)
        .args(["push", "origin", "--json"])
        .output()
        .unwrap();
    assert!(
        push.status.success(),
        "{}",
        String::from_utf8_lossy(&push.stderr)
    );
    assert_eq!(json_of(&push)["status"], "pushed");

    // …and is never sent to another remote.
    let (other_url, requests) = recording_server();
    sorrel(&work, &config)
        .args(["remote", "add", "other", &other_url, "--repo-id", REPO_ID])
        .assert()
        .success();
    let other = sorrel(&work, &config)
        .args(["push", "other"])
        .output()
        .unwrap();
    assert!(!other.status.success());
    assert!(String::from_utf8_lossy(&other.stderr).contains("run `sorrel login"));
    let head = requests
        .recv_timeout(Duration::from_secs(5))
        .expect("request to other remote");
    assert!(!head.contains("authorization:"), "{head}");

    // SORREL_HUB_TOKEN overrides the stored credential.
    let overridden = sorrel(&work, &config)
        .env("SORREL_HUB_TOKEN", "not-a-real-token")
        .args(["push", "origin"])
        .output()
        .unwrap();
    assert!(
        !overridden.status.success(),
        "the env token must be used instead"
    );

    // A credentials file readable by others is refused, not used.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = config.join("credentials.json");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let refused = sorrel(&work, &config)
            .args(["push", "origin"])
            .output()
            .unwrap();
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("chmod 600"));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // Logout revokes the token on the Hub and removes it locally.
    assert!(hub.session_for(&token).is_object());
    let logout = sorrel(&work, &config)
        .args(["logout", "--json"])
        .output()
        .unwrap();
    assert!(
        logout.status.success(),
        "{}",
        String::from_utf8_lossy(&logout.stderr)
    );
    let logout_json = json_of(&logout);
    assert_eq!(logout_json["revoked"], true);
    assert_eq!(logout_json["hub"], hub.url);
    assert!(hub.session_for(&token).is_null(), "revoked on the Hub");
    let after = json_of(
        &sorrel(&work, &config)
            .args(["auth", "status", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(after["hubs"], serde_json::json!([]));
}

#[test]
fn login_refuses_plain_http_hubs_and_hubs_without_device_login() {
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    let insecure = sorrel(temp.path(), &config)
        .args(["login", "http://hub.example.com/api"])
        .output()
        .unwrap();
    assert!(!insecure.status.success());
    assert!(String::from_utf8_lossy(&insecure.stderr).contains("plain HTTP"));

    // A Hub without browser sign-in advertises cliLogin "none".
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let mut buffer = [0_u8; 1024];
            let _ = stream.read(&mut buffer);
            let body = br#"{"data":{"auth":{"mode":"dev","cliLogin":"none"}}}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
        }
    });
    let unsupported = sorrel(temp.path(), &config)
        .args(["login", &url])
        .output()
        .unwrap();
    assert!(!unsupported.status.success());
    assert!(String::from_utf8_lossy(&unsupported.stderr).contains("does not offer CLI login"));
    assert!(!config.join("credentials.json").exists());
}

#[test]
fn concurrent_logins_keep_each_others_credentials() {
    let hub_a = LoginHub::start();
    let hub_b = LoginHub::start();
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");

    // Both logins read the (empty) credentials file before either is approved.
    let login_a = start_login(&hub_a, temp.path(), &config);
    let login_b = start_login(&hub_b, temp.path(), &config);
    hub_a.approve(&login_a.code);
    login_a.finish();
    assert_eq!(stored_hubs(&config), vec![hub_a.url.clone()]);
    hub_b.approve(&login_b.code);
    login_b.finish();

    let mut expected = vec![hub_a.url, hub_b.url];
    expected.sort();
    assert_eq!(
        stored_hubs(&config),
        expected,
        "the second login must not drop the first one's credential"
    );
}

#[test]
fn login_does_not_restore_a_credential_logged_out_while_it_waited() {
    let hub_a = LoginHub::start();
    let hub_b = LoginHub::start();
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    login(&hub_a, temp.path(), &config);

    let login_b = start_login(&hub_b, temp.path(), &config);
    let logout = sorrel(temp.path(), &config)
        .args(["logout", &hub_a.url, "--json"])
        .output()
        .unwrap();
    assert!(logout.status.success());
    assert_eq!(json_of(&logout)["revoked"], true);
    hub_b.approve(&login_b.code);
    login_b.finish();

    assert_eq!(
        stored_hubs(&config),
        vec![hub_b.url],
        "a login must not write back the credential logout removed"
    );
}

#[test]
fn logout_keeps_a_credential_saved_while_it_revoked() {
    // A Hub that holds the revoke request until the test lets it answer.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let hub_a = format!("http://{}", listener.local_addr().unwrap());
    let (received_tx, received) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0_u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        received_tx
            .send(String::from_utf8_lossy(&head).to_lowercase())
            .unwrap();
        release_rx.recv().unwrap();
        let body = br#"{"data":{"revoked":true}}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(body);
    });

    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    seed_credentials(&config, &[(&hub_a, "srl_cli_a")]);
    let logout = Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .args(["logout", &hub_a, "--json"])
        .current_dir(temp.path())
        .env("SORREL_CONFIG_DIR", &config)
        .env_remove("SORREL_HUB_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let head = received
        .recv_timeout(Duration::from_secs(15))
        .expect("revoke request");
    assert!(
        head.starts_with("delete /auth/cli/tokens/current "),
        "{head}"
    );

    // Another login stores a credential while logout waits for the Hub.
    let hub_b = "https://hub-b.example";
    seed_credentials(&config, &[(&hub_a, "srl_cli_a"), (hub_b, "srl_cli_b")]);
    release.send(()).unwrap();
    let output = logout.wait_with_output().unwrap();
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(json_of(&output)["revoked"], true);
    assert_eq!(
        stored_hubs(&config),
        vec![hub_b.to_owned()],
        "logout removes only its own Hub's credential"
    );
}

#[test]
fn logout_does_not_take_a_refusal_for_a_revocation() {
    // As after a change of the sign-in mode, which can be changed back.
    let (hub, _requests) = recording_server();
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    seed_credentials(&config, &[(&hub, "srl_cli_a")]);
    let output = sorrel(temp.path(), &config)
        .args(["logout", &hub, "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(json_of(&output)["removed"], true);
    assert_eq!(json_of(&output)["revoked"], false);
    assert!(stored_hubs(&config).is_empty());
}

#[test]
fn stored_tokens_are_only_sent_inside_their_hub_path() {
    let (server, requests) = recording_server();
    let hub_a = format!("{server}/hub-a");
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    seed_credentials(&config, &[(&hub_a, "srl_cli_hub_a_fixture")]);
    sorrel(&work, &config).arg("init").assert().success();
    std::fs::write(work.join("a.txt"), "one\n").unwrap();
    sorrel(&work, &config)
        .args(["change", "create", "-m", "one"])
        .assert()
        .success();

    // A differently spelled remote for the same Hub sends requests below the
    // canonical Hub path, with the Hub's token.
    let spelled = format!("{}/hub-a//", server.replace("http://", "HTTP://"));
    sorrel(&work, &config)
        .args(["remote", "add", "origin", &spelled, "--repo-id", "repo_x"])
        .assert()
        .success();
    let push = sorrel(&work, &config)
        .args(["push", "origin"])
        .output()
        .unwrap();
    assert!(!push.status.success(), "the recording Hub answers 401");
    let head = requests.try_recv().expect("request to the Hub");
    assert!(head.starts_with("get /hub-a/repo_x/refs "), "{head}");
    assert!(
        head.contains("authorization: bearer srl_cli_hub_a_fixture\r\n"),
        "{head}"
    );

    // Repository ids are logical ids sent as exactly one encoded path segment.
    // `sorrel://` ids and remotes stored already percent-encoded keep working,
    // and ids with path delimiters stay inside the Hub path.
    for (repo_id, segment) in [
        ("sorrel://review/repo", "sorrel%3a%2f%2freview%2frepo"),
        (
            "sorrel%3A%2F%2Freview%2Frepo",
            "sorrel%3a%2f%2freview%2frepo",
        ),
        ("repo%5Fx", "repo_x"),
        ("../hub-b/repo_x", "..%2fhub-b%2frepo_x"),
        (
            "repo_x/../../hub-b/repo_x",
            "repo_x%2f..%2f..%2fhub-b%2frepo_x",
        ),
        ("repo_x%2F..", "repo_x%2f.."),
        ("..\\hub-b", "..%5chub-b"),
        ("repo_x?#", "repo_x%3f%23"),
    ] {
        sorrel(&work, &config)
            .args(["remote", "add", "other", &hub_a, "--repo-id", repo_id])
            .assert()
            .success();
        let push = sorrel(&work, &config)
            .args(["push", "other"])
            .output()
            .unwrap();
        assert!(!push.status.success(), "the recording Hub answers 401");
        let head = requests.try_recv().expect("request to the Hub");
        assert!(
            head.starts_with(&format!("get /hub-a/{segment}/refs ")),
            "{repo_id:?}: {head}"
        );
        assert!(
            head.contains("authorization: bearer srl_cli_hub_a_fixture\r\n"),
            "{head}"
        );
    }

    // Ids that cannot be one path segment are refused before any request.
    for repo_id in ["", ".", "..", "%2e%2E", "repo\u{1}x", "repo%zz"] {
        sorrel(&work, &config)
            .args(["remote", "add", "evil", &hub_a, "--repo-id", repo_id])
            .assert()
            .success();
        let push = sorrel(&work, &config)
            .args(["push", "evil"])
            .output()
            .unwrap();
        assert!(!push.status.success(), "{repo_id:?}");
        let stderr = String::from_utf8_lossy(&push.stderr);
        assert!(stderr.contains("repository id"), "{repo_id:?}: {stderr}");
        assert!(
            requests.try_recv().is_err(),
            "{repo_id:?}: no request may be sent"
        );
    }
}

#[test]
fn push_ref_names_cannot_leave_the_hub_path() {
    let (server, requests) = recording_server();
    let hub_a = format!("{server}/hub-a");
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    seed_credentials(&config, &[(&hub_a, "srl_cli_hub_a_fixture")]);
    sorrel(&work, &config).arg("init").assert().success();
    std::fs::write(work.join("a.txt"), "one\n").unwrap();
    sorrel(&work, &config)
        .args(["change", "create", "-m", "one"])
        .assert()
        .success();
    sorrel(&work, &config)
        .args(["remote", "add", "origin", &hub_a, "--repo-id", "repo_x"])
        .assert()
        .success();

    // Ref names follow the Hub grammar and are sent as one encoded segment;
    // anything else is refused before any request carries the token.
    for name in [
        "..",
        "lane/..",
        "../../hub-b/repo_x",
        "lane\\..\\..",
        ".hidden",
        "lane//main",
        "",
    ] {
        let push = sorrel(&work, &config)
            .args(["push", "origin", "--ref", name])
            .output()
            .unwrap();
        assert!(!push.status.success(), "{name:?}");
        let stderr = String::from_utf8_lossy(&push.stderr);
        assert!(stderr.contains("ref name"), "{name:?}: {stderr}");
        assert!(
            requests.try_recv().is_err(),
            "{name:?}: no request may be sent"
        );
    }
    let client = SyncClient::with_auth(
        &Remote {
            url: hub_a,
            repo_id: "repo_x".to_owned(),
        },
        "{}",
        Some("srl_cli_hub_a_fixture"),
    )
    .unwrap();
    let snapshot = ObjectId::for_bytes(b"snapshot");
    assert!(client.advance_ref("lane/main", &snapshot, false).is_err());
    let head = requests.try_recv().expect("ref advance request");
    assert!(
        head.starts_with("post /hub-a/repo_x/refs/lane%2fmain "),
        "{head}"
    );
    for name in ["lane/../../../hub-b", "lane\\..", "."] {
        assert!(
            client.advance_ref(name, &snapshot, false).is_err(),
            "{name:?}"
        );
        assert!(
            requests.try_recv().is_err(),
            "{name:?}: no request may be sent"
        );
    }
}

/// Sync in a stripped environment (no HOME, XDG_CONFIG_HOME or
/// SORREL_CONFIG_DIR) has no stored login, so it proceeds without a token.
#[cfg(unix)]
#[test]
fn sync_without_a_config_directory_sends_no_stored_token() {
    let (server, requests) = recording_server();
    let temp = TempDir::new().unwrap();
    let config = temp.path().join("config");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    sorrel(&work, &config).arg("init").assert().success();
    std::fs::write(work.join("a.txt"), "one\n").unwrap();
    sorrel(&work, &config)
        .args(["change", "create", "-m", "one"])
        .assert()
        .success();
    sorrel(&work, &config)
        .args(["remote", "add", "origin", &server, "--repo-id", "repo_x"])
        .assert()
        .success();
    let push = AssertCommand::cargo_bin("sorrel")
        .unwrap()
        .current_dir(&work)
        .env_clear()
        .args(["push", "origin"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&push.stderr);
    assert!(!stderr.contains("config directory"), "{stderr}");
    let head = requests.try_recv().expect("request to the Hub");
    assert!(head.starts_with("get /repo_x/refs "), "{head}");
    assert!(!head.contains("authorization:"), "{head}");
}
