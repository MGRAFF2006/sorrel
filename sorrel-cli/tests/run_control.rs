//! Following and cancelling runs while they go on.
#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use tempfile::TempDir;

fn sorrel(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sorrel"));
    command
        .current_dir(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn ok(root: &Path, args: &[&str]) -> Value {
    let args = [args, &["--json"]].concat();
    let output = sorrel(root, &args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "no {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A workspace where `command` runs as job `test`, and the id of the run once
/// the job has created the file `started`.
fn start(command: &str) -> (TempDir, Child, String) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    let job = serde_json::to_string(&format!("touch started; {command}")).unwrap();
    let workflow = format!("jobs:\n  test:\n    command: {job}\n");
    fs::write(root.join("sorrel.workflow.yml"), workflow).unwrap();
    fs::write(root.join(".sorrelignore"), "started\npid\ngo\n").unwrap();
    ok(root, &["change", "create", "-m", "base"]);
    let run = sorrel(root, &["workflow", "run", "test", "--json"]);
    let run = { run }.spawn().unwrap();
    wait_for("start", || root.join("started").exists().then_some(()));
    let runs = ok(root, &["run", "list"]);
    assert_eq!(runs["runs"][0]["status"], "running");
    let id = runs["runs"][0]["id"].as_str().unwrap().to_owned();
    (dir, run, id)
}

fn result(run: Child) -> (Output, Value) {
    let output = run.wait_with_output().unwrap();
    let json = serde_json::from_slice(&output.stdout).unwrap();
    (output, json)
}

fn is_alive(pid: &str) -> bool {
    let status = Command::new("sh")
        .args(["-c", &format!("kill -0 {pid}")])
        .stderr(Stdio::null())
        .status();
    status.unwrap().success()
}

#[test]
fn output_can_be_followed_while_a_job_runs() {
    let (dir, run, id) = start("echo one; while [ ! -f go ]; do sleep 0.05; done; echo two >&2");
    let root = dir.path();
    let mut follow = sorrel(root, &["run", "logs", "--follow", "--json"])
        .spawn()
        .unwrap();
    let mut events = BufReader::new(follow.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap());
    assert_eq!(events.next().unwrap()["type"], "started");
    assert_eq!(events.next().unwrap()["chunk"], "one\n");
    // Neither keeps others from working.
    ok(root, &["status"]);
    let so_far = ok(root, &["run", "logs", &id]);
    assert_eq!(so_far["status"], "running");
    assert_eq!(so_far["events"].as_array().unwrap().len(), 2);

    fs::write(root.join("go"), "").unwrap();
    let two = events.next().unwrap();
    assert_eq!(
        (&two["stream"], &two["chunk"]),
        (&"stderr".into(), &"two\n".into())
    );
    assert_eq!(events.next().unwrap()["status"], "completed");
    assert!(events.next().is_none());
    assert!(follow.wait().unwrap().success());
    let (_, json) = result(run);
    assert_eq!(json["job"]["stdout"], "one\n");
    assert_eq!(
        ok(root, &["run", "show", &id])["run"]["status"],
        "completed"
    );
}

#[test]
fn a_run_can_be_cancelled_with_all_its_processes() {
    let (dir, run, id) = start("sleep 300 & echo $! > pid; wait");
    let root = dir.path();
    let pid = wait_for("pid", || {
        fs::read_to_string(root.join("pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    assert!(is_alive(pid.trim()));
    assert_eq!(ok(root, &["run", "cancel", &id])["status"], "cancelled");
    let (output, json) = result(run);
    assert_eq!(output.status.code(), Some(130));
    assert_eq!(json["status"], "cancelled");
    wait_for("end of the process", || {
        (!is_alive(pid.trim())).then_some(())
    });
    let shown = ok(root, &["run", "list"]);
    assert_eq!(shown["runs"][0].get("tested"), None);
    // It is no result of the files, and there is nothing left to cancel.
    let handoff = ok(root, &["handoff", "create", "--task", "x"]);
    assert_eq!(handoff["handoff"]["verification"], Value::Array(vec![]));
    let again = sorrel(root, &["run", "cancel", &id]).output().unwrap();
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("it is cancelled"));
}

#[test]
fn an_interrupt_ends_the_job_and_its_record() {
    let (dir, run, id) = start("exec sleep 300");
    let status = Command::new("sh")
        .args(["-c", &format!("kill -s INT {}", run.id())])
        .status();
    assert!(status.unwrap().success());
    let (_, json) = result(run);
    assert_eq!(json["status"], "cancelled");
    let shown = ok(dir.path(), &["run", "show", &id]);
    assert_eq!(shown["run"]["status"], "cancelled");
}

#[test]
fn a_run_whose_process_is_gone_is_not_shown_as_running() {
    let (dir, mut run, id) = start("while [ ! -f go ]; do sleep 0.05; done");
    let root = dir.path();
    run.kill().unwrap();
    run.wait().unwrap();
    assert_eq!(
        ok(root, &["run", "show", &id])["run"]["status"],
        "interrupted"
    );
    let follow = sorrel(root, &["run", "logs", &id, "--follow"])
        .output()
        .unwrap();
    assert!(!follow.status.success());
    assert!(String::from_utf8_lossy(&follow.stderr).contains("without a result"));
    fs::write(root.join("go"), "").unwrap();
}

/// Some of what a job started may outlive the job itself.
#[test]
fn what_ignores_the_request_is_killed() {
    let (dir, run, id) = start(
        "sh -c 'trap \"\" TERM; echo $$ > pid; while :; do sleep 0.1; done' > out 2>&1 & wait",
    );
    let root = dir.path();
    let pid = wait_for("pid", || {
        fs::read_to_string(root.join("pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    assert_eq!(ok(root, &["run", "cancel", &id])["status"], "cancelled");
    result(run);
    wait_for("end of the process", || {
        (!is_alive(pid.trim())).then_some(())
    });
}

#[test]
fn a_job_that_ends_well_when_interrupted_is_cancelled() {
    let (_dir, run, _) = start("trap 'exit 0' INT TERM; while :; do sleep 0.05; done");
    let signal = format!("kill -s INT {}", run.id());
    let status = Command::new("sh").args(["-c", &signal]).status();
    assert!(status.unwrap().success());
    let (output, json) = result(run);
    assert_eq!(json["status"], "cancelled");
    assert_eq!(output.status.code(), Some(130));
}

/// The job ends by itself, but not what it left behind.
#[test]
fn what_a_finished_job_left_behind_is_stopped_too() {
    let (dir, run, id) = start(
        "sh -c 'echo $$ > pid; while :; do sleep 0.1; done' > out 2>&1 & \
         while ! ls .sorrel/runs/*/cancel* > found 2>/dev/null; do :; done",
    );
    let root = dir.path();
    let pid = wait_for("pid", || {
        fs::read_to_string(root.join("pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    assert_eq!(ok(root, &["run", "cancel", &id])["status"], "cancelled");
    result(run);
    wait_for("end of the process", || {
        (!is_alive(pid.trim())).then_some(())
    });
}

#[test]
fn what_an_earlier_job_left_behind_is_stopped_too() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init"]);
    let setup = "sh -c 'echo $$ > pid; while :; do sleep 0.1; done' > out 2>&1 &";
    let workflow = format!(
        "jobs:\n  setup:\n    command: {}\n  test:\n    needs: [setup]\n    command: touch started; sleep 60\n",
        serde_json::to_string(setup).unwrap()
    );
    fs::write(root.join("sorrel.workflow.yml"), workflow).unwrap();
    let run = sorrel(root, &["workflow", "run", "test", "--json"])
        .spawn()
        .unwrap();
    wait_for("start", || root.join("started").exists().then_some(()));
    let pid = wait_for("pid", || {
        fs::read_to_string(root.join("pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    assert!(is_alive(pid.trim()));
    let runs = ok(root, &["run", "list"]);
    let id = runs["runs"][0]["id"].as_str().unwrap();
    assert_eq!(ok(root, &["run", "cancel", id])["status"], "cancelled");
    result(run);
    wait_for("end of the process", || {
        (!is_alive(pid.trim())).then_some(())
    });
}

#[test]
fn a_second_interrupt_kills_the_job() {
    let (dir, run, _) = start("echo $$ > pid; trap '' INT TERM; while :; do sleep 0.05; done");
    let pid = wait_for("pid", || {
        fs::read_to_string(dir.path().join("pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    let began = Instant::now();
    for signal in ["INT", "HUP"] {
        let signal = format!("kill -s {signal} {}", run.id());
        let status = Command::new("sh").args(["-c", &signal]).status();
        assert!(status.unwrap().success());
    }
    let (output, json) = result(run);
    assert!(began.elapsed() < Duration::from_secs(4));
    assert_eq!(json["status"], "cancelled");
    assert_eq!(output.status.code(), Some(130));
    assert!(!is_alive(pid.trim()));
}

/// `setsid` is not everywhere, but Python is where these tests run.
#[test]
fn an_interrupted_run_is_written_down_though_something_escaped() {
    let escape = "import os, time\nif os.fork() == 0:\n os.setsid()\n open('pid', 'w').write(f'{os.getpid()}\\n')\n time.sleep(60)\ntime.sleep(60)";
    let command = format!("python3 -c {}", shell_quoted(escape));
    let (dir, run, id) = start(&command);
    let pid = wait_for("pid", || {
        fs::read_to_string(dir.path().join("pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    for _ in 0..2 {
        let signal = format!("kill -s INT {}", run.id());
        let status = Command::new("sh").args(["-c", &signal]).status();
        assert!(status.unwrap().success());
        thread::sleep(Duration::from_millis(300));
    }
    let (_, json) = result(run);
    let _ = Command::new("kill").arg(pid.trim()).status();
    assert_eq!(json["status"], "cancelled");
    let shown = ok(dir.path(), &["run", "show", &id]);
    assert_eq!(shown["run"]["status"], "cancelled");
}

fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[test]
fn a_hangup_cancels_except_under_nohup() {
    for (wrapper, status) in [("", "cancelled"), ("trap '' HUP; ", "completed")] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let workflow = "jobs:\n  test:\n    command: touch started; sleep 2\n";
        fs::write(root.join("sorrel.workflow.yml"), workflow).unwrap();
        let command = format!(
            "{wrapper}exec '{}' workflow run test --json",
            env!("CARGO_BIN_EXE_sorrel")
        );
        let run = Command::new("sh")
            .args(["-c", &command])
            .current_dir(root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait_for("start", || root.join("started").exists().then_some(()));
        let signal = format!("kill -s HUP {}", run.id());
        assert!(Command::new("sh")
            .args(["-c", &signal])
            .status()
            .unwrap()
            .success());
        assert_eq!(result(run).1["status"], status);
    }
}
