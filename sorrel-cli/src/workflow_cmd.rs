use std::path::{Path, PathBuf};

use crate::cli_policy::{Grant, PolicyContext, PrincipalId, ResourceScope};
use crate::cli_runner::{parse_workflow_file_selected, ParsedWorkflow, RunError, WorkflowError};
use crate::cli_runner::{CorePermissionEvaluator, JobBundle, LocalProcessRunner, RunStatus};
use crate::env_cmd::{devenv_run, select_backend, RunnerBackendKind};
use crate::preview;
use crate::run_log::{self, Recorder, RunManifest, Tested};
use crate::secretspec_bridge::{
    load_secret_handles, redact_text, resolve_handles, secret_policy_context_for, BridgeError,
};
use clap::Args;
use serde_json::{json, Value};
use sorrel_runners::{Observer, OutputStream};

use crate::CommandOutput;

pub const DEFAULT_WORKFLOW_FILE: &str = "sorrel.workflow.yml";
const CLI_AGENT_PRINCIPAL: &str = "agent:agent_mock_cli";

#[derive(Debug, Args)]
pub struct WorkflowFileArgs {
    /// Path to a workflow file. Defaults to ./sorrel.workflow.yml.
    #[arg(long)]
    pub file: Option<PathBuf>,

    /// Named workflow in a canonical workflow file.
    #[arg(long)]
    pub workflow: Option<String>,
}

#[derive(Debug, Args)]
pub struct WorkflowRunJobArgs {
    /// Job name to run from the workflow file.
    pub job_name: String,

    /// Path to a workflow file. Defaults to ./sorrel.workflow.yml.
    #[arg(long)]
    pub file: Option<PathBuf>,

    /// Named workflow in a canonical workflow file.
    #[arg(long)]
    pub workflow: Option<String>,
}

pub fn workflow_validate_output(args: WorkflowFileArgs) -> CommandOutput {
    match load_workflow(&args.file, args.workflow.as_deref()) {
        Ok(workflow) => CommandOutput {
            json: validation_success_json(&workflow),
            human: format!(
                "Valid workflow {} (version {}) with jobs: {}",
                workflow.id,
                workflow.version,
                workflow.job_names().join(", ")
            ),
        },
        Err(WorkflowError::FileNotFound { path }) => {
            missing_workflow_file_output("workflow validate", &path)
        }
        Err(error) => workflow_error_output("workflow validate", &error),
    }
}

/// Why the rules of this workspace do not let the job run on the files in
/// `directory`, which has no rules of its own. What cannot be read is left for
/// `workflow_run_output` to report.
pub fn refusal_elsewhere(directory: &Path, args: &WorkflowRunJobArgs) -> Option<CommandOutput> {
    let file = Some(directory.join(DEFAULT_WORKFLOW_FILE));
    let workflow = load_workflow(&file, args.workflow.as_deref()).ok()?;
    let bundle = workflow.job_bundle(&args.job_name).ok()?;
    if !bundle.secret_refs.is_empty() {
        let message = "jobs that need secrets do not run on combined lanes";
        return Some(CommandOutput {
            json: json!({
                "mocked": false,
                "status": "failed",
                "workflow": workflow_summary_json(&workflow),
                "bundle": bundle_json(&bundle),
                "error": { "kind": "secrets_unavailable", "message": message },
            }),
            human: format!("Job {} was not run: {message}", bundle.job_name),
        });
    }
    let context = match workflow_execution_context(Some(&bundle)) {
        Ok(context) => context,
        Err(error) => return Some(policy_load_failed(&error)),
    };
    let principal =
        PrincipalId::parse(CLI_AGENT_PRINCIPAL).expect("CLI agent principal is well-formed");
    let evaluator = CorePermissionEvaluator {
        context: &context,
        principal,
    };
    let denial = evaluator.authorize(&bundle).err()?;
    Some(policy_denial_output(&workflow, &bundle, &denial))
}

fn policy_load_failed(error: &BridgeError) -> CommandOutput {
    CommandOutput {
        json: json!({"command": "workflow run", "mocked": false, "status": "failed", "error": {"kind": "policy_load_failed", "message": error.to_string()}}),
        human: format!("Cannot load workflow policy: {error}"),
    }
}

pub fn workflow_run_output(args: WorkflowRunJobArgs) -> CommandOutput {
    // Before the job is read: the files it comes from are part of what is tested.
    let before = look_at_files();
    let workflow = match load_workflow(&args.file, args.workflow.as_deref()) {
        Ok(workflow) => workflow,
        Err(WorkflowError::FileNotFound { path }) => {
            return missing_workflow_file_output("workflow run", &path);
        }
        Err(error) => return workflow_error_output("workflow run", &error),
    };

    let bundle = match workflow.job_bundle(&args.job_name) {
        Ok(bundle) => bundle,
        Err(WorkflowError::InvalidDocument { message }) if message.contains("was not found") => {
            return missing_job_output(&workflow, &args.job_name);
        }
        Err(error) => return workflow_error_output("workflow run", &error),
    };

    let principal =
        PrincipalId::parse(CLI_AGENT_PRINCIPAL).expect("CLI agent principal is well-formed");
    let context = match workflow_execution_context(Some(&bundle)) {
        Ok(context) => context,
        Err(error) => return policy_load_failed(&error),
    };
    let evaluator = CorePermissionEvaluator {
        context: &context,
        principal,
    };

    if let Err(denial) = evaluator.authorize(&bundle) {
        return policy_denial_output(&workflow, &bundle, &denial);
    }

    let secret_env = match resolve_job_secrets(&bundle) {
        Ok(env) => env,
        Err(error) => {
            return CommandOutput {
                json: json!({
                    "command": "workflow run",
                    "mocked": false,
                    "status": "failed",
                    "workflow": workflow_summary_json(&workflow),
                    "job": {
                        "name": bundle.job_name,
                        "status": "failed",
                        "command": bundle.command
                    },
                    "bundle": bundle_json(&bundle),
                    "error": {
                        "kind": "secret_resolve_failed",
                        "message": error.to_string()
                    }
                }),
                human: format!(
                    "Workflow {} job {} failed to resolve secrets: {error}",
                    workflow.id, bundle.job_name
                ),
            };
        }
    };

    let redact = |text: &str| redact_text(text, &secret_env);
    let backend = backend_for(&bundle, &secret_env);
    let mut recorder = Recorder::begin(new_run(&workflow, &bundle, backend), &redact);
    match run_job_with_backend(backend, &bundle, &evaluator, &secret_env, &mut recorder) {
        Ok(mut outcome) => {
            let stopped = recorder.stopped();
            if stopped {
                outcome.status = RunStatus::Cancelled;
            }
            // A job that was stopped has no result for any files.
            let before = before.filter(|_| !stopped);
            let tested = before.and_then(|before| Some(Tested::new(&before, &look_at_files()?)));
            outcome.stdout = redact(&outcome.stdout);
            outcome.stderr = redact(&outcome.stderr);
            let run_id = match recorder.finish(|run| {
                run.backend.clone_from(&outcome.backend);
                run.status = outcome.status.as_str().to_owned();
                run.exit_code = outcome.exit_code;
                run.injected_secrets.clone_from(&outcome.injected_secrets);
                run.tested.clone_from(&tested);
            }) {
                Ok(id) => id,
                Err(error) => {
                    let mut json = run_success_json(&workflow, &bundle, &outcome);
                    json["status"] = json!("failed");
                    json["error"] = json!({"kind": "run_log_failed", "message": error.to_string()});
                    return CommandOutput {
                        json,
                        human: format!(
                            "Workflow {} job {} {}; failed to save run log: {error}",
                            workflow.id,
                            bundle.job_name,
                            outcome.status.as_str()
                        ),
                    };
                }
            };
            let mut json = run_success_json(&workflow, &bundle, &outcome);
            let mut human = String::new();
            for stream in [&outcome.stdout, &outcome.stderr] {
                if !stream.is_empty() {
                    human.push_str(stream);
                    if !stream.ends_with('\n') {
                        human.push('\n');
                    }
                }
            }
            human.push_str(&format!(
                "Workflow {} job {} {} (backend: {})",
                workflow.id,
                bundle.job_name,
                outcome.status.as_str(),
                outcome.backend
            ));
            if let Some(tested) = &tested {
                json["tested"] = json!(tested);
                human.push_str(&match &tested.snapshot {
                    Some(snapshot) => format!("\nTested snapshot {}", &snapshot[..12]),
                    None if tested.changed_during_run => {
                        "\nFiles changed during the run, so it tested no single state".to_owned()
                    }
                    None => "\nTested files that are not recorded".to_owned(),
                });
            }
            if let Some(id) = run_id {
                json["runId"] = json!(id);
                human.push_str(&format!("\nLogs: sorrel run logs {id}"));
            }
            CommandOutput { json, human }
        }
        Err(error) => {
            recorder.discard();
            run_error_output(&workflow, &bundle, error)
        }
    }
}

fn run_error_output(
    workflow: &ParsedWorkflow,
    bundle: &JobBundle,
    error: RunError,
) -> CommandOutput {
    match error {
        RunError::PolicyDenied(denial) => policy_denial_output(workflow, bundle, &denial),
        RunError::SpawnFailed { message } => CommandOutput {
            json: json!({
                "command": "workflow run",
                "mocked": false,
                "status": "failed",
                "workflow": workflow_summary_json(workflow),
                "job": {
                    "name": bundle.job_name,
                    "status": "failed",
                    "command": bundle.command
                },
                "bundle": bundle_json(bundle),
                "error": {
                    "kind": "spawn_failed",
                    "message": message
                }
            }),
            human: format!(
                "Workflow {} job {} failed to start",
                workflow.id, bundle.job_name
            ),
        },
        RunError::SecretResolve { message } => CommandOutput {
            json: json!({
                "command": "workflow run",
                "mocked": false,
                "status": "failed",
                "workflow": workflow_summary_json(workflow),
                "job": {
                    "name": bundle.job_name,
                    "status": "failed",
                    "command": bundle.command
                },
                "bundle": bundle_json(bundle),
                "error": {
                    "kind": "secret_resolve_failed",
                    "message": message
                }
            }),
            human: format!(
                "Workflow {} job {} failed to resolve secrets",
                workflow.id, bundle.job_name
            ),
        },
    }
}

fn backend_for(
    bundle: &JobBundle,
    secret_env: &crate::secretspec_bridge::ResolvedSecrets,
) -> RunnerBackendKind {
    // Secret env injection into devenv is deferred: when secrets are required we
    // stay on the local runner so values stay in the child env only.
    let simple_job = bundle
        .native
        .as_ref()
        .is_none_or(|native| native.jobs.len() == 1 && native.jobs[0].env.is_empty());
    if simple_job && secret_env.values.is_empty() {
        select_backend(Path::new("."))
    } else {
        RunnerBackendKind::LocalFallback
    }
}

fn run_job_with_backend(
    backend: RunnerBackendKind,
    bundle: &JobBundle,
    evaluator: &CorePermissionEvaluator<'_>,
    secret_env: &crate::secretspec_bridge::ResolvedSecrets,
    recorder: &mut Recorder<'_>,
) -> Result<crate::cli_runner::RunOutcome, RunError> {
    let cwd = std::env::current_dir().map_err(|error| RunError::SpawnFailed {
        message: error.to_string(),
    })?;

    if backend == RunnerBackendKind::Devenv {
        let redaction = bundle
            .native
            .as_ref()
            .map(|native| native.redaction.clone())
            .unwrap_or_default();
        match devenv_run(&cwd, &bundle.command, &redaction, recorder) {
            Ok(devenv) => {
                return Ok(crate::cli_runner::RunOutcome {
                    status: if devenv.success {
                        RunStatus::Completed
                    } else {
                        RunStatus::Failed
                    },
                    exit_code: devenv.exit_code,
                    stdout: devenv.stdout,
                    stderr: devenv.stderr,
                    backend: RunnerBackendKind::Devenv.as_str().to_owned(),
                    injected_secrets: vec![],
                });
            }
            Err(error) => {
                // Fall through to local with a stderr note via local runner.
                let note = format!(
                    "devenv backend failed ({error}); used {}\n",
                    RunnerBackendKind::LocalFallback.as_str()
                );
                recorder.output(OutputStream::Stderr, &note);
                let mut outcome = LocalProcessRunner.run_observed(
                    bundle,
                    evaluator,
                    secret_env.values.clone(),
                    recorder,
                )?;
                outcome.stderr.insert_str(0, &note);
                outcome.backend = RunnerBackendKind::LocalFallback.as_str().to_owned();
                return Ok(outcome);
            }
        }
    }

    let mut env = secret_env.values.clone();
    let mut bundle = bundle.clone();
    if let Some(native) = &mut bundle.native {
        for job in &mut native.jobs {
            for secret in &job.secret_refs {
                if let Some(name) = secret_env.id_to_name.get(&secret.id) {
                    job.env.entry(name.clone()).or_insert_with(|| {
                        sorrel_runners::EnvValue::SecretRef {
                            secret: secret.clone(),
                        }
                    });
                }
            }
            for (name, value) in &job.env {
                if let sorrel_runners::EnvValue::SecretRef { secret } = value {
                    let provider_name = secret_env.id_to_name.get(&secret.id).unwrap_or(&secret.id);
                    let value = secret_env.values.get(provider_name).ok_or_else(|| {
                        RunError::SecretResolve {
                            message: format!("missing resolved secret {}", secret.id),
                        }
                    })?;
                    env.insert(name.clone(), value.clone());
                }
            }
        }
        if !env.is_empty()
            && !native
                .required_capabilities
                .iter()
                .any(|capability| capability == "secret.inject")
        {
            native
                .required_capabilities
                .push("secret.inject".to_owned());
        }
    }
    LocalProcessRunner.run_observed(&bundle, evaluator, env, recorder)
}

/// What the job works on. A run without that is worth more than none.
fn look_at_files() -> Option<preview::Contents> {
    if !crate::repo::is_initialized() {
        return None;
    }
    preview::contents()
        .map_err(|error| eprintln!("note: cannot tell which files are tested: {error}"))
        .ok()
}

/// The workflow file relative to the workspace, if it is in there.
fn shown_file(path: &Path) -> String {
    let inside = std::env::current_dir()
        .and_then(|root| Ok((root.canonicalize()?, path.canonicalize()?)))
        .ok()
        .and_then(|(root, path)| Some(path.strip_prefix(root).ok()?.to_path_buf()));
    let path = inside.as_deref().unwrap_or(path);
    path.to_string_lossy().into_owned()
}

fn job_digest(bundle: &JobBundle) -> std::io::Result<String> {
    let job = serde_json::to_vec(&(bundle, &bundle.native))?;
    Ok(sorrel_core::ObjectId::for_bytes(&job).to_hex())
}

fn new_run(
    workflow: &ParsedWorkflow,
    bundle: &JobBundle,
    backend: RunnerBackendKind,
) -> RunManifest {
    RunManifest {
        schema_version: 1,
        id: run_log::new_run_id(),
        started_at: run_log::now_rfc3339(),
        finished_at: None,
        backend: backend.as_str().to_owned(),
        principal: CLI_AGENT_PRINCIPAL.to_owned(),
        workflow_id: Some(workflow.id.clone()),
        job_name: Some(bundle.job_name.clone()),
        workflow_file: workflow.source_path.as_deref().map(shown_file),
        job_digest: job_digest(bundle).ok(),
        status: run_log::RUNNING.to_owned(),
        exit_code: None,
        injected_secrets: Vec::new(),
        tested: None,
    }
}

fn resolve_job_secrets(
    bundle: &JobBundle,
) -> Result<crate::secretspec_bridge::ResolvedSecrets, BridgeError> {
    if bundle.secret_refs.is_empty() {
        return Ok(crate::secretspec_bridge::ResolvedSecrets::default());
    }
    let cwd = std::env::current_dir().map_err(BridgeError::Io)?;
    let handles = load_secret_handles(&cwd)?;
    resolve_handles(&cwd, &handles, &bundle.secret_refs, None)
}

fn load_workflow(
    file: &Option<PathBuf>,
    selected: Option<&str>,
) -> Result<ParsedWorkflow, WorkflowError> {
    let path = resolve_workflow_path(file)?;
    parse_workflow_file_selected(&path, selected)
}

fn resolve_workflow_path(file: &Option<PathBuf>) -> Result<PathBuf, WorkflowError> {
    if let Some(path) = file {
        let path = path.clone();
        if path.is_file() {
            return Ok(path);
        }
        return Err(WorkflowError::FileNotFound { path });
    }

    let cwd = std::env::current_dir().map_err(|error| WorkflowError::ReadFailed {
        path: PathBuf::from(DEFAULT_WORKFLOW_FILE),
        message: error.to_string(),
    })?;
    let default_path = cwd.join(DEFAULT_WORKFLOW_FILE);
    if default_path.is_file() {
        return Ok(default_path);
    }

    Err(WorkflowError::FileNotFound { path: default_path })
}

fn workflow_execution_context(bundle: Option<&JobBundle>) -> Result<PolicyContext, BridgeError> {
    if std::env::var_os("SORREL_WORKFLOW_POLICY").as_deref()
        == Some(std::ffi::OsStr::new("restrictive"))
    {
        return Ok(PolicyContext {
            repo_id: "repo_mock_local".to_owned(),
            authority_principals: vec![],
            grants: vec![],
            default_rules: vec![],
        });
    }

    let grants = crate::repo::registry_dir(crate::repo::GRANTS_DIR);
    if grants.try_exists()? && !grants.is_dir() {
        return Err(BridgeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "workspace grant registry is not a directory",
        )));
    }
    if let Some(bundle) = bundle.filter(|bundle| !bundle.secret_refs.is_empty()) {
        let handles = load_secret_handles(&std::env::current_dir()?)?;
        for id in &bundle.secret_refs {
            let handle = handles
                .iter()
                .find(|handle| handle.id == *id)
                .ok_or_else(|| BridgeError::NotFound(id.clone()))?;
            if bundle.environment.as_deref() != Some(handle.environment.as_str()) {
                return Err(BridgeError::Policy {
                    action: "secret.read".to_owned(),
                    secret_id: id.clone(),
                    environment: bundle.environment.clone(),
                    reason:
                        "SecretRef environment does not match the workflow execution environment"
                            .to_owned(),
                    result: "deny".to_owned(),
                });
            }
        }
    }
    let mut context = secret_policy_context_for(
        bundle.and_then(|bundle| bundle.environment.as_deref()),
        bundle.map(|bundle| bundle.workflow_id.as_str()),
        bundle.map(|bundle| bundle.runner_id.as_str()),
    )?;
    context
        .default_rules
        .retain(|rule| rule.action != "workflow.run");

    let principal =
        PrincipalId::parse(CLI_AGENT_PRINCIPAL).expect("CLI agent principal is well-formed");
    context.grants.push(Grant {
        principal,
        capabilities: vec!["workflow.run".to_owned(), "runner.use".to_owned()],
        resources: vec![
            ResourceScope {
                scope: "workflow".to_owned(),
                fields: Default::default(),
            },
            ResourceScope {
                scope: "runner".to_owned(),
                fields: Default::default(),
            },
        ],
        issued_by: None,
    });
    Ok(context)
}

/// Process status for workflow commands, after their structured output is printed.
pub fn exit_code(output: &CommandOutput) -> u8 {
    if matches!(output.json["status"].as_str(), Some("valid" | "completed")) {
        return 0;
    }
    if output.json["status"] == "cancelled" {
        return 130;
    }
    output
        .json
        .pointer("/job/exitCode")
        .and_then(Value::as_u64)
        .and_then(|code| u8::try_from(code).ok())
        .filter(|code| *code != 0)
        .unwrap_or(1)
}

fn validation_success_json(workflow: &ParsedWorkflow) -> Value {
    json!({
        "command": "workflow validate",
        "mocked": false,
        "status": "valid",
        "workflow": workflow_report_json(workflow)
    })
}

fn workflow_error_output(command: &str, error: &WorkflowError) -> CommandOutput {
    CommandOutput {
        json: json!({
            "command": command,
            "mocked": false,
            "status": "invalid",
            "error": workflow_error_json(error)
        }),
        human: format!("Workflow command failed: {error}"),
    }
}

fn missing_workflow_file_output(command: &str, path: &Path) -> CommandOutput {
    CommandOutput {
        json: json!({
            "command": command,
            "mocked": false,
            "status": "not_found",
            "error": {
                "kind": "workflow_file_not_found",
                "path": path.display().to_string()
            }
        }),
        human: format!("Workflow file not found: {}", path.display()),
    }
}

fn missing_job_output(workflow: &ParsedWorkflow, job_name: &str) -> CommandOutput {
    CommandOutput {
        json: json!({
            "command": "workflow run",
            "mocked": false,
            "status": "not_found",
            "workflow": workflow_summary_json(workflow),
            "error": {
                "kind": "job_not_found",
                "job": job_name,
                "availableJobs": workflow.job_names()
            }
        }),
        human: format!(
            "Job `{job_name}` was not found in workflow `{}`",
            workflow.id
        ),
    }
}

fn policy_denial_output(
    workflow: &ParsedWorkflow,
    bundle: &JobBundle,
    denial: &crate::cli_runner::PolicyGateError,
) -> CommandOutput {
    let explanation = (denial.resource_type == "secret").then(|| {
        crate::denial::explain(&crate::denial::Request {
            // Includes reading, which a job needs too.
            action: "secret.inject",
            secret: &denial.resource_ref,
            environment: bundle.environment.as_deref().unwrap_or("dev"),
            workflow: Some(&bundle.workflow_id),
            runner: &bundle.runner_id,
        })
    });
    let mut human = format!(
        "Policy denied workflow run for job {}: {}",
        bundle.job_name, denial.reason
    );
    if let Some(explanation) = &explanation {
        human.push_str(&format!("\n{explanation}"));
    }
    CommandOutput {
        json: json!({
            "command": "workflow run",
            "mocked": false,
            "status": "denied",
            "workflow": workflow_summary_json(workflow),
            "job": {
                "name": bundle.job_name,
                "command": bundle.command
            },
            "bundle": bundle_json(bundle),
            "decision": {
                "action": denial.action,
                "result": denial.result,
                "reason": denial.reason,
                "resource": {
                    "type": denial.resource_type,
                    "ref": denial.resource_ref
                },
                "explanation": explanation
            }
        }),
        human,
    }
}

fn run_success_json(
    workflow: &ParsedWorkflow,
    bundle: &JobBundle,
    outcome: &crate::cli_runner::RunOutcome,
) -> Value {
    json!({
        "command": "workflow run",
        "mocked": false,
        "status": outcome.status.as_str(),
        "backend": outcome.backend,
        "workflow": workflow_summary_json(workflow),
        "job": {
            "name": bundle.job_name,
            "status": outcome.status.as_str(),
            "command": bundle.command,
            "exitCode": outcome.exit_code,
            "stdout": outcome.stdout,
            "stderr": outcome.stderr,
            "injectedSecrets": outcome.injected_secrets
        },
        "bundle": bundle_json(bundle)
    })
}

fn workflow_report_json(workflow: &ParsedWorkflow) -> Value {
    let mut report = workflow_summary_json(workflow);
    if let Some(object) = report.as_object_mut() {
        object.insert(
            "jobs".to_owned(),
            json!(workflow
                .job_names()
                .into_iter()
                .filter_map(|name| workflow.job(&name).map(|job| {
                    json!({
                        "name": job.name,
                        "command": job.command,
                        "shell": job.shell,
                        "secretRefs": job.secret_refs
                    })
                }))
                .collect::<Vec<_>>()),
        );
        if let Some(path) = &workflow.source_path {
            object.insert("path".to_owned(), json!(path.display().to_string()));
        }
    }
    report
}

fn workflow_summary_json(workflow: &ParsedWorkflow) -> Value {
    json!({
        "id": workflow.id,
        "version": workflow.version
    })
}

fn bundle_json(bundle: &JobBundle) -> Value {
    json!({
        "workflowId": bundle.workflow_id,
        "jobName": bundle.job_name,
        "runnerId": bundle.runner_id,
        "command": bundle.command,
        "shell": bundle.shell,
        "secretRefs": bundle.secret_refs,
        "environment": bundle.environment
    })
}

fn workflow_error_json(error: &WorkflowError) -> Value {
    let kind = match error {
        WorkflowError::FileNotFound { .. } => "workflow_file_not_found",
        WorkflowError::ReadFailed { .. } => "workflow_read_failed",
        WorkflowError::ParseFailed { .. } => "workflow_parse_failed",
        WorkflowError::InvalidDocument { .. } => "workflow_invalid_document",
    };

    json!({
        "kind": kind,
        "message": error.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restrictive_policy_mode_denies_without_grants() {
        std::env::set_var("SORREL_WORKFLOW_POLICY", "restrictive");
        let context = workflow_execution_context(None).unwrap();
        std::env::remove_var("SORREL_WORKFLOW_POLICY");
        assert!(context.grants.is_empty());
        assert!(context.default_rules.is_empty());
    }
}
