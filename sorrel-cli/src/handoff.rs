//! `sorrel handoff`: what the next person or agent needs to continue a lane,
//! pinned to recorded snapshots so that it can be checked later.

use crate::{preview, repo, run_log, CommandOutput};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sorrel_core::{
    parse_object_id_hex, read_snapshot, snapshot_diff, FileObjectStore, ObjectId, PathChangeKind,
};
use std::{collections::BTreeSet, io};

const HANDOFFS_DIR: &str = "handoffs";
const VERSION: u32 = 1;

#[derive(Debug, Subcommand)]
pub enum HandoffCommand {
    /// Describe the recorded work of the active lane for whoever continues it.
    Create(HandoffCreateArgs),
    /// List handoffs, newest first.
    List,
    /// Show a handoff and whether the lane has moved on since.
    Show {
        /// Id from `sorrel handoff list`.
        handoff_id: String,
    },
}

#[derive(Debug, Args)]
pub struct HandoffCreateArgs {
    /// What is to be done, and what is done already.
    #[arg(long)]
    task: String,

    /// Something that is still open (repeatable).
    #[arg(long = "question")]
    questions: Vec<String>,

    /// Where the work began: a snapshot id. Defaults to where the lane began.
    #[arg(long)]
    since: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Handoff {
    version: u32,
    id: String,
    created_at: String,
    lane: Lane,
    base_snapshot: String,
    head_snapshot: String,
    task: String,
    questions: Vec<String>,
    /// Newest first.
    changes: Vec<Change>,
    paths: Vec<ChangedPath>,
    /// The latest run of each job that tested exactly the files of the head.
    verification: Vec<Verification>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Lane {
    id: String,
    name: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Change {
    snapshot: String,
    message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ChangedPath {
    path: String,
    kind: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verification {
    run: String,
    workflow: Option<String>,
    job: Option<String>,
    /// The workflow file, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    status: String,
    exit_code: Option<i32>,
    finished_at: Option<String>,
}

pub fn execute(command: HandoffCommand) -> io::Result<CommandOutput> {
    match command {
        HandoffCommand::Create(args) => create(args),
        HandoffCommand::List => list(),
        HandoffCommand::Show { handoff_id } => show(&handoff_id),
    }
}

fn create(args: HandoffCreateArgs) -> io::Result<CommandOutput> {
    let Some(head) = repo::load_head()? else {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    };
    if repo::merge_in_progress() {
        return Err(io::Error::other(
            "a merge is in progress; continue or abort it first",
        ));
    }
    // Whoever takes over sees only what is recorded.
    if preview::contents()?.snapshot.is_none() {
        return Err(io::Error::other(
            "the working tree has unrecorded changes, which a handoff cannot include; record them first",
        ));
    }
    let store = open_store()?;
    let head_id = parse(&head.snapshot)?;
    let since = args.since.is_some();
    let base = match args.since {
        Some(since) => since,
        None => lane_base(&head.lane)?.ok_or_else(|| {
            io::Error::other("the lane does not say where it began; name a snapshot with --since")
        })?,
    };
    let base_id = parse(&base)?;
    let (changes, found) = changes_since(&store, base_id, head_id)?;
    // Imported history does not begin at the empty snapshot of the lane, but all
    // of it is work on the lane.
    if since && !found {
        return Err(io::Error::other(format!(
            "the lane does not descend from {}",
            short(&base)
        )));
    }
    let paths = snapshot_diff(&store, &base_id, &head_id)
        .map_err(io::Error::other)?
        .changes
        .into_iter()
        .map(|change| ChangedPath {
            path: change.path.to_string_lossy().into_owned(),
            kind: match change.kind {
                PathChangeKind::Added => "added",
                PathChangeKind::Deleted => "deleted",
                PathChangeKind::Modified => "modified",
            }
            .to_owned(),
        })
        .collect();
    let handoff = Handoff {
        version: VERSION,
        id: repo::generate_repo_id().replace("repo_", "handoff_"),
        created_at: repo::now_rfc3339(),
        lane: Lane {
            name: repo::lane_display_name(&head.lane),
            id: head.lane,
        },
        base_snapshot: base,
        head_snapshot: head.snapshot,
        task: args.task,
        questions: args.questions,
        changes,
        paths,
        verification: verification()?,
    };
    std::fs::create_dir_all(repo::registry_dir(HANDOFFS_DIR))?;
    repo::write_registry_entry(HANDOFFS_DIR, &handoff.id, &serde_json::to_value(&handoff)?)?;
    Ok(CommandOutput {
        human: format!(
            "Created {}\n\n{}",
            handoff.id,
            handoff.text(&handoff.head_snapshot)
        ),
        json: json!({
            "command": "handoff create",
            "mocked": false,
            "status": "created",
            "handoff": handoff,
        }),
    })
}

fn list() -> io::Result<CommandOutput> {
    let handoffs = load_all()?;
    let lines: Vec<_> = handoffs
        .iter()
        .map(|handoff| {
            let title = handoff.task.lines().next().unwrap_or_default();
            format!(
                "{}  {}  {}  {}",
                handoff.id,
                handoff.created_at,
                repo::quote_path_for_terminal(&handoff.lane.name),
                repo::quote_path_for_terminal(title)
            )
        })
        .collect();
    Ok(CommandOutput {
        human: if lines.is_empty() {
            "(no handoffs)".to_owned()
        } else {
            lines.join("\n")
        },
        json: json!({
            "command": "handoff list",
            "mocked": false,
            "count": handoffs.len(),
            "handoffs": handoffs,
        }),
    })
}

fn show(id: &str) -> io::Result<CommandOutput> {
    let handoff = load_all()?
        .into_iter()
        .find(|handoff| handoff.id == id)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("handoff `{id}` not found; see `sorrel handoff list`"),
            )
        })?;
    let now = repo::shown_lane_head(&handoff.lane.id)?.unwrap_or_default();
    Ok(CommandOutput {
        human: handoff.text(&now),
        json: json!({
            "command": "handoff show",
            "mocked": false,
            "laneHead": (!now.is_empty()).then_some(&now),
            "laneMoved": now != handoff.head_snapshot,
            "handoff": handoff,
        }),
    })
}

impl Handoff {
    /// `now` is the current head of the lane, or empty if it is gone.
    fn text(&self, now: &str) -> String {
        let mut text = format!(
            "{}\n\nLane {} from {} to {}",
            printable(&self.task),
            repo::quote_path_for_terminal(&self.lane.name),
            short(&self.base_snapshot),
            short(&self.head_snapshot),
        );
        if now.is_empty() {
            text.push_str("\nThe lane no longer exists.");
        } else if now != self.head_snapshot {
            text.push_str(&format!(
                "\nThe lane has moved on to {} since; what follows is about {}.",
                short(now),
                short(&self.head_snapshot)
            ));
        }
        let mut section = |title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                text.push_str(&format!("\n\n{title}:\n  {}", lines.join("\n  ")));
            }
        };
        let questions = self.questions.iter().map(|one| printable(one)).collect();
        section("Open questions", questions);
        let change = |change: &Change| {
            let message = change.message.as_deref().unwrap_or_default();
            let title = message.lines().next().unwrap_or_default();
            format!("{}  {}", short(&change.snapshot), printable(title))
        };
        section("Changes", self.changes.iter().map(change).collect());
        let path = |path: &ChangedPath| {
            format!(
                "{:8}  {}",
                path.kind,
                repo::quote_path_for_terminal(&path.path)
            )
        };
        section("Paths", self.paths.iter().map(path).collect());
        let run = |run: &Verification| {
            let mut job = run.job.clone().unwrap_or_else(|| "?".to_owned());
            // Workflows can have jobs of the same name.
            let ambiguous = self
                .verification
                .iter()
                .any(|other| other.job == run.job && other.workflow != run.workflow);
            if let Some(workflow) = run.workflow.as_ref().filter(|_| ambiguous) {
                job = format!("{workflow}/{job}");
            }
            let file = run
                .file
                .as_deref()
                .filter(|file| *file != "sorrel.workflow.yml");
            let file = file.map(|file| format!(" ({})", repo::quote_path_for_terminal(file)));
            let file = file.unwrap_or_default();
            format!("{}{file}  {}  {}", printable(&job), run.status, run.run)
        };
        let runs: Vec<_> = self.verification.iter().map(run).collect();
        section(
            "Workflow runs on these files",
            if runs.is_empty() {
                vec!["none".to_owned()]
            } else {
                runs
            },
        );
        text
    }
}

/// Keeps line breaks, but no other control characters.
fn printable(text: &str) -> String {
    text.chars()
        .map(|one| {
            if one.is_control() && one != '\n' {
                '\u{fffd}'
            } else {
                one
            }
        })
        .collect()
}

fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

fn parse(id: &str) -> io::Result<ObjectId> {
    parse_object_id_hex(id)
        .map_err(|error| io::Error::other(format!("`{id}` is no snapshot id: {error}")))
}

fn open_store() -> io::Result<FileObjectStore> {
    FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)
}

fn lane_base(lane: &str) -> io::Result<Option<String>> {
    let lanes = repo::list_registry_entries(repo::LANES_DIR)?;
    let record = lanes.iter().find(|record| record["id"] == lane);
    Ok(record.and_then(|record| record["baseSnapshot"]["id"].as_str().map(str::to_owned)))
}

/// The changes from `head` back to `base`, or to the beginning if `base` is not
/// among them, and which of both.
fn changes_since(
    store: &FileObjectStore,
    base: ObjectId,
    head: ObjectId,
) -> io::Result<(Vec<Change>, bool)> {
    let mut changes = Vec::new();
    let mut seen = BTreeSet::new();
    let mut next = Some(head);
    while let Some(id) = next.filter(|id| *id != base) {
        if !seen.insert(id) {
            break;
        }
        let snapshot = read_snapshot(store, &id).map_err(io::Error::other)?;
        next = snapshot.parents.first().map(|parent| parent.id);
        changes.push(Change {
            snapshot: id.to_hex(),
            message: snapshot.message,
        });
    }
    if next == Some(base) {
        return Ok((changes, true));
    }
    // It may have come in by a merge. The lane's own changes then begin where
    // both had parted.
    if !ancestry(store, head)?.contains(&base) {
        return Ok((changes, false));
    }
    let known: BTreeSet<_> = ancestry(store, base)?
        .into_iter()
        .map(ObjectId::to_hex)
        .collect();
    changes.retain(|change| !known.contains(&change.snapshot));
    Ok((changes, true))
}

/// The snapshot and all that it descends from.
fn ancestry(store: &FileObjectStore, of: ObjectId) -> io::Result<BTreeSet<ObjectId>> {
    let mut found = BTreeSet::new();
    let mut pending = vec![of];
    while let Some(id) = pending.pop() {
        if found.insert(id) {
            let snapshot = read_snapshot(store, &id).map_err(io::Error::other)?;
            pending.extend(snapshot.parents.iter().map(|parent| parent.id));
        }
    }
    Ok(found)
}

fn verification() -> io::Result<Vec<Verification>> {
    let mut jobs = BTreeSet::new();
    let mut found = Vec::new();
    // Newest first.
    for run in run_log::testing_head()? {
        if run.status == "cancelled" {
            continue;
        }
        // Only the same job again replaces an earlier result.
        let job = (
            run.workflow_id.clone(),
            run.job_name.clone(),
            run.workflow_file.clone(),
            run.job_digest,
        );
        if jobs.insert(job) {
            found.push(Verification {
                run: run.id,
                workflow: run.workflow_id,
                job: run.job_name,
                file: run.workflow_file,
                status: run.status,
                exit_code: run.exit_code,
                finished_at: run.finished_at,
            });
        }
    }
    Ok(found)
}

fn load_all() -> io::Result<Vec<Handoff>> {
    let mut handoffs = Vec::new();
    for entry in repo::list_registry_entries(HANDOFFS_DIR)? {
        let handoff: Handoff = serde_json::from_value(entry)
            .map_err(|error| io::Error::other(format!("invalid handoff record: {error}")))?;
        if handoff.version != VERSION {
            return Err(io::Error::other(format!(
                "handoff {} was written by a newer Sorrel",
                printable(&handoff.id)
            )));
        }
        handoffs.push(handoff);
    }
    handoffs.sort_by(|one, other| other.created_at.cmp(&one.created_at));
    Ok(handoffs)
}
