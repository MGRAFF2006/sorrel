//! `sorrel lane test`: runs a workflow job on the combined work of several lanes,
//! before anybody merges it.

use crate::{
    lane_conflicts::{self, Tip},
    preview::StatusPreview,
    repo,
    stack::Lanes,
    workflow_cmd::{self, WorkflowRunJobArgs},
    CommandOutput,
};
use clap::Args;
use serde_json::{json, Value};
use sorrel_core::{restore_snapshot_to_directory, FileObjectStore};
use std::{env, io};
use tempfile::TempDir;

#[derive(Debug, Args)]
pub struct LaneTestArgs {
    /// Job of `sorrel.workflow.yml` to run, as the combined files have it.
    job_name: String,

    /// Lane to include, by name or id. Repeatable; defaults to every lane with work
    /// that is not in `lane_main`.
    #[arg(long = "lane")]
    lanes: Vec<String>,

    /// Named workflow, if the file has several.
    #[arg(long)]
    workflow: Option<String>,
}

/// The combined files in a directory of their own, or why there are none.
pub enum Combined {
    Files { directory: TempDir, parts: Vec<Tip> },
    Conflict(CommandOutput),
}

/// Merges the lanes one after the other into `lane_main`, without storing anything.
/// Call with the lock of the workspace; `run` does not need it.
pub fn combine(args: &LaneTestArgs) -> io::Result<Combined> {
    let lanes = Lanes::load()?;
    let mut chosen = lanes.open()?;
    if !args.lanes.is_empty() {
        chosen.clear();
        for selector in &args.lanes {
            let tip = lanes.tip(&repo::resolve_lane(selector)?)?;
            if chosen.iter().all(|other: &Tip| other.id != tip.id) {
                chosen.push(tip);
            }
        }
    }
    if chosen.is_empty() {
        return Err(io::Error::other(
            "no lane has work that is not in lane_main; name lanes with --lane",
        ));
    }

    let store =
        FileObjectStore::open_existing(repo::object_store_root()).map_err(io::Error::other)?;
    let preview = StatusPreview::new(&store, &repo::sorrel_dir().join("tmp"))?;
    let mut parts: Vec<Tip> = Vec::new();
    let mut head = None;
    for tip in lanes.main().into_iter().chain(chosen) {
        if parts.iter().any(|part| part.id == tip.id) {
            continue;
        }
        head = Some(match head {
            None => tip.head,
            Some(head) => match lane_conflicts::merge(&preview, &head, &tip.head)? {
                Ok(merged) => merged,
                Err(conflicts) => {
                    preview.close()?;
                    return Ok(Combined::Conflict(conflict_output(
                        &parts, &tip, &conflicts,
                    )));
                }
            },
        });
        parts.push(tip);
    }
    let head = head.expect("at least one lane was chosen");
    // Outside of the workspace, whose files and settings tools would find otherwise.
    let directory = tempfile::Builder::new().prefix("sorrel-test-").tempdir()?;
    restore_snapshot_to_directory(&preview, &head, directory.path()).map_err(io::Error::other)?;
    preview.close()?;
    Ok(Combined::Files { directory, parts })
}

/// Runs the job on the combined files and removes them again.
pub fn run(args: LaneTestArgs, directory: TempDir, parts: &[Tip]) -> io::Result<CommandOutput> {
    let job = WorkflowRunJobArgs {
        job_name: args.job_name,
        file: None,
        workflow: args.workflow,
    };
    // The directory has none of the rules of the workspace, so ask here.
    let mut output = match workflow_cmd::refusal_elsewhere(directory.path(), &job) {
        Some(refusal) => refusal,
        None => {
            let workspace = env::current_dir()?;
            env::set_current_dir(directory.path())?;
            let output = workflow_cmd::workflow_run_output(job);
            env::set_current_dir(workspace)?;
            output
        }
    };
    if let Err(error) = directory.close() {
        eprintln!("note: cannot remove the combined files: {error}");
    }
    output.json["command"] = json!("lane test");
    output.json["combined"] = described(parts);
    output.human = format!("{}\nCombined: {}", output.human, names(parts));
    Ok(output)
}

fn described(parts: &[Tip]) -> Value {
    parts.iter().map(lane_conflicts::describe).collect()
}

fn names(parts: &[Tip]) -> String {
    let names: Vec<_> = parts.iter().map(|part| part.name.as_str()).collect();
    names.join(", ")
}

fn conflict_output(
    parts: &[Tip],
    lane: &Tip,
    conflicts: &[lane_conflicts::Conflict],
) -> CommandOutput {
    let lines: Vec<_> = conflicts.iter().map(ToString::to_string).collect();
    CommandOutput {
        json: json!({
            "command": "lane test",
            "mocked": false,
            "status": "conflict",
            "combined": described(parts),
            "lane": lane_conflicts::describe(lane),
            "conflicts": conflicts.iter().map(lane_conflicts::Conflict::json).collect::<Vec<_>>(),
        }),
        human: format!(
            "Nothing was tested: {} does not merge cleanly with {}\n{}",
            lane.name,
            names(parts),
            lines.join("\n")
        ),
    }
}
