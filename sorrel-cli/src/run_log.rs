//! Local structured execution logs under `.sorrel/runs/<id>/`.
//!
//! Media type: `application/vnd.sorrel.runner.log+jsonl;version=1`

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sorrel_runners::{Observer, OutputStream};

use crate::preview::{self, Contents};
use crate::repo;
use crate::CommandOutput;

pub const LOG_MEDIA_TYPE: &str = "application/vnd.sorrel.runner.log+jsonl;version=1";
pub const RUNS_DIR: &str = "runs";
/// Status until the run is finished.
pub const RUNNING: &str = "running";

const MANIFEST_FILE: &str = "manifest.json";
const LOG_FILE: &str = "log.jsonl";
const LOCK_FILE: &str = "lock";
/// Whoever creates it asks for the end of the run.
const CANCEL_FILE: &str = "cancel";
/// How long `run cancel` waits. The job may clean up for a while.
const CANCEL_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, Subcommand)]
pub enum RunCommand {
    /// List recent local runs.
    List,
    /// Show run metadata and step summary.
    Show { run_id: String },
    /// Print the log of a run, also of one that is not finished.
    Logs {
        /// The latest run if omitted.
        run_id: Option<String>,
        /// Print what is new until the run is finished. With `--json`, one event
        /// per line.
        #[arg(long)]
        follow: bool,
    },
    /// Stop a running job and what it started.
    Cancel { run_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunManifest {
    pub schema_version: u32,
    pub id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub backend: String,
    pub principal: String,
    pub workflow_id: Option<String>,
    pub job_name: Option<String>,
    /// The workflow file as it was given, and a digest of what the job does, to
    /// tell jobs of the same name apart. Missing in runs of older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_digest: Option<String>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub injected_secrets: Vec<String>,
    /// Missing in runs of older versions, and if the files could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested: Option<Tested>,
}

/// The files a run worked on.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tested {
    /// Root tree of the working files when the run began.
    pub tree: String,
    /// The snapshot that records exactly these files, if it was HEAD and they
    /// were the same at the end.
    pub snapshot: Option<String>,
    /// Whether files that a snapshot includes were different at the end. The
    /// result then belongs to no single state. Files that were changed and put
    /// back in between are not noticed.
    pub changed_during_run: bool,
    /// Whether a snapshot could include everything the job could see, except
    /// ignored files.
    pub complete: bool,
}

impl Tested {
    #[must_use]
    pub fn new(before: &Contents, after: &Contents) -> Self {
        let changed_during_run = before.tree != after.tree;
        let complete = before.complete && after.complete;
        let snapshot = before.snapshot.filter(|_| complete && !changed_during_run);
        Self {
            tree: before.tree.to_hex(),
            snapshot: snapshot.map(|id| id.to_hex()),
            changed_during_run,
            complete,
        }
    }

    /// Whether the run was about the files of `tree` and nothing else.
    fn is_of(&self, tree: &str) -> bool {
        self.complete && !self.changed_during_run && self.tree == tree
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LogEvent {
    #[serde(rename = "started")]
    Started {
        ts: String,
        run_id: String,
        backend: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        workflow_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        job_name: Option<String>,
    },
    #[serde(rename = "stream")]
    Stream {
        ts: String,
        stream: String,
        chunk: String,
    },
    #[serde(rename = "finished")]
    Finished {
        ts: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
}

pub fn execute(command: RunCommand) -> io::Result<CommandOutput> {
    match command {
        RunCommand::List => list_output(),
        RunCommand::Show { run_id } => show_output(&run_id),
        RunCommand::Logs { follow: true, .. } => {
            unreachable!("following prints events as they come")
        }
        RunCommand::Logs { run_id, .. } => logs_output(run_id.as_deref()),
        RunCommand::Cancel { run_id } => cancel_output(&run_id),
    }
}

pub fn runs_dir() -> PathBuf {
    repo::sorrel_dir().join(RUNS_DIR)
}

pub fn run_dir(run_id: &str) -> PathBuf {
    runs_dir().join(sanitize(run_id))
}

fn sanitize(id: &str) -> String {
    id.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Writes a run down while it goes on, and stops it when somebody asks for that.
pub struct Recorder<'a> {
    manifest: RunManifest,
    /// None without a workspace, or if the run could not be recorded.
    run: Option<Recording>,
    /// What went wrong first. The job goes on; its result says so in the end.
    error: Option<io::Error>,
    redact: &'a dyn Fn(&str) -> String,
    /// How many signals have asked for the end.
    signals: Arc<AtomicUsize>,
    stopped: bool,
}

struct Recording {
    dir: PathBuf,
    /// Locked until the run is finished, however that happens.
    _lock: File,
}

impl<'a> Recorder<'a> {
    /// `redact` removes what the runner does not know as secret.
    pub fn begin(manifest: RunManifest, redact: &'a dyn Fn(&str) -> String) -> Self {
        let signals = Arc::new(AtomicUsize::new(0));
        let mut error = count_signals(&signals).err();
        let mut run = None;
        if repo::is_initialized() {
            match begin_run(&manifest) {
                Ok(recording) => run = Some(recording),
                Err(failed) => error = Some(failed),
            }
        }
        Self {
            manifest,
            run,
            error,
            redact,
            signals,
            stopped: false,
        }
    }

    /// Whether the job was stopped on request.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Completes the record. Returns the id of the run if it has one.
    pub fn finish(self, update: impl FnOnce(&mut RunManifest)) -> io::Result<Option<String>> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let Some(run) = self.run else {
            return Ok(None);
        };
        let mut manifest = self.manifest;
        update(&mut manifest);
        let id = manifest.id.clone();
        finish_run(&run.dir, manifest)?;
        Ok(Some(id))
    }

    /// Forgets a run whose job could not be started.
    pub fn discard(self) {
        if let Some(Recording { dir, _lock }) = self.run {
            drop(_lock);
            let _ = fs::remove_dir_all(dir);
        }
    }
}

impl Observer for Recorder<'_> {
    fn output(&mut self, stream: OutputStream, text: &str) {
        let (Some(run), None) = (&self.run, &self.error) else {
            return;
        };
        let stream = match stream {
            OutputStream::Stdout => "stdout",
            OutputStream::Stderr => "stderr",
        };
        self.error = append_stream(&run.dir, stream, &(self.redact)(text)).err();
    }

    fn is_cancelled(&mut self) -> bool {
        let asked = |run: &Recording| run.dir.join(CANCEL_FILE).exists();
        self.stopped = self.stopped
            || self.signals.load(Ordering::Relaxed) > 0
            || self.run.as_ref().is_some_and(asked);
        self.stopped
    }

    fn is_impatient(&mut self) -> bool {
        self.signals.load(Ordering::Relaxed) > 1
    }
}

/// Counts requests to end, which the job does not get: it is in a process group
/// of its own. After the second one this process ends soon in any case.
#[cfg(unix)]
fn count_signals(count: &Arc<AtomicUsize>) -> io::Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    let mut wanted = vec![SIGINT, SIGQUIT, SIGTERM];
    if !hangup_is_ignored() {
        wanted.push(SIGHUP);
    }
    let mut signals = signal_hook::iterator::Signals::new(wanted)?;
    let count = Arc::clone(count);
    thread::spawn(move || {
        for _ in signals.forever() {
            if count.fetch_add(1, Ordering::Relaxed) > 0 {
                // Time for killing the job.
                thread::sleep(Duration::from_secs(2));
                std::process::exit(130);
            }
        }
    });
    Ok(())
}

#[cfg(not(unix))]
fn count_signals(_: &Arc<AtomicUsize>) -> io::Result<()> {
    Ok(())
}

/// Whether this runs under `nohup`, whose purpose a handler would defeat.
#[cfg(unix)]
fn hangup_is_ignored() -> bool {
    use std::io::IsTerminal;
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let ignored = status.lines().find_map(|line| line.strip_prefix("SigIgn:"));
    match ignored.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok()) {
        Some(mask) => mask & 1 != 0,
        // Other systems do not tell, but it redirects both.
        None => !io::stdout().is_terminal() && !io::stderr().is_terminal(),
    }
}

/// Whether the process that records the run is still there.
fn is_running(dir: &Path) -> io::Result<bool> {
    let lock = match File::open(dir.join(LOCK_FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        lock => lock?,
    };
    match lock.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// The manifest, with the status `interrupted` if the run ended without a result.
fn load_run(dir: &Path) -> io::Result<Value> {
    let read = || -> io::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(dir.join(MANIFEST_FILE))?)?)
    };
    let mut run = read()?;
    if run["status"] == RUNNING && !is_running(dir)? {
        // It may have been finished in between.
        run = read()?;
        if run["status"] == RUNNING {
            run["status"] = "interrupted".into();
        }
    }
    Ok(run)
}

/// The directory of a run, or of the latest.
fn find_run(run_id: Option<&str>) -> io::Result<PathBuf> {
    let not_found = |message: String| io::Error::new(io::ErrorKind::NotFound, message);
    let Some(run_id) = run_id else {
        let mut latest = None;
        if runs_dir().is_dir() {
            for entry in fs::read_dir(runs_dir())? {
                let dir = entry?.path();
                if dir.join(MANIFEST_FILE).is_file() {
                    // Ids are the time in nanoseconds.
                    latest = latest.max(Some(dir));
                }
            }
        }
        return latest.ok_or_else(|| not_found("there are no local runs".to_owned()));
    };
    let dir = run_dir(run_id);
    if dir.join(MANIFEST_FILE).is_file() {
        Ok(dir)
    } else {
        Err(not_found(format!("run `{run_id}` not found")))
    }
}

/// Create a new run directory and write the started event.
fn begin_run(manifest: &RunManifest) -> io::Result<Recording> {
    let dir = run_dir(&manifest.id);
    fs::create_dir_all(&dir)?;
    let lock = File::create(dir.join(LOCK_FILE))?;
    lock.lock()?;
    append_event(
        &dir,
        &LogEvent::Started {
            ts: manifest.started_at.clone(),
            run_id: manifest.id.clone(),
            backend: manifest.backend.clone(),
            workflow_id: manifest.workflow_id.clone(),
            job_name: manifest.job_name.clone(),
        },
    )?;
    // Last, because it makes the run visible to others.
    repo::write_json_atomic(&dir.join(MANIFEST_FILE), &serde_json::to_value(manifest)?)?;
    Ok(Recording { dir, _lock: lock })
}

fn append_stream(dir: &Path, stream: &str, chunk: &str) -> io::Result<()> {
    append_event(
        dir,
        &LogEvent::Stream {
            ts: now_rfc3339(),
            stream: stream.to_owned(),
            chunk: chunk.to_owned(),
        },
    )
}

fn finish_run(dir: &Path, mut manifest: RunManifest) -> io::Result<()> {
    let finished_at = now_rfc3339();
    manifest.finished_at = Some(finished_at.clone());
    // First, because whoever follows the log stops at the event.
    repo::write_json_atomic(&dir.join(MANIFEST_FILE), &serde_json::to_value(&manifest)?)?;
    append_event(
        dir,
        &LogEvent::Finished {
            ts: finished_at,
            status: manifest.status.clone(),
            exit_code: manifest.exit_code,
        },
    )
}

fn append_event(dir: &Path, event: &LogEvent) -> io::Result<()> {
    let path = dir.join(LOG_FILE);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    file.write_all(&line)
}

#[must_use]
pub fn new_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("run_{nanos}")
}

#[must_use]
pub fn now_rfc3339() -> String {
    repo::now_rfc3339()
}

/// Runs whose files were exactly those HEAD records, newest first.
pub fn testing_head() -> io::Result<Vec<RunManifest>> {
    let Some(tree) = preview::head_tree()?.map(|id| id.to_hex()) else {
        return Ok(Vec::new());
    };
    let mut runs = Vec::new();
    let entries = match fs::read_dir(runs_dir()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(runs),
        entries => entries?,
    };
    for entry in entries {
        // A run that is being written, or was not finished, proves nothing.
        let Ok(bytes) = fs::read(entry?.path().join(MANIFEST_FILE)) else {
            continue;
        };
        let Ok(run) = serde_json::from_slice::<RunManifest>(&bytes) else {
            continue;
        };
        let tested = run.tested.as_ref();
        if run.finished_at.is_some() && tested.is_some_and(|tested| tested.is_of(&tree)) {
            runs.push(run);
        }
    }
    // Ids are the time in nanoseconds.
    runs.sort_by(|one, other| other.id.cmp(&one.id));
    Ok(runs)
}

fn list_output() -> io::Result<CommandOutput> {
    let dir = runs_dir();
    let mut runs = Vec::new();
    // Without it the list is still useful.
    let head_tree = preview::head_tree().ok().flatten().map(|id| id.to_hex());
    if dir.is_dir() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if let Ok(mut value) = load_run(&entry.path()) {
                if let Ok(tested) = Tested::deserialize(&value["tested"]) {
                    let is_head = head_tree.as_deref().is_some_and(|tree| tested.is_of(tree));
                    value["testedHead"] = is_head.into();
                }
                runs.push(value);
            }
        }
    }
    runs.sort_by(|left, right| {
        right["startedAt"]
            .as_str()
            .unwrap_or_default()
            .cmp(left["startedAt"].as_str().unwrap_or_default())
    });
    Ok(CommandOutput {
        json: json!({
            "command": "run list",
            "mocked": false,
            "mediaType": LOG_MEDIA_TYPE,
            "count": runs.len(),
            "runs": runs
        }),
        human: if runs.is_empty() {
            "No local runs under .sorrel/runs/".to_owned()
        } else {
            runs.iter()
                .filter_map(|run| {
                    let head = if run["testedHead"] == true {
                        "  HEAD"
                    } else {
                        ""
                    };
                    Some(format!(
                        "{}  {}  {}{head}",
                        run.get("id")?.as_str()?,
                        run.get("status")?.as_str().unwrap_or("?"),
                        run.get("backend")?.as_str().unwrap_or("?")
                    ))
                })
                .collect::<Vec<_>>()
                .join("\n")
        },
    })
}

fn show_output(run_id: &str) -> io::Result<CommandOutput> {
    let manifest = load_run(&find_run(Some(run_id))?)?;
    Ok(CommandOutput {
        json: json!({
            "command": "run show",
            "mocked": false,
            "mediaType": LOG_MEDIA_TYPE,
            "run": manifest
        }),
        human: serde_json::to_string_pretty(&manifest).unwrap_or_default(),
    })
}

/// Shows the events of a run as they come, until it is finished.
pub fn follow(
    run_id: Option<&str>,
    show: &mut dyn FnMut(&Value) -> io::Result<()>,
) -> io::Result<()> {
    let dir = find_run(run_id)?;
    let mut log = BufReader::new(File::open(dir.join(LOG_FILE))?);
    let mut line = Vec::new();
    loop {
        // Asked first, so that nothing written before the end is missed.
        let running = is_running(&dir)?;
        while log.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            let event: Value = serde_json::from_slice(&line)?;
            line.clear();
            show(&event)?;
            if event["type"] == "finished" {
                return Ok(());
            }
        }
        if !running {
            return Err(io::Error::other(
                "the run ended without a result; the process that ran it is gone",
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn cancel_output(run_id: &str) -> io::Result<CommandOutput> {
    let dir = find_run(Some(run_id))?;
    if !is_running(&dir)? {
        let status = load_run(&dir)?["status"].clone();
        return Err(io::Error::other(format!(
            "run `{run_id}` is not running; it is {}",
            status.as_str().unwrap_or("finished")
        )));
    }
    fs::write(dir.join(CANCEL_FILE), "")?;
    let deadline = Instant::now() + CANCEL_DEADLINE;
    while is_running(&dir)? && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    let status = match load_run(&dir)?["status"].as_str() {
        Some(RUNNING) => "cancelling".to_owned(),
        status => status.unwrap_or_default().to_owned(),
    };
    Ok(CommandOutput {
        human: match status.as_str() {
            "cancelled" => format!("Cancelled {run_id}"),
            "cancelling" => format!("Asked {run_id} to stop; it is not finished yet"),
            other => format!("{run_id} ended before that: {other}"),
        },
        json: json!({
            "command": "run cancel",
            "mocked": false,
            "status": status,
            "runId": run_id,
        }),
    })
}

fn logs_output(run_id: Option<&str>) -> io::Result<CommandOutput> {
    let dir = find_run(run_id)?;
    let run = load_run(&dir)?;
    let path = dir.join(LOG_FILE);
    let file = File::open(&path)?;
    let reader = BufReader::new(file);
    let mut lines = Vec::new();
    let mut human = String::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&line) {
            lines.push(value.clone());
            human.push_str(&format_log_line(&value));
            human.push('\n');
        } else {
            lines.push(json!({ "raw": line }));
        }
    }
    Ok(CommandOutput {
        json: json!({
            "command": "run logs",
            "mocked": false,
            "mediaType": LOG_MEDIA_TYPE,
            "runId": run["id"],
            "status": run["status"],
            "follow": false,
            "events": lines
        }),
        human: human.trim_end().to_owned(),
    })
}

/// One event for people.
pub fn format_log_line(value: &Value) -> String {
    match value.get("type").and_then(Value::as_str) {
        Some("started") => format!(
            "started backend={} job={}",
            value.get("backend").and_then(Value::as_str).unwrap_or("?"),
            value.get("job_name").and_then(Value::as_str).unwrap_or("-")
        ),
        Some("stream") => format!(
            "[{}] {}",
            value.get("stream").and_then(Value::as_str).unwrap_or("out"),
            value
                .get("chunk")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_end_matches('\n')
        ),
        Some("finished") => format!(
            "finished status={} exit={}",
            value.get("status").and_then(Value::as_str).unwrap_or("?"),
            value.get("exit_code").unwrap_or(&Value::Null)
        ),
        _ => value.to_string(),
    }
}
