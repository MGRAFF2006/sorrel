//! `sorrel mcp` as a client sees it: one JSON message per line.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use serde_json::{json, Value};
use tempfile::TempDir;

struct Client {
    server: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u64,
}

fn server(root: &Path) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin("sorrel"));
    command.current_dir(root).arg("mcp");
    command
}

impl Client {
    fn new(root: &Path, options: &[&str]) -> Self {
        Self::start(server(root).args(options))
    }

    fn start(command: &mut Command) -> Self {
        let mut server = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            input: server.stdin.take(),
            output: BufReader::new(server.stdout.take().unwrap()),
            server,
            id: 0,
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.input.as_ref().unwrap(), "{line}").unwrap();
    }

    fn receive(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// Sends a request exactly as given and returns the whole answer.
    fn raw(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        );
        let answer = self.receive();
        assert_eq!(answer["id"], id);
        assert_eq!(answer["jsonrpc"], "2.0");
        answer
    }

    /// A request of the stateless protocol.
    fn request(&mut self, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let answer = self.raw(method, params);
        assert_eq!(answer["result"]["resultType"], "complete", "{answer}");
        answer["result"].clone()
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": tool, "arguments": arguments}))
    }

    fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments);
        assert_eq!(result["isError"], false, "{tool}: {result}");
        result["structuredContent"].clone()
    }

    fn fail(&mut self, tool: &str, arguments: Value, reason: &str) {
        let result = self.call(tool, arguments);
        assert_eq!(result["isError"], true, "{tool}: {result}");
        assert!(result["content"].to_string().contains(reason), "{result}");
    }

    fn end(mut self) {
        drop(self.input.take());
        assert!(self.server.wait().unwrap().success());
    }
}

fn repository() -> TempDir {
    let dir = TempDir::new().unwrap();
    let status = Command::new(assert_cmd::cargo::cargo_bin("sorrel"))
        .current_dir(dir.path())
        .args(["init", "--json"])
        .stdout(Stdio::null())
        .status();
    assert!(status.unwrap().success());
    dir
}

#[test]
fn an_agent_can_work_on_a_lane_and_merge_it() {
    let dir = repository();
    let root = dir.path();
    let mut client = Client::new(root, &[]);
    let about = client.request("server/discover", json!({}));
    assert_eq!(about["supportedVersions"], json!(["2026-07-28"]));

    fs::write(root.join("a.txt"), "one\n").unwrap();
    fs::write(root.join("later.txt"), "later\n").unwrap();
    client.ok(
        "change_create",
        json!({"message": "--json", "paths": ["a.txt"]}),
    );
    let status = client.ok("status", json!({}));
    assert_eq!(status["worktree"]["changes"]["added"], json!(["later.txt"]));
    client.ok("change_create", json!({"message": "rest"}));
    client.ok("checkpoint_create", json!({"name": "start"}));

    client.ok("lane_create", json!({"name": "agent"}));
    client.ok("lane_switch", json!({"lane": "agent"}));
    fs::write(root.join("a.txt"), "two\n").unwrap();
    client.fail("lane_switch", json!({"lane": "lane_main"}), "uncommitted");
    client.ok("change_create", json!({"message": "two"}));
    client.ok("lane_switch", json!({"lane": "lane_main"}));
    fs::write(root.join("a.txt"), "three\n").unwrap();
    client.ok("change_create", json!({"message": "three"}));

    let preview = client.ok("merge", json!({"lane": "agent", "dryRun": true}));
    assert_eq!(preview["outcome"], "conflicts");
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"three\n");
    client.fail("merge", json!({"lane": "agent"}), "a.txt");
    fs::write(root.join("a.txt"), "both\n").unwrap();
    client.ok("merge_continue", json!({}));
    client.ok("undo", json!({}));
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"three\n");
    client.ok("checkpoint_restore", json!({"name": "start"}));
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"one\n");

    // A value is never taken for an option.
    client.fail("merge", json!({"lane": "--abort"}), "--abort");
    client.fail("status", json!({"force": true}), "no argument `force`");
    client.end();
}

#[test]
fn workflows_run_under_the_same_policy_and_keep_their_logs() {
    let dir = repository();
    let root = dir.path();
    fs::write(
        root.join("sorrel.workflow.yml"),
        "jobs:\n  greet:\n    command: echo hello from the job\n",
    )
    .unwrap();
    let mut client = Client::new(root, &[]);
    let ran = client.ok("workflow_run", json!({"job": "greet"}));
    let runs = client.ok("run_list", json!({}));
    assert_eq!(runs["runs"][0]["id"], ran["runId"]);
    let logs = client.ok("run_logs", json!({"run": ran["runId"]}));
    assert_eq!(logs["events"][1]["chunk"], "hello from the job\n");

    client.end();
    // Whoever starts the server sets the policy, not its client.
    let mut client = Client::start(server(root).env("SORREL_WORKFLOW_POLICY", "restrictive"));
    client.fail("workflow_run", json!({"job": "greet"}), "workflow.run");
    client.end();
}

#[test]
fn read_only_offers_and_accepts_no_changes() {
    let dir = repository();
    let mut client = Client::new(dir.path(), &["--read-only"]);
    let listed = client.request("tools/list", json!({}));
    let tools = listed["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "status"));
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    client.ok("status", json!({}));
    let answer = client.raw(
        "tools/call",
        json!({"name": "undo", "arguments": {}, "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }}),
    );
    assert_eq!(answer["error"]["code"], -32602);
    client.end();
}

#[test]
fn older_clients_open_with_initialize() {
    let dir = repository();
    let mut client = Client::new(dir.path(), &[]);
    // Nothing works before.
    let early = client.raw("tools/list", json!({}));
    assert_eq!(early["error"]["code"], -32602);
    for (asked, answered) in [("2025-06-18", "2025-06-18"), ("1999-01-01", "2025-11-25")] {
        let answer = client.raw(
            "initialize",
            json!({"protocolVersion": asked, "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}}),
        );
        assert_eq!(answer["result"]["protocolVersion"], answered);
    }
    client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    assert_eq!(client.raw("ping", json!({}))["result"], json!({}));
    let listed = client.raw("tools/list", json!({}));
    assert!(listed["result"]["tools"].as_array().unwrap().len() > 10);
    let status = client.raw("tools/call", json!({"name": "status"}));
    assert_eq!(status["result"]["isError"], false, "{status}");
    client.end();
}

#[test]
fn mistakes_are_answered_and_do_not_end_the_server() {
    let dir = repository();
    let mut client = Client::new(dir.path(), &[]);
    client.send("not json");
    assert_eq!(client.receive()["error"]["code"], -32700);
    client.send("[]");
    assert_eq!(client.receive()["error"]["code"], -32600);
    client.send("");
    let meta = |version: &str| {
        json!({"_meta": {
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientCapabilities": {},
        }})
    };
    let answer = client.raw("tools/list", meta("2031-01-01"));
    assert_eq!(answer["error"]["code"], -32022);
    assert_eq!(answer["error"]["data"]["supported"], json!(["2026-07-28"]));
    // Not taken for a call without arguments, which would be a real undo.
    let mut call = meta("2026-07-28");
    call["name"] = "undo".into();
    for arguments in [json!(r#"{"dryRun":true}"#), Value::Null] {
        call["arguments"] = arguments;
        let answer = client.raw("tools/call", call.clone());
        assert_eq!(answer["error"]["code"], -32602);
    }
    let answer = client.raw("resources/list", meta("2026-07-28"));
    assert_eq!(answer["error"]["code"], -32601);
    client.ok("status", json!({}));
    client.end();
}
