//! Hub collaboration companion client (proposals / lane-submit).
//!
//! Talks to a live `sorrel-hub` over HTTP — no mocks. Sync transport stays in
//! [`crate::sync`]; this module covers the product/metadata collaboration API.

use std::io;

use serde_json::{json, Value};

use crate::repo::Remote;
use crate::sync::{apply_hub_authorization, hub_base_and_token, DEFAULT_ACTING_PRINCIPAL};

/// Result of `POST /collaboration/lane-submit`.
#[derive(Debug, Clone)]
pub struct LaneSubmitResult {
    pub proposal: Value,
    pub reused: bool,
    pub project_id: String,
}

/// Ensure a Hub project exists for this workspace (create if missing).
pub fn ensure_project(hub_base_url: &str, organization_id: &str, name: &str) -> io::Result<String> {
    let (base, token) = hub_base_and_token(hub_base_url)?;
    let agent = ureq::Agent::new();

    // Prefer an existing project with the same name in the org.
    let list_url = format!(
        "{base}/projects?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("organizationId", organization_id)
            .finish()
    );
    let listed: Value = apply_hub_authorization(agent.get(&list_url), token.as_deref())
        .call()
        .map_err(http_error)?
        .into_json()
        .map_err(|error| io::Error::other(error.to_string()))?;
    if let Some(projects) = listed.get("data").and_then(Value::as_array) {
        for project in projects {
            if project.get("name").and_then(Value::as_str) == Some(name) {
                if let Some(id) = project.get("id").and_then(Value::as_str) {
                    return Ok(id.to_owned());
                }
            }
        }
    }

    let request = agent
        .post(&format!("{base}/projects"))
        .set("Content-Type", "application/json");
    let created: Value = apply_hub_authorization(request, token.as_deref())
        .send_json(json!({
            "organizationId": organization_id,
            "name": name,
            "description": "Auto-created by sorrel lane submit",
        }))
        .map_err(http_error)?
        .into_json()
        .map_err(|error| io::Error::other(error.to_string()))?;

    created
        .pointer("/data/id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("hub project create missing data.id"))
}

/// Submit the active lane tip as a Hub proposal via `/collaboration/lane-submit`.
pub fn lane_submit(
    remote: &Remote,
    project_id: &str,
    title: &str,
    source_lane: &str,
    source_snapshot: &str,
    target_lane: &str,
) -> io::Result<LaneSubmitResult> {
    lane_submit_with_target_snapshot(
        remote,
        project_id,
        title,
        source_lane,
        source_snapshot,
        target_lane,
        None,
    )
}

/// Submit a review with an immutable target snapshot for comparison.
pub fn lane_submit_with_target_snapshot(
    remote: &Remote,
    project_id: &str,
    title: &str,
    source_lane: &str,
    source_snapshot: &str,
    target_lane: &str,
    target_snapshot: Option<&str>,
) -> io::Result<LaneSubmitResult> {
    let (base, token) = hub_base_and_token(&remote.url)?;
    let body = json!({
        "projectId": project_id,
        "syncRepoId": remote.repo_id,
        "title": title,
        "sourceLane": source_lane,
        "targetLane": target_lane,
        "sourceSnapshot": source_snapshot,
        "targetSnapshot": target_snapshot,
        "authorPrincipal": serde_json::from_str::<Value>(DEFAULT_ACTING_PRINCIPAL)
            .unwrap_or_else(|_| json!({"type":"user","id":"local"})),
        "open": true,
    });

    let request = ureq::Agent::new()
        .post(&format!("{base}/collaboration/lane-submit"))
        .set("Content-Type", "application/json")
        .set("x-sorrel-acting-principal", DEFAULT_ACTING_PRINCIPAL);
    let response = apply_hub_authorization(request, token.as_deref())
        .send_json(&body)
        .map_err(http_error)?;

    let status = response.status();
    let payload: Value = response
        .into_json()
        .map_err(|error| io::Error::other(error.to_string()))?;

    if status != 200 && status != 201 {
        let message = payload
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("lane-submit failed");
        return Err(io::Error::other(format!("hub lane-submit: {message}")));
    }

    let proposal = payload
        .get("data")
        .cloned()
        .ok_or_else(|| io::Error::other("hub lane-submit missing data"))?;
    let reused = payload
        .get("reused")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(LaneSubmitResult {
        proposal,
        reused,
        project_id: project_id.to_owned(),
    })
}

/// Converts a Hub request failure into an error that keeps the Hub's own
/// explanation: the request URL, status code, and (bounded) response body.
pub(crate) fn http_error(error: ureq::Error) -> io::Error {
    const MAX_BODY_CHARS: usize = 500;
    match error {
        ureq::Error::Status(code, response) => {
            let url = response.get_url().to_owned();
            let body = response.into_string().unwrap_or_default();
            let body = body.trim();
            if body.is_empty() {
                return io::Error::other(format!("{url}: hub HTTP {code}"));
            }
            let mut detail: String = body.chars().take(MAX_BODY_CHARS).collect();
            if detail.len() < body.len() {
                detail.push('…');
            }
            io::Error::other(format!("{url}: hub HTTP {code}: {detail}"))
        }
        other => io::Error::other(other.to_string()),
    }
}
