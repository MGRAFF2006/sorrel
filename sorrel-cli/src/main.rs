use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use cli_policy::{
    evaluate, evaluate_policy_change, Decision, EvaluateInput, PolicyChange, PolicyContext,
    PrincipalId, ResourceRef,
};
use serde_json::{json, Value};
use sorrel_core::merge3::{merge3, MergeOutcome};
use sorrel_core::{
    create_change, create_lane, create_stack, git_export, git_export_with_force, git_import,
    is_descendant, materialize_workspace_snapshot_with_registry, merge_base,
    merge_snapshots_with_worktree, parse_object_id_hex, read_conflict, read_merge_result,
    read_snapshot, read_snapshot_files, read_stack, read_tree, restore_snapshot_to_directory,
    snapshot_diff, validate_snapshot_restore, validate_workspace_snapshot_secrets, write_snapshot,
    write_tree, ChangeOptions, ConflictType, EntryMode, FileObjectStore, GitExportOptions,
    GitImportOptions, ImportResult, ImportedCommit, LaneOptions, MergeOptions, ObjectId,
    ObjectKind, ObjectRef, ObjectStore, ObjectStoreError, ObjectStoreResult, PathChangeKind,
    Principal, SnapshotOptions, StackOptions, StatCache, Visibility,
};
use sorrel_core::{git_worktree_differs_from_ref, validate_git_import};

use sorrel_cli::{cli_policy, hub, linediff, repo, sync, workspace, CommandOutput};

use sorrel_cli::workflow_cmd::{self, WorkflowFileArgs, WorkflowRunJobArgs};

const PROTOCOL_VERSION: &str = "sorrel.protocol.v0";
/// Fixed evaluation timestamp for policy decision/evaluation output so that
/// `--json` shapes stay deterministic for tooling and tests. (Policy evaluation
/// is pure given its inputs; the wall-clock stamp is not part of the decision.)
const POLICY_EVALUATED_AT: &str = "2026-06-24T09:00:00Z";

#[derive(Debug, Parser)]
#[command(name = "sorrel")]
#[command(about = "Sorrel agent-native version control CLI")]
#[command(version)]
struct Cli {
    /// Emit stable structured JSON output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialize Sorrel metadata for the current repository.
    Init,
    /// Explicitly enable sharing and attach fixed-lane native directories.
    Workspace {
        #[command(subcommand)]
        command: WorkspaceCommand,
    },
    /// Explain how workspace paths are selected.
    Path {
        #[command(subcommand)]
        command: PathCommand,
    },
    /// Show working-tree changes and pending merge conflicts.
    Status,
    /// Show line-level differences between the working tree and HEAD.
    Diff(DiffArgs),
    /// Show the change history reachable from HEAD.
    Log(LogArgs),
    /// Inspect durable local ref operation history.
    Operation {
        #[command(subcommand)]
        command: OperationCommand,
    },
    /// Name and restore recorded snapshots (requires a clean working tree).
    Checkpoint {
        #[command(subcommand)]
        command: CheckpointCommand,
    },
    /// Undo the latest local HEAD transition, retaining all recorded history.
    Undo,
    /// Work with Sorrel Change objects.
    Change {
        #[command(subcommand)]
        command: ChangeCommand,
    },
    /// Work with Sorrel Lane objects.
    Lane {
        #[command(subcommand)]
        command: LaneCommand,
    },
    /// Work with Sorrel Stack objects.
    Stack {
        #[command(subcommand)]
        command: StackCommand,
    },
    /// Work with Sorrel Slice objects.
    Slice {
        #[command(subcommand)]
        command: SliceCommand,
    },
    /// Work with Sorrel Workflow objects.
    Workflow {
        #[command(subcommand)]
        command: WorkflowCommand,
    },
    /// Inspect and exercise Sorrel policy decisions.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// Create and list Sorrel permission grants.
    Grant {
        #[command(subcommand)]
        command: GrantCommand,
    },
    /// Inspect and manage Sorrel secret handles via SecretSpec providers.
    Secret {
        #[command(subcommand)]
        command: sorrel_cli::secret_cmd::SecretCommand,
    },
    /// Detect and scaffold project environments (devenv-first).
    Env {
        #[command(subcommand)]
        command: sorrel_cli::env_cmd::EnvCommand,
    },
    /// Inspect local workflow/task execution logs.
    Run {
        #[command(subcommand)]
        command: sorrel_cli::run_log::RunCommand,
    },
    /// Configure and inspect sync remotes.
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// Sign in to a Hub in the browser and store a revocable CLI token for it.
    Login(sorrel_cli::auth_cmd::LoginArgs),
    /// Revoke and remove the stored CLI token for a Hub.
    Logout(sorrel_cli::auth_cmd::LogoutArgs),
    /// Inspect stored Hub credentials.
    Auth {
        #[command(subcommand)]
        command: sorrel_cli::auth_cmd::AuthCommand,
    },
    /// Push local HEAD to a configured remote.
    Push(PushArgs),
    /// Pull a remote ref and update local HEAD.
    Pull(PullArgs),
    /// Merge another lane into the active lane.
    Merge(MergeArgs),
    /// Git bridge commands (import, export, colocated sync).
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
}

#[derive(Debug, Subcommand)]
enum WorkspaceCommand {
    /// Preview compatibility and backup requirements; --apply explicitly enables sharing.
    Enable {
        #[arg(long)]
        apply: bool,
    },
    /// Attach an existing inactive lane to a new, nonoverlapping directory.
    Add { lane_id: String, path: PathBuf },
    /// List the common repository's fixed-lane directory bindings.
    List,
}

#[derive(Debug, Subcommand)]
enum OperationCommand {
    /// List local ref publications, newest first.
    Log,
}

#[derive(Debug, Subcommand)]
enum CheckpointCommand {
    /// Name the current recorded snapshot; never saves unfinished or ignored files.
    Create { name: String },
    /// List named recorded snapshots.
    List,
    /// Restore a named snapshot onto the current lane, preserving other lanes.
    Restore { name: String },
}

#[derive(Debug, Args)]
struct MergeArgs {
    /// Lane name or id to merge into the active lane (from `sorrel lane list`).
    lane_id: Option<String>,

    /// Abort an in-progress conflicted merge and restore the pre-merge tree.
    #[arg(long)]
    abort: bool,

    /// Finalize an in-progress merge after conflicts are resolved in the worktree.
    #[arg(long = "continue")]
    r#continue: bool,

    /// Acknowledge a resolved non-text conflict path; repeat for every binary or modify/delete conflict.
    #[arg(long, requires = "continue")]
    resolved: Vec<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum GitCommand {
    /// Import Git history into this Sorrel workspace (one-way).
    Import(GitImportArgs),
    /// Export Sorrel snapshot history into a Git repository (one-way).
    Export(GitExportArgs),
    /// Keep a colocated Git mirror in sync (bidirectional fast-forward).
    Sync(GitSyncArgs),
}

#[derive(Debug, Args)]
struct GitSyncArgs {
    /// Path to the mirrored Git repository. Defaults to `.` (colocated).
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Git branch to keep in sync (default: the branch checked out in that
    /// repository, otherwise `main`).
    #[arg(long)]
    branch: Option<String>,

    /// Restore the working tree even when it has uncommitted changes.
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct GitExportArgs {
    /// Path for the destination Git repository. Defaults to `.`.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Branch to update, created if missing (default: the branch checked out
    /// in that repository, otherwise `main`).
    #[arg(long)]
    branch: Option<String>,

    /// Snapshot id to export (defaults to HEAD).
    #[arg(long)]
    snapshot: Option<String>,

    /// Allow a non-fast-forward update of the destination branch.
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Subcommand)]
enum StackCommand {
    /// Create a Stack from the current HEAD (single tip change span).
    Create(StackCreateArgs),
    /// List registered stacks.
    List,
    /// Show a stack by id.
    Show(StackShowArgs),
}

#[derive(Debug, Args)]
struct StackCreateArgs {
    /// Name for the new Stack.
    #[arg(long, default_value = "stack/default")]
    name: String,

    /// Optional description.
    #[arg(long)]
    description: Option<String>,
}

#[derive(Debug, Args)]
struct StackShowArgs {
    /// Stack id (from `sorrel stack list`).
    stack_id: String,
}

#[derive(Debug, Args)]
struct GitImportArgs {
    /// Path to the Git repository (working tree or bare). Defaults to `.`.
    #[arg(default_value = ".")]
    path: PathBuf,

    /// Git ref to import (default `HEAD`).
    #[arg(long = "ref", default_value = "HEAD")]
    git_ref: String,

    /// Import at most N newest commits reachable from the ref.
    #[arg(long)]
    limit: Option<usize>,

    /// Proceed even if the working tree is dirty or a previous git-map exists.
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Subcommand)]
enum ChangeCommand {
    /// Create a Change from the working tree.
    Create(ChangeCreateArgs),
    /// List recorded Change objects.
    List,
}

#[derive(Debug, Args)]
struct ChangeCreateArgs {
    /// Short message describing the change.
    #[arg(short = 'm', long)]
    message: String,

    /// Record only this literal workspace-relative file or directory (repeatable).
    #[arg(long = "path")]
    paths: Vec<PathBuf>,

    /// Optional longer description.
    #[arg(long)]
    description: Option<String>,
}

#[derive(Debug, Subcommand)]
enum PathCommand {
    /// Explain inclusion, tracking, ignore, protection, and metadata rules without reading file contents.
    Explain { path: PathBuf },
}

#[derive(Debug, Args)]
struct DiffArgs {
    /// Maximum number of context lines is not configurable yet; reserved.
    #[arg(long, hide = true, default_value_t = 3)]
    context: usize,
}

#[derive(Debug, Args)]
struct LogArgs {
    /// Limit the number of changes shown (most recent first).
    #[arg(long)]
    limit: Option<usize>,
}

#[derive(Debug, Subcommand)]
enum LaneCommand {
    /// Create a Lane from the current HEAD.
    Create(LaneCreateArgs),
    /// List registered lanes and their head snapshots.
    List,
    /// Switch the active lane and restore its head snapshot.
    Switch(LaneSwitchArgs),
    /// Submit the active lane tip to Hub as a collaboration proposal.
    Submit(LaneSubmitArgs),
}

#[derive(Debug, Args)]
struct LaneCreateArgs {
    /// Name for the new Lane (for example `feature/login` or `agent/docs`).
    #[arg(long)]
    name: String,
}

#[derive(Debug, Args)]
struct LaneSwitchArgs {
    /// Lane name or id to activate (from `sorrel lane list`).
    lane_id: String,
}

#[derive(Debug, Args)]
struct LaneSubmitArgs {
    /// Remote name configured via `sorrel remote add` (Hub base URL).
    #[arg(long, default_value = "origin")]
    remote: String,

    /// Hub project id. When omitted, a project named after the sync repo id is ensured.
    #[arg(long)]
    project_id: Option<String>,

    /// Organization id used when auto-creating a Hub project.
    #[arg(long, default_value = "org_local")]
    organization_id: String,

    /// Proposal title (defaults to "Submit <lane name>").
    #[arg(long)]
    title: Option<String>,

    /// Target lane id recorded on the proposal.
    #[arg(long, default_value = "lane_main")]
    target_lane: String,

    /// Push the active lane tip to the remote before submitting.
    #[arg(long, default_value_t = true)]
    push: bool,

    /// Skip pushing even if the remote is configured.
    #[arg(long)]
    no_push: bool,
}

#[derive(Debug, Subcommand)]
enum SliceCommand {
    /// Create a Slice manifest.
    Create(SliceCreateArgs),
}

#[derive(Debug, Args)]
struct SliceCreateArgs {
    /// Name for the new Slice.
    #[arg(long, default_value = "mock-slice")]
    name: String,

    /// Source repository for the Slice.
    #[arg(long, default_value = "sorrel://local/repo")]
    source_repo: String,

    /// Source path for the Slice.
    #[arg(long, default_value = "src")]
    source_path: String,

    /// Entrypoint path for the Slice.
    #[arg(long, default_value = "src/main.rs")]
    entrypoint: String,
}

#[derive(Debug, Subcommand)]
enum WorkflowCommand {
    /// Validate a sorrel.workflow.yml file.
    Validate(WorkflowFileArgs),
    /// Run a named job from a sorrel.workflow.yml file.
    Run(WorkflowRunJobArgs),
}

#[derive(Debug, Subcommand)]
enum PolicyCommand {
    /// Evaluate a Sorrel Core permission decision.
    Evaluate(PolicyEvaluateArgs),
    /// Evaluate signed policy changes against the previous effective policy.
    Change {
        #[command(subcommand)]
        command: PolicyChangeCommand,
    },
}

#[derive(Debug, Subcommand)]
enum PolicyChangeCommand {
    /// Evaluate a PolicyChange before it would be applied.
    Apply(PolicyChangeApplyArgs),
}

#[derive(Debug, Args)]
struct PolicyEvaluateArgs {
    /// Principal requesting permission, such as agent:docs.
    #[arg(long, default_value = "agent:agent_mock_cli")]
    principal: String,

    /// Core permission action to evaluate, such as path.write.
    #[arg(long, default_value = "path.write")]
    action: String,

    /// Resource reference, such as path:README.md or secret:secret_database_url_dev.
    #[arg(long, default_value = "path:README.md")]
    resource: String,

    /// Environment for secret.* permissions.
    #[arg(long, default_value = "dev")]
    environment: String,
}

#[derive(Debug, Args)]
struct PolicyChangeApplyArgs {
    /// JSON PolicyChange document to evaluate.
    #[arg(long)]
    file: Option<String>,

    /// Actor principal for inline policy changes.
    #[arg(long)]
    actor: Option<String>,

    /// Policy change operation, such as grant.
    #[arg(long, default_value = "grant")]
    operation: String,

    /// Target principal for grant operations.
    #[arg(long)]
    target_principal: Option<String>,

    /// Capability to grant. Repeat for multiple capabilities.
    #[arg(long = "capability")]
    capabilities: Vec<String>,

    /// Signature attached to the policy change. Repeat for multiple signatures.
    #[arg(long = "signature")]
    signatures: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum GrantCommand {
    /// Create a permission grant and evaluate it via Core.
    Create(Box<GrantCreateArgs>),
    /// List persisted permission grants.
    List,
}

#[derive(Debug, Args)]
struct GrantCreateArgs {
    /// Core permission action the grant authorizes.
    #[arg(long, default_value = "secret.inject")]
    action: String,

    /// Agent policies allowed by the grant (repeat for multiple recipients).
    #[arg(long, default_value = "agent_mock_cli")]
    agent: Vec<String>,

    /// Workflow allowed by the grant.
    #[arg(long)]
    workflow: Vec<String>,

    /// Runner allowed by the grant.
    #[arg(long)]
    runner: Vec<String>,

    /// SecretRef id for secret.* grants.
    #[arg(long, default_value = "secret_database_url_dev")]
    secret: String,

    /// Environment for secret.* grants.
    #[arg(long, default_value = "dev")]
    environment: String,

    /// Human-readable reason attached to the grant.
    #[arg(
        long,
        default_value = "Local validation can inject the dev secret handle."
    )]
    reason: String,

    /// Output the canonical scope and native proposals for operator signing; do not persist.
    #[arg(long, conflicts_with_all = ["local_demo", "authority_context", "policy_change"])]
    request_only: bool,

    /// Issue an explicitly mocked local-demo grant, never an authoritative approval.
    #[arg(long, conflicts_with_all = ["authority_context", "policy_change"])]
    local_demo: bool,

    /// Operator-trusted native Core authority context JSON (never persisted).
    #[arg(long, requires = "policy_change")]
    authority_context: Option<PathBuf>,

    /// Signed native Core PolicyChange matching the request-only proposals.
    #[arg(long, requires = "authority_context")]
    policy_change: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum RemoteCommand {
    /// Add or update a named remote.
    Add(RemoteAddArgs),
    /// List configured remotes.
    List,
}

#[derive(Debug, Args)]
struct RemoteAddArgs {
    /// Remote name (e.g. origin).
    name: String,

    /// Sync transport base URL.
    url: String,

    /// Remote repository id (defaults to local manifest repoId).
    #[arg(long)]
    repo_id: Option<String>,
}

#[derive(Debug, Args)]
struct PushArgs {
    /// Remote name (default: origin).
    remote: Option<String>,

    /// Ref to push (default: HEAD).
    #[arg(long, default_value = "HEAD")]
    r#ref: String,
}

#[derive(Debug, Args)]
struct PullArgs {
    /// Remote name (default: origin).
    remote: Option<String>,

    /// Ref to pull (default: HEAD).
    #[arg(long, default_value = "HEAD")]
    r#ref: String,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("sorrel: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> io::Result<ExitCode> {
    // Hub sign-in is per user, not per workspace: run it anywhere, without
    // touching or locking workspace metadata.
    let output = match cli.command {
        Commands::Login(args) => sorrel_cli::auth_cmd::login(args)?,
        Commands::Logout(args) => sorrel_cli::auth_cmd::logout(args)?,
        Commands::Auth { command } => sorrel_cli::auth_cmd::status(&command)?,
        command => return run_workspace(cli.json, command),
    };
    if cli.json {
        write_json(io::stdout().lock(), &output.json)?;
    } else {
        writeln!(io::stdout().lock(), "{}", output.human)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn run_workspace(json: bool, command: Commands) -> io::Result<ExitCode> {
    let cli = Cli { json, command };
    if let Some(root) = repo::enclosing_workspace_root()? {
        let root = repo::display_path(&root);
        return Err(io::Error::other(format!(
            "this directory is inside the Sorrel workspace at {root}; run sorrel from {root} \
             (commands do not yet find the workspace from a subdirectory, and a workspace \
             initialized here would be recorded as ordinary files by the outer one)"
        )));
    }
    // Check before recovery, registry writes, or launching external commands.
    workspace::configure()?;
    let _ = repo::load_manifest()?;
    if matches!(&cli.command, Commands::Git { .. })
        && workspace::current().is_some_and(|layout| layout.id != "default")
    {
        return Err(io::Error::other(
            "Git bridge commands are unavailable in linked workspaces; use the default directory",
        ));
    }
    if let Commands::Secret {
        command: sorrel_cli::secret_cmd::SecretCommand::Run(args),
    } = cli.command
    {
        return match sorrel_cli::secret_cmd::execute_run(args, cli.json)? {
            sorrel_cli::secret_cmd::SecretRunResult::Output(output) => {
                if cli.json {
                    write_json(io::stdout().lock(), &output.json).map(|()| ExitCode::SUCCESS)
                } else {
                    let mut stdout = io::stdout().lock();
                    writeln!(stdout, "{}", output.human).map(|()| ExitCode::SUCCESS)
                }
            }
            sorrel_cli::secret_cmd::SecretRunResult::Exit(code) => {
                std::process::exit(code);
            }
        };
    }

    let is_workflow = matches!(&cli.command, Commands::Workflow { .. });
    let output = execute(cli.command)?;
    let code = if is_workflow {
        workflow_cmd::exit_code(&output)
    } else {
        0
    };

    if cli.json {
        write_json(io::stdout().lock(), &output.json)?;
    } else {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{}", output.human)?;
    }
    Ok(ExitCode::from(code))
}

fn execute(command: Commands) -> io::Result<CommandOutput> {
    // Workflow processes can invoke Sorrel themselves; never hold a workspace
    // mutation lock while waiting for arbitrary user commands.
    let root = workspace::common_dir();
    if matches!(
        &command,
        Commands::Workspace {
            command: WorkspaceCommand::Enable { .. }
        }
    ) && root.join("metadata-transaction.json").exists()
    {
        return Err(io::Error::other(
            "pending metadata transaction; recover it with another command before enabling sharing",
        ));
    }
    // Headless commands must not create metadata. Only init and Git import
    // bootstrap a workspace; other writers require existing metadata.
    let needs_workspace_lock = root.exists()
        || matches!(
            &command,
            Commands::Init
                | Commands::Git {
                    command: GitCommand::Import(_)
                }
        );
    // Taking the lock creates `.sorrel/`, so a first import runs its own
    // read-only checks before that: a refused first import leaves no metadata.
    // When the lock file already exists, another command may hold it; taking
    // the lock then creates nothing, so take it first to report a busy
    // workspace and run the checks under it.
    let first_git_import = match &command {
        Commands::Git {
            command: GitCommand::Import(args),
        } if !repo::is_initialized() => Some(args),
        _ => None,
    };
    let preflight_under_lock = root.join("write.lock").exists();
    if let Some(args) = first_git_import {
        if !preflight_under_lock {
            preflight_first_git_import(args)?;
        }
    }
    let _workspace_lock = if matches!(&command, Commands::Workflow { .. })
        || (matches!(&command, Commands::Path { .. }) && workspace::current().is_none())
    {
        None
    } else if needs_workspace_lock {
        Some(repo::WorkspaceLock::acquire(&root)?)
    } else {
        None
    };
    if let Some(args) = first_git_import {
        if preflight_under_lock {
            preflight_first_git_import(args)?;
        }
    }
    match command {
        Commands::Workspace { command } => {
            let json = match command {
                WorkspaceCommand::Enable { apply } => workspace::enable(apply)?,
                WorkspaceCommand::Add { lane_id, path } => workspace::add(&lane_id, &path)?,
                WorkspaceCommand::List => workspace::list()?,
            };
            Ok(CommandOutput {
                human: serde_json::to_string_pretty(&json)?,
                json,
            })
        }
        Commands::Init => init_output(),
        Commands::Status => status_output(),
        Commands::Path {
            command: PathCommand::Explain { path },
        } => path_explain_output(&path),
        Commands::Diff(args) => diff_output(args),
        Commands::Log(args) => log_output(args),
        Commands::Operation {
            command: OperationCommand::Log,
        } => operation_log_output(),
        Commands::Checkpoint { command } => checkpoint_output(command),
        Commands::Undo => recovery_output(None),
        Commands::Change { command } => match command {
            ChangeCommand::Create(args) => change_create_output(args),
            ChangeCommand::List => change_list_output(),
        },
        Commands::Lane { command } => match command {
            LaneCommand::Create(args) => lane_create_output(args),
            LaneCommand::List => lane_list_output(),
            LaneCommand::Switch(args) => lane_switch_output(args),
            LaneCommand::Submit(args) => lane_submit_output(args),
        },
        Commands::Stack { command } => match command {
            StackCommand::Create(args) => stack_create_output(args),
            StackCommand::List => stack_list_output(),
            StackCommand::Show(args) => stack_show_output(args),
        },
        Commands::Slice { command } => match command {
            SliceCommand::Create(args) => slice_create_output(args),
        },
        Commands::Workflow { command } => match command {
            WorkflowCommand::Validate(args) => Ok(workflow_cmd::workflow_validate_output(args)),
            WorkflowCommand::Run(args) => Ok(workflow_cmd::workflow_run_output(args)),
        },
        Commands::Policy { command } => match command {
            PolicyCommand::Evaluate(args) => policy_evaluate_output(args),
            PolicyCommand::Change { command } => match command {
                PolicyChangeCommand::Apply(args) => policy_change_apply_output(args),
            },
        },
        Commands::Grant { command } => match command {
            GrantCommand::Create(args) => grant_create_output(*args),
            GrantCommand::List => grant_list_output(),
        },
        Commands::Secret { command } => sorrel_cli::secret_cmd::execute(command),
        Commands::Env { command } => sorrel_cli::env_cmd::execute(command),
        Commands::Run { command } => sorrel_cli::run_log::execute(command),
        Commands::Remote { command } => match command {
            RemoteCommand::Add(args) => remote_add_output(args),
            RemoteCommand::List => remote_list_output(),
        },
        Commands::Login(_) | Commands::Logout(_) | Commands::Auth { .. } => {
            unreachable!("account commands run before workspace setup")
        }
        Commands::Push(args) => push_output(args),
        Commands::Pull(args) => pull_output(args),
        Commands::Merge(args) => merge_output(args),
        Commands::Git { command } => match command {
            GitCommand::Import(args) => git_import_output(args),
            GitCommand::Export(args) => git_export_output(args),
            GitCommand::Sync(args) => git_sync_output(args),
        },
    }
}

fn operation_log_output() -> io::Result<CommandOutput> {
    let context = open_repo()?;
    let operations: Vec<_> = repo::load_operations()?
        .into_iter()
        .rev()
        .map(|(id, operation)| json!({"id": id, "operation": operation}))
        .collect();
    let human = if operations.is_empty() {
        "No local operations recorded".to_owned()
    } else {
        operations
            .iter()
            .map(|value| {
                format!(
                    "{}  {}  {}",
                    value["id"].as_str().unwrap(),
                    value["operation"]["createdAt"].as_str().unwrap(),
                    value["operation"]["action"].as_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(CommandOutput {
        json: json!({"command": "operation log", "mocked": false,
        "repoId": context.repo_id, "count": operations.len(), "operations": operations}),
        human,
    })
}

fn require_clean_recovery(context: &RepoContext) -> io::Result<ObjectId> {
    if repo::merge_in_progress() {
        return Err(io::Error::other(
            "pending merge; continue or abort it before checkpoint/recovery commands",
        ));
    }
    let current = head_snapshot_id(&context.head)?
        .ok_or_else(|| io::Error::other("HEAD has no recorded snapshot"))?;
    // Validate paths and graph before the dirty check reads tracked files.
    to_io(validate_snapshot_restore(&context.store, &current))?;
    if worktree_is_dirty(&context.store, &context.repo_id, &current)? {
        return Err(io::Error::other(
            "working tree has uncommitted changes; record them before checkpoint/recovery commands",
        ));
    }
    Ok(current)
}

fn checkpoint_output(command: CheckpointCommand) -> io::Result<CommandOutput> {
    if let CheckpointCommand::Restore { name } = command {
        return recovery_output(Some(name));
    }
    let context = open_repo()?;
    match command {
        CheckpointCommand::Create { name } => {
            require_clean_recovery(&context)?;
            let checkpoint = repo::create_checkpoint(&name, &context.head)?;
            Ok(CommandOutput {
                json: json!({"command": "checkpoint create", "mocked": false,
                "repoId": context.repo_id, "status": "created", "checkpoint": checkpoint}),
                human: format!(
                    "Checkpoint {name} references recorded snapshot {}",
                    context.head.snapshot
                ),
            })
        }
        CheckpointCommand::List => {
            let checkpoints = repo::load_checkpoints()?;
            let human = if checkpoints.is_empty() {
                "No checkpoints recorded".to_owned()
            } else {
                checkpoints
                    .iter()
                    .map(|c| format!("{}  {}  {}", c.name, c.head.lane, c.head.snapshot))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(CommandOutput {
                json: json!({"command": "checkpoint list", "mocked": false,
                "repoId": context.repo_id, "count": checkpoints.len(), "checkpoints": checkpoints}),
                human,
            })
        }
        CheckpointCommand::Restore { .. } => unreachable!(),
    }
}

fn recovery_output(checkpoint_name: Option<String>) -> io::Result<CommandOutput> {
    let context = open_repo()?;
    let current = require_clean_recovery(&context)?;
    let (target, prepared, command) = if let Some(name) = &checkpoint_name {
        let checkpoint = repo::load_checkpoints()?
            .into_iter()
            .find(|c| &c.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "checkpoint does not exist"))?;
        let target = repo::Head {
            lane: context.head.lane.clone(),
            snapshot: checkpoint.head.snapshot,
        };
        let prepared = repo::prepare_head_transition(&target, None, "checkpoint restore", None)?;
        (target, prepared, "checkpoint restore")
    } else {
        let (target, prepared) = repo::prepare_undo()?;
        (target, prepared, "undo")
    };
    let target_id = to_io(parse_object_id_hex(&target.snapshot))?;
    let operation_id = prepared.operation_id.clone();
    restore_worktree_to_snapshot(&context.store, &current, &target_id)?;
    // Compare again after restore, then journal the record and refs together.
    repo::publish_prepared(prepared)?;
    Ok(CommandOutput {
        json: json!({"command": command, "mocked": false, "status": "restored",
        "repoId": context.repo_id, "checkpoint": checkpoint_name, "operationId": operation_id,
        "before": context.head, "after": target}),
        human: format!(
            "Restored recorded snapshot {} on lane {} (operation {operation_id})",
            target.snapshot, target.lane
        ),
    })
}

fn init_output() -> io::Result<CommandOutput> {
    // Idempotent-safe: never clobber an existing repository's history.
    if repo::is_initialized() {
        let manifest = repo::load_manifest()?.unwrap_or_else(|| json!({}));
        let repo_id = manifest
            .get("repoId")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        return Ok(CommandOutput {
            json: json!({
                "command": "init",
                "mocked": false,
                "repoId": repo_id,
                "sorrelDir": repo::SORREL_DIR,
                "initialized": true,
                "status": "already_initialized"
            }),
            human: format!("Sorrel repository {repo_id} already initialized in .sorrel"),
        });
    }
    // A leftover MERGE_STATE without a manifest belongs to an unknown merge;
    // never publish a fresh HEAD underneath it.
    refuse_during_pending_merge("initializing")?;

    fs::create_dir_all(repo::sorrel_dir().join(repo::SLICES_DIR))?;
    fs::create_dir_all(repo::registry_dir(repo::LANES_DIR))?;
    fs::create_dir_all(repo::registry_dir(repo::STACKS_DIR))?;
    fs::create_dir_all(repo::heads_dir())?;

    let store = to_io(FileObjectStore::new(repo::object_store_root()))?;

    // The initial HEAD is an empty (unborn) tree. Build it directly from an
    // empty tree object instead of materializing a directory, so init touches
    // no temp scratch and never risks recursing into `.sorrel/`.
    let repo_id = repo::generate_repo_id();
    let created_at = repo::now_rfc3339();
    let mut options = SnapshotOptions::new(repo_id.clone());
    options.created_at = created_at.clone();
    options.message = Some("initial snapshot".to_owned());
    let empty_tree = to_io(write_tree(&store, Vec::new()))?;
    let snapshot = to_io(write_snapshot(&store, empty_tree.id, options))?;
    let head_snapshot = snapshot.id.to_hex();

    let manifest = repo::build_manifest(&repo_id, &created_at);
    repo::write_manifest(&manifest)?;
    // write_head also seeds `.sorrel/heads/<default-lane>`.
    repo::write_head_action(
        &repo::Head {
            lane: repo::DEFAULT_LANE_ID.to_owned(),
            snapshot: head_snapshot.clone(),
        },
        "init",
    )?;
    // Register the default lane so `lane list` has an entry after init.
    let default_lane = json!({
        "kind": "Lane",
        "id": repo::DEFAULT_LANE_ID,
        "name": repo::DEFAULT_LANE_NAME,
        "baseSnapshot": { "kind": "Snapshot", "id": head_snapshot },
        "headSnapshot": { "kind": "Snapshot", "id": head_snapshot },
        "createdAt": created_at,
    });
    repo::write_registry_entry(repo::LANES_DIR, repo::DEFAULT_LANE_ID, &default_lane)?;

    Ok(CommandOutput {
        json: json!({
            "command": "init",
            "mocked": false,
            "repoId": repo_id,
            "sorrelDir": repo::SORREL_DIR,
            "initialized": true,
            "status": "initialized",
            "createdAt": created_at,
            "defaultLane": { "id": repo::DEFAULT_LANE_ID, "name": repo::DEFAULT_LANE_NAME },
            "headSnapshot": { "kind": "Snapshot", "id": head_snapshot }
        }),
        human: format!(
            "Initialized Sorrel repository {repo_id} in .sorrel\n\nNext steps:\n  1. Add or edit files\n  2. Review them with `sorrel status` and `sorrel diff`\n  3. Record them with `sorrel change create -m \"Describe the change\"`"
        ),
    })
}

fn status_output() -> io::Result<CommandOutput> {
    let Some(manifest) = repo::load_manifest()? else {
        return Ok(CommandOutput {
            json: json!({
                "command": "status",
                "mocked": false,
                "sorrelDir": repo::SORREL_DIR,
                "initialized": false,
                "status": "uninitialized",
                "currentLane": null,
                "headSnapshot": null
            }),
            human: "Sorrel workspace is not initialized; run `sorrel init`".to_owned(),
        });
    };

    let repo_id = manifest
        .get("repoId")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let head = repo::load_head()?;
    let lane = head
        .as_ref()
        .map(|head| head.lane.clone())
        .unwrap_or_else(|| repo::DEFAULT_LANE_ID.to_owned());
    let head_snapshot = head
        .as_ref()
        .map(|head| head.snapshot.clone())
        .filter(|snapshot| !snapshot.is_empty());

    // Real working-tree dirty detection: snapshot the current tree (minus
    // `.sorrel/`) and diff it against HEAD.
    let store = to_io(FileObjectStore::new(repo::object_store_root()))?;
    let merge_in_progress = repo::merge_in_progress();
    // A damaged MERGE_STATE (directory, symlink) still blocks writers as a
    // pending merge, but has no conflicts to count. Report it instead of
    // failing, so status keeps describing the working tree.
    let merge_state_error =
        (merge_in_progress && !merge_state_is_regular_file()).then_some(MERGE_STATE_NOT_REGULAR);
    let conflicts = if merge_in_progress && merge_state_error.is_none() {
        let merge_result = repo::load_merge_state()?
            .ok_or_else(|| io::Error::other("MERGE_STATE has no merge result id"))?;
        let merge_result_id = merge_result
            .parse::<ObjectId>()
            .map_err(|_| io::Error::other("invalid merge result id in MERGE_STATE"))?;
        to_io(read_merge_result(&store, &merge_result_id))?
            .conflicts
            .len()
    } else {
        0
    };

    let (mut worktree_json, dirty, status_label) = match head.as_ref().and_then(|head| {
        head_snapshot_id(head)
            .transpose()
            .map(|id| id.map(|id| (head, id)))
    }) {
        Some(result) => {
            let (_, base_id) = result?;
            let mut stat_cache = repo::load_stat_cache();
            let preview = StatusPreview::new(&store)?;
            let current =
                materialize_worktree(&preview, &repo_id, None, &[], Some(&mut stat_cache))?;
            let diff = to_io(snapshot_diff(&preview, &base_id, &current))?;
            // Changed paths may reference preview-only blobs. Keep cache entries
            // only for unchanged files whose content remains in the durable store.
            for change in &diff.changes {
                let path = change
                    .path
                    .iter()
                    .map(|part| part.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                stat_cache.remove(&path);
            }
            preview.close()?;
            repo::save_stat_cache(&stat_cache)?;
            let (changes, total) = diff_json(&diff);
            let dirty = total > 0;
            (
                json!({ "dirty": dirty, "changes": changes, "conflicts": conflicts, "mergeInProgress": merge_in_progress }),
                dirty,
                if dirty { "dirty" } else { "clean" },
            )
        }
        None => (
            json!({ "dirty": false, "changes": json!({"added": [], "modified": [], "deleted": []}), "conflicts": conflicts, "mergeInProgress": merge_in_progress }),
            false,
            "clean",
        ),
    };

    let mut human = if dirty {
        format!("Sorrel repository {repo_id} on lane {lane}: dirty")
    } else {
        format!("Sorrel repository {repo_id} on lane {lane}: clean")
    };
    if let Some(error) = merge_state_error {
        worktree_json["mergeStateError"] = json!(error);
        human.push_str(&format!("; {error}"));
    } else if merge_in_progress {
        human.push_str(&format!(
            "; merge in progress ({conflicts} pending conflict(s)); use `sorrel merge --continue` or `sorrel merge --abort`"
        ));
    }
    if dirty {
        human.push_str(&status_changes_human(
            &worktree_json["changes"],
            merge_in_progress,
        ));
    }

    Ok(CommandOutput {
        json: json!({
            "command": "status",
            "mocked": false,
            "repoId": repo_id,
            "sorrelDir": repo::SORREL_DIR,
            "initialized": true,
            "status": status_label,
            "currentLane": { "kind": "Lane", "id": lane },
            "headSnapshot": head_snapshot
                .as_ref()
                .map(|id| json!({ "kind": "Snapshot", "id": id }))
                .unwrap_or(Value::Null),
            "worktree": worktree_json
        }),
        human,
    })
}

/// Refuses commands that would move HEAD or record outside the merge flow
/// while a conflicted merge is pending; its MERGE_STATE would otherwise
/// describe a different HEAD than the one `merge --continue/--abort` acts on.
fn refuse_during_pending_merge(action: &str) -> io::Result<()> {
    if repo::merge_in_progress() {
        return Err(io::Error::other(format!(
            "a merge is in progress; finish it with `sorrel merge --continue` or `sorrel merge --abort` before {action}"
        )));
    }
    Ok(())
}

fn change_create_output(args: ChangeCreateArgs) -> io::Result<CommandOutput> {
    let Some(manifest) = repo::load_manifest()? else {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    };
    let repo_id = manifest
        .get("repoId")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();

    let head = repo::load_head()?.ok_or_else(|| io::Error::other("missing HEAD pointer"))?;
    let base_id =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    let store = to_io(FileObjectStore::new(repo::object_store_root()))?;

    if args.paths.is_empty() {
        refuse_during_pending_merge("recording a change")?;
    }
    let mut stat_cache = repo::load_stat_cache();
    let new_snapshot = if args.paths.is_empty() {
        materialize_worktree(
            &store,
            &repo_id,
            Some(args.message.clone()),
            &[base_id],
            Some(&mut stat_cache),
        )?
    } else {
        if repo::merge_in_progress() {
            return Err(io::Error::other(
                "cannot selectively record during a pending merge; use `sorrel merge --continue`",
            ));
        }
        let mut options = SnapshotOptions::new(repo_id);
        options.created_at = repo::now_rfc3339();
        options.message = Some(args.message.clone());
        options.parents = vec![ObjectRef::new(ObjectKind::Snapshot, base_id)];
        to_io(
            sorrel_core::materialize_workspace_snapshot_paths_with_registry(
                &store,
                Path::new("."),
                &base_id,
                &args.paths,
                Some(&mut stat_cache),
                options,
                Some(&repo::registry_dir(repo::SECRETS_DIR)),
            ),
        )?
        .id
    };
    let diff = to_io(snapshot_diff(&store, &base_id, &new_snapshot))?;

    if diff.is_empty() {
        return Err(io::Error::other("no changes to record since HEAD"));
    }

    repo::save_stat_cache(&stat_cache)?;

    let change = to_io(create_change(&store, base_id, new_snapshot, {
        let mut options = ChangeOptions::new(Principal::system(), args.message.clone());
        options.description = args.description.clone();
        options
    }))?;

    let change_id = change.id.to_hex();
    repo::write_head_and_change_action(
        &repo::Head {
            lane: head.lane,
            snapshot: new_snapshot.to_hex(),
        },
        &repo::ChangesIndexEntry {
            snapshot: new_snapshot.to_hex(),
            change: change_id.clone(),
        },
        "change create",
    )?;

    let (changes, total) = diff_json(&change.diff);

    Ok(CommandOutput {
        json: json!({
            "command": "change create",
            "mocked": false,
            "status": "created",
            "object": {
                "kind": "Change",
                "id": change_id,
                "message": args.message,
                "description": args.description,
                "baseSnapshot": { "kind": "Snapshot", "id": base_id.to_hex() },
                "resultingSnapshot": { "kind": "Snapshot", "id": new_snapshot.to_hex() },
                "changedPaths": total,
                "diff": changes
            }
        }),
        human: format!("Created change {change_id} ({total} path(s))"),
    })
}

/// Loaded repository context shared by read-only commands.
struct RepoContext {
    repo_id: String,
    head: repo::Head,
    store: FileObjectStore,
}

/// Loads manifest + HEAD + object store, or errors if uninitialized.
fn open_repo() -> io::Result<RepoContext> {
    let Some(manifest) = repo::load_manifest()? else {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    };
    let repo_id = manifest
        .get("repoId")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let head = repo::load_head()?.ok_or_else(|| io::Error::other("missing HEAD pointer"))?;
    let store = to_io(FileObjectStore::new(repo::object_store_root()))?;
    Ok(RepoContext {
        repo_id,
        head,
        store,
    })
}

fn path_explain_output(path: &Path) -> io::Result<CommandOutput> {
    let root = std::env::current_dir()?;
    let explanation = if repo::is_initialized() {
        repo::load_manifest()?;
        let head = repo::load_head()?.ok_or_else(|| io::Error::other("missing HEAD pointer"))?;
        let store = to_io(FileObjectStore::open_existing(repo::object_store_root()))?;
        let baseline = parse_object_id_hex(&head.snapshot).map_err(io::Error::other)?;
        to_io(sorrel_core::explain_workspace_path_with_registry(
            &store,
            &root,
            Some(&baseline),
            path,
            Some(&repo::registry_dir(repo::SECRETS_DIR)),
        ))?
    } else {
        to_io(sorrel_core::explain_workspace_path_with_registry(
            &sorrel_core::InMemoryObjectStore::new(),
            &root,
            None,
            path,
            Some(&repo::registry_dir(repo::SECRETS_DIR)),
        ))?
    };
    let state = if explanation.included {
        "Included"
    } else {
        "Excluded"
    };
    let fact =
        |value: Option<bool>| value.map_or("unknown", |value| if value { "true" } else { "false" });
    let human = format!("{state}: {}\ntracked={} ignored={} protected={} metadata={} exists={} directory={} supportedType={}", explanation.path.display(), explanation.tracked, explanation.ignored, explanation.protected, explanation.metadata, fact(explanation.exists), fact(explanation.is_directory), fact(explanation.supported_type));
    let mut json = serde_json::to_value(&explanation)?;
    json["command"] = json!("path explain");
    json["mocked"] = json!(false);
    Ok(CommandOutput { json, human })
}

fn diff_output(_args: DiffArgs) -> io::Result<CommandOutput> {
    let context = 3usize;
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    let base_id =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    // Snapshot the current working tree (minus `.sorrel/`) and diff vs HEAD.
    // Diff is a read-only view and does not persist the stat cache.
    let current = materialize_worktree(&store, &repo_id, None, &[], None)?;
    let diff = to_io(snapshot_diff(&store, &base_id, &current))?;

    let base_files = to_io(read_snapshot_files(&store, &base_id))?;
    let current_files = to_io(read_snapshot_files(&store, &current))?;
    let base_modes = snapshot_modes(&store, &base_id)?;
    let current_modes = snapshot_modes(&store, &current)?;

    let mut files_json = Vec::new();
    let mut human = String::new();
    for change in &diff.changes {
        let path = change.path.clone();
        let path_str = path.to_string_lossy().into_owned();
        let kind = match change.kind {
            PathChangeKind::Added => "added",
            PathChangeKind::Modified => "modified",
            PathChangeKind::Deleted => "deleted",
        };

        let old_bytes = base_files.get(&path).map(Vec::as_slice).unwrap_or(&[]);
        let new_bytes = current_files.get(&path).map(Vec::as_slice).unwrap_or(&[]);

        let header = format!("diff --sorrel {path_str} ({kind})\n");
        let (mut file_json, mut file_human) = match (
            std::str::from_utf8(old_bytes),
            std::str::from_utf8(new_bytes),
        ) {
            (Ok(old_text), Ok(new_text)) => {
                let hunks = linediff::hunks(old_text, new_text, context);
                let rendered = linediff::render_unified(&hunks);
                let hunks_json: Vec<Value> = hunks
                    .iter()
                    .map(|hunk| {
                        json!({
                            "oldStart": hunk.old_start,
                            "oldLen": hunk.old_len,
                            "newStart": hunk.new_start,
                            "newLen": hunk.new_len,
                            "lines": hunk.lines.iter().map(|line| {
                                let mut value = json!({
                                    "kind": match line.kind {
                                        linediff::LineKind::Context => "context",
                                        linediff::LineKind::Added => "added",
                                        linediff::LineKind::Removed => "removed",
                                    },
                                    "text": line.text,
                                });
                                match line.line_ending {
                                    linediff::LineEnding::Lf => {},
                                    linediff::LineEnding::CrLf => value["lineEnding"] = json!("crlf"),
                                    linediff::LineEnding::None => value["lineEnding"] = json!("none"),
                                }
                                value
                            }).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                (
                    json!({ "path": path_str, "kind": kind, "binary": false, "hunks": hunks_json }),
                    format!("{header}{rendered}"),
                )
            }
            _ => (
                json!({ "path": path_str, "kind": kind, "binary": true, "hunks": [] }),
                format!(
                    "{header}{}",
                    if old_bytes == new_bytes {
                        ""
                    } else {
                        "Binary file changed\n"
                    }
                ),
            ),
        };

        let old_mode = base_modes.get(&path).copied();
        let new_mode = current_modes.get(&path).copied();
        file_json["oldMode"] = json!(old_mode);
        file_json["newMode"] = json!(new_mode);
        if old_mode != new_mode {
            let mut mode_lines = String::new();
            if let Some(mode) = old_mode {
                mode_lines.push_str(&format!("old mode {mode}\n"));
            }
            if let Some(mode) = new_mode {
                mode_lines.push_str(&format!("new mode {mode}\n"));
            }
            file_human.insert_str(header.len(), &mode_lines);
        }
        files_json.push(file_json);
        human.push_str(&file_human);
    }

    if files_json.is_empty() {
        human = "No changes against HEAD".to_owned();
    }

    Ok(CommandOutput {
        json: json!({
            "command": "diff",
            "mocked": false,
            "repoId": repo_id,
            "baseSnapshot": { "kind": "Snapshot", "id": base_id.to_hex() },
            "files": files_json
        }),
        human: human.trim_end().to_owned(),
    })
}

fn snapshot_modes(
    store: &impl ObjectStore,
    snapshot: &ObjectId,
) -> io::Result<BTreeMap<PathBuf, &'static str>> {
    fn collect(
        store: &impl ObjectStore,
        tree: &ObjectId,
        modes: &mut BTreeMap<PathBuf, &'static str>,
    ) -> io::Result<()> {
        for entry in to_io(read_tree(store, tree))?.entries {
            modes.insert(
                entry.path,
                match entry.mode {
                    EntryMode::Normal => "normal",
                    EntryMode::Executable => "executable",
                    EntryMode::Directory => "directory",
                },
            );
            if entry.object.kind == ObjectKind::Tree {
                collect(store, &entry.object.id, modes)?;
            }
        }
        Ok(())
    }
    let mut modes = BTreeMap::new();
    collect(
        store,
        &to_io(read_snapshot(store, snapshot))?.root_tree.id,
        &mut modes,
    )?;
    Ok(modes)
}

fn log_output(args: LogArgs) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;

    // Walk snapshot ancestry from HEAD. Each `change create` materializes a
    // resulting snapshot whose first parent is the prior HEAD snapshot, so the
    // first-parent chain reconstructs history back to the initial snapshot.
    let head_snapshot =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    // Optional index: missing/corrupt entries never break log (pre-index repos,
    // initial snapshot, etc.).
    let changes_index = repo::load_changes_index();

    let mut entries: Vec<Value> = Vec::new();
    let mut human = String::new();
    let mut current = Some(head_snapshot);
    let mut seen = std::collections::BTreeSet::new();

    while let Some(snapshot_id) = current {
        if !seen.insert(snapshot_id.to_hex()) {
            break;
        }
        let snapshot = to_io(read_snapshot(&store, &snapshot_id))?;
        // The initial snapshot has no parents and no message we treat as a change.
        let parent = snapshot.parents.first().map(|parent| parent.id);

        if let Some(snapshot_message) = snapshot.message.clone() {
            let is_initial = parent.is_none();
            let snapshot_hex = snapshot_id.to_hex();

            // Prefer Change metadata from the index when available; fall back to
            // the snapshot message/timestamp (e.g. initial snapshot, pre-index).
            // Load via the object store + JSON so a missing typed reader never
            // breaks log; failed lookups degrade to the snapshot-only shape.
            let entry = match load_indexed_change(&store, &changes_index, &snapshot_hex) {
                Some(change) => json!({
                    "snapshot": { "kind": "Snapshot", "id": snapshot_hex },
                    "change": { "kind": "Change", "id": change.id },
                    "author": change.author,
                    "message": change.message,
                    "createdAt": change
                        .created_at
                        .unwrap_or_else(|| snapshot.created_at.clone()),
                    "root": is_initial,
                }),
                None => json!({
                    "snapshot": { "kind": "Snapshot", "id": snapshot_hex },
                    "change": Value::Null,
                    "author": Value::Null,
                    "message": snapshot_message,
                    "createdAt": snapshot.created_at,
                    "root": is_initial,
                }),
            };
            entries.push(entry);
        }

        if let Some(limit) = args.limit {
            if entries.len() >= limit {
                break;
            }
        }
        current = parent;
    }

    for entry in &entries {
        human.push_str(&format_log_entry_human(entry));
        human.push('\n');
    }
    if entries.is_empty() {
        human = "No history yet".to_owned();
    }

    Ok(CommandOutput {
        json: json!({
            "command": "log",
            "mocked": false,
            "repoId": repo_id,
            "count": entries.len(),
            "entries": entries
        }),
        human: human.trim_end().to_owned(),
    })
}

/// Formats one `log` entry for human output.
///
/// Indexed changes: short change id, author, timestamp, message, short snapshot.
/// Unindexed snapshots (e.g. initial): short snapshot id and message, as before.
fn format_log_entry_human(entry: &Value) -> String {
    let snapshot_id = entry["snapshot"]["id"].as_str().unwrap_or_default();
    let message = entry["message"].as_str().unwrap_or_default();
    let short_snapshot = &snapshot_id[..snapshot_id.len().min(12)];

    if let Some(change_id) = entry["change"]["id"].as_str() {
        let author = entry["author"].as_str().unwrap_or_default();
        let created_at = entry["createdAt"].as_str().unwrap_or_default();
        let short_change = &change_id[..change_id.len().min(12)];
        format!("{short_change}  {author}  {created_at}  {message}  ({short_snapshot})")
    } else {
        format!("{short_snapshot}  {message}")
    }
}

/// Change metadata resolved through `.sorrel/changes.index` + the object store.
struct IndexedChange {
    id: String,
    author: String,
    message: String,
    /// Change objects don't carry a timestamp in the engine schema; log falls
    /// back to the snapshot's `createdAt` when this is absent.
    created_at: Option<String>,
}

/// Looks up `snapshot_hex` in the index and loads Change fields from the store.
///
/// Returns `None` when the index has no entry, the change id is invalid, the
/// object is missing/unreadable, or required fields are absent — never errors.
fn load_indexed_change(
    store: &FileObjectStore,
    index: &std::collections::BTreeMap<String, String>,
    snapshot_hex: &str,
) -> Option<IndexedChange> {
    let change_hex = index.get(snapshot_hex)?;
    let change_id = change_hex.parse::<ObjectId>().ok()?;
    let bytes = store.read(&change_id).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let message = json_field_str(&value, "message", "message")?.to_owned();
    let created_at = json_field_str(&value, "created_at", "createdAt").map(str::to_owned);
    let author = author_from_change_json(&value)?;
    Some(IndexedChange {
        id: change_hex.clone(),
        author,
        message,
        created_at,
    })
}

fn json_field_str<'a>(value: &'a Value, snake: &str, camel: &str) -> Option<&'a str> {
    value
        .get(snake)
        .or_else(|| value.get(camel))
        .and_then(Value::as_str)
}

fn author_from_change_json(value: &Value) -> Option<String> {
    match value.get("author") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Object(map)) => {
            let kind = map
                .get("kind")
                .or_else(|| map.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let id = map.get("id").and_then(Value::as_str).unwrap_or_default();
            Some(format!("{kind}:{id}"))
        }
        _ => None,
    }
}

fn change_list_output() -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;

    // Walk the snapshot DAG from HEAD; each non-root snapshot corresponds to a
    // recorded change (same traversal as `log`, surfaced as change objects).
    let head_snapshot =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    let mut objects: Vec<Value> = Vec::new();
    let mut human = String::new();
    let mut current = Some(head_snapshot);
    let mut seen = std::collections::BTreeSet::new();

    while let Some(snapshot_id) = current {
        if !seen.insert(snapshot_id.to_hex()) {
            break;
        }
        let snapshot = to_io(read_snapshot(&store, &snapshot_id))?;
        let parent = snapshot.parents.first().map(|parent| parent.id);

        // The initial (parentless) snapshot is not a change.
        if let (Some(message), Some(base)) = (snapshot.message.clone(), parent) {
            objects.push(json!({
                "kind": "Change",
                "message": message,
                "createdAt": snapshot.created_at,
                "baseSnapshot": { "kind": "Snapshot", "id": base.to_hex() },
                "resultingSnapshot": { "kind": "Snapshot", "id": snapshot_id.to_hex() },
            }));
        }
        current = parent;
    }

    for object in &objects {
        let id = object["resultingSnapshot"]["id"]
            .as_str()
            .unwrap_or_default();
        let message = object["message"].as_str().unwrap_or_default();
        human.push_str(&format!("{}  {message}\n", &id[..id.len().min(12)]));
    }
    if objects.is_empty() {
        human = "No changes recorded yet".to_owned();
    }

    Ok(CommandOutput {
        json: json!({
            "command": "change list",
            "mocked": false,
            "repoId": repo_id,
            "count": objects.len(),
            "objects": objects
        }),
        human: human.trim_end().to_owned(),
    })
}

fn lane_create_output(args: LaneCreateArgs) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    let base_id =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    // A new lane branches from the current HEAD snapshot (base == head == HEAD).
    let mut options = LaneOptions::new(
        args.name.clone(),
        base_id,
        base_id,
        Principal::system(),
        Visibility::Private,
    );
    options.created_at = repo::now_rfc3339();
    let lane = to_io(create_lane(&store, options))?;
    let lane_id = lane.id.to_hex();
    let head_snapshot = base_id.to_hex();

    // Persist a lane registry entry: name -> lane object id + per-lane HEAD.
    let entry = json!({
        "kind": "Lane",
        "id": lane_id,
        "name": lane.name,
        "baseSnapshot": { "kind": "Snapshot", "id": head_snapshot },
        "headSnapshot": { "kind": "Snapshot", "id": head_snapshot },
        "createdAt": lane.created_at,
    });
    repo::write_registry_entry(repo::LANES_DIR, &lane_id, &entry)?;
    // Seed the new lane's independent head pointer at the current HEAD snapshot.
    repo::ensure_heads_migrated()?;
    repo::write_lane_head_action(&lane_id, &head_snapshot, "lane create")?;

    Ok(CommandOutput {
        json: json!({
            "command": "lane create",
            "mocked": false,
            "status": "created",
            "repoId": repo_id,
            "object": entry
        }),
        human: format!("Created lane {} ({lane_id})", args.name),
    })
}

fn stack_create_output(args: StackCreateArgs) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    let tip =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    let mut options = StackOptions::new(
        args.name.clone(),
        tip,
        tip,
        Principal::system(),
        Visibility::Private,
    );
    options.created_at = repo::now_rfc3339();
    options.description = args.description.clone();
    let stack = to_io(create_stack(&store, options))?;
    let stack_id = stack.id.to_hex();

    let entry = json!({
        "kind": "Stack",
        "id": stack_id,
        "name": stack.name,
        "baseSnapshot": { "kind": "Snapshot", "id": tip.to_hex() },
        "headSnapshot": { "kind": "Snapshot", "id": tip.to_hex() },
        "description": stack.description,
        "createdAt": stack.created_at,
    });
    fs::create_dir_all(repo::registry_dir(repo::STACKS_DIR))?;
    repo::write_registry_entry(repo::STACKS_DIR, &stack_id, &entry)?;

    Ok(CommandOutput {
        json: json!({
            "command": "stack create",
            "mocked": false,
            "status": "created",
            "repoId": repo_id,
            "object": entry
        }),
        human: format!("Created stack {} ({stack_id})", args.name),
    })
}

fn stack_list_output() -> io::Result<CommandOutput> {
    let RepoContext { repo_id, .. } = open_repo()?;
    let entries = repo::list_registry_entries(repo::STACKS_DIR).unwrap_or_default();
    let mut human = String::new();
    for entry in &entries {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or("?");
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("?");
        human.push_str(&format!("{name}  {id}\n"));
    }
    if human.is_empty() {
        human.push_str("(no stacks)\n");
    }
    Ok(CommandOutput {
        json: json!({
            "command": "stack list",
            "mocked": false,
            "repoId": repo_id,
            "count": entries.len(),
            "objects": entries,
        }),
        human: human.trim_end().to_owned(),
    })
}

fn stack_show_output(args: StackShowArgs) -> io::Result<CommandOutput> {
    let RepoContext { repo_id, store, .. } = open_repo()?;
    let id = to_io(parse_object_id_hex(&args.stack_id))?;
    let stack = to_io(read_stack(&store, &id))?;
    let object = json!({
        "kind": "Stack",
        "id": stack.id.to_hex(),
        "name": stack.name,
        "baseSnapshot": { "kind": "Snapshot", "id": stack.base_snapshot.id.to_hex() },
        "headSnapshot": { "kind": "Snapshot", "id": stack.head_snapshot.id.to_hex() },
        "changes": stack.changes.iter().map(|c| json!({
            "kind": "Change",
            "id": c.id.to_hex(),
        })).collect::<Vec<_>>(),
        "dependencyStacks": stack.dependency_stacks.iter().map(|s| json!({
            "kind": "Stack",
            "id": s.id.to_hex(),
        })).collect::<Vec<_>>(),
        "description": stack.description,
        "createdAt": stack.created_at,
    });
    Ok(CommandOutput {
        json: json!({
            "command": "stack show",
            "mocked": false,
            "repoId": repo_id,
            "object": object,
        }),
        human: format!(
            "Stack {} ({})\n  base {}\n  head {}",
            stack.name,
            stack.id.to_hex(),
            stack.base_snapshot.id.to_hex(),
            stack.head_snapshot.id.to_hex()
        ),
    })
}

fn lane_list_output() -> io::Result<CommandOutput> {
    let RepoContext { repo_id, head, .. } = open_repo()?;
    repo::ensure_heads_migrated()?;

    let entries = repo::list_registry_entries(repo::LANES_DIR)?;
    let active_lane = head.lane;
    let mut objects = Vec::with_capacity(entries.len());
    let mut human = String::new();

    for entry in entries {
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let head_snapshot = repo::load_lane_head(&id)?.or_else(|| {
            entry
                .get("headSnapshot")
                .and_then(|value| value.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        let active = id == active_lane;
        objects.push(json!({
            "kind": "Lane",
            "id": id,
            "name": name,
            "active": active,
            "headSnapshot": head_snapshot
                .as_ref()
                .map(|snapshot| json!({ "kind": "Snapshot", "id": snapshot }))
                .unwrap_or(Value::Null),
        }));
        let marker = if active { "*" } else { " " };
        let snapshot_label = head_snapshot
            .as_deref()
            .map(|snapshot| &snapshot[..snapshot.len().min(12)])
            .unwrap_or("(none)");
        human.push_str(&format!("{marker} {id}  {name}  {snapshot_label}\n"));
    }

    if objects.is_empty() {
        human = "No lanes recorded".to_owned();
    }

    Ok(CommandOutput {
        json: json!({
            "command": "lane list",
            "mocked": false,
            "repoId": repo_id,
            "activeLane": { "kind": "Lane", "id": active_lane },
            "count": objects.len(),
            "objects": objects,
        }),
        human: human.trim_end().to_owned(),
    })
}

fn lane_switch_output(mut args: LaneSwitchArgs) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    let selector = std::mem::take(&mut args.lane_id);
    args.lane_id = repo::resolve_lane(&selector)?;
    workspace::check_head_lane(&args.lane_id)?;
    refuse_during_pending_merge("switching lanes")?;
    repo::ensure_heads_migrated()?;

    if !repo::lane_exists(&args.lane_id) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("lane `{}` does not exist", args.lane_id),
        ));
    }

    let current_snapshot =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    // Refuse to switch with a dirty working tree so we never lose uncommitted edits.
    if worktree_is_dirty(&store, &repo_id, &current_snapshot)? {
        return Err(io::Error::other(
            "working tree has uncommitted changes; commit or discard them before switching lanes",
        ));
    }

    let target_snapshot_hex = repo::load_lane_head(&args.lane_id)?
        .ok_or_else(|| io::Error::other(format!("lane `{}` has no head snapshot", args.lane_id)))?;
    let target_snapshot = target_snapshot_hex
        .parse::<ObjectId>()
        .map_err(|error| io::Error::other(format!("invalid lane head snapshot id: {error}")))?;

    // Restore target snapshot into the working tree without touching `.sorrel/`.
    // Snapshots never contain `.sorrel`, but restore does not delete extras, so
    // remove paths present in the current HEAD that are absent from the target.
    let prepared = repo::prepare_head_transition(
        &repo::Head {
            lane: args.lane_id.clone(),
            snapshot: target_snapshot_hex.clone(),
        },
        None,
        "lane switch",
        None,
    )?;
    restore_worktree_to_snapshot(&store, &current_snapshot, &target_snapshot)?;
    repo::publish_prepared(prepared)?;

    Ok(CommandOutput {
        json: json!({
            "command": "lane switch",
            "mocked": false,
            "status": "switched",
            "repoId": repo_id,
            "lane": { "kind": "Lane", "id": args.lane_id },
            "headSnapshot": { "kind": "Snapshot", "id": target_snapshot_hex },
        }),
        human: format!(
            "Switched to lane {} at {}",
            lane_label(&selector, &args.lane_id),
            &target_snapshot_hex[..target_snapshot_hex.len().min(12)]
        ),
    })
}

/// Human label for a lane the user selected: the id alone when they typed it,
/// otherwise the typed name followed by the resolved id.
fn lane_label(selector: &str, lane_id: &str) -> String {
    if selector == lane_id {
        lane_id.to_owned()
    } else {
        format!("{selector} ({lane_id})")
    }
}

fn lane_submit_output(args: LaneSubmitArgs) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    let snapshot_id = head_snapshot_id(&head)?
        .ok_or_else(|| io::Error::other("HEAD has no snapshot to submit"))?;
    let source_lane = head.lane;
    let snapshot_hex = snapshot_id.to_hex();

    let remotes = repo::load_remotes()?;
    let (remote_name, remote) = remotes.resolve(Some(&args.remote))?;

    let target_snapshot = repo::load_lane_head(&args.target_lane)?;
    let do_push = args.push && !args.no_push;
    let mut uploaded = 0usize;
    if do_push {
        let push_result = sync::push(&store, &remote, &remote_name, "HEAD", &snapshot_id, None)?;
        uploaded = push_result.uploaded;
        if let Some(target_hex) = target_snapshot.as_deref() {
            let target_id = target_hex.parse::<ObjectId>().map_err(|error| {
                io::Error::other(format!("invalid target lane snapshot id: {error}"))
            })?;
            if target_id != snapshot_id {
                // A diverged target is not reachable from the pushed source snapshot.
                uploaded += sync::upload_snapshot_closure(&store, &remote, &target_id)?;
            }
        }
    }

    let project_id = match args.project_id {
        Some(id) => id,
        None => hub::ensure_project(&remote.url, &args.organization_id, &repo_id)?,
    };

    let title = args
        .title
        .unwrap_or_else(|| format!("Submit {}", repo::lane_display_name(&source_lane)));
    let result = hub::lane_submit_with_target_snapshot(
        &remote,
        &project_id,
        &title,
        &source_lane,
        &snapshot_hex,
        &args.target_lane,
        target_snapshot.as_deref(),
    )?;

    let proposal_id = result
        .proposal
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_owned();
    let status = result
        .proposal
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("open");

    Ok(CommandOutput {
        json: json!({
            "command": "lane submit",
            "mocked": false,
            "status": if result.reused { "reused" } else { "submitted" },
            "remote": remote_name,
            "pushed": do_push,
            "uploaded": uploaded,
            "projectId": result.project_id,
            "proposal": result.proposal,
            "reused": result.reused,
            "lane": { "kind": "Lane", "id": source_lane },
            "snapshot": { "kind": "Snapshot", "id": snapshot_hex },
        }),
        human: format!(
            "{} proposal {proposal_id} ({status}) on project {} via {remote_name}",
            if result.reused { "Reused" } else { "Submitted" },
            result.project_id,
        ),
    })
}

const GIT_WORKTREE_DIFFERS: &str = "Git working tree differs from the imported ref; commit or back up your changes before importing (or explicitly pass --force)";

fn git_import_path(args: &GitImportArgs) -> PathBuf {
    if args.path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        args.path.clone()
    }
}

/// Runs, without creating or writing anything, the checks that would refuse a
/// first import: a pending merge (checked first, so its refusal wins), the
/// Git repository and ref, entries the import cannot represent, and
/// (colocated, without `--force`) uncommitted Git edits.
/// `git_import_output` repeats them under the workspace lock; anything that
/// fails after initialization keeps the new workspace.
fn preflight_first_git_import(args: &GitImportArgs) -> io::Result<()> {
    refuse_during_pending_merge("importing from Git")?;
    let git_path = git_import_path(args);
    let colocated = fs::canonicalize(&git_path)? == fs::canonicalize(".")?;
    let mut options = GitImportOptions::new(&git_path, "git-import-preflight");
    options.git_ref = args.git_ref.clone();
    options.limit = args.limit;
    to_io(validate_git_import(&options))?;
    if colocated && !args.force && to_io(git_worktree_differs_from_ref(&options, Path::new(".")))? {
        return Err(io::Error::other(GIT_WORKTREE_DIFFERS));
    }
    Ok(())
}

fn git_import_output(args: GitImportArgs) -> io::Result<CommandOutput> {
    let git_path = git_import_path(&args);

    let colocated = fs::canonicalize(&git_path)? == fs::canonicalize(".")?;
    refuse_during_pending_merge("importing from Git")?;

    let created_workspace = if !repo::is_initialized() {
        let _ = init_output()?;
        true
    } else {
        false
    };

    let RepoContext {
        store,
        repo_id,
        head,
        ..
    } = open_repo()?;

    if !args.force {
        if repo::git_map_path().is_file() {
            return Err(io::Error::other(
                "`.sorrel/git-map.json` already exists; pass --force to re-import",
            ));
        }
        // Fresh init leaves an empty HEAD while the Git working tree has files —
        // that is expected. Only refuse a dirty tree when the workspace already
        // existed (unrelated uncommitted Sorrel edits).
        if !created_workspace {
            if let Some(base) = head_snapshot_id(&head)? {
                if !(colocated && snapshot_is_empty_root(&store, &base)?)
                    && worktree_is_dirty(&store, &repo_id, &base)?
                {
                    return Err(io::Error::other(
                        "working tree has uncommitted changes; commit, discard, or pass --force",
                    ));
                }
            }
        }
    }

    let mut options = GitImportOptions::new(&git_path, repo_id.clone());
    options.git_ref = args.git_ref.clone();
    options.limit = args.limit;

    let imported = to_io(git_import(&store, options))?;
    let head_hex = imported.head_snapshot.to_hex();

    // A first colocated import must compare against Git's committed tree, not
    // the empty Sorrel HEAD. Newly initialized metadata does not authorize
    // overwriting the checkout's uncommitted work.
    let empty_workspace = head_snapshot_id(&head)?
        .map(|base| snapshot_is_empty_root(&store, &base))
        .transpose()?
        .unwrap_or(true);
    let previous = if empty_workspace && colocated {
        let current = to_io(materialize_workspace_snapshot_with_registry(
            &store,
            ".",
            Some(&imported.head_snapshot),
            None,
            SnapshotOptions::new(repo_id.clone()),
            Some(&repo::registry_dir(repo::SECRETS_DIR)),
        ))?;
        if !args.force
            && !to_io(snapshot_diff(&store, &imported.head_snapshot, &current.id))?.is_empty()
        {
            return Err(io::Error::other(GIT_WORKTREE_DIFFERS));
        }
        current.id
    } else {
        head_snapshot_id(&head)?.unwrap_or(imported.empty_base_snapshot)
    };
    let prepared = repo::prepare_head_transition(
        &repo::Head {
            lane: head.lane,
            snapshot: head_hex.clone(),
        },
        None,
        "git import",
        None,
    )?;
    restore_worktree_to_snapshot(&store, &previous, &imported.head_snapshot)?;

    for commit in &imported.commits {
        repo::append_changes_index(&repo::ChangesIndexEntry {
            snapshot: commit.snapshot_id.to_hex(),
            change: commit.change_id.to_hex(),
        })?;
    }

    let map_value = json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "GitImportMap",
        "ref": args.git_ref,
        "commits": imported
            .commits
            .iter()
            .map(|c| {
                json!({
                    "gitSha": c.git_sha,
                    "snapshot": c.snapshot_id.to_hex(),
                    "change": c.change_id.to_hex(),
                    "message": c.message,
                })
            })
            .collect::<Vec<_>>(),
        "gitToSnapshot": imported
            .git_to_snapshot
            .iter()
            .map(|(sha, id)| (sha.clone(), Value::String(id.to_hex())))
            .collect::<serde_json::Map<String, Value>>(),
    });
    repo::write_json_atomic(&repo::git_map_path(), &map_value)?;

    repo::publish_prepared(prepared)?;

    let count = imported.commits.len();
    Ok(CommandOutput {
        json: json!({
            "command": "git import",
            "mocked": false,
            "status": "imported",
            "repoId": repo_id,
            "createdWorkspace": created_workspace,
            "gitPath": git_path,
            "ref": args.git_ref,
            "limit": args.limit,
            "importedCommits": count,
            "headSnapshot": { "kind": "Snapshot", "id": head_hex },
            "gitMap": repo::GIT_MAP_FILE,
            "commits": imported.commits.iter().map(|c| json!({
                "gitSha": c.git_sha,
                "snapshot": c.snapshot_id.to_hex(),
                "change": c.change_id.to_hex(),
                "message": c.message,
            })).collect::<Vec<_>>(),
        }),
        human: format!(
            "Imported {count} commit(s) from Git ({}) into Sorrel; HEAD → {head_hex}",
            args.git_ref
        ),
    })
}

fn git_export_output(args: GitExportArgs) -> io::Result<CommandOutput> {
    let git_path = if args.path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        args.path.clone()
    };

    let RepoContext {
        store,
        repo_id,
        head,
        ..
    } = open_repo()?;
    // A first export into this checkout's own Git repository writes working
    // files, which would mix into a partial conflict resolution.
    refuse_during_pending_merge("exporting to Git")?;
    git_finish_pending_refresh()?;

    let tip = if let Some(hex) = args.snapshot.as_deref() {
        to_io(parse_object_id_hex(hex))?
    } else {
        head_snapshot_id(&head)?
            .ok_or_else(|| io::Error::other("HEAD has no snapshot to export"))?
    };

    let mut snapshot_to_git: std::collections::BTreeMap<ObjectId, String> =
        std::collections::BTreeMap::new();
    if let Some(map) = load_git_map_fields()? {
        if let Some(obj) = map.git_to_snapshot.as_object() {
            for (sha, snap) in obj {
                if let Some(hex) = snap.as_str() {
                    if let Ok(id) = parse_object_id_hex(hex) {
                        snapshot_to_git.insert(id, sha.clone());
                    }
                }
            }
        }
        if let Some(commits) = map.commits.as_array() {
            for commit in commits {
                let sha = commit.get("gitSha").and_then(Value::as_str);
                let snap = commit.get("snapshot").and_then(Value::as_str);
                if let (Some(sha), Some(hex)) = (sha, snap) {
                    if let Ok(id) = parse_object_id_hex(hex) {
                        snapshot_to_git.insert(id, sha.to_owned());
                    }
                }
            }
        }
    }

    let mut options = GitExportOptions::new(&git_path, tip);
    options.branch = default_git_branch(&git_path, args.branch);
    options.snapshot_to_git = snapshot_to_git;
    let checked_out_tip = git_guard_checked_out_index(&git_path, &options.branch)?;
    if let Some(previous_tip) = &checked_out_tip {
        git_record_pending_refresh(&git_path, &options.branch, previous_tip)?;
    }

    let exported = git_export_recording_refresh(
        git_export_with_force(&store, options, args.force),
        checked_out_tip.is_some(),
    )?;
    let created = exported.commits.iter().filter(|c| c.created).count();

    let commits_json: Vec<Value> = exported
        .commits
        .iter()
        .map(|c| {
            json!({
                "gitSha": c.git_sha,
                "snapshot": c.snapshot_id.to_hex(),
                "message": c.message,
                "created": c.created,
            })
        })
        .collect();

    let git_to_snapshot: serde_json::Map<String, Value> = exported
        .snapshot_to_git
        .iter()
        .map(|(id, sha)| (sha.clone(), Value::String(id.to_hex())))
        .collect();

    let map_value = json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "GitExportMap",
        "branch": exported.branch,
        "commits": commits_json,
        "gitToSnapshot": git_to_snapshot,
    });
    repo::write_json_atomic(&repo::git_map_path(), &map_value)?;
    if let Some(previous_tip) = checked_out_tip {
        git_complete_refresh(
            &git_path,
            &exported.branch,
            &previous_tip,
            &exported.head_git_sha,
        )?;
    }

    Ok(CommandOutput {
        json: json!({
            "command": "git export",
            "mocked": false,
            "status": "exported",
            "repoId": repo_id,
            "gitPath": git_path,
            "branch": exported.branch,
            "tipSnapshot": { "kind": "Snapshot", "id": tip.to_hex() },
            "headGitSha": exported.head_git_sha,
            "exportedCommits": exported.commits.len(),
            "createdCommits": created,
            "gitMap": repo::GIT_MAP_FILE,
            "commits": exported.commits.iter().map(|c| json!({
                "gitSha": c.git_sha,
                "snapshot": c.snapshot_id.to_hex(),
                "message": c.message,
                "created": c.created,
            })).collect::<Vec<_>>(),
        }),
        human: format!(
            "Exported {} snapshot(s) ({} new) to Git branch '{}' at {}; tip {}",
            exported.commits.len(),
            created,
            exported.branch,
            git_path.display(),
            exported.head_git_sha
        ),
    })
}

/// Bidirectional fast-forward sync between the workspace and a mirrored Git
/// branch (colocated `.git` or a separate mirror directory).
///
/// - Git moved, Sorrel did not → import the new commits and fast-forward HEAD.
/// - Sorrel moved, Git did not → export the new snapshots and advance the branch.
/// - Both moved → import the Git tip, park it on lane `git/<branch>`, and ask
///   the user to `sorrel merge` it; the next sync pushes the merge result.
fn git_sync_output(args: GitSyncArgs) -> io::Result<CommandOutput> {
    let git_path = if args.path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        args.path.clone()
    };
    let branch = default_git_branch(&git_path, args.branch);

    let RepoContext {
        store,
        repo_id,
        head,
    } = open_repo()?;
    refuse_during_pending_merge("syncing with Git")?;
    git_finish_pending_refresh()?;
    repo::ensure_heads_migrated()?;
    let head_id = head_snapshot_id(&head)?;

    let sha_map = load_git_sha_map()?;
    let git_tip = git_branch_tip(&git_path, &branch);

    match (git_tip.as_deref(), head_id) {
        (None, None) => Err(io::Error::other(
            "nothing to sync: the Git branch does not exist and Sorrel HEAD is unborn",
        )),
        // Sorrel has history, the Git branch does not exist yet → bootstrap/push.
        (None, Some(tip)) => git_sync_push(&store, &repo_id, &git_path, &branch, tip, &sha_map),
        // Git has history, Sorrel HEAD is unborn → pull everything.
        (Some(tip_sha), None) => {
            let imported = git_sync_import(&store, &repo_id, &git_path, &branch, &sha_map)?;
            write_git_sync_map(&branch, &imported.git_to_snapshot)?;
            git_sync_finish_pull(
                &store,
                &repo_id,
                &head,
                Some(imported.empty_base_snapshot),
                imported.head_snapshot,
                args.force,
            )?;
            Ok(git_sync_pulled_output(
                &repo_id,
                &git_path,
                &branch,
                tip_sha,
                &imported.head_snapshot.to_hex(),
                &imported.commits,
            ))
        }
        (Some(tip_sha), Some(head_snapshot)) => {
            if let Some(&mapped) = sha_map.get(tip_sha) {
                if mapped == head_snapshot {
                    return Ok(CommandOutput {
                        json: json!({
                            "command": "git sync",
                            "mocked": false,
                            "status": "up-to-date",
                            "repoId": repo_id,
                            "gitPath": git_path,
                            "branch": branch,
                            "headSnapshot": { "kind": "Snapshot", "id": head_snapshot.to_hex() },
                            "headGitSha": tip_sha,
                        }),
                        human: format!(
                            "Git mirror up to date (branch '{}' at {})",
                            branch,
                            &tip_sha[..12.min(tip_sha.len())]
                        ),
                    });
                }
                // Sorrel moved past the mapped Git tip → push.
                if to_io(is_descendant(&store, mapped, head_snapshot))? {
                    return git_sync_push(
                        &store,
                        &repo_id,
                        &git_path,
                        &branch,
                        head_snapshot,
                        &sha_map,
                    );
                }
                // The mapped Git tip is ahead of HEAD → fast-forward locally.
                // A parentless empty-root HEAD (fresh `sorrel init`) may be
                // fast-forwarded past even though the histories are unrelated.
                if to_io(is_descendant(&store, head_snapshot, mapped))?
                    || snapshot_is_empty_root(&store, &head_snapshot)?
                {
                    git_sync_finish_pull(
                        &store,
                        &repo_id,
                        &head,
                        Some(head_snapshot),
                        mapped,
                        args.force,
                    )?;
                    return Ok(git_sync_pulled_output(
                        &repo_id,
                        &git_path,
                        &branch,
                        tip_sha,
                        &mapped.to_hex(),
                        &[],
                    ));
                }
                let (lane_id, lane_name) = park_git_lane(&store, &branch, &mapped)?;
                return Ok(git_sync_diverged_output(
                    &repo_id,
                    &git_path,
                    &branch,
                    &head_snapshot,
                    &mapped,
                    &lane_id,
                    &lane_name,
                    0,
                ));
            }

            // The Git tip is unmapped → Git gained new commits; import them.
            let imported = git_sync_import(&store, &repo_id, &git_path, &branch, &sha_map)?;
            write_git_sync_map(&branch, &imported.git_to_snapshot)?;
            let theirs = imported.head_snapshot;
            if to_io(is_descendant(&store, head_snapshot, theirs))?
                || snapshot_is_empty_root(&store, &head_snapshot)?
            {
                git_sync_finish_pull(
                    &store,
                    &repo_id,
                    &head,
                    Some(head_snapshot),
                    theirs,
                    args.force,
                )?;
                Ok(git_sync_pulled_output(
                    &repo_id,
                    &git_path,
                    &branch,
                    tip_sha,
                    &theirs.to_hex(),
                    &imported.commits,
                ))
            } else {
                let (lane_id, lane_name) = park_git_lane(&store, &branch, &theirs)?;
                Ok(git_sync_diverged_output(
                    &repo_id,
                    &git_path,
                    &branch,
                    &head_snapshot,
                    &theirs,
                    &lane_id,
                    &lane_name,
                    imported.commits.len(),
                ))
            }
        }
    }
}

/// True when `id` is a parentless snapshot of an empty tree — the state a
/// fresh `sorrel init` leaves behind. Such a HEAD carries no work, so a pull
/// may fast-forward past it even though the imported history is unrelated.
fn snapshot_is_empty_root(store: &FileObjectStore, id: &ObjectId) -> io::Result<bool> {
    let snapshot = to_io(read_snapshot(store, id))?;
    if !snapshot.parents.is_empty() {
        return Ok(false);
    }
    let tree = to_io(read_tree(store, &snapshot.root_tree.id))?;
    Ok(tree.entries.is_empty())
}

/// Incremental Git → Sorrel import of the mirrored branch; known commits are
/// skipped and new commits are appended to the changes index for `sorrel log`.
fn git_sync_import(
    store: &FileObjectStore,
    repo_id: &str,
    git_path: &Path,
    branch: &str,
    sha_map: &std::collections::BTreeMap<String, ObjectId>,
) -> io::Result<ImportResult> {
    let mut options = GitImportOptions::new(git_path, repo_id.to_owned());
    options.git_ref = format!("refs/heads/{branch}");
    options.known_commits = sha_map.clone();
    let imported = to_io(git_import(store, options))?;
    for commit in &imported.commits {
        repo::append_changes_index(&repo::ChangesIndexEntry {
            snapshot: commit.snapshot_id.to_hex(),
            change: commit.change_id.to_hex(),
        })?;
    }
    Ok(imported)
}

/// Fast-forwards HEAD (and the working tree) to `target` after a pull.
///
/// The working tree is left untouched when it already matches `target`
/// (typical colocated case: the user just committed via Git). It is restored
/// when it cleanly matches `baseline` (typical mirror-directory case). Any
/// other state is an uncommitted-changes error unless `force` is set.
fn git_sync_finish_pull(
    store: &FileObjectStore,
    repo_id: &str,
    head: &repo::Head,
    baseline: Option<ObjectId>,
    target: ObjectId,
    force: bool,
) -> io::Result<()> {
    let prepared = repo::prepare_head_transition(
        &repo::Head {
            lane: head.lane.clone(),
            snapshot: target.to_hex(),
        },
        None,
        "git sync",
        None,
    )?;
    let current = materialize_worktree(store, repo_id, None, &[], None)?;
    let matches_target = to_io(snapshot_diff(store, &target, &current))?.is_empty();
    if !matches_target {
        let clean = match baseline {
            Some(base) => to_io(snapshot_diff(store, &base, &current))?.is_empty(),
            None => false,
        };
        if !clean && !force {
            return Err(io::Error::other(
                "working tree has uncommitted changes; commit or discard them, or pass --force",
            ));
        }
        restore_worktree_to_snapshot(store, &current, &target)?;
    }
    repo::publish_prepared(prepared)
}

/// Exports Sorrel history onto the mirrored Git branch and refreshes the map.
fn git_sync_push(
    store: &FileObjectStore,
    repo_id: &str,
    git_path: &Path,
    branch: &str,
    tip: ObjectId,
    sha_map: &std::collections::BTreeMap<String, ObjectId>,
) -> io::Result<CommandOutput> {
    let snapshot_to_git: std::collections::BTreeMap<ObjectId, String> =
        sha_map.iter().map(|(sha, id)| (*id, sha.clone())).collect();
    let mut options = GitExportOptions::new(git_path, tip);
    options.branch = branch.to_owned();
    options.snapshot_to_git = snapshot_to_git;
    let checked_out_tip = git_guard_checked_out_index(git_path, branch)?;
    if let Some(previous_tip) = &checked_out_tip {
        git_record_pending_refresh(git_path, branch, previous_tip)?;
    }
    let exported =
        git_export_recording_refresh(git_export(store, options), checked_out_tip.is_some())?;

    let mut merged = sha_map.clone();
    for (id, sha) in &exported.snapshot_to_git {
        merged.insert(sha.clone(), *id);
    }
    write_git_sync_map(branch, &merged)?;

    // Colocated checkouts keep the synced branch checked out; refresh the Git
    // index so `git status` stays clean after the ref moved (worktree already
    // matches the exported content). The map is already written because the
    // ref moved; a failed refresh stays recorded for the next sync to finish.
    if let Some(previous_tip) = checked_out_tip {
        git_complete_refresh(git_path, branch, &previous_tip, &exported.head_git_sha)?;
    }

    let created = exported.commits.iter().filter(|c| c.created).count();
    let sha = exported.head_git_sha.clone();
    Ok(CommandOutput {
        json: json!({
            "command": "git sync",
            "mocked": false,
            "status": "pushed",
            "repoId": repo_id,
            "gitPath": git_path,
            "branch": branch,
            "headSnapshot": { "kind": "Snapshot", "id": tip.to_hex() },
            "headGitSha": sha,
            "exportedCommits": exported.commits.len(),
            "createdCommits": created,
            "gitMap": repo::GIT_MAP_FILE,
        }),
        human: format!(
            "Pushed {created} new commit(s) to Git branch '{branch}'; tip {}",
            &sha[..12.min(sha.len())]
        ),
    })
}

fn git_sync_pulled_output(
    repo_id: &str,
    git_path: &Path,
    branch: &str,
    tip_sha: &str,
    head_hex: &str,
    commits: &[ImportedCommit],
) -> CommandOutput {
    CommandOutput {
        json: json!({
            "command": "git sync",
            "mocked": false,
            "status": "pulled",
            "repoId": repo_id,
            "gitPath": git_path,
            "branch": branch,
            "headSnapshot": { "kind": "Snapshot", "id": head_hex },
            "headGitSha": tip_sha,
            "importedCommits": commits.len(),
            "gitMap": repo::GIT_MAP_FILE,
            "commits": commits.iter().map(|c| json!({
                "gitSha": c.git_sha,
                "snapshot": c.snapshot_id.to_hex(),
                "change": c.change_id.to_hex(),
                "message": c.message,
            })).collect::<Vec<_>>(),
        }),
        human: format!(
            "Pulled {} Git commit(s) from branch '{branch}'; HEAD → {}",
            commits.len(),
            &head_hex[..12.min(head_hex.len())]
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn git_sync_diverged_output(
    repo_id: &str,
    git_path: &Path,
    branch: &str,
    ours: &ObjectId,
    theirs: &ObjectId,
    lane_id: &str,
    lane_name: &str,
    imported_commits: usize,
) -> CommandOutput {
    CommandOutput {
        json: json!({
            "command": "git sync",
            "mocked": false,
            "status": "diverged",
            "repoId": repo_id,
            "gitPath": git_path,
            "branch": branch,
            "headSnapshot": { "kind": "Snapshot", "id": ours.to_hex() },
            "theirsSnapshot": { "kind": "Snapshot", "id": theirs.to_hex() },
            "importedCommits": imported_commits,
            "lane": { "kind": "Lane", "id": lane_id, "name": lane_name },
            "gitMap": repo::GIT_MAP_FILE,
        }),
        human: format!(
            "Sorrel and Git histories diverged; Git tip parked on lane {lane_id} ({lane_name}). \
             Run `sorrel merge {lane_id}`, then `sorrel git sync` again."
        ),
    }
}

/// Parks the imported Git tip on lane `git/<branch>` so a divergent mirror can
/// be resolved with a normal `sorrel merge`. Reuses the lane when it exists.
fn park_git_lane(
    store: &FileObjectStore,
    branch: &str,
    theirs: &ObjectId,
) -> io::Result<(String, String)> {
    let name = format!("git/{branch}");
    let theirs_hex = theirs.to_hex();
    repo::ensure_heads_migrated()?;

    for entry in repo::list_registry_entries(repo::LANES_DIR)? {
        if entry.get("name").and_then(Value::as_str) == Some(name.as_str()) {
            if let Some(id) = entry.get("id").and_then(Value::as_str).map(str::to_owned) {
                workspace::check_lane_writer(&id)?;
                let mut updated = entry;
                updated["headSnapshot"] = json!({ "kind": "Snapshot", "id": theirs_hex });
                repo::write_registry_entry(repo::LANES_DIR, &id, &updated)?;
                repo::write_lane_head_action(&id, &theirs_hex, "git sync")?;
                return Ok((id, name));
            }
        }
    }

    let mut options = LaneOptions::new(
        name.clone(),
        *theirs,
        *theirs,
        Principal::system(),
        Visibility::Private,
    );
    options.created_at = repo::now_rfc3339();
    let lane = to_io(create_lane(store, options))?;
    let lane_id = lane.id.to_hex();
    let entry = json!({
        "kind": "Lane",
        "id": lane_id,
        "name": lane.name,
        "baseSnapshot": { "kind": "Snapshot", "id": theirs_hex },
        "headSnapshot": { "kind": "Snapshot", "id": theirs_hex },
        "createdAt": lane.created_at,
    });
    repo::write_registry_entry(repo::LANES_DIR, &lane_id, &entry)?;
    repo::write_lane_head_action(&lane_id, &theirs_hex, "git sync")?;
    Ok((lane_id, name))
}

#[derive(serde::Deserialize)]
struct GitMapFields {
    #[serde(default, rename = "gitToSnapshot")]
    git_to_snapshot: Value,
    #[serde(default)]
    commits: Value,
}

fn load_git_map_fields() -> io::Result<Option<GitMapFields>> {
    if !repo::git_map_path().is_file() {
        return Ok(None);
    }
    // Serde skips legacy `previous` archives iteratively instead of building
    // their recursive Value trees. Keep normal limits on the fields we use.
    serde_json::from_reader(io::BufReader::new(fs::File::open(repo::git_map_path())?))
        .map(Some)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Loads `.sorrel/git-map.json` into a Git SHA → snapshot id map. Reads the
/// `gitToSnapshot` object plus per-commit entries from import/export/sync maps.
fn load_git_sha_map() -> io::Result<std::collections::BTreeMap<String, ObjectId>> {
    let mut map = std::collections::BTreeMap::new();
    let Some(value) = load_git_map_fields()? else {
        return Ok(map);
    };
    if let Some(obj) = value.git_to_snapshot.as_object() {
        for (sha, snap) in obj {
            if let Some(hex) = snap.as_str() {
                if let Ok(id) = parse_object_id_hex(hex) {
                    map.insert(sha.clone(), id);
                }
            }
        }
    }
    if let Some(commits) = value.commits.as_array() {
        for commit in commits {
            let sha = commit.get("gitSha").and_then(Value::as_str);
            let snap = commit.get("snapshot").and_then(Value::as_str);
            if let (Some(sha), Some(hex)) = (sha, snap) {
                if let Ok(id) = parse_object_id_hex(hex) {
                    map.insert(sha.to_owned(), id);
                }
            }
        }
    }
    Ok(map)
}

/// Atomically writes the merged SHA ↔ snapshot map after a sync operation.
fn write_git_sync_map(
    branch: &str,
    map: &std::collections::BTreeMap<String, ObjectId>,
) -> io::Result<()> {
    let git_to_snapshot: serde_json::Map<String, Value> = map
        .iter()
        .map(|(sha, id)| (sha.clone(), Value::String(id.to_hex())))
        .collect();
    let value = json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "GitSyncMap",
        "branch": branch,
        "gitToSnapshot": git_to_snapshot,
    });
    repo::write_json_atomic(&repo::git_map_path(), &value)
}

/// Environment variables that make `git` operate on a repository other than
/// the one in its working directory (for example `GIT_DIR` exported by a Git
/// hook or a wrapper script).
const GIT_REPOSITORY_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_IMPLICIT_WORK_TREE",
];

/// A `git` command for the repository at `git_path` itself, which is the one
/// `git export` writes through libgit2, never one selected by the inherited
/// environment.
fn git_command(git_path: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.current_dir(git_path);
    for name in GIT_REPOSITORY_ENV {
        command.env_remove(name);
    }
    command
}

/// Resolves the full SHA of `refs/heads/<branch>`, or `None` when the branch
/// (or repository) does not exist.
fn git_branch_tip(git_path: &Path, branch: &str) -> Option<String> {
    let output = git_command(git_path)
        .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

/// The branch Git export/sync uses when `--branch` is omitted: the branch
/// checked out in the target repository (so a `master` checkout is not left
/// behind while a new `main` advances), or `main` for a new or detached one.
fn default_git_branch(git_path: &Path, explicit: Option<String>) -> String {
    explicit
        .or_else(|| git_checked_out_branch(git_path))
        .unwrap_or_else(|| "main".to_owned())
}

/// Whether `git_path` is itself a Git repository (a working tree with `.git`,
/// or a bare repository) rather than a plain directory inside some other
/// checkout, which `git` would otherwise resolve by searching upwards.
fn is_git_repository_root(git_path: &Path) -> bool {
    git_path.join(".git").exists()
        || (git_path.join("HEAD").is_file() && git_path.join("objects").is_dir())
}

/// Returns the branch checked out in the repository rooted at `git_path`, if
/// its HEAD is a symbolic ref to `refs/heads/...`. A plain directory inside
/// some other checkout has no checked-out branch of its own.
fn git_checked_out_branch(git_path: &Path) -> Option<String> {
    if !is_git_repository_root(git_path) {
        return None;
    }
    // The full ref name: `--short` abbreviates to `heads/<name>` when a tag of
    // the same name exists.
    let output = git_command(git_path)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let refname = String::from_utf8(output.stdout).ok()?;
    refname
        .trim_end_matches('\n')
        .strip_prefix("refs/heads/")
        .filter(|branch| !branch.is_empty())
        .map(str::to_owned)
}

/// Runs `git` in `git_path`; failing to start Git at all is an error, so the
/// index guard is never skipped silently.
fn git_output(git_path: &Path, args: &[&str]) -> io::Result<std::process::Output> {
    git_command(git_path).args(args).output().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("could not run git in {}: {error}", git_path.display()),
        )
    })
}

/// Runs `git rev-parse <flag>` in `git_path` for a Git directory and returns
/// it as a canonical path (Git prints it relative to `git_path` or absolute).
fn git_rev_parse_dir(git_path: &Path, flag: &str) -> io::Result<PathBuf> {
    let output = git_output(git_path, &["rev-parse", flag])?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "could not locate the Git directory of {} ({})",
            git_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let dir = String::from_utf8_lossy(&output.stdout);
    fs::canonicalize(git_path.join(dir.trim_end_matches('\n')))
}

/// Reads the boolean Git config `key` in `git_path` (after any global
/// `options` such as `--git-dir`); unset is `false`, an unreadable value an
/// error.
fn git_config_bool(git_path: &Path, options: &[&str], key: &str) -> io::Result<bool> {
    let mut args = options.to_vec();
    args.extend(["config", "--bool", key]);
    let output = git_output(git_path, &args)?;
    match output.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&output.stdout).trim() == "true"),
        Some(1) => Ok(false),
        _ => Err(io::Error::other(format!(
            "could not read Git config {key} in {} ({})",
            git_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Reads `path`, or `None` when it does not exist.
fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether `path` exists, without following a symlink there; errors other
/// than "not found" are reported, so a guard never skips what it cannot see.
fn path_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The per-worktree Git directories of the repository whose common Git
/// directory is `common_dir`: the main one first, then every entry under
/// `worktrees/`, locked and prunable ones included. Reading them directly
/// works with every Git version and identifies worktrees by Git directory,
/// not by checkout path. An entry that is not a directory or has no usable
/// `gitdir` backlink is refused: Git may still serve a checkout from it, and
/// export cannot tell which one.
fn git_worktree_dirs(common_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![common_dir.to_path_buf()];
    let entries = match fs::read_dir(common_dir.join("worktrees")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(dirs),
        Err(error) => return Err(error),
    };
    let mut linked = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let backlink = if path.is_dir() {
            read_optional(&path.join("gitdir"))?
        } else {
            None
        };
        if backlink
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
        {
            return Err(io::Error::other(format!(
                "the Git worktree metadata {} has no valid `gitdir` file, so export cannot \
                 tell which checkout uses it; run `git worktree repair` in that checkout, or \
                 `git worktree prune` if it no longer exists, then export again",
                path.display()
            )));
        }
        linked.push(fs::canonicalize(path)?);
    }
    linked.sort();
    dirs.extend(linked);
    Ok(dirs)
}

/// The full ref HEAD points at in the worktree whose Git directory is
/// `git_dir` (also when that branch is unborn), or `None` when it is detached.
fn git_worktree_head_ref(git_path: &Path, git_dir: &Path) -> io::Result<Option<String>> {
    let git_dir_arg = format!("--git-dir={}", git_dir.display());
    let output = git_output(git_path, &[&git_dir_arg, "symbolic-ref", "--quiet", "HEAD"])?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout)
                .trim_end_matches('\n')
                .to_owned(),
        )),
        Some(1) => Ok(None),
        _ => Err(io::Error::other(format!(
            "could not read HEAD of the Git worktree at {} ({})",
            git_dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Describes the checkout that owns the per-worktree Git directory `git_dir`
/// for error messages.
fn describe_git_worktree(git_dir: &Path) -> String {
    // A linked worktree records the path of its `.git` file.
    if let Ok(Some(dot_git)) = read_optional(&git_dir.join("gitdir")) {
        if let Some(worktree) = Path::new(dot_git.trim_end_matches('\n')).parent() {
            return format!("the worktree {}", worktree.display());
        }
    }
    match git_dir.parent() {
        Some(worktree) if git_dir.file_name() == Some(".git".as_ref()) => {
            format!("the worktree {}", worktree.display())
        }
        _ => format!("the Git directory {}", git_dir.display()),
    }
}

/// State files Git keeps in a per-worktree Git directory while an operation
/// is in progress. When it finishes or is aborted, such an operation may
/// rewrite or restore any branch, detached worktrees included (a rebase with
/// `--update-refs`, `git rebase --abort`, `git bisect reset`), so their
/// presence alone refuses an export; their contents are never parsed.
const GIT_OPERATION_STATE: &[(&str, &str)] = &[
    ("rebase-merge", "rebase"),
    ("rebase-apply", "rebase or `git am`"),
    ("update-refs", "rebase"),
    ("sequencer", "cherry-pick or revert sequence"),
    ("MERGE_HEAD", "merge"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("BISECT_START", "bisect"),
    ("BISECT_LOG", "bisect"),
];

/// Refuses while the per-worktree Git directory `git_dir` records a Git
/// operation in progress or a locked index.
fn git_refuse_operation_state(git_dir: &Path) -> io::Result<()> {
    for (marker, operation) in GIT_OPERATION_STATE {
        if path_present(&git_dir.join(marker))? {
            return Err(io::Error::other(format!(
                "a Git {operation} is in progress in {} ({} exists), and finishing or \
                 aborting it may rewrite or restore any branch of that repository; finish \
                 or abort it in Git first, then export again",
                describe_git_worktree(git_dir),
                git_dir.join(marker).display()
            )));
        }
    }
    let lock = git_dir.join("index.lock");
    if path_present(&lock)? {
        return Err(io::Error::other(format!(
            "the Git index of {} is locked ({} exists), so export could not keep it in step \
             with the branch it moves; wait for the Git command using it to finish, or \
             remove the lock if no Git process is running, then export again",
            describe_git_worktree(git_dir),
            lock.display()
        )));
    }
    Ok(())
}

/// Refuses an index the post-move refresh cannot update faithfully: a sparse
/// checkout, or any entry marked skip-worktree, assume-unchanged or unmerged.
/// `git read-tree -m -i` drops those markers on the entries it replaces, so
/// Git would then report files outside the sparse cone as deleted.
fn git_refuse_unusual_index(git_path: &Path, branch: &str) -> io::Result<()> {
    let sparse = git_config_bool(git_path, &[], "core.sparseCheckout")?;
    let entries = git_output(git_path, &["ls-files", "-v", "-z"])?;
    if !entries.status.success() {
        return Err(io::Error::other(format!(
            "could not inspect the Git index in {} ({})",
            git_path.display(),
            String::from_utf8_lossy(&entries.stderr).trim()
        )));
    }
    let marked = entries
        .stdout
        .split(|byte| *byte == 0)
        .any(|entry| !entry.is_empty() && !entry.starts_with(b"H "));
    if sparse || marked {
        return Err(io::Error::other(format!(
            "the Git checkout {} uses sparse checkout or has index entries marked \
             skip-worktree, assume-unchanged or unmerged, which export cannot keep when \
             it moves checked-out branch '{branch}'; pass --branch to update a branch \
             that is not checked out, or restore a full checkout first \
             (`git sparse-checkout disable`, `git update-index --no-skip-worktree` / \
             `--no-assume-unchanged`)",
            git_path.display()
        )));
    }
    Ok(())
}

/// Guards moving `branch` in the Git repository at `git_path`, before any
/// ref moves. Each worktree has its own index; one that still matches the old
/// tip would present the exported change, reversed, as staged changes, and a
/// Git operation in progress could later restore or rewrite the branch. Only
/// the worktree at `git_path` itself is refreshed after the move (see
/// [`git_refresh_checked_out_index`]), so this fails closed, refusing when:
///
/// - `git_path` is a Git administrative directory (`.git`, a directory
///   inside it, or a linked worktree's metadata) rather than a work tree or
///   a bare repository;
/// - any worktree's Git directory, detached ones included, records a Git
///   operation in progress or a locked index (see [`GIT_OPERATION_STATE`]),
///   or a linked worktree has no usable `gitdir` backlink;
/// - the branch is checked out in another worktree, even while unborn there;
/// - in the checkout at `git_path`, sparse checkout is on, an index entry is
///   marked skip-worktree, assume-unchanged or unmerged, or the index has
///   staged changes, intent-to-add entries included.
///
/// Returns the validated tip when the caller must refresh the index after the
/// move; `None` when `git_path` is not an existing repository or no worktree
/// has the branch checked out, or when it is checked out unborn at `git_path`
/// itself (the first checkout in Core then aligns the index).
fn git_guard_checked_out_index(git_path: &Path, branch: &str) -> io::Result<Option<String>> {
    if !git_path.is_dir() {
        return Ok(None);
    }
    // Paths Core would open as an existing repository rather than initialize.
    let looks_like_repository =
        is_git_repository_root(git_path) || path_present(&git_path.join("commondir"))?;
    let probe = match git_output(git_path, &["rev-parse", "--is-inside-git-dir"]) {
        Ok(probe) => probe,
        Err(_) if !looks_like_repository => return Ok(None),
        Err(error) => return Err(error),
    };
    if !probe.status.success() {
        if looks_like_repository {
            return Err(io::Error::other(format!(
                "could not inspect the Git repository at {} ({})",
                git_path.display(),
                String::from_utf8_lossy(&probe.stderr).trim()
            )));
        }
        return Ok(None);
    }
    let inside_git_dir = String::from_utf8_lossy(&probe.stdout).trim() == "true";

    let destination = fs::canonicalize(git_path)?;
    let own_git_dir = git_rev_parse_dir(git_path, "--absolute-git-dir")?;
    let common_dir = git_rev_parse_dir(git_path, "--git-common-dir")?;
    let common_dir_arg = format!("--git-dir={}", common_dir.display());
    let bare = git_config_bool(git_path, &[&common_dir_arg], "core.bare")?;
    if inside_git_dir {
        if !(bare && destination == own_git_dir && own_git_dir == common_dir) {
            return Err(io::Error::other(format!(
                "{} is inside the Git directory {}, not a Git work tree or bare repository; \
                 export to the checkout that uses it instead",
                git_path.display(),
                own_git_dir.display()
            )));
        }
    } else if git_rev_parse_dir(git_path, "--show-toplevel")? != destination {
        // A plain directory inside some other checkout: Core creates a new
        // repository there and never moves that checkout's branches.
        return Ok(None);
    }

    let refname = format!("refs/heads/{branch}");
    let mut checked_out_here = false;
    let mut found_own = false;
    for git_dir in git_worktree_dirs(&common_dir)? {
        git_refuse_operation_state(&git_dir)?;
        found_own |= git_dir == own_git_dir;
        // A bare repository's HEAD names no checkout.
        if bare && git_dir == common_dir {
            continue;
        }
        if git_worktree_head_ref(git_path, &git_dir)?.as_deref() != Some(refname.as_str()) {
            continue;
        }
        if git_dir == own_git_dir {
            checked_out_here = true;
        } else {
            return Err(io::Error::other(format!(
                "Git branch '{branch}' is checked out in {}, whose index export cannot \
                 refresh; switch that worktree to another branch (or remove it with \
                 `git worktree remove`/`git worktree prune`) first, or pass --branch to \
                 update a different branch",
                describe_git_worktree(&git_dir)
            )));
        }
    }
    if !found_own {
        return Err(io::Error::other(format!(
            "the Git directory {} of {} is not among the worktrees of {}, so export cannot \
             check who has '{branch}' checked out",
            own_git_dir.display(),
            git_path.display(),
            common_dir.display()
        )));
    }
    if !checked_out_here {
        return Ok(None);
    }
    let tip = git_output(
        git_path,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{refname}^{{commit}}"),
        ],
    )?;
    if !tip.status.success() {
        return Ok(None);
    }
    let tip = String::from_utf8_lossy(&tip.stdout).trim().to_owned();

    git_refuse_unusual_index(git_path, branch)?;
    // `--ignore-submodules=none` overrides `diff.ignoreSubmodules` and
    // `.gitmodules` settings that would hide staged gitlinks;
    // `--ita-visible-in-index` reports `git add -N` entries, which the
    // refresh would otherwise keep as staged deletions of exported files.
    let status = git_command(git_path)
        .args([
            "diff",
            "--cached",
            "--quiet",
            "--ignore-submodules=none",
            "--ita-visible-in-index",
            &tip,
            "--",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    match status.code() {
        Some(0) => Ok(Some(tip)),
        Some(1) => Err(io::Error::other(format!(
            "the Git index in {} has staged changes (`git add -N` intent-to-add entries \
             included) on checked-out branch '{branch}'; commit or unstage them in Git \
             first (`git reset` keeps the files), or pass --branch to update a different \
             branch",
            git_path.display()
        ))),
        _ => Err(io::Error::other(format!(
            "could not inspect the Git index in {}",
            git_path.display()
        ))),
    }
}

/// `.sorrel/` record of a checked-out Git index that still needs refreshing
/// after export moved its branch. It is written before the ref moves and
/// removed once the refresh succeeds, so an export interrupted in between
/// (the refresh failing, or the process dying) is completed by the next
/// `git export` or `git sync` instead of leaving the Sorrel↔Git map claiming
/// an up-to-date mirror while `git status` shows the change reversed.
const GIT_INDEX_REFRESH_FILE: &str = "git-index-refresh.json";

fn git_index_refresh_path() -> PathBuf {
    repo::sorrel_dir().join(GIT_INDEX_REFRESH_FILE)
}

/// Records, before `branch` moves, that the index of the checkout at
/// `git_path` matches `previous_tip` and must follow the branch.
fn git_record_pending_refresh(git_path: &Path, branch: &str, previous_tip: &str) -> io::Result<()> {
    repo::write_json_atomic(
        &git_index_refresh_path(),
        &json!({
            "schemaVersion": PROTOCOL_VERSION,
            "kind": "GitIndexRefresh",
            "worktree": fs::canonicalize(git_path)?,
            "branch": branch,
            "previousTip": previous_tip,
        }),
    )
}

/// Passes on Core's export result. When it failed, the branch did not move
/// (Core moves the ref last), so a refresh recorded for it is dropped.
fn git_export_recording_refresh<T, E: std::fmt::Display>(
    result: Result<T, E>,
    recorded: bool,
) -> io::Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            if recorded {
                match fs::remove_file(git_index_refresh_path()) {
                    Ok(()) => {}
                    Err(remove) if remove.kind() == io::ErrorKind::NotFound => {}
                    Err(remove) => return Err(remove),
                }
            }
            to_io(Err(error))
        }
    }
}

/// Moves the index at `git_path` from `previous_tip` to `new_tip` (see
/// [`git_refresh_checked_out_index`]) and clears the pending-refresh record.
fn git_complete_refresh(
    git_path: &Path,
    branch: &str,
    previous_tip: &str,
    new_tip: &str,
) -> io::Result<()> {
    git_refresh_checked_out_index(git_path, branch, previous_tip, new_tip)?;
    fs::remove_file(git_index_refresh_path())
}

/// Completes the index refresh an earlier export or sync left pending, before
/// this one compares anything. Nothing is left to do (and the record is
/// cleared) when the branch never moved, is no longer checked out there, or
/// the checkout is gone; otherwise the index moves from the recorded tip to
/// the branch's current tip, and a failure keeps the record and stops.
fn git_finish_pending_refresh() -> io::Result<()> {
    let record_path = git_index_refresh_path();
    let Some(text) = read_optional(&record_path)? else {
        return Ok(());
    };
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is not a valid pending Git index refresh; check `git status` in the Git \
                 checkout Sorrel exports to, then remove that file",
                record_path.display()
            ),
        )
    };
    let record: Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    let field = |name: &str| record.get(name).and_then(Value::as_str).ok_or_else(invalid);
    let (worktree, branch, previous_tip) = (
        Path::new(field("worktree")?),
        field("branch")?,
        field("previousTip")?,
    );
    let refname = format!("refs/heads/{branch}");
    // Running `git` here is required: skipping the refresh would drop it.
    let checked_out = worktree.is_dir()
        && is_git_repository_root(worktree)
        && String::from_utf8_lossy(
            &git_output(worktree, &["symbolic-ref", "--quiet", "HEAD"])?.stdout,
        )
        .trim_end_matches('\n')
            == refname;
    if checked_out {
        let tip = git_output(
            worktree,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{refname}^{{commit}}"),
            ],
        )?;
        if tip.status.success() {
            let tip = String::from_utf8_lossy(&tip.stdout).trim().to_owned();
            return git_complete_refresh(worktree, branch, previous_tip, &tip).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "an earlier Sorrel export moved Git branch '{branch}' but did not \
                         finish refreshing the index of {}: {error}. After fixing it (for \
                         example with `git reset`, which keeps the files), run the command \
                         again",
                        worktree.display()
                    ),
                )
            });
        }
    }
    fs::remove_file(record_path)
}

/// Refreshes the index of the worktree at `git_path` after `branch` moved
/// from `previous_tip` to `new_tip`, so Git does not present the previous
/// tree as staged changes. Only the index changes, never a ref or the working
/// tree, and only while `branch` is still checked out there.
///
/// `git read-tree -m -i <previous> <new>` is an index-only two-tree merge:
/// entries that still match the previous tip take the new commit's version,
/// anything staged after the guard ran is kept, and a staged entry that
/// conflicts with the exported change makes it fail without writing the index.
fn git_refresh_checked_out_index(
    git_path: &Path,
    branch: &str,
    previous_tip: &str,
    new_tip: &str,
) -> io::Result<()> {
    if previous_tip == new_tip || git_checked_out_branch(git_path).as_deref() != Some(branch) {
        return Ok(());
    }
    let output = git_output(git_path, &["read-tree", "-m", "-i", previous_tip, new_tip])?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "updated Git branch '{branch}' to {new_tip}, but could not refresh the Git index \
             in {} ({}); the index was left unchanged, so `git status` there may show the \
             exported change reversed as staged changes. Check `git status` and \
             `git diff --cached`; if '{branch}' is still checked out and nothing else is \
             staged, `git read-tree {new_tip}` updates only the index",
            git_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn merge_output(args: MergeArgs) -> io::Result<CommandOutput> {
    match (args.abort, args.r#continue, args.lane_id.as_deref()) {
        (true, true, _) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "specify either --abort or --continue, not both",
        )),
        (true, false, None) => merge_abort_output(),
        (true, false, Some(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "specify either a lane id or --abort, not both",
        )),
        (false, true, None) => merge_continue_output(&args.resolved),
        (false, true, Some(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "specify either a lane id or --continue, not both",
        )),
        (false, false, Some(lane_id)) => merge_lane_output(lane_id),
        (false, false, None) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing lane id (or pass --abort / --continue)",
        )),
    }
}

fn merge_abort_output() -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;

    if !repo::merge_in_progress() {
        return Err(io::Error::other(
            "no merge in progress (`.sorrel/MERGE_STATE` not found)",
        ));
    }
    require_regular_merge_state()?;

    let head_snapshot =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    let (merge_snapshot, left_in_place) = match plan_merge_abort(&store, &head_snapshot)? {
        AbortPlan::HeadMoved { ours } => {
            // Recording or switching lanes moved HEAD after the merge started;
            // the working tree now belongs to that HEAD, so only drop the
            // stale merge state.
            repo::clear_merge_state()?;
            return Ok(CommandOutput {
                json: json!({
                    "command": "merge",
                    "mocked": false,
                    "status": "aborted",
                    "repoId": repo_id,
                    "headSnapshot": { "kind": "Snapshot", "id": head_snapshot.to_hex() },
                    "workingTree": "unchanged",
                    "leftInPlace": [],
                }),
                human: format!(
                    "Merge state cleared; HEAD ({}) moved since the merge started from {}, so the working tree was left unchanged",
                    &head_snapshot.to_hex()[..12],
                    &ours.to_hex()[..12]
                ),
            });
        }
        AbortPlan::Restore {
            from,
            left_in_place,
        } => (from, left_in_place),
    };
    // Removing merge-added paths must not delete a file that is now a
    // protected secret provider.
    to_io(validate_workspace_snapshot_secrets(
        &store,
        Path::new("."),
        &merge_snapshot,
        &repo::registry_dir(repo::SECRETS_DIR),
    ))?;
    restore_worktree_to_snapshot(&store, &merge_snapshot, &head_snapshot)?;
    repo::clear_merge_state()?;

    let mut human = format!(
        "Merge aborted; restored working tree to {}",
        &head_snapshot.to_hex()[..12]
    );
    if !left_in_place.is_empty() {
        human.push_str(&format!(
            "; this merge was started by an older Sorrel that did not record which files it wrote, so these incoming paths were left in place for review: {}",
            left_in_place.join(", ")
        ));
    }
    Ok(CommandOutput {
        json: json!({
            "command": "merge",
            "mocked": false,
            "status": "aborted",
            "repoId": repo_id,
            "headSnapshot": { "kind": "Snapshot", "id": head_snapshot.to_hex() },
            "workingTree": "restored",
            "leftInPlace": left_in_place,
        }),
        human,
    })
}

/// What `merge --abort` may safely undo.
enum AbortPlan {
    /// HEAD no longer matches the snapshot the merge started from.
    HeadMoved { ours: ObjectId },
    /// Restore the working tree from `from` to HEAD. `left_in_place` lists
    /// incoming paths that may have been written but are not removed.
    Restore {
        from: ObjectId,
        left_in_place: Vec<String>,
    },
}

/// Reads MERGE_STATE and checks it against its stored objects. A conflicted
/// merge applies its tentative snapshot and writes conflict markers without
/// advancing HEAD; restoring from that snapshot to HEAD undoes exactly that,
/// removing paths the merge added while files it never wrote (for example
/// notes created while resolving) stay. Unreadable or inconsistent records
/// are refused with MERGE_STATE and the working tree unchanged.
fn plan_merge_abort(store: &FileObjectStore, head_snapshot: &ObjectId) -> io::Result<AbortPlan> {
    let refuse = |detail: String| {
        io::Error::other(format!(
            "cannot abort: `.sorrel/MERGE_STATE` {detail}; the working tree and merge state were left unchanged"
        ))
    };
    let state = repo::load_merge_state_record()
        .map_err(|error| refuse(format!("is unreadable ({error})")))?
        .ok_or_else(|| refuse("is unreadable (missing mergeResult)".to_owned()))?;
    let parse = |field: &str, value: &str| {
        value
            .parse::<ObjectId>()
            .map_err(|error| refuse(format!("is unreadable (invalid {field}: {error})")))
    };
    let ours = parse("oursSnapshot", &state.ours_snapshot)?;
    let base = parse("baseSnapshot", &state.base_snapshot)?;
    let theirs = parse("theirsSnapshot", &state.theirs_snapshot)?;
    let result_id = parse("mergeResult", &state.merge_result)?;
    let working = state
        .working_snapshot
        .as_deref()
        .map(|id| parse("workingSnapshot", id))
        .transpose()?;

    // Check the whole record before acting on it, so an altered
    // `oursSnapshot` cannot pass for a moved HEAD.
    let result = read_merge_result(store, &result_id)
        .map_err(|error| refuse(format!("names an unreadable merge result ({error})")))?;
    if (
        result.base_snapshot,
        result.ours_snapshot,
        result.theirs_snapshot,
    ) != (base, ours, theirs)
    {
        return Err(refuse("does not match its stored merge result".to_owned()));
    }
    if let Some(working) = &working {
        let parents: Vec<ObjectId> = read_snapshot(store, working)
            .map_err(|error| refuse(format!("names an unreadable tentative snapshot ({error})")))?
            .parents
            .iter()
            .map(|parent| parent.id)
            .collect();
        if parents != [ours, theirs] {
            return Err(refuse(
                "names a tentative snapshot that was not produced by this merge".to_owned(),
            ));
        }
    }

    if ours != *head_snapshot {
        return Ok(AbortPlan::HeadMoved { ours });
    }
    if let Some(working) = working {
        return Ok(AbortPlan::Restore {
            from: working,
            left_in_place: Vec::new(),
        });
    }

    // Older CLIs did not record the tentative snapshot, and some of them did
    // not apply clean incoming changes either, so it is unknown which files
    // the merge wrote. Restore HEAD's tracked files only, report incoming
    // changes instead of deleting them, and refuse to overwrite a file at a
    // path the incoming lane deleted unless it still holds HEAD's bytes: the
    // merge may have deleted it and the user created a new file there. Only
    // comparing against the merge base tells what the incoming lane changed.
    let base_files = to_io(read_snapshot_files(store, &base))?;
    let head_files = to_io(read_snapshot_files(store, head_snapshot))?;
    let theirs_files = to_io(read_snapshot_files(store, &theirs))?;
    let conflict_paths = result
        .conflicts
        .iter()
        .map(|id| read_conflict(store, id).map(|conflict| conflict.path))
        .collect::<Result<std::collections::BTreeSet<_>, _>>();
    let conflict_paths = to_io(conflict_paths)?;
    let mut ambiguous = Vec::new();
    for (path, bytes) in &head_files {
        let deleted_by_incoming = base_files.contains_key(path) && !theirs_files.contains_key(path);
        if !deleted_by_incoming || conflict_paths.contains(path) {
            continue;
        }
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() && fs::read(path)? == *bytes => {}
            Ok(_) => ambiguous.push(path.to_string_lossy().into_owned()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error),
        }
    }
    if !ambiguous.is_empty() {
        return Err(io::Error::other(format!(
            "cannot abort: this merge was started by an older Sorrel that did not record which files it deleted, and these paths the incoming lane deletes now differ from HEAD, so they may be files you created: {}; move them aside and run `sorrel merge --abort` again (the working tree and merge state were left unchanged)",
            ambiguous.join(", ")
        )));
    }
    // Use the snapshot diff so mode-only changes (for example `chmod +x`)
    // count as incoming changes too.
    let incoming_changes = to_io(snapshot_diff(store, &base, &theirs))?;
    let left_in_place = incoming_changes
        .changes
        .into_iter()
        .filter(|change| {
            matches!(
                change.kind,
                PathChangeKind::Added | PathChangeKind::Modified
            )
        })
        .map(|change| change.path)
        .filter(|path| {
            theirs_files.contains_key(path)
                && !head_files.contains_key(path)
                && fs::symlink_metadata(path).is_ok()
        })
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    Ok(AbortPlan::Restore {
        from: *head_snapshot,
        left_in_place,
    })
}

/// Refuses to act on a MERGE_STATE that is not a regular file: it blocks
/// other commands as a pending merge, but cannot describe one.
fn require_regular_merge_state() -> io::Result<()> {
    if fs::symlink_metadata(repo::merge_state_path())?.is_file() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{MERGE_STATE_NOT_REGULAR}. The working tree was left unchanged"
    )))
}

const MERGE_STATE_NOT_REGULAR: &str =
    "`.sorrel/MERGE_STATE` is not a regular file; inspect and remove it manually";

fn merge_state_is_regular_file() -> bool {
    fs::symlink_metadata(repo::merge_state_path()).is_ok_and(|meta| meta.is_file())
}

fn merge_continue_output(resolved: &[PathBuf]) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    repo::ensure_heads_migrated()?;
    if repo::merge_in_progress() {
        require_regular_merge_state()?;
    }

    let state = repo::load_merge_state_record()?.ok_or_else(|| {
        io::Error::other("no merge in progress (`.sorrel/MERGE_STATE` not found)")
    })?;

    if state.ours_snapshot.is_empty() || state.theirs_snapshot.is_empty() {
        return Err(io::Error::other(
            "MERGE_STATE is missing ours/theirs snapshots; abort and re-merge",
        ));
    }

    let ours_id = state
        .ours_snapshot
        .parse::<ObjectId>()
        .map_err(|error| io::Error::other(format!("invalid ours snapshot id: {error}")))?;
    let theirs_id = state
        .theirs_snapshot
        .parse::<ObjectId>()
        .map_err(|error| io::Error::other(format!("invalid theirs snapshot id: {error}")))?;

    let head_id =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;
    if head_id != ours_id {
        return Err(io::Error::other(
            "HEAD moved since the conflicted merge started; abort and re-merge",
        ));
    }

    let merge_result_id = state
        .merge_result
        .parse::<ObjectId>()
        .map_err(|error| io::Error::other(format!("invalid merge result id: {error}")))?;
    let merge_result = to_io(read_merge_result(&store, &merge_result_id))?;
    if merge_result.ours_snapshot != ours_id || merge_result.theirs_snapshot != theirs_id {
        return Err(io::Error::other(
            "MERGE_STATE does not match its stored merge result; abort and re-merge",
        ));
    }
    let mut conflict_paths = std::collections::BTreeSet::new();
    let mut nontext_paths = std::collections::BTreeSet::new();
    for id in &merge_result.conflicts {
        let conflict = to_io(read_conflict(&store, id))?;
        if matches!(
            conflict.conflict_type,
            ConflictType::Binary | ConflictType::ModifyDelete
        ) {
            nontext_paths.insert(conflict.path.clone());
        }
        conflict_paths.insert(conflict.path);
    }
    let mut acknowledged = std::collections::BTreeSet::new();
    for path in resolved {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::Normal(name) => normalized.push(name),
                std::path::Component::CurDir => {}
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--resolved paths must be workspace-relative without parent components",
                    ))
                }
            }
        }
        if !conflict_paths.contains(&normalized) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "--resolved path is not a pending conflict: {}",
                    path.display()
                ),
            ));
        }
        acknowledged.insert(normalized);
    }
    let missing: Vec<_> = nontext_paths
        .difference(&acknowledged)
        .map(|path| path.display().to_string())
        .collect();
    if !missing.is_empty() {
        return Err(io::Error::other(format!("non-text conflicts need explicit acknowledgment: {}; choose each file's contents or deletion, then repeat --resolved <path> for every listed path with --continue", missing.join(", "))));
    }

    let remaining = conflict_marker_paths()?;
    if !remaining.is_empty() {
        return Err(io::Error::other(format!(
            "unresolved conflict markers in: {}; remove markers before --continue",
            remaining.join(", ")
        )));
    }

    let message = if state.message.is_empty() {
        format!("merge {}", state.lane)
    } else {
        state.message.clone()
    };

    let result_snapshot = materialize_worktree(
        &store,
        &repo_id,
        Some(message.clone()),
        &[ours_id, theirs_id],
        None,
    )?;

    let change = to_io(create_change(
        &store,
        ours_id,
        result_snapshot,
        ChangeOptions::new(Principal::system(), message.clone()),
    ))?;

    let result_hex = result_snapshot.to_hex();
    let change_id = change.id.to_hex();
    repo::write_head_and_change_action(
        &repo::Head {
            lane: head.lane,
            snapshot: result_hex.clone(),
        },
        &repo::ChangesIndexEntry {
            snapshot: result_hex.clone(),
            change: change_id.clone(),
        },
        "merge continue",
    )?;
    repo::clear_merge_state()?;

    let (changes, total) = diff_json(&change.diff);
    let lane_id = if state.lane.is_empty() {
        "unknown".to_owned()
    } else {
        state.lane.clone()
    };

    Ok(CommandOutput {
        json: json!({
            "command": "merge",
            "mocked": false,
            "status": "merged",
            "fastForward": false,
            "continued": true,
            "repoId": repo_id,
            "lane": { "kind": "Lane", "id": lane_id },
            "baseSnapshot": { "kind": "Snapshot", "id": state.base_snapshot },
            "oursSnapshot": { "kind": "Snapshot", "id": state.ours_snapshot },
            "theirsSnapshot": { "kind": "Snapshot", "id": state.theirs_snapshot },
            "headSnapshot": { "kind": "Snapshot", "id": result_hex },
            "mergeResult": { "kind": "MergeResult", "id": state.merge_result },
            "change": {
                "kind": "Change",
                "id": change_id,
                "message": message,
                "baseSnapshot": { "kind": "Snapshot", "id": ours_id.to_hex() },
                "resultingSnapshot": { "kind": "Snapshot", "id": result_hex },
                "changedPaths": total,
                "diff": changes,
            },
        }),
        human: format!("Continued merge of {lane_id} ({change_id}; {total} path(s))"),
    })
}

/// Returns sorted worktree paths that still contain Git-style conflict markers.
fn conflict_marker_paths() -> io::Result<Vec<String>> {
    let mut paths = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if name == repo::SORREL_DIR || name == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(&path, out)?;
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            if text.contains("<<<<<<< ours") || text.contains(">>>>>>> theirs") {
                let relative = path
                    .strip_prefix(".")
                    .unwrap_or(path.as_path())
                    .to_string_lossy()
                    .trim_start_matches("./")
                    .to_owned();
                out.push(relative);
            }
        }
        Ok(())
    }
    walk(Path::new("."), &mut paths)?;
    paths.sort();
    Ok(paths)
}

fn merge_lane_output(selector: &str) -> io::Result<CommandOutput> {
    let RepoContext {
        repo_id,
        head,
        store,
    } = open_repo()?;
    repo::ensure_heads_migrated()?;

    if repo::merge_in_progress() {
        return Err(io::Error::other(
            "a merge is already in progress; resolve conflicts or run `sorrel merge --abort`",
        ));
    }

    let lane_id = repo::resolve_lane(selector)?;
    let lane_id = lane_id.as_str();

    if lane_id == head.lane {
        return Err(io::Error::other(format!(
            "cannot merge lane `{lane_id}` into itself"
        )));
    }

    let ours_id =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no base snapshot"))?;

    if worktree_is_dirty(&store, &repo_id, &ours_id)? {
        return Err(io::Error::other(
            "working tree has uncommitted changes; commit or discard them before merging",
        ));
    }

    let theirs_hex = repo::load_lane_head(lane_id)?
        .ok_or_else(|| io::Error::other(format!("lane `{lane_id}` has no head snapshot")))?;
    let theirs_id = theirs_hex
        .parse::<ObjectId>()
        .map_err(|error| io::Error::other(format!("invalid lane head snapshot id: {error}")))?;

    if let Some(layout) = workspace::current() {
        workspace::validate_snapshot_secrets(layout, &store, &theirs_id)?;
    }
    if ours_id == theirs_id {
        return Err(io::Error::other(format!(
            "nothing to merge: active lane and `{lane_id}` already share the same head"
        )));
    }

    let base_id = to_io(merge_base(&store, ours_id, theirs_id))?.ok_or_else(|| {
        io::Error::other(format!(
            "refusing to merge unrelated histories (no merge base with `{lane_id}`)"
        ))
    })?;

    // Fast-forward: active lane has not diverged; just advance to theirs.
    if base_id == ours_id {
        let prepared = repo::prepare_head_transition(
            &repo::Head {
                lane: head.lane,
                snapshot: theirs_hex.clone(),
            },
            None,
            "merge",
            None,
        )?;
        restore_worktree_to_snapshot(&store, &ours_id, &theirs_id)?;
        repo::publish_prepared(prepared)?;

        return Ok(CommandOutput {
            json: json!({
                "command": "merge",
                "mocked": false,
                "status": "merged",
                "fastForward": true,
                "repoId": repo_id,
                "lane": { "kind": "Lane", "id": lane_id },
                "baseSnapshot": { "kind": "Snapshot", "id": base_id.to_hex() },
                "oursSnapshot": { "kind": "Snapshot", "id": ours_id.to_hex() },
                "theirsSnapshot": { "kind": "Snapshot", "id": theirs_hex },
                "headSnapshot": { "kind": "Snapshot", "id": theirs_hex },
                "change": Value::Null,
            }),
            human: format!(
                "Fast-forwarded to {} (merged {})",
                &theirs_hex[..theirs_hex.len().min(12)],
                lane_label(selector, lane_id)
            ),
        });
    }

    let message = format!("merge {lane_id}");
    let mut merge_options =
        MergeOptions::new(Principal::system(), repo_id.clone(), message.clone());
    merge_options.created_at = repo::now_rfc3339();
    let (merge_result, working_snapshot) = to_io(merge_snapshots_with_worktree(
        &store,
        &base_id,
        &ours_id,
        &theirs_id,
        &merge_options,
    ))?;

    let Some(result_snapshot) = merge_result.merged_snapshot else {
        // Apply clean changes before overlaying conflict markers; HEAD stays at ours.
        restore_worktree_to_snapshot(&store, &ours_id, &working_snapshot)?;
        let paths = write_conflict_markers(&store, &merge_result, &base_id, &ours_id, &theirs_id)?;
        repo::write_merge_state_record(&repo::MergeState {
            merge_result: merge_result.id.to_hex(),
            lane: lane_id.to_owned(),
            base_snapshot: base_id.to_hex(),
            ours_snapshot: ours_id.to_hex(),
            theirs_snapshot: theirs_id.to_hex(),
            working_snapshot: Some(working_snapshot.to_hex()),
            message,
        })?;

        let listed = paths.join(", ");
        return Err(io::Error::other(format!(
            "merge conflicts in: {listed}; fix text markers and acknowledge every binary or modify/delete path with `sorrel merge --continue --resolved <path>` (repeat --resolved), or `sorrel merge --abort`"
        )));
    };

    // Clean three-way merge: restore merged tree, advance HEAD, record Change.
    let change = to_io(create_change(
        &store,
        ours_id,
        result_snapshot,
        ChangeOptions::new(Principal::system(), message.clone()),
    ))?;

    let result_hex = result_snapshot.to_hex();
    let change_id = change.id.to_hex();
    let prepared = repo::prepare_head_transition(
        &repo::Head {
            lane: head.lane,
            snapshot: result_hex.clone(),
        },
        Some(&repo::ChangesIndexEntry {
            snapshot: result_hex.clone(),
            change: change_id.clone(),
        }),
        "merge",
        None,
    )?;
    restore_worktree_to_snapshot(&store, &ours_id, &result_snapshot)?;
    repo::publish_prepared(prepared)?;

    let (changes, total) = diff_json(&change.diff);

    Ok(CommandOutput {
        json: json!({
            "command": "merge",
            "mocked": false,
            "status": "merged",
            "fastForward": false,
            "repoId": repo_id,
            "lane": { "kind": "Lane", "id": lane_id },
            "baseSnapshot": { "kind": "Snapshot", "id": base_id.to_hex() },
            "oursSnapshot": { "kind": "Snapshot", "id": ours_id.to_hex() },
            "theirsSnapshot": { "kind": "Snapshot", "id": theirs_hex },
            "headSnapshot": { "kind": "Snapshot", "id": result_hex },
            "mergeResult": { "kind": "MergeResult", "id": merge_result.id.to_hex() },
            "change": {
                "kind": "Change",
                "id": change_id,
                "message": message,
                "baseSnapshot": { "kind": "Snapshot", "id": ours_id.to_hex() },
                "resultingSnapshot": { "kind": "Snapshot", "id": result_snapshot.to_hex() },
                "changedPaths": total,
                "diff": changes,
            },
        }),
        human: format!(
            "Merged {} ({change_id}; {total} path(s))",
            lane_label(selector, lane_id)
        ),
    })
}

/// Writes marker-annotated content into the working tree for every conflicted
/// path of `merge_result` and returns the sorted list of those paths.
///
/// The working tree already contains clean merged changes, so only conflicted
/// paths are touched: content/add-add conflicts get
/// `merge3` marker output, modify/delete keeps whichever side still has the
/// file, and binary conflicts keep ours untouched.
fn write_conflict_markers(
    store: &FileObjectStore,
    merge_result: &sorrel_core::MergeResult,
    base_id: &ObjectId,
    ours_id: &ObjectId,
    theirs_id: &ObjectId,
) -> io::Result<Vec<String>> {
    let base_files = to_io(read_snapshot_files(store, base_id))?;
    let ours_files = to_io(read_snapshot_files(store, ours_id))?;
    let theirs_files = to_io(read_snapshot_files(store, theirs_id))?;
    let empty: Vec<u8> = Vec::new();

    let mut paths = Vec::new();
    for conflict_id in &merge_result.conflicts {
        let conflict = to_io(read_conflict(store, conflict_id))?;
        let path = conflict.path.clone();
        paths.push(path.to_string_lossy().into_owned());

        match conflict.conflict_type {
            ConflictType::Content | ConflictType::AddAdd => {
                let base = base_files.get(&path).unwrap_or(&empty);
                let ours = ours_files.get(&path).unwrap_or(&empty);
                let theirs = theirs_files.get(&path).unwrap_or(&empty);
                if let MergeOutcome::Conflicted {
                    merged_with_markers,
                    ..
                } = merge3(base, ours, theirs)
                {
                    write_worktree_file(&path, &merged_with_markers)?;
                }
            }
            ConflictType::ModifyDelete => {
                // Keep the surviving modified version; when ours deleted the
                // file, resurrect theirs so the conflict is visible.
                if !ours_files.contains_key(&path) {
                    if let Some(theirs) = theirs_files.get(&path) {
                        write_worktree_file(&path, theirs)?;
                    }
                }
            }
            ConflictType::Binary => {}
        }
    }

    paths.sort();
    Ok(paths)
}

/// Writes `bytes` to a repo-relative working-tree path, creating parents.
fn write_worktree_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, bytes)
}

/// Returns true when the working tree differs from `base_snapshot`.
fn worktree_is_dirty(
    store: &FileObjectStore,
    repo_id: &str,
    base_snapshot: &ObjectId,
) -> io::Result<bool> {
    let current = materialize_worktree(store, repo_id, None, &[], None)?;
    let diff = to_io(snapshot_diff(store, base_snapshot, &current))?;
    Ok(!diff.is_empty())
}

/// Restores `target` into the working tree, deleting paths that exist in
/// `current` but not in `target`. Never modifies `.sorrel/`.
fn restore_worktree_to_snapshot(
    store: &FileObjectStore,
    current: &ObjectId,
    target: &ObjectId,
) -> io::Result<()> {
    if let Some(layout) = workspace::current() {
        workspace::validate_snapshot_secrets(layout, store, target)?;
    }
    // Validate the complete object graph before removing any existing file.
    let current_paths = to_io(validate_snapshot_restore(store, current))?;
    let target_paths = to_io(validate_snapshot_restore(store, target))?;
    let current_files = to_io(read_snapshot_files(store, current))?;
    let target_files = to_io(read_snapshot_files(store, target))?;
    let removed: std::collections::BTreeSet<_> = current_files
        .keys()
        .filter(|path| !target_files.contains_key(*path))
        .cloned()
        .collect();
    let mut replaced_directories = Vec::new();
    for path in current_files.keys().chain(target_paths.iter()) {
        for ancestor in path.ancestors().filter(|path| !path.as_os_str().is_empty()) {
            match fs::symlink_metadata(ancestor) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(io::Error::other(format!(
                        "refusing to restore through symlink {}",
                        ancestor.display()
                    )));
                }
                Ok(metadata)
                    if !metadata.is_dir() && ancestor != path && !removed.contains(ancestor) =>
                {
                    return Err(io::Error::other(format!(
                        "restore path is blocked by {}",
                        ancestor.display()
                    )));
                }
                Ok(metadata)
                    if ancestor == path
                        && target_paths.contains(path)
                        && !target_files.contains_key(path)
                        && !metadata.is_dir()
                        && !removed.contains(path) =>
                {
                    return Err(io::Error::other(format!(
                        "restore directory is blocked by an untracked or ignored path: {}",
                        path.display()
                    )));
                }
                Ok(metadata)
                    if ancestor == path
                        && current_files.contains_key(path)
                        && !metadata.is_file() =>
                {
                    return Err(io::Error::other(format!(
                        "tracked file is blocked by {}",
                        path.display()
                    )));
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => return Err(error),
            }
        }
    }
    for path in target_files.keys() {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {
                validate_directory_replacement(path, &removed, &current_paths)?;
                replaced_directories.push(path.clone());
            }
            Ok(metadata) if !metadata.is_file() || !current_files.contains_key(path) => {
                return Err(io::Error::other(format!(
                    "restore would overwrite an untracked or ignored path: {}",
                    path.display()
                )));
            }
            Ok(metadata) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if metadata.nlink() > 1 {
                        return Err(io::Error::other(format!(
                            "restore would modify a hard-linked file: {}",
                            path.display()
                        )));
                    }
                }
                #[cfg(not(unix))]
                let _ = metadata;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error),
        }
    }

    for path in current_files.keys() {
        if !target_files.contains_key(path) {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            remove_empty_parent_dirs(path)?;
        }
    }

    for path in replaced_directories {
        remove_empty_directory_tree(&path)?;
    }

    to_io(restore_snapshot_to_directory(store, target, Path::new(".")))?;
    Ok(())
}

fn validate_directory_replacement(
    path: &Path,
    removed: &std::collections::BTreeSet<PathBuf>,
    current_paths: &std::collections::BTreeSet<PathBuf>,
) -> io::Result<()> {
    // Empty untracked directories carry local state too.
    if !current_paths.contains(path) {
        return Err(io::Error::other(format!(
            "restore would overwrite an untracked or ignored path: {}",
            path.display()
        )));
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        if entry.file_type()?.is_dir() {
            validate_directory_replacement(&child, removed, current_paths)?;
        } else if !entry.file_type()?.is_file() || !removed.contains(&child) {
            return Err(io::Error::other(format!(
                "restore would overwrite an untracked or ignored path: {}",
                child.display()
            )));
        }
    }
    Ok(())
}

fn remove_empty_directory_tree(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        remove_empty_directory_tree(&entry?.path())?;
    }
    fs::remove_dir(path)
}

/// Removes empty parent directories of `path` up to (but not including) `.`.
fn remove_empty_parent_dirs(path: &Path) -> io::Result<()> {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() || dir == Path::new(".") {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => current = dir.parent(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            // Directory not empty or not removable — stop walking up.
            Err(_) => break,
        }
    }
    Ok(())
}

fn slice_create_output(args: SliceCreateArgs) -> io::Result<CommandOutput> {
    let language = if is_js_ts_slice(&args) {
        "javascript/typescript"
    } else {
        "generic"
    };
    let slice = local_slice(&args, language);
    let persisted = workspace_initialized();
    if persisted {
        persist_slice_if_initialized(&args.name, &slice)?;
    }

    Ok(CommandOutput {
        json: json!({
            "command": "slice create",
            "mocked": false,
            "status": "created",
            "persisted": persisted,
            "object": slice
        }),
        human: format!(
            "Created {language} Slice {} ({})",
            args.name,
            if persisted {
                "persisted"
            } else {
                "not persisted: run `sorrel init`"
            }
        ),
    })
}

fn policy_evaluate_output(args: PolicyEvaluateArgs) -> io::Result<CommandOutput> {
    let principal = PrincipalId::parse(&args.principal).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid principal `{}` (expected kind:id)", args.principal),
        )
    })?;
    let resource = ResourceRef::parse(&args.resource).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid resource `{}` (expected scope:id)", args.resource),
        )
    })?;

    let context = PolicyContext::headless_default();
    let core_decision = evaluate(
        &EvaluateInput {
            principal,
            action: args.action.clone(),
            resource: resource.clone(),
            environment: Some(args.environment.clone()),
        },
        &context,
    );

    let status = core_decision.decision.as_str();
    let decision_json = core_decision_to_json(&core_decision, &args);

    Ok(CommandOutput {
        json: json!({
            "command": "policy evaluate",
            "mocked": false,
            "status": status,
            "decision": decision_json
        }),
        human: format!(
            "Policy decision {} on {}:{}: {}",
            args.action, resource.scope, resource.id, status
        ),
    })
}

fn policy_change_apply_output(args: PolicyChangeApplyArgs) -> io::Result<CommandOutput> {
    let change = load_policy_change(&args)?;
    let context = PolicyContext::headless_default();
    let evaluation = evaluate_policy_change(&change, &context);
    let status = evaluation.decision.as_str();

    Ok(CommandOutput {
        json: json!({
            "command": "policy change apply",
            "mocked": false,
            "status": status,
            "trusted": evaluation.trusted,
            "evaluation": {
                "schemaVersion": PROTOCOL_VERSION,
                "kind": "PolicyChangeEvaluation",
                "actor": principal_json(&evaluation.actor),
                "operation": evaluation.operation,
                "decision": status,
                "reason": evaluation.reason,
                "trusted": evaluation.trusted,
                "evaluatedAt": POLICY_EVALUATED_AT,
                "metadata": {
                    "mocked": false,
                    "backend": "sorrel-core"
                }
            },
            "change": policy_change_to_json(&change)
        }),
        human: format!(
            "Policy change {} by {}: {} ({})",
            change.operation,
            change.actor.to_ref(),
            status,
            if evaluation.trusted {
                "trusted"
            } else {
                "untrusted"
            }
        ),
    })
}

fn load_policy_change(args: &PolicyChangeApplyArgs) -> io::Result<PolicyChange> {
    if let Some(path) = &args.file {
        let bytes = fs::read(path)?;
        return serde_json::from_slice(&bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid PolicyChange JSON in {}: {error}", path),
            )
        });
    }

    let actor = args.actor.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "policy change apply requires --file or --actor",
        )
    })?;
    let actor = PrincipalId::parse(actor).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid actor `{}` (expected kind:id)", actor),
        )
    })?;
    let target_principal = args.target_principal.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "inline policy change apply requires --target-principal",
        )
    })?;
    let target = PrincipalId::parse(target_principal).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "invalid target principal `{}` (expected kind:id)",
                target_principal
            ),
        )
    })?;

    Ok(PolicyChange {
        actor,
        operation: args.operation.clone(),
        grant: Some(cli_policy::ProposedGrant {
            principal: target,
            capabilities: if args.capabilities.is_empty() {
                vec!["path.write".to_owned()]
            } else {
                args.capabilities.clone()
            },
            resources: vec![cli_policy::ResourceScope {
                scope: "repo".to_owned(),
                fields: json!({ "ref": "repo_mock_local" })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            }],
        }),
        signatures: args.signatures.clone(),
    })
}

fn core_decision_to_json(
    core_decision: &cli_policy::PolicyDecision,
    args: &PolicyEvaluateArgs,
) -> Value {
    let required_grant = if core_decision.decision == Decision::NeedsGrant {
        json!({
            "kind": "Grant",
            "action": &args.action,
            "resource": {
                "type": core_decision.resource.scope,
                "ref": core_decision.resource.id
            },
            "environment": &args.environment
        })
    } else {
        Value::Null
    };

    json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "PolicyDecision",
        "id": format!("decision_{}", args.action.replace('.', "_")),
        "action": &args.action,
        "subject": principal_json(&core_decision.principal),
        "resource": {
            "type": core_decision.resource.scope,
            "ref": core_decision.resource.id
        },
        "environment": &args.environment,
        "result": core_decision.decision.as_str(),
        "effect": core_decision.decision.effect(),
        "policy": {
            "kind": "Policy",
            "id": "policy_headless_core"
        },
        "matchedRule": {
            "effect": core_decision.decision.effect(),
            "action": &args.action,
            "subjects": [
                core_decision.principal.to_ref()
            ],
            "resources": [
                {
                    "type": core_decision.resource.scope,
                    "ref": core_decision.resource.id
                }
            ],
            "reason": core_decision.reason
        },
        "requiredGrant": required_grant,
        "evaluatedAt": POLICY_EVALUATED_AT,
        "metadata": {
            "mocked": false,
            "backend": "sorrel-core"
        }
    })
}

fn policy_change_to_json(change: &PolicyChange) -> Value {
    json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "PolicyChange",
        "actor": principal_json(&change.actor),
        "operation": change.operation,
        "grant": change.grant.as_ref().map(|grant| json!({
            "principal": principal_json(&grant.principal),
            "capabilities": grant.capabilities,
            "resources": grant.resources.iter().map(resource_scope_json).collect::<Vec<_>>()
        })),
        "signatures": change.signatures
    })
}

fn principal_json(principal: &PrincipalId) -> Value {
    json!({
        "type": principal.kind,
        "ref": principal.to_ref()
    })
}

fn resource_scope_json(scope: &cli_policy::ResourceScope) -> Value {
    let mut value = json!({ "scope": scope.scope });
    if let Some(object) = value.as_object_mut() {
        for (key, field) in &scope.fields {
            object.insert(key.clone(), field.clone());
        }
    }
    value
}

fn grant_create_output(args: GrantCreateArgs) -> io::Result<CommandOutput> {
    let (grant_json, human) = grant_create_real(&args)?;
    Ok(CommandOutput {
        json: grant_json,
        human,
    })
}

/// Persist only an explicitly approved, fully bound secret grant.
fn grant_create_real(args: &GrantCreateArgs) -> io::Result<(Value, String)> {
    use sorrel_cli::secretspec_bridge::{
        load_authority_context, verify_secret_grant_approval, SecretGrantScope,
    };
    let canonical = |values: &[String]| {
        let mut values = values.to_vec();
        values.sort();
        values.dedup();
        values
    };
    let scope = SecretGrantScope {
        action: args.action.clone(),
        agents: canonical(&args.agent),
        workflows: canonical(&args.workflow),
        runners: canonical(&args.runner),
        secret: args.secret.clone(),
        environment: args.environment.clone(),
    };
    let invalid = |error: sorrel_cli::secretspec_bridge::BridgeError| {
        io::Error::new(io::ErrorKind::InvalidInput, error)
    };
    let grant_id = scope.id().map_err(invalid)?;
    if args.request_only {
        return Ok((
            json!({
                "command":"grant create", "mocked":false, "status":"request", "persisted":false,
                "grantId":grant_id, "scope":scope, "proposedGrants":scope.proposals().map_err(invalid)?,
            }),
            format!(
                "Grant request {grant_id}: sign the native proposals with an authorized operator"
            ),
        ));
    }
    let approval = if args.local_demo {
        Some(json!({"mode":"local-demo"}))
    } else if let (Some(context_path), Some(change_path)) =
        (&args.authority_context, &args.policy_change)
    {
        let context = load_authority_context(context_path).map_err(invalid)?;
        let change = serde_json::from_slice(&fs::read(change_path)?).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid native policy change")
        })?;
        if !verify_secret_grant_approval(&scope, &change, &context).map_err(invalid)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native secret grant approval is untrusted, unauthorized, or does not match the requested scope"));
        }
        Some(json!({"mode":"native", "policyChange":change}))
    } else {
        None
    };
    let approved = approval.is_some();
    let status = if approved { "allow" } else { "needs_grant" };
    let grant = json!({
        "schemaVersion":PROTOCOL_VERSION, "kind":"Grant", "id":grant_id,
        "action":scope.action, "resource":{"type":"secret", "ref":scope.secret},
        "environment":scope.environment,
        "access":{
            "agents":scope.agents.iter().map(|id| json!({"kind":"AgentPolicy", "id":id})).collect::<Vec<_>>(),
            "workflows":scope.workflows.iter().map(|id| json!({"kind":"Workflow", "id":id})).collect::<Vec<_>>(),
            "runners":scope.runners.iter().map(|id| json!({"kind":"Runner", "id":id})).collect::<Vec<_>>()
        },
        "scope":scope, "approval":approval,
        "reason":args.reason, "createdAt":repo::now_rfc3339(), "decision":status,
        "metadata":{"mocked":args.local_demo, "backend":if args.local_demo {"local-demo"} else {"native-authority"}}
    });
    let persisted = approved && repo::is_initialized();
    if persisted {
        repo::write_registry_entry(repo::GRANTS_DIR, &grant_id, &grant)?;
    }
    Ok((
        json!({"command":"grant create", "mocked":args.local_demo, "status":status, "persisted":persisted, "object":grant}),
        format!(
            "Grant {grant_id} {} ({}: {status})",
            if persisted {
                "persisted"
            } else {
                "not persisted: requires approval and initialized workspace"
            },
            args.action
        ),
    ))
}

fn grant_list_output() -> io::Result<CommandOutput> {
    let objects = repo::list_registry_entries(repo::GRANTS_DIR)?;
    let mut human = String::new();
    for object in &objects {
        let id = object["id"].as_str().unwrap_or_default();
        let action = object["action"].as_str().unwrap_or_default();
        let secret = object["resource"]["ref"].as_str().unwrap_or_default();
        human.push_str(&format!("{id}  {action}  {secret}\n"));
    }
    if objects.is_empty() {
        human = "No grants recorded (use `sorrel grant create`)".to_owned();
    }
    Ok(CommandOutput {
        json: json!({
            "command": "grant list",
            "mocked": false,
            "count": objects.len(),
            "objects": objects
        }),
        human: human.trim_end().to_owned(),
    })
}

fn remote_add_output(args: RemoteAddArgs) -> io::Result<CommandOutput> {
    if !repo::is_initialized() {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    }

    let repo_id = match args.repo_id {
        Some(id) => id,
        None => {
            let manifest = repo::load_manifest()?.ok_or_else(|| {
                io::Error::other("workspace is not initialized; run `sorrel init`")
            })?;
            manifest
                .get("repoId")
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::other("manifest missing repoId"))?
                .to_owned()
        }
    };

    repo::add_remote(&args.name, &args.url, &repo_id)?;

    Ok(CommandOutput {
        json: json!({
            "command": "remote add",
            "mocked": false,
            "status": "added",
            "remote": {
                "name": args.name,
                "url": args.url,
                "repoId": repo_id,
            }
        }),
        human: format!("Added remote {} -> {} ({repo_id})", args.name, args.url),
    })
}

fn remote_list_output() -> io::Result<CommandOutput> {
    let config = repo::load_remotes()?;
    let mut remotes_json = serde_json::Map::new();
    let mut human = String::new();
    for (name, remote) in &config.remotes {
        remotes_json.insert(
            name.clone(),
            json!({
                "url": remote.url,
                "repoId": remote.repo_id,
            }),
        );
        human.push_str(&format!("{name}  {}  {}\n", remote.url, remote.repo_id));
    }
    if config.remotes.is_empty() {
        human = "No remotes configured (use `sorrel remote add`)".to_owned();
    }
    Ok(CommandOutput {
        json: json!({
            "command": "remote list",
            "mocked": false,
            "count": config.remotes.len(),
            "remotes": remotes_json,
        }),
        human: human.trim_end().to_owned(),
    })
}

fn push_output(args: PushArgs) -> io::Result<CommandOutput> {
    let RepoContext { head, store, .. } = open_repo()?;
    let snapshot_id =
        head_snapshot_id(&head)?.ok_or_else(|| io::Error::other("HEAD has no snapshot to push"))?;

    let remotes = repo::load_remotes()?;
    let (remote_name, remote) = remotes.resolve(args.remote.as_deref())?;
    let result = sync::push(
        &store,
        &remote,
        &remote_name,
        &args.r#ref,
        &snapshot_id,
        None,
    )?;

    Ok(CommandOutput {
        json: json!({
            "command": "push",
            "mocked": false,
            "status": "pushed",
            "remote": result.remote,
            "ref": result.ref_name,
            "snapshot": { "kind": "Snapshot", "id": result.snapshot },
            "uploaded": result.uploaded,
        }),
        human: format!(
            "Pushed {} to {}/{} ({} object(s))",
            &result.snapshot[..result.snapshot.len().min(12)],
            result.remote,
            result.ref_name,
            result.uploaded
        ),
    })
}

fn pull_output(args: PullArgs) -> io::Result<CommandOutput> {
    let RepoContext {
        store,
        repo_id,
        head: before,
    } = open_repo()?;
    if !repo::is_initialized() {
        return Err(io::Error::other(
            "workspace is not initialized; run `sorrel init`",
        ));
    }

    let remotes = repo::load_remotes()?;
    let (remote_name, remote) = remotes.resolve(args.remote.as_deref())?;
    if repo::merge_in_progress() {
        return Err(io::Error::other(
            "a merge is in progress; resolve it or run `sorrel merge --abort` before pulling",
        ));
    }
    let before_snapshot = parse_object_id_hex(&before.snapshot)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    if worktree_is_dirty(&store, &repo_id, &before_snapshot)? {
        return Err(io::Error::other(
            "working tree has uncommitted changes; record them before pulling",
        ));
    }
    let result = sync::fetch(&store, &remote, &remote_name, &args.r#ref, None)?;
    let after_snapshot = parse_object_id_hex(&result.snapshot)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    if before_snapshot != after_snapshot {
        let prepared = repo::prepare_head_transition(
            &repo::Head {
                lane: before.lane,
                snapshot: result.snapshot.clone(),
            },
            None,
            "pull",
            None,
        )?;
        restore_worktree_to_snapshot(&store, &before_snapshot, &after_snapshot)?;
        repo::publish_prepared(prepared)?;
    }

    Ok(CommandOutput {
        json: json!({
            "command": "pull",
            "mocked": false,
            "status": "pulled",
            "remote": result.remote,
            "ref": result.ref_name,
            "snapshot": { "kind": "Snapshot", "id": result.snapshot },
            "downloaded": result.downloaded,
        }),
        human: format!(
            "Pulled {}/{} to {} ({} object(s))",
            result.remote,
            result.ref_name,
            &result.snapshot[..result.snapshot.len().min(12)],
            result.downloaded
        ),
    })
}

fn local_slice(args: &SliceCreateArgs, language: &str) -> Value {
    // Derive a stable slice id from its defining fields.
    let seed = format!(
        "{}|{}|{}|{}",
        args.name, args.source_repo, args.source_path, args.entrypoint
    );
    let slice_id = format!(
        "slice_{}",
        &sorrel_core::ObjectId::for_bytes(seed.as_bytes()).to_hex()[..16]
    );
    json!({
        "schemaVersion": PROTOCOL_VERSION,
        "kind": "Slice",
        "id": slice_id,
        "name": &args.name,
        "sourceRepo": &args.source_repo,
        "sourcePath": &args.source_path,
        "entrypoints": [
            &args.entrypoint
        ],
        "permissionsPolicy": "projected",
        "linkMode": "live",
        "includes": [
            {
                "type": "path",
                "value": &args.source_path
            }
        ],
        "excludes": [],
        "createdBy": {
            "type": "agent",
            "id": "agent_local_cli",
            "displayName": "Sorrel CLI"
        },
        "createdAt": repo::now_rfc3339(),
        "metadata": {
            "mocked": false,
            "language": language,
            "backend": "local"
        }
    })
}

fn write_json(mut writer: impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut writer, value)?;
    writeln!(writer)
}

fn write_json_file(path: &Path, value: &Value) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    write_json(&mut file, value)
}

/// Maps an engine error into an `io::Error` for uniform CLI error reporting.
fn to_io<T, E: std::fmt::Display>(result: Result<T, E>) -> io::Result<T> {
    result.map_err(|error| io::Error::other(error.to_string()))
}

/// Parses the persisted HEAD snapshot id, if any, into an engine `ObjectId`.
fn head_snapshot_id(head: &repo::Head) -> io::Result<Option<ObjectId>> {
    if head.snapshot.is_empty() {
        return Ok(None);
    }
    let id = head
        .snapshot
        .parse::<ObjectId>()
        .map_err(|error| io::Error::other(format!("invalid HEAD snapshot id: {error}")))?;
    Ok(Some(id))
}

/// Preview objects never enter the durable store or change its object schema.
struct StatusPreview<'a> {
    durable: &'a FileObjectStore,
    scratch: FileObjectStore,
    directory: tempfile::TempDir,
}

impl<'a> StatusPreview<'a> {
    fn new(durable: &'a FileObjectStore) -> io::Result<Self> {
        let temporary = repo::sorrel_dir().join("tmp");
        if !fs::symlink_metadata(&temporary)?.file_type().is_dir() {
            return Err(io::Error::other(
                "workspace temporary path must be a directory, not a symlink",
            ));
        }
        let directory = tempfile::Builder::new()
            .prefix("status-")
            .tempdir_in(temporary)?;
        let scratch = to_io(FileObjectStore::new(directory.path()))?;
        Ok(Self {
            durable,
            scratch,
            directory,
        })
    }

    fn close(self) -> io::Result<()> {
        self.directory.close()
    }
}

impl ObjectStore for StatusPreview<'_> {
    fn read(&self, id: &ObjectId) -> ObjectStoreResult<Vec<u8>> {
        match self.durable.read(id) {
            Err(ObjectStoreError::NotFound(_)) => self.scratch.read(id),
            result => result,
        }
    }

    fn write(&self, bytes: &[u8]) -> ObjectStoreResult<ObjectId> {
        let id = ObjectId::for_bytes(bytes);
        if self.durable.has(&id)? {
            self.durable.read(&id)?;
            Ok(id)
        } else {
            self.scratch.write(bytes)
        }
    }

    fn has(&self, id: &ObjectId) -> ObjectStoreResult<bool> {
        Ok(self.durable.has(id)? || self.scratch.has(id)?)
    }
}

/// Materializes the current working tree (excluding `.sorrel/`) into the object
/// store and returns the resulting snapshot id (hex) plus its `ObjectId`.
///
/// When `stat_cache` is `Some`, unchanged files (same size + mtime with a live
/// blob in the store) are not re-hashed; the cache is updated in place and the
/// caller is responsible for persisting it after a successful command.
fn materialize_worktree(
    store: &impl ObjectStore,
    repo_id: &str,
    message: Option<String>,
    parents: &[ObjectId],
    stat_cache: Option<&mut StatCache>,
) -> io::Result<ObjectId> {
    let mut options = SnapshotOptions::new(repo_id.to_owned());
    options.created_at = repo::now_rfc3339();
    options.message = message;
    options.parents = parents
        .iter()
        .map(|id| ObjectRef::new(ObjectKind::Snapshot, *id))
        .collect();
    // Snapshot the working tree in place, excluding the on-disk object store
    // (`.sorrel/`) and a colocated Git metadata dir (`.git/`) at the root.
    // No copy-to-scratch. The stat cache lets unchanged files skip re-hashing.
    let baseline = match repo::load_merge_state_record()?.and_then(|state| state.working_snapshot) {
        Some(snapshot) => Some(snapshot.parse::<ObjectId>().map_err(|error| {
            io::Error::other(format!("invalid tentative merge snapshot id: {error}"))
        })?),
        None => repo::load_head()?
            .map(|head| head_snapshot_id(&head))
            .transpose()?
            .flatten(),
    };
    let snapshot = to_io(materialize_workspace_snapshot_with_registry(
        store,
        Path::new("."),
        baseline.as_ref(),
        stat_cache,
        options,
        Some(&repo::registry_dir(repo::SECRETS_DIR)),
    ))?;
    Ok(snapshot.id)
}

/// Renders a `SnapshotDiff` into grouped added/modified/deleted path lists.
fn diff_json(diff: &sorrel_core::SnapshotDiff) -> (Value, usize) {
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    for change in &diff.changes {
        let path = change.path.to_string_lossy().into_owned();
        match change.kind {
            PathChangeKind::Added => added.push(path),
            PathChangeKind::Modified => modified.push(path),
            PathChangeKind::Deleted => deleted.push(path),
        }
    }
    let total = added.len() + modified.len() + deleted.len();
    (
        json!({ "added": added, "modified": modified, "deleted": deleted }),
        total,
    )
}

/// Human `status` detail: every unrecorded path with its change kind, then the
/// commands that inspect or record them. A pending merge is finished with
/// `merge --continue` instead, which the summary line already names.
fn status_changes_human(changes: &Value, merge_in_progress: bool) -> String {
    let mut text = String::from("\n\nUnrecorded changes:");
    for (key, label) in [
        ("added", "added:   "),
        ("modified", "modified:"),
        ("deleted", "deleted: "),
    ] {
        for path in changes[key].as_array().into_iter().flatten() {
            if let Some(path) = path.as_str() {
                text.push_str(&format!(
                    "\n  {label} {}",
                    repo::quote_path_for_terminal(path)
                ));
            }
        }
    }
    if merge_in_progress {
        text.push_str("\n\nReview with `sorrel diff`.");
    } else {
        text.push_str(
            "\n\nReview with `sorrel diff`; record with `sorrel change create -m \"Describe the change\"`.",
        );
    }
    text
}

fn workspace_initialized() -> bool {
    repo::is_initialized()
}

fn is_js_ts_slice(args: &SliceCreateArgs) -> bool {
    let source_path = Path::new(&args.source_path);
    let entrypoint = Path::new(&args.entrypoint);

    has_js_ts_extension(source_path)
        || has_js_ts_extension(entrypoint)
        || source_path.join("package.json").is_file()
        || source_path.join("tsconfig.json").is_file()
        || Path::new("package.json").is_file()
        || Path::new("tsconfig.json").is_file()
}

fn has_js_ts_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs")
    )
}

fn persist_slice_if_initialized(name: &str, slice: &Value) -> io::Result<()> {
    if !workspace_initialized() {
        return Ok(());
    }

    let slices_dir = repo::registry_dir(repo::SLICES_DIR);
    fs::create_dir_all(&slices_dir)?;
    write_json_file(&slices_dir.join(slice_file_name(name)), slice)
}

fn slice_file_name(name: &str) -> PathBuf {
    let safe_name: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();

    PathBuf::from(format!("{safe_name}.json"))
}

#[cfg(test)]
mod git_index_refresh_tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = git_command(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A repository on `main` at commit M (`a.txt` = two) whose index still
    /// holds the previous commit H (`a.txt` = one), as right after export
    /// moved the branch. Returns (H, M).
    fn moved_branch(dir: &Path) -> (String, String) {
        git(dir, &["init", "--quiet", "--initial-branch", "main"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        fs::write(dir.join("keep.txt"), "keep\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "--quiet", "-m", "H"]);
        let previous = git(dir, &["rev-parse", "HEAD"]);
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        git(dir, &["commit", "--quiet", "-am", "M"]);
        let new = git(dir, &["rev-parse", "HEAD"]);
        git(dir, &["read-tree", &previous]);
        (previous, new)
    }

    #[test]
    fn refresh_keeps_entries_staged_after_the_guard() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        let (previous, new) = moved_branch(dir);
        fs::write(dir.join("keep.txt"), "staged later\n").unwrap();
        fs::write(dir.join("late.txt"), "late\n").unwrap();
        git(dir, &["add", "keep.txt", "late.txt"]);

        git_refresh_checked_out_index(dir, "main", &previous, &new).unwrap();

        assert_eq!(git(dir, &["show", ":a.txt"]), "two");
        assert_eq!(git(dir, &["show", ":keep.txt"]), "staged later");
        assert_eq!(git(dir, &["show", ":late.txt"]), "late");
    }

    #[test]
    fn refresh_fails_without_touching_a_conflicting_staged_entry() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        let (previous, new) = moved_branch(dir);
        fs::write(dir.join("a.txt"), "staged later\n").unwrap();
        git(dir, &["add", "a.txt"]);
        fs::write(dir.join("a.txt"), "two\n").unwrap();

        let error = git_refresh_checked_out_index(dir, "main", &previous, &new).unwrap_err();

        assert!(
            error.to_string().contains("index was left unchanged"),
            "{error}"
        );
        assert_eq!(git(dir, &["show", ":a.txt"]), "staged later");
    }

    #[test]
    fn refresh_skips_a_worktree_switched_to_another_branch() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        let (previous, new) = moved_branch(dir);
        git(dir, &["branch", "other", &previous]);
        git(dir, &["symbolic-ref", "HEAD", "refs/heads/other"]);

        git_refresh_checked_out_index(dir, "main", &previous, &new).unwrap();

        assert_eq!(git(dir, &["rev-parse", "refs/heads/other"]), previous);
        assert_eq!(git(dir, &["show", ":a.txt"]), "one");
    }
}
