//! Says why a secret was denied and what could be done about it. Only explains:
//! the decision was made before, and nothing here is asked for one.

use crate::{
    repo,
    secretspec_bridge::{
        load_authority_context, verify_secret_grant_approval, SecretGrantScope,
        CLI_SECRET_PRINCIPAL,
    },
};
use serde::Serialize;
use serde_json::Value;
use std::{env, path::Path};

/// What was denied.
pub struct Request<'a> {
    pub action: &'a str,
    pub secret: &'a str,
    pub environment: &'a str,
    /// None if a secret command asked, not a workflow.
    pub workflow: Option<&'a str>,
    pub runner: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Explanation {
    /// Stored grants for this secret, and why each did not help.
    pub stored_grants: Vec<Unhelpful>,
    /// Prepares a request that an operator can sign.
    pub request_command: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unhelpful {
    pub id: String,
    pub scope: SecretGrantScope,
    pub reasons: Vec<String>,
}

#[must_use]
pub fn explain(request: &Request) -> Explanation {
    let agent = CLI_SECRET_PRINCIPAL.trim_start_matches("agent:");
    let mut arguments = vec![
        ("action", request.action),
        ("agent", agent),
        ("secret", request.secret),
        ("environment", request.environment),
        ("runner", request.runner),
    ];
    arguments.extend(request.workflow.map(|workflow| ("workflow", workflow)));
    let mut request_command = "sorrel grant create --request-only --json".to_owned();
    for (name, value) in arguments {
        request_command.push_str(&format!(" --{name} {}", quoted(value)));
    }
    // An unreadable registry was reported when it mattered.
    let stored = repo::list_registry_entries(repo::GRANTS_DIR).unwrap_or_default();
    Explanation {
        stored_grants: stored
            .iter()
            .filter_map(|grant| unhelpful(grant, agent, request))
            .collect(),
        request_command,
    }
}

/// None if the grant is about something else.
fn unhelpful(grant: &Value, agent: &str, request: &Request) -> Option<Unhelpful> {
    let scope: SecretGrantScope = serde_json::from_value(grant["scope"].clone()).ok()?;
    if scope.secret != request.secret {
        return None;
    }
    let mut reasons = Vec::new();
    if !scope.capabilities().iter().any(|one| one == request.action) {
        reasons.push(format!("allows {}, not {}", scope.action, request.action));
    }
    if !scope.agents.iter().any(|one| one == agent) {
        reasons.push(format!("is for {}, not {agent}", scope.agents.join(", ")));
    }
    if scope.environment != request.environment {
        reasons.push(format!(
            "is for environment {}, not {}",
            scope.environment, request.environment
        ));
    }
    let excludes = |allowed: &[String], actual: Option<&str>| {
        !allowed.is_empty() && !actual.is_some_and(|actual| allowed.iter().any(|one| one == actual))
    };
    if excludes(&scope.workflows, request.workflow) {
        reasons.push(format!(
            "is only for workflow {}",
            scope.workflows.join(", ")
        ));
    }
    if excludes(&scope.runners, Some(request.runner)) {
        reasons.push(format!("is only for runner {}", scope.runners.join(", ")));
    }
    reasons.extend(approval_problem(grant, &scope).map(str::to_owned));
    if reasons.is_empty() {
        reasons.push("matches, but another rule or grant blocks this use".to_owned());
    }
    Some(Unhelpful {
        id: grant["id"].as_str().unwrap_or_default().to_owned(),
        scope,
        reasons,
    })
}

fn approval_problem(grant: &Value, scope: &SecretGrantScope) -> Option<&'static str> {
    let approval = &grant["approval"];
    match approval["mode"].as_str() {
        Some("local-demo") => {
            let demo = env::var_os("SORREL_LOCAL_DEMO").is_some_and(|value| value == "1");
            (!demo).then_some("is a local demo, which counts only with SORREL_LOCAL_DEMO=1")
        }
        Some("native") => {
            let Some(path) = env::var_os("SORREL_AUTHORITY_CONTEXT") else {
                return Some(
                    "names an approval, but SORREL_AUTHORITY_CONTEXT does not name the \
                     operator's authority context to check it against",
                );
            };
            let approved = load_authority_context(Path::new(&path)).is_ok_and(|authority| {
                serde_json::from_value(approval["policyChange"].clone()).is_ok_and(|change| {
                    verify_secret_grant_approval(scope, &change, &authority).unwrap_or(false)
                })
            });
            (!approved).then_some(
                "has an approval that this authority context does not confirm; have it reissued",
            )
        }
        _ => Some("has no approval that can be checked"),
    }
}

/// A shell word.
fn quoted(value: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_-./:".contains(&byte);
    if !value.is_empty() && value.bytes().all(plain) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

impl std::fmt::Display for Explanation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for grant in &self.stored_grants {
            let reasons = grant.reasons.join("; ");
            writeln!(
                f,
                "Stored {} {reasons}.",
                repo::display_path(Path::new(&grant.id))
            )?;
        }
        write!(
            f,
            "To ask an operator for approval, start with:\n  {}",
            self.request_command
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn values_stay_one_shell_word() {
        assert_eq!(super::quoted("secret_a-1"), "secret_a-1");
        assert_eq!(super::quoted("a b; rm 'x'"), r"'a b; rm '\''x'\'''");
        assert_eq!(super::quoted(""), "''");
    }
}
