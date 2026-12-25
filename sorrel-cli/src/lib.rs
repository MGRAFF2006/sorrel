//! Library surface for `sorrel-cli`.
//!
//! The CLI is primarily a binary (`src/main.rs`), but its modules live here so
//! that integration tests (e.g. the protocol policy-conformance suite) can
//! exercise them directly. The CLI-facing policy and runner modules
//! (`cli_policy`, `cli_runner`) retain CLI-shaped contracts. Workflow adapters
//! delegate parsing/execution to `sorrel-runners` and decisions to Core policy.

pub mod auth_cmd;
pub mod cli_policy;
pub mod cli_runner;
pub mod credentials;
pub mod denial;
pub mod doctor;
pub mod env_cmd;
pub mod handoff;
pub mod hub;
pub mod lane_conflicts;
pub mod lane_test;
pub mod linediff;
pub mod mcp;
pub mod preview;
pub mod proposal;
pub mod repo;
pub mod restore;
pub mod run_log;
pub mod secret_cmd;
pub mod secretspec_bridge;
mod signals;
pub mod slice_files;
pub mod stack;
pub mod sync;
pub mod workflow_cmd;
pub mod workspace;

/// Structured result of a CLI command: a machine-readable `--json` value and a
/// human-readable line. Shared by the binary and the workflow command module.
pub struct CommandOutput {
    /// Machine-readable JSON output (printed with `--json`).
    pub json: serde_json::Value,
    /// Human-readable summary line.
    pub human: String,
}
