//! `sorrel proposal`: what became of submitted work. Reads the Hub and decides
//! nothing itself.

use crate::{hub, repo, CommandOutput};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::io;

#[derive(Debug, Subcommand)]
pub enum ProposalCommand {
    /// List proposals of this repository, newest first.
    List {
        #[command(flatten)]
        remote: RemoteArg,

        /// Only proposals of this lane (name or id).
        #[arg(long)]
        lane: Option<String>,

        /// Include those that are merged or closed.
        #[arg(long)]
        all: bool,
    },
    /// Show a proposal with its review comments, checks and what blocks it.
    Show {
        /// Id from `sorrel proposal list` or `sorrel lane submit`.
        proposal_id: String,

        #[command(flatten)]
        remote: RemoteArg,
    },
}

#[derive(Debug, Args)]
pub struct RemoteArg {
    /// Remote name configured via `sorrel remote add` (Hub base URL).
    #[arg(long, default_value = "origin")]
    remote: String,
}

pub fn execute(command: ProposalCommand) -> io::Result<CommandOutput> {
    match command {
        ProposalCommand::List { remote, lane, all } => list(&remote.remote, lane.as_deref(), all),
        ProposalCommand::Show {
            proposal_id,
            remote,
        } => show(&remote.remote, &proposal_id),
    }
}

fn list(remote: &str, lane: Option<&str>, all: bool) -> io::Result<CommandOutput> {
    let (name, remote) = repo::load_remotes()?.resolve(Some(remote))?;
    let lane = lane.map(repo::resolve_lane).transpose()?;
    let mut proposals = hub::proposals(&remote, lane.as_deref())?;
    if !all {
        proposals.retain(|proposal| !is_over(proposal));
    }
    proposals.sort_by(|one, other| text(other, "createdAt").cmp(text(one, "createdAt")));
    let lines: Vec<_> = proposals
        .iter()
        .map(|proposal| {
            format!(
                "{}  {}  {}",
                shown(proposal, "id"),
                shown(proposal, "status"),
                shown(proposal, "title")
            )
        })
        .collect();
    Ok(CommandOutput {
        human: if lines.is_empty() {
            "(no proposals)".to_owned()
        } else {
            lines.join("\n")
        },
        json: json!({
            "command": "proposal list",
            "mocked": false,
            "remote": name,
            "count": proposals.len(),
            "proposals": proposals,
        }),
    })
}

fn show(remote: &str, id: &str) -> io::Result<CommandOutput> {
    let (name, remote) = repo::load_remotes()?.resolve(Some(remote))?;
    let proposal = hub::proposal(&remote, id)?;
    let integration = hub::proposal_integration(&remote, id)?;
    // Someone who goes on working wants to know whether the review saw it.
    let lane = text(&proposal, "sourceLane");
    let is_here = repo::resolve_lane(lane).is_ok_and(|id| id == lane);
    let head = if is_here {
        repo::load_lane_head(lane)?
    } else {
        None
    };
    let submitted = text(&proposal, "sourceSnapshot");
    let moved = head.as_ref().map(|head| head != submitted);
    Ok(CommandOutput {
        human: describe(&proposal, &integration, moved, &name),
        json: json!({
            "command": "proposal show",
            "mocked": false,
            "remote": name,
            "proposal": proposal,
            "integration": integration,
            "laneMoved": moved,
        }),
    })
}

fn describe(proposal: &Value, integration: &Value, moved: Option<bool>, remote: &str) -> String {
    let mut lines = vec![
        format!("{}  {}", shown(proposal, "id"), shown(proposal, "title")),
        format!("Status: {}", shown(proposal, "status")),
    ];
    let state = shown(integration, "state");
    lines.push(match integration["message"].as_str() {
        Some(message) => format!("Integration: {state} ({})", line(message)),
        None => format!("Integration: {state}"),
    });
    for blocker in list_of(integration, "blockers") {
        let blocker = blocker.as_str().unwrap_or("?").replace('_', " ");
        lines.push(format!("  blocked: {}", line(&blocker)));
    }
    for check in list_of(integration, "requiredChecks") {
        lines.push(format!(
            "  check {}: {}",
            shown(check, "id"),
            shown(check, "outcome")
        ));
    }
    if moved == Some(true) {
        lines.push(format!(
            "The lane is not what was submitted here; to propose what it has now, switch to it and \
             run `sorrel lane submit --remote {}`",
            line(remote)
        ));
    }
    let comments = list_of(proposal, "comments");
    if !comments.is_empty() {
        lines.push("Comments:".to_owned());
    }
    for comment in comments {
        let place = match (comment["path"].as_str(), comment["line"].as_u64()) {
            (Some(path), Some(number)) => format!(" {}:{number}", line(path)),
            (Some(path), None) => format!(" {}", line(path)),
            _ => String::new(),
        };
        lines.push(format!(
            "  [{}]{place} {}: {}",
            shown(comment, "state"),
            shown(comment, "authorRef"),
            shown(comment, "body")
        ));
    }
    lines.join("\n")
}

fn is_over(proposal: &Value) -> bool {
    matches!(text(proposal, "status"), "merged" | "closed")
}

fn list_of<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value[field].as_array().map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn shown(value: &Value, field: &str) -> String {
    line(text(value, field))
}

/// Text of other people on one line of a terminal.
fn line(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(|c| {
            if repo::is_unsafe_display_char(c) {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}
