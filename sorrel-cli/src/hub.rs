//! Hub collaboration companion client (proposals / lane-submit).
//!
//! Talks to a live `sorrel-hub` over HTTP — no mocks. Sync transport stays in
//! [`crate::sync`]; this module covers the product/metadata collaboration API.

use std::io::{self, Read};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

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
pub fn ensure_project(remote: &Remote, organization_id: &str, name: &str) -> io::Result<String> {
    let (base, token) = hub_base_and_token(&remote.url)?;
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
        .map_err(|error| http_error(error, &list_url, token.as_deref()))?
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

    let create_url = format!("{base}/projects");
    let request = agent
        .post(&create_url)
        .set("Content-Type", "application/json");
    let created: Value = apply_hub_authorization(request, token.as_deref())
        .send_json(json!({
            "organizationId": organization_id,
            "name": name,
            "description": "Auto-created by sorrel lane submit",
            // The Hub integrates only into repositories of the project.
            "repositoryIds": [crate::sync::logical_repo_id(&remote.repo_id)?],
        }))
        .map_err(|error| http_error(error, &create_url, token.as_deref()))?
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
    lane_submit_against(
        remote,
        project_id,
        title,
        source_lane,
        source_snapshot,
        target_lane,
        target_snapshot,
        false,
    )
}

/// Like [`lane_submit_with_target_snapshot`]. With `exact_target`, an open proposal that compares with another state of the
/// target lane is not reused.
#[allow(clippy::too_many_arguments)]
pub fn lane_submit_against(
    remote: &Remote,
    project_id: &str,
    title: &str,
    source_lane: &str,
    source_snapshot: &str,
    target_lane: &str,
    target_snapshot: Option<&str>,
    exact_target: bool,
) -> io::Result<LaneSubmitResult> {
    let (base, token) = hub_base_and_token(&remote.url)?;
    let body = json!({
        "projectId": project_id,
        "syncRepoId": crate::sync::logical_repo_id(&remote.repo_id)?,
        "title": title,
        "sourceLane": source_lane,
        "targetLane": target_lane,
        "sourceSnapshot": source_snapshot,
        "targetSnapshot": target_snapshot,
        "exactTarget": exact_target,
        "authorPrincipal": serde_json::from_str::<Value>(DEFAULT_ACTING_PRINCIPAL)
            .unwrap_or_else(|_| json!({"type":"user","id":"local"})),
        "open": true,
    });

    let submit_url = format!("{base}/collaboration/lane-submit");
    let request = ureq::Agent::new()
        .post(&submit_url)
        .set("Content-Type", "application/json")
        .set("x-sorrel-acting-principal", DEFAULT_ACTING_PRINCIPAL);
    let response = apply_hub_authorization(request, token.as_deref())
        .send_json(&body)
        .map_err(|error| http_error(error, &submit_url, token.as_deref()))?;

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

    // Hubs before this version look only at the source.
    if proposal["targetLane"].as_str() != Some(target_lane)
        || exact_target && proposal["targetSnapshot"].as_str() != target_snapshot
    {
        return Err(io::Error::other(format!(
            "this Hub answered with proposal {}, which goes to another lane or an earlier state of it; close it there, or update the Hub, then submit again",
            proposal["id"].as_str().unwrap_or("?")
        )));
    }

    Ok(LaneSubmitResult {
        proposal,
        reused,
        project_id: project_id.to_owned(),
    })
}

/// Proposals of the remote's repository, of one source lane if given.
pub fn proposals(remote: &Remote, source_lane: Option<&str>) -> io::Result<Vec<Value>> {
    // The Hub takes an empty filter for none.
    let repo_id = crate::sync::logical_repo_id(&remote.repo_id)?;
    let mut query = vec![("syncRepoId", repo_id.as_str())];
    query.extend(source_lane.map(|lane| ("sourceLane", lane)));
    match read(remote, &["admin", "proposals"], &query, &[])? {
        Answer::Data(Value::Array(proposals)) => Ok(proposals),
        _ => Err(io::Error::other("the Hub sent no list of proposals")),
    }
}

/// One proposal of the remote's repository, with its comments.
pub fn proposal(remote: &Remote, id: &str) -> io::Result<Value> {
    let repo_id = crate::sync::logical_repo_id(&remote.repo_id)?;
    let query = [("include", "comments")];
    match read(remote, &["admin", "proposals", id], &query, &[])? {
        // The id could name one of another repository on the same Hub.
        Answer::Data(proposal) if proposal["syncRepoId"] == repo_id.as_str() => Ok(proposal),
        _ => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the Hub has no proposal {id:?} of this repository"),
        )),
    }
}

/// Approval, required checks and what blocks integration. A Hub that cannot
/// tell, by its setup or because the proposal's content is unusable, says why:
/// `{"state": "unavailable", "message": …}`.
pub fn proposal_integration(remote: &Remote, id: &str) -> io::Result<Value> {
    let path = ["admin", "proposals", id, "integration"];
    Ok(match read(remote, &path, &[], &[409, 503])? {
        Answer::Data(state) => state,
        Answer::Refused(reason) => json!({"state": "unavailable", "message": reason}),
    })
}

enum Answer {
    Data(Value),
    /// One of the statuses the caller expects, with what the Hub said.
    Refused(String),
}

/// `data` of a Hub answer. `path` holds one URL segment per item.
fn read(
    remote: &Remote,
    path: &[&str],
    query: &[(&str, &str)],
    expected: &[u16],
) -> io::Result<Answer> {
    let (base, token) = hub_base_and_token(&remote.url)?;
    // The URL parser would resolve these instead of asking for them.
    if path.iter().any(|part| matches!(*part, "" | "." | "..")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a proposal id is needed",
        ));
    }
    let mut url = url::Url::parse(&base).map_err(io::Error::other)?;
    url.path_segments_mut()
        .map_err(|()| io::Error::other("the remote's URL cannot be a Hub"))?
        .pop_if_empty()
        .extend(path);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let agent = ureq::AgentBuilder::new().timeout(READ_DEADLINE).build();
    match apply_hub_authorization(agent.get(url.as_str()), token.as_deref()).call() {
        Ok(response) => {
            let mut body: Value = response.into_json()?;
            Ok(Answer::Data(body["data"].take()))
        }
        Err(ureq::Error::Status(status, response)) if expected.contains(&status) => {
            let reason = read_error_body(response)
                .and_then(|body| hub_error_message(&body))
                .unwrap_or_else(|| format!("the Hub answered HTTP {status}"));
            let reason = printable(&reason, token.as_deref(), ERROR_MESSAGE_MAX_CHARS);
            Ok(Answer::Refused(reason))
        }
        Err(error) => Err(http_error(error, url.as_str(), token.as_deref())),
    }
}

/// How long reading proposals may take before the Hub counts as unreachable.
const READ_DEADLINE: Duration = Duration::from_secs(30);
/// Upper bound on the error-response bytes read for a diagnostic.
const ERROR_BODY_MAX_BYTES: u64 = 16 * 1024;
/// How long a diagnostic waits for an error-response body before reporting
/// the status alone. Successful responses are not affected.
const ERROR_BODY_DEADLINE: Duration = Duration::from_secs(2);
/// Upper bound on the characters shown from a server-provided message.
const ERROR_MESSAGE_MAX_CHARS: usize = 300;
/// Upper bound on the characters shown from a request URL.
const ERROR_URL_MAX_CHARS: usize = 512;

/// Converts a Hub request failure into a single-line error naming the request
/// URL (without credentials or query), the status, and the Hub's structured
/// `error.message` when the body is the Hub's JSON error envelope.
///
/// `request_url` is the URL the CLI requested. The response URL is not shown:
/// after a redirect it is chosen by the server and may carry request data.
/// Other bodies are not shown, so a proxy that echoes request headers or
/// uploads cannot put them in terminal or CI logs. The body read is bounded in
/// bytes and time, server text is reduced to printable characters, and
/// `bearer_token` is redacted from anything shown, including transport-error
/// text.
pub(crate) fn http_error(
    error: ureq::Error,
    request_url: &str,
    bearer_token: Option<&str>,
) -> io::Error {
    match error {
        ureq::Error::Status(code, response) => {
            let mut summary = format!("hub HTTP {code}");
            let status_text = printable(response.status_text(), bearer_token, 64);
            if !status_text.is_empty() {
                summary.push(' ');
                summary.push_str(&status_text);
            }
            if let Some(url) = display_url(request_url, bearer_token) {
                summary = format!("{url}: {summary}");
            }
            let message = read_error_body(response)
                .and_then(|body| hub_error_message(&body))
                .map(|message| printable(&message, bearer_token, ERROR_MESSAGE_MAX_CHARS))
                .filter(|message| !message.is_empty());
            match message {
                Some(message) => io::Error::other(format!("{summary}: {message}")),
                None => io::Error::other(summary),
            }
        }
        // A transport error's text can carry server-provided data, such as a
        // malformed redirect `Location`, so it gets the same treatment.
        other => io::Error::other(printable(
            &other.to_string(),
            bearer_token,
            ERROR_URL_MAX_CHARS + ERROR_MESSAGE_MAX_CHARS,
        )),
    }
}

/// A request URL safe to print: no userinfo, query, or fragment, the bearer
/// token redacted, and reduced to printable characters.
pub(crate) fn display_url(raw: &str, bearer_token: Option<&str>) -> Option<String> {
    let mut url = url::Url::parse(raw).ok()?;
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(printable(url.as_str(), bearer_token, ERROR_URL_MAX_CHARS))
}

/// Reads at most [`ERROR_BODY_MAX_BYTES`] of an error body, giving up after
/// [`ERROR_BODY_DEADLINE`]. The reader thread is left to finish on its own if
/// the server stalls; the caller still gets the status immediately after the
/// deadline.
fn read_error_body(response: ureq::Response) -> Option<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    let reader = response.into_reader();
    thread::Builder::new()
        .name("sorrel-hub-error-body".to_owned())
        .spawn(move || {
            let mut body = Vec::new();
            let result = reader
                .take(ERROR_BODY_MAX_BYTES)
                .read_to_end(&mut body)
                .map(|_| body);
            let _ = sender.send(result);
        })
        .ok()?;
    receiver.recv_timeout(ERROR_BODY_DEADLINE).ok()?.ok()
}

/// The `error.message` of a Hub JSON error envelope.
fn hub_error_message(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Server-provided `text` as one printable line: the bearer token redacted,
/// control and bidirectional-override characters replaced by spaces, trimmed,
/// and cut to `max_chars`.
fn printable(text: &str, bearer_token: Option<&str>, max_chars: usize) -> String {
    let redacted = match bearer_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        Some(token) => text.replace(token, "[redacted]"),
        None => text.to_owned(),
    };
    let neutral: String = redacted
        .chars()
        .map(|c| {
            if crate::repo::is_unsafe_display_char(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let neutral = neutral.trim();
    let mut shown: String = neutral.chars().take(max_chars).collect();
    if shown.len() < neutral.len() {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::display_url;

    #[test]
    fn error_urls_omit_credentials_query_and_fragment() {
        assert_eq!(
            display_url(
                "https://user:secret@hub.example:8443/collaboration/lane-submit?token=abc#x",
                None,
            )
            .as_deref(),
            Some("https://hub.example:8443/collaboration/lane-submit")
        );
        assert_eq!(
            display_url("https://hub.example/tok-123/refs", Some("tok-123")).as_deref(),
            Some("https://hub.example/[redacted]/refs")
        );
        assert_eq!(display_url("not a url", None), None);
    }
}
