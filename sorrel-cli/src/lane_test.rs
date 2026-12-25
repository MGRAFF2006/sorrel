//! `sorrel lane test`: runs a workflow job on the combined work of several lanes,
//! before anybody merges it.

use crate::{
    lane_conflicts::{self, stop_if_asked, Tip},
    preview::StatusPreview,
    repo,
    signals::Signals,
    stack::Lanes,
    workflow_cmd::{self, WorkflowRunJobArgs},
    CommandOutput,
};
use clap::Args;
use serde_json::{json, Value};
use sorrel_core::{
    restore_snapshot_to_directory, validate_copied_snapshot_secrets, FileObjectStore,
};
#[cfg(unix)]
use std::path::Path;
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
    Files {
        directory: TempDir,
        parts: Vec<Tip>,
        /// Held until the directory is gone.
        signals: Signals,
    },
    Conflict(CommandOutput),
}

/// Merges the lanes one after the other into `lane_main`, without storing anything.
/// Call with the lock of the workspace; `run` does not need it.
pub fn combine(args: &LaneTestArgs) -> io::Result<Combined> {
    let signals = Signals::expect()?;
    let temporary = env::temp_dir().canonicalize()?;
    if let Some(workspace) = repo::workspace_above(&temporary.join("sorrel-test"))? {
        return Err(io::Error::other(format!(
            "the directory for temporary files is inside the workspace {}, which would record them; set TMPDIR to another one",
            repo::display_path(&workspace)
        )));
    }
    let lanes = Lanes::load()?;
    let mut chosen = Vec::new();
    if args.lanes.is_empty() {
        lanes.require_heads()?;
        chosen = lanes.open()?;
    } else {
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
    for tip in std::iter::once(lanes.tip(repo::DEFAULT_LANE_ID)?).chain(chosen) {
        stop_if_asked(&signals)?;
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
    let head = head.expect("lane_main is always there");
    // A file may have been recorded before it was protected.
    let secrets = repo::registry_dir(repo::SECRETS_DIR);
    validate_copied_snapshot_secrets(&preview, ".", &head, &secrets).map_err(io::Error::other)?;
    // Outside of the workspace, whose files and settings tools would find otherwise.
    let mut builder = tempfile::Builder::new();
    builder.prefix("sorrel-test-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Other users can look into the directory for temporary files.
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(temporary)?;
    restore_snapshot_to_directory(&preview, &head, directory.path()).map_err(io::Error::other)?;
    preview.close()?;
    stop_if_asked(&signals)?;
    Ok(Combined::Files {
        directory,
        parts,
        signals,
    })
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
    let left = directory.path().to_owned();
    #[cfg(unix)]
    let _ = make_removable(&left);
    let removed = directory.close();
    output.json["command"] = json!("lane test");
    output.json["combined"] = described(parts);
    output.human = format!("{}\nCombined: {}", output.human, names(parts));
    if let Err(error) = removed {
        output.json["leftDirectory"] = json!(left.to_string_lossy());
        output.human += &format!(
            "\nCannot remove the combined files in {}: {error}",
            repo::display_path(&left)
        );
    }
    Ok(output)
}

/// Jobs can leave directories that nobody may write, such as caches of modules.
#[cfg(unix)]
fn make_removable(directory: &Path) -> io::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        // Not true for links, whose targets must stay as they are.
        if entry.file_type()?.is_dir() {
            make_removable(&entry.path())?;
        }
    }
    Ok(())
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
