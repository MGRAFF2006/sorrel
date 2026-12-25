//! Core storage primitives for Sorrel.

pub mod authority;
pub mod change;
pub mod conflict;
pub mod dag;
pub mod durability;
mod git_checkout;
pub mod git_export;
pub mod git_import;
pub mod history;
pub mod lane_stack;
pub mod merge;
pub mod merge3;
pub mod object;
pub mod permissions;
pub mod policy;
pub mod restore;
pub mod snapshot;
pub mod stat_cache;
pub mod store;
pub mod transport;
pub mod workspace;

pub use authority::{
    evaluate_policy_change, AuthorityRoot, AuthoritySignature, AuthoritySigningKey, PolicyChange,
    PolicyChangeAction, PolicyChangeContext, PolicyChangeEvaluation, PolicyChangeOutcome,
    PolicyChangeTrust, PolicyRoot, ProposedGrant, CAP_AUTHORITY_ADMIN, CAP_AUTHORITY_ROTATE,
    CAP_POLICY_DELEGATE, CAP_POLICY_GRANT,
};
pub use change::{
    apply_change, apply_loaded_change, create_change, differ_only_in_modes, read_change,
    snapshot_diff, Change, ChangeError, ChangeOptions, ChangeResult, PathChange, PathChangeKind,
    SnapshotDiff,
};
pub use conflict::{
    conflict_from_hunks, conflict_with_type, read_conflict, read_merge_result, write_conflict,
    write_merge_result, Conflict, ConflictError, ConflictResult, ConflictSides, ConflictType,
    MergeResult, MergeResultStatus,
};
pub use dag::{DagError, DagResult};
pub use git_export::{
    git_branch_tip, git_checkout_root, git_current_branch, git_export, git_export_recorded,
    git_export_with_force, git_recover_export, ExportResult, ExportedCommit, GitExportError,
    GitExportOptions, GitExportResult,
};
pub use git_import::{
    git_import, git_worktree_differs_from_ref, validate_git_import, GitImportError,
    GitImportOptions, GitImportResult, ImportResult, ImportedCommit,
};
pub use history::{collect_ancestors, merge_base, merge_bases, HistoryError, HistoryResult};
pub use lane_stack::{
    create_lane, create_stack, read_lane, read_stack, Lane, LaneOptions, LaneStackError,
    LaneStackResult, Stack, StackOptions,
};
pub use merge::{
    merge_path_collisions, merge_snapshots, merge_snapshots_with_worktree, MergeError, MergeOptions,
};
pub use object::{parse_object_id_hex, ObjectId, ObjectIdParseError};
pub use permissions::{
    AuditHook, Grant, GrantRef, PermissionError, PermissionMetadata, PermissionResult, PolicyRef,
    ResourceRef, Visibility,
};
pub use policy::{
    evaluate_policy, AuditEvent as PolicyAuditEvent, Capability, DecisionKind,
    Grant as PolicyGrant, GrantEffect, Policy, PolicyDecision, PolicyEvaluationRequest, PolicyRule,
    PrincipalDescriptor, PrincipalId, PrincipalKind, RedactionMarker, ResourceKind,
    ResourceRef as PolicyResourceRef, SecretRef,
};
pub use restore::{record_originals, undo_restore, Original, Originals, UndoneRestore};
pub use snapshot::{
    copy_snapshot_files, materialize_snapshot, materialize_snapshot_excluding,
    materialize_snapshot_excluding_with_stat_cache, materialize_snapshot_with_stat_cache,
    read_blob, read_snapshot, read_snapshot_files, read_tree, replace_file, replace_snapshot_files,
    restore_snapshot_replacing, restore_snapshot_to_directory, validate_snapshot_restore,
    write_blob, write_snapshot, write_tree, write_tree_from_directory,
    write_tree_from_directory_excluding, write_tree_from_directory_excluding_with_stat_cache,
    write_tree_from_directory_with_stat_cache, Blob, EntryMode, EntryType, ObjectKind, ObjectRef,
    Principal, Snapshot, SnapshotError, SnapshotOptions, SnapshotResult, Tree, TreeEntry,
    UnrecordablePath, UnrecordableReason,
};
pub use stat_cache::{StatCache, StatCacheEntry, StatCacheError, StatCacheResult};
pub use store::{
    FileObjectStore, InMemoryObjectStore, ObjectStore, ObjectStoreError, ObjectStoreResult,
};
pub use transport::{
    collect_closure, is_descendant, missing_in_target, missing_objects, transfer_objects,
    TransportError, TransportResult,
};

pub use workspace::{
    copy_snapshot, explain_workspace_path, explain_workspace_path_with_registry,
    materialize_workspace_snapshot, materialize_workspace_snapshot_paths,
    materialize_workspace_snapshot_paths_with_registry,
    materialize_workspace_snapshot_with_registry, preview_workspace_snapshot, record_copied_files,
    record_selected_paths, secret_provider_paths, validate_copied_paths_secrets,
    validate_copied_snapshot_secrets, validate_workspace_snapshot_secrets,
    validate_workspace_snapshot_secrets_at, validate_workspace_snapshot_secrets_during_merge,
    WorkspacePathExplanation, PROVIDER_CONFIGS,
};
