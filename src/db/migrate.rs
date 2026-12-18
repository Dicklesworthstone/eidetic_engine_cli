//! Mutating apply-mode entry point for the shard fan-out migration owned by
//! `bd-f6jfs.4`. This module wraps the existing planner and source-preservation
//! helpers in [`crate::db::shard`] to provide a single deterministic call site
//! the CLI invokes when running `ee migrate shard-fanout` without `--dry-run`.
//!
//! Per the bead's scope and `AGENTS.md`, the apply path:
//!
//! * never deletes the legacy database — preservation is by rename/copy via
//!   [`shard::preserve_shard_fanout_source_database`];
//! * refuses to advance when the planner reported blockers, returning an
//!   `Outcome::Blocked` report rather than partially mutating state;
//! * copies workspace-owned rows and shared curation policies into each shard;
//! * leaves retrieval affinity cold so the next accumulation reads local
//!   positions in the copied pack and audit histories;
//! * writes a thin catalog row for each migrated workspace with source,
//!   target, rollback, and verification hashes;
//! * uses stable ordering, fixed schema-migration timestamps, and deterministic
//!   migration audit IDs so idempotent reruns do not duplicate rows.
//!
//! This operation produces copies for isolated inspection. It does not
//! redirect normal reads or writes away from the legacy database.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::Serialize;
use sqlmodel_core::Value;

use crate::db::shard::{
    self, SHARD_FANOUT_CATALOG_SCHEMA_VERSION, SHARD_FANOUT_MIGRATION_AUDIT_SCHEMA_V1,
    ShardFanoutMigrationPlan, ShardFanoutMigrationPlanInput, ShardFanoutMigrationWorkspaceInput,
    ShardFanoutMigrationWorkspacePlan, ShardFanoutPreserveSourceError,
    ShardFanoutPreservedSourceReport,
};
use crate::db::{
    DbConnection, DbError, DbOperation, MIGRATIONS, MigrationRecord, StoredAuditEntry,
    StoredCurationTtlPolicy, WalCheckpointMode, compute_audit_row_hash,
};
use crate::models::DomainError;

/// Schema id for the apply-mode report. Distinct from the planner schema so
/// CLI consumers can discriminate dry-run output from a mutating-apply outcome.
pub const SHARD_FANOUT_MIGRATION_APPLY_REPORT_SCHEMA_V1: &str =
    "ee.migration.shard_fanout.apply.v1";

/// Degraded code emitted when the planner reported blockers and the apply
/// path refuses to advance. The structured blockers are echoed into the
/// report's `degraded` array via `ShardFanoutMigrationApplyDegradation`.
pub const SHARD_FANOUT_APPLY_PLAN_BLOCKED_CODE: &str = "shard_fanout_apply_plan_blocked";

pub const SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE: &str = "shard_fanout_target_hash_mismatch";

const DETERMINISTIC_MIGRATION_APPLIED_AT: &str = "1970-01-01T00:00:00Z";
const MIGRATION_AUDIT_TIMESTAMP: &str = "1970-01-01T00:00:00Z";
const MIGRATION_AUDIT_ACTION: &str = "migration.shard_fanout";
const MIGRATION_ACTOR: &str = "ee migrate shard-fanout";
const CATALOG_TABLE: &str = "shard_fanout_catalog";
const POLICY_TABLE: &str = "curation_ttl_policies";
const GENERATION_TABLE: &str = "workspace_generations";
// A cursor stores source database rowids. Partitioning packs and rechaining
// audits both change those positions. As on backup restore, rebuild the
// weights and cursor together or the first local pass will double count.
const REBUILD_ON_SHARD: [&str; 2] = [
    "retrieval_affinity_cursor",
    "retrieval_affinity_accumulation",
];
const MIGRATION_TABLE_DDL: &str = "CREATE TABLE IF NOT EXISTS ee_schema_migrations (
    version INTEGER PRIMARY KEY CHECK (version > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    checksum TEXT NOT NULL CHECK (length(trim(checksum)) > 0),
    applied_at TEXT NOT NULL CHECK (length(trim(applied_at)) > 0)
)";
const MIGRATION_TABLE_NAME_INDEX_DDL: &str =
    "CREATE UNIQUE INDEX IF NOT EXISTS idx_ee_schema_migrations_name ON ee_schema_migrations(name)";
const CATALOG_DDL: &str = "CREATE TABLE IF NOT EXISTS shard_fanout_catalog (
    workspace_id TEXT PRIMARY KEY CHECK (length(trim(workspace_id)) > 0),
    workspace_registry_mirror TEXT NOT NULL CHECK (json_valid(workspace_registry_mirror)),
    shard_id TEXT NOT NULL CHECK (length(trim(shard_id)) > 0),
    shard_path TEXT NOT NULL CHECK (length(trim(shard_path)) > 0),
    catalog_schema_version INTEGER NOT NULL CHECK (catalog_schema_version > 0),
    shard_generation INTEGER NOT NULL CHECK (shard_generation > 0),
    migration_state TEXT NOT NULL CHECK (length(trim(migration_state)) > 0),
    last_verified_hashes TEXT NOT NULL CHECK (json_valid(last_verified_hashes)),
    rollback_available INTEGER NOT NULL CHECK (rollback_available IN (0, 1)),
    preserved_source_path TEXT NOT NULL CHECK (length(trim(preserved_source_path)) > 0),
    source_database_path TEXT NOT NULL CHECK (length(trim(source_database_path)) > 0),
    source_database_hash TEXT,
    target_database_hash TEXT,
    migrated_at TEXT NOT NULL CHECK (length(trim(migrated_at)) > 0)
)";

/// Outcome classification used by the apply report and persisted into the
/// `localBuildPolicy`-style structured-error surface so support bundles and
/// completion-audit consumers can describe the migration without re-running
/// it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShardFanoutMigrationOutcome {
    /// Apply succeeded for everything the current slice covers: source was
    /// preserved and per-workspace shard paths were resolved.
    Applied,
    /// A prior apply already produced the preserved-source artifact with a
    /// matching hash; nothing was mutated this call.
    AlreadyApplied,
    /// The planner emitted blockers or the source database was unreachable;
    /// the apply path refused to advance and reported the blockers verbatim.
    Blocked,
}

impl ShardFanoutMigrationOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::AlreadyApplied => "already_applied",
            Self::Blocked => "blocked",
        }
    }
}

/// Per-workspace summary returned by the apply path. Mirrors the planner
/// row counts but drops blocker text (echoed at report level) so consumers
/// can iterate by workspace without re-walking the planner output.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardFanoutMigrationWorkspaceOutcome {
    pub workspace_id: String,
    pub workspace_root: PathBuf,
    pub shard_id: Option<String>,
    pub shard_path: Option<PathBuf>,
    pub row_copy_status: &'static str,
    pub planned_row_count: Option<u64>,
    pub row_counts_by_table: BTreeMap<String, u64>,
    pub copied_row_counts_by_table: BTreeMap<String, u64>,
    pub copied_row_count: u64,
    pub source_hash: Option<String>,
    pub target_database_hash: Option<String>,
    pub audit_event_id: Option<String>,
    pub blocker_count: usize,
}

impl ShardFanoutMigrationWorkspaceOutcome {
    fn blocked_from_plan(plan: &ShardFanoutMigrationWorkspacePlan) -> Self {
        Self {
            workspace_id: plan.workspace_id.clone(),
            workspace_root: plan.workspace_root.clone(),
            shard_id: plan.shard_id.clone(),
            shard_path: plan.shard_path.clone(),
            row_copy_status: "blocked_by_plan",
            planned_row_count: plan.planned_row_count,
            row_counts_by_table: plan.row_counts_by_table.clone(),
            copied_row_counts_by_table: BTreeMap::new(),
            copied_row_count: 0,
            source_hash: plan.source_hash.clone(),
            target_database_hash: None,
            audit_event_id: None,
            blocker_count: plan.blockers.len(),
        }
    }
}

/// Structured degradation echoed into the apply report. Keeps the planner's
/// stable codes verbatim and lets callers distinguish planner blockers from
/// stubbed row-copy work without re-parsing message text.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardFanoutMigrationApplyDegradation {
    pub code: String,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
}

/// Apply-mode report. Stable, redaction-safe shape. The `preservedSource`
/// field is `Some(..)` whenever the apply path actually invoked the source
/// preservation helper; on `Blocked` outcomes it is `None`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardFanoutMigrationApplyReport {
    pub schema: &'static str,
    pub outcome: ShardFanoutMigrationOutcome,
    pub routing_mode: shard::DbShardRoutingMode,
    pub plan_schema: &'static str,
    pub elapsed_ms: u64,
    pub source_database_path: PathBuf,
    pub preserved_source_database_path: PathBuf,
    pub source_database_hash: Option<String>,
    pub shard_root: Option<PathBuf>,
    pub catalog_path: Option<PathBuf>,
    pub catalog_rows_written: usize,
    pub workspaces: Vec<ShardFanoutMigrationWorkspaceOutcome>,
    pub preserved_source: Option<ShardFanoutPreservedSourceReport>,
    pub degraded: Vec<ShardFanoutMigrationApplyDegradation>,
}

/// Build the shard fan-out migration plan from a source database and annotate
/// each workspace with deterministic per-table row counts.
pub fn plan_shard_fanout_migration_from_database(
    source_database_path: PathBuf,
    shards_dir_override: Option<PathBuf>,
) -> Result<ShardFanoutMigrationPlan, DomainError> {
    inventory_migration(source_database_path, shards_dir_override, None)
        .map(|inventory| inventory.plan)
}

struct MigrationInventory {
    plan: ShardFanoutMigrationPlan,
    // Read under the same writer fence as the source digest. A database
    // predating the policy table differs from an intentionally empty set.
    policies: Option<Vec<StoredCurationTtlPolicy>>,
    revisions: BTreeMap<String, WorkspaceRevisions>,
}

struct WorkspaceRevisions {
    generation: Option<WorkspaceGeneration>,
    needs_supersession_backfill: bool,
}

impl MigrationInventory {
    fn revisions_for(&self, id: &str) -> Result<&WorkspaceRevisions, DomainError> {
        self.revisions
            .get(id)
            .ok_or_else(|| storage_error("Missing workspace revision inventory.".to_owned(), None))
    }
}

// Indexes and anchors bind to the source revision, including the time of
// the last change. Replaying the surviving rows cannot reconstruct edits.
#[derive(Debug, PartialEq, Eq)]
struct WorkspaceGeneration {
    generation: i64,
    updated_at: String,
}

fn workspace_generation(
    db: &DbConnection,
    workspace_id: &str,
) -> Result<WorkspaceGeneration, DomainError> {
    let invalid = || {
        storage_error(
            "Cannot verify the workspace generation before shard fan-out completes.".to_owned(),
            Some("Preserve the database and inspect workspace_generations.".to_owned()),
        )
    };
    let rows = db
        .query(
            "SELECT generation, updated_at FROM workspace_generations WHERE workspace_id = ?1",
            &[Value::Text(workspace_id.to_owned())],
        )
        .map_err(|_| invalid())?;
    let [row] = rows.as_slice() else {
        return Err(invalid());
    };
    let generation = row.get(0).and_then(Value::as_i64).ok_or_else(invalid)?;
    let updated_at = row.get(1).and_then(Value::as_str).ok_or_else(invalid)?;
    if generation < 0 || updated_at.trim().is_empty() {
        return Err(invalid());
    }
    Ok(WorkspaceGeneration {
        generation,
        updated_at: updated_at.to_owned(),
    })
}

// A missing table is not evidence of an old schema. Replaying surviving
// rows can silently replace a lost revision or policy with a fresh default.
fn verified_source_version(source: &DbConnection) -> Result<u32, DomainError> {
    let invalid = || {
        storage_error(
            "Cannot verify the source migration history before shard fan-out.".to_owned(),
            Some("Preserve the source and compare its history with a backup.".to_owned()),
        )
    };
    let applied = source.applied_migrations().map_err(|_| invalid())?;
    super::validate_applied_migration_records(&applied).map_err(|_| invalid())?;
    let version = applied.last().ok_or_else(invalid)?.version();
    // Only a complete prefix can establish which tables may be absent.
    // A gap must not turn off reference checks on a current database.
    let expected = MIGRATIONS.get(..applied.len()).ok_or_else(invalid)?;
    if applied
        .iter()
        .zip(expected)
        .any(|(record, migration)| record.version() != migration.version())
    {
        return Err(invalid());
    }
    Ok(version)
}

fn verify_source_schema(
    version: u32,
    observed: &BTreeMap<String, Vec<String>>,
) -> Result<(), DomainError> {
    // The copy projects common columns across versions. A missing
    // tombstoned_at would therefore turn a forgotten memory back into a
    // live one without changing any count. Derive the expected shape from
    // the compiled prefix, never from SQL in the database under inspection.
    let build_error = |error: DbError| {
        storage_error(
            format!("Cannot build the reference schema for v{version}: {error}"),
            None,
        )
    };
    let reference = DbConnection::open_memory().map_err(build_error)?;
    reference.ensure_migration_table().map_err(build_error)?;
    for migration in MIGRATIONS.iter().take_while(|m| m.version() <= version) {
        if super::migration_requires_foreign_key_relaxation(migration) {
            reference
                .apply_foreign_key_relaxed_migration(migration, DETERMINISTIC_MIGRATION_APPLIED_AT)
        } else {
            reference.apply_migration(migration, DETERMINISTIC_MIGRATION_APPLIED_AT)
        }
        .map_err(build_error)?;
    }
    let tables = source_user_tables(&reference)?;
    for table in &tables {
        let Some(actual) = observed.get(table) else {
            return Err(storage_error(
                format!("Source schema v{version} requires the missing table {table}."),
                Some("Preserve the source and review backups before retrying.".to_owned()),
            ));
        };
        let columns = table_columns(&reference, table)?;
        if copy_scope_for_table(table, &columns, tables.contains("recorder_links"))
            == CopyScope::Skip
        {
            continue;
        }
        if columns.is_empty()
            || actual.len() != columns.len()
            || columns.iter().any(|column| !actual.contains(column))
        {
            return Err(storage_error(
                format!("Source table {table} columns do not match schema v{version}."),
                Some("Preserve the source and compare its schema with a backup.".to_owned()),
            ));
        }
    }
    Ok(())
}

// Rebuild the complete inventory before apply. A caller-provided plan can
// omit an entire workspace or a count without changing the source digest.
fn inventory_migration(
    source_database_path: PathBuf,
    shards_dir_override: Option<PathBuf>,
    requested: Option<&ShardFanoutMigrationPlan>,
) -> Result<MigrationInventory, DomainError> {
    // The plan, rollback path and catalog receipts must all be representable
    // before acquiring a write lock or opening an engine.
    path_string(&source_database_path)?;
    if let Some(root) = &shards_dir_override {
        path_string(root)?;
    }
    super::validate_file_database_open_path(&source_database_path, DbOperation::OpenReadOnly)
        .map_err(|error| storage_error(error.to_string(), None))?;
    let mut workspaces = Vec::new();
    let source_exists = source_database_path.try_exists().map_err(|error| {
        storage_error(format!("Cannot inspect migration source: {error}"), None)
    })?;
    // Keep the workspace inventory, row counts and physical digest on the
    // same side of any ee writer's commit.
    let plan_guard = if source_exists {
        check_migration_database(&source_database_path)?;
        Some(
            super::lock_file_write_owner_gate(&super::DatabaseLocation::File(
                source_database_path.clone(),
            ))
            .map_err(|error| {
                storage_error(
                    format!("Failed to fence source migration inventory: {error}"),
                    None,
                )
            })?,
        )
    } else {
        None
    };
    let source = if source_exists {
        shard::ensure_standalone_database(&source_database_path).map_err(|error| {
            storage_error(
                error.to_string(),
                Some(
                    "Recover the source database and checkpoint its WAL before replanning."
                        .to_owned(),
                ),
            )
        })?;
        let conn = DbConnection::open_file_read_only(&source_database_path).map_err(|error| {
            storage_error(
                format!("Failed to open source database: {error}"),
                Some("ee doctor".to_owned()),
            )
        })?;
        check_migration_integrity(&conn, "source")?;
        workspaces = conn
            .list_workspaces()
            .map_err(|error| {
                storage_error(
                    format!("Failed to enumerate workspaces: {error}"),
                    Some("ee doctor".to_owned()),
                )
            })?
            .into_iter()
            .map(|workspace| ShardFanoutMigrationWorkspaceInput {
                workspace_id: workspace.id,
                workspace_root: PathBuf::from(workspace.path),
            })
            .collect();
        Some(conn)
    } else {
        None
    };

    let plan = shard::plan_shard_fanout_migration(ShardFanoutMigrationPlanInput {
        source_database_path,
        shards_dir_override,
        workspaces,
    });

    // The public layout planner does not annotate counts. Accept that exact
    // layout too, but always use freshly measured counts for the copy.
    let matches_layout = requested == Some(&plan);
    let mut inventory = MigrationInventory {
        plan,
        policies: None,
        revisions: BTreeMap::new(),
    };
    if let Some(source) = source.as_ref() {
        if inventory.plan.source_database_hash.is_none() {
            return Err(storage_error(
                "Could not compute the shard migration source digest.".to_owned(),
                Some("Check the source file and retry the migration preview.".to_owned()),
            ));
        }
        let tables = source_user_tables(source)?;
        let version = verified_source_version(source)?;
        let mut observed = BTreeMap::new();
        for table in &tables {
            observed.insert(table.clone(), table_columns(source, table)?);
        }
        // Read everything under one fence. Even an in-memory migration
        // needs a second write owner, which cannot nest inside this one.
        // Diagnose missing schema before reporting dependent query errors.
        let rows = inventory_source_rows(source, &tables, version, &mut inventory);
        // Apply checks the rollback image under the preservation lock.
        let rollback_conflict =
            requested.is_none() && shard::inspect_rollback_image(&inventory.plan).is_err();
        drop(plan_guard);
        verify_source_schema(version, &observed)?;
        rows?;
        if rollback_conflict {
            let plan = &mut inventory.plan;
            plan.blockers.push(shard::ShardFanoutDegradation::new(
                "shard_fanout_rollback_conflict",
                "high",
                "The rollback path is unsafe or its image cannot be verified against the source.",
                "Preserve the source, rollback image and sidecars. Inspect the planned rollback path before retrying.",
            ));
            // A later source write can invalidate both the rollback digest and
            // old catalog receipts. Preserve the actionable plan-level blocker.
            return Ok(inventory);
        }
    } else {
        let plan = &mut inventory.plan;
        plan.blockers.push(shard::ShardFanoutDegradation::new(
            "shard_fanout_source_missing",
            "high",
            "The selected source database does not exist.",
            "Check the workspace and database path before retrying the dry run.",
        ));
    }
    if let Some(requested) = requested {
        let plan = &inventory.plan;
        if !plan.blockers.is_empty() || (!matches_layout && requested != plan) {
            return Err(storage_error(
                "Shard migration plan does not match the current source inventory.".to_owned(),
                Some("Regenerate the migration preview before applying it.".to_owned()),
            ));
        }
        return Ok(inventory);
    }
    for (index, blocker) in inspect_destinations(&inventory)?.blockers {
        let plan = &mut inventory.plan;
        plan.workspaces[index].blockers.push(blocker.clone());
        if !plan.blockers.iter().any(|entry| entry.code == blocker.code) {
            plan.blockers.push(blocker);
        }
    }

    Ok(inventory)
}

fn inventory_source_rows(
    source: &DbConnection,
    tables: &BTreeSet<String>,
    version: u32,
    inventory: &mut MigrationInventory,
) -> Result<(), DomainError> {
    // Pre-V071 sources have no revision to preserve. For newer sources
    // require exactly one stamp per workspace before creating any files.
    for workspace in &inventory.plan.workspaces {
        let id = &workspace.workspace_id;
        let generation = tables
            .contains(GENERATION_TABLE)
            .then(|| workspace_generation(source, id))
            .transpose()?;
        inventory.revisions.insert(
            id.clone(),
            WorkspaceRevisions {
                generation,
                needs_supersession_backfill: version < super::V125_SUPERSESSION_REDERIVE.version(),
            },
        );
    }
    verify_source_audit(source)?;
    if tables.contains(POLICY_TABLE) {
        inventory.policies = Some(source.list_curation_ttl_policies().map_err(|error| {
            storage_error(format!("Cannot inventory curation policies: {error}"), None)
        })?);
    }
    annotate_workspace_row_counts(source, tables, &mut inventory.plan)?;
    // Older sources can predate the native pack tables. Every target
    // uses the current schema and must pass the same check before commit.
    if version == super::latest_schema_version() {
        check_migration_references(source, "source")?;
    }
    Ok(())
}

/// Apply the shard fan-out migration described by `plan`.
///
/// The plan MUST come from [`plan_shard_fanout_migration_from_database`] or
/// [`shard::plan_shard_fanout_migration`]. Apply mode is deterministic and
/// idempotent: it preserves the source DB, creates a catalog, materializes one
/// shard DB per workspace, copies workspace-owned rows with `INSERT OR IGNORE`,
/// writes deterministic migration audit rows, verifies row counts, and records
/// target hashes in the catalog.
pub fn apply_shard_fanout_migration(
    plan: &ShardFanoutMigrationPlan,
) -> Result<ShardFanoutMigrationApplyReport, DomainError> {
    let started = Instant::now();
    if !plan.blockers.is_empty() {
        let degraded = plan
            .blockers
            .iter()
            .map(|blocker| ShardFanoutMigrationApplyDegradation {
                code: blocker.code.to_owned(),
                severity: blocker.severity,
                message: blocker.message.to_owned(),
                repair: if blocker.repair.is_empty() {
                    None
                } else {
                    Some(blocker.repair.to_owned())
                },
            })
            .chain(std::iter::once(ShardFanoutMigrationApplyDegradation {
                code: SHARD_FANOUT_APPLY_PLAN_BLOCKED_CODE.to_owned(),
                severity: "high",
                message: "Refusing to apply shard fan-out migration: planner reported blockers."
                    .to_owned(),
                repair: Some(
                    "Resolve the listed blockers and rerun `ee migrate shard-fanout --dry-run --json` before retrying."
                        .to_owned(),
                ),
            }))
            .collect::<Vec<_>>();

        return Ok(ShardFanoutMigrationApplyReport {
            schema: SHARD_FANOUT_MIGRATION_APPLY_REPORT_SCHEMA_V1,
            outcome: ShardFanoutMigrationOutcome::Blocked,
            routing_mode: shard::DbShardRoutingMode::Legacy,
            plan_schema: plan.schema,
            elapsed_ms: elapsed_ms(started),
            source_database_path: plan.source_database_path.clone(),
            preserved_source_database_path: plan.preserved_source_database_path.clone(),
            source_database_hash: plan.source_database_hash.clone(),
            shard_root: plan.shard_root.clone(),
            catalog_path: plan.catalog_path.clone(),
            catalog_rows_written: 0,
            workspaces: plan
                .workspaces
                .iter()
                .map(ShardFanoutMigrationWorkspaceOutcome::blocked_from_plan)
                .collect(),
            preserved_source: None,
            degraded,
        });
    }

    let shard_root = plan.shard_root.as_ref().ok_or_else(|| {
        storage_error(
            "Shard fan-out migration cannot apply without a resolved shard root.".to_owned(),
            Some(
                "Rerun `ee migrate shard-fanout --dry-run --json` and resolve blockers.".to_owned(),
            ),
        )
    })?;
    let inventory = inventory_migration(
        plan.source_database_path.clone(),
        Some(shard_root.clone()),
        Some(plan),
    )?;
    let plan = &inventory.plan;
    let policies = inventory.policies.as_deref();
    let catalog_path = plan.catalog_path.as_ref().ok_or_else(|| {
        storage_error(
            "Shard fan-out migration cannot apply without a resolved catalog path.".to_owned(),
            Some(
                "Rerun `ee migrate shard-fanout --dry-run --json` and resolve blockers.".to_owned(),
            ),
        )
    })?;

    // A dry-run may be stale. Check *all* targets before creating the
    // rollback image, catalog or first shard, including late conflicts.
    let mut destinations = inspect_destinations(&inventory)?;
    if let Some((_, blocker)) = destinations.blockers.first() {
        return Err(storage_error(
            blocker.message.to_owned(),
            Some(blocker.repair.to_owned()),
        ));
    }
    let preserved_source = match shard::preserve_shard_fanout_source_database(plan) {
        Ok(report) => report,
        Err(error) => {
            return Err(domain_error_for_preserve_failure(plan, &error));
        }
    };
    create_dir_all(shard_root)?;
    if let Some(parent) = catalog_path.parent() {
        create_dir_all(parent)?;
    }

    // A later commit to the legacy database must not change the source of a
    // partially completed fan-out. Both discovery and ATTACH use the verified
    // rollback image named by the preservation receipt.
    let source =
        DbConnection::open_file_read_only(&preserved_source.preserved_path).map_err(|error| {
            storage_error(
            format!("Failed to open source database for shard fan-out copy: {error}"),
            Some(
                "Inspect the source database and rerun `ee migrate shard-fanout --dry-run --json`."
                    .to_owned(),
            ),
        )
        })?;
    let source_tables = source_user_tables(&source)?;

    // A replay must not open a verified target for writing, upsert receipts
    // or checkpoint an otherwise unchanged catalog.
    let needs_catalog_write =
        destinations.catalog_hash.is_none() || destinations.verified.len() != plan.workspaces.len();
    let mut catalog_rows_written = 0;
    let mut outcomes = Vec::with_capacity(plan.workspaces.len());
    let catalog = if needs_catalog_write {
        Some(open_migration_catalog(
            catalog_path,
            destinations.catalog_hash.as_deref(),
        )?)
    } else {
        None
    };

    for (index, workspace) in plan.workspaces.iter().enumerate() {
        if let Some(verified) = destinations.verified.remove(&index) {
            outcomes.push(verified);
            continue;
        }
        let catalog = catalog.as_ref().ok_or_else(|| {
            storage_error("Missing writable catalog for a new shard.".to_owned(), None)
        })?;
        outcomes.push(copy_workspace_to_shard(
            plan,
            workspace,
            &preserved_source,
            &source_tables,
            policies,
            inventory.revisions_for(&workspace.workspace_id)?,
            catalog,
        )?);
        catalog_rows_written += 1;
    }
    if let Some(catalog) = catalog {
        catalog
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| {
                storage_error(format!("Failed to checkpoint shard catalog: {error}"), None)
            })?;
    }

    let outcome = if !preserved_source.copied && !needs_catalog_write {
        ShardFanoutMigrationOutcome::AlreadyApplied
    } else {
        ShardFanoutMigrationOutcome::Applied
    };

    Ok(ShardFanoutMigrationApplyReport {
        schema: SHARD_FANOUT_MIGRATION_APPLY_REPORT_SCHEMA_V1,
        outcome,
        routing_mode: shard::DbShardRoutingMode::Legacy,
        plan_schema: plan.schema,
        elapsed_ms: elapsed_ms(started),
        source_database_path: plan.source_database_path.clone(),
        preserved_source_database_path: plan.preserved_source_database_path.clone(),
        source_database_hash: plan.source_database_hash.clone(),
        shard_root: plan.shard_root.clone(),
        catalog_path: plan.catalog_path.clone(),
        catalog_rows_written,
        workspaces: outcomes,
        preserved_source: Some(preserved_source),
        degraded: Vec::new(),
    })
}

fn domain_error_for_preserve_failure(
    plan: &ShardFanoutMigrationPlan,
    error: &ShardFanoutPreserveSourceError,
) -> DomainError {
    DomainError::Storage {
        message: format!(
            "shard fan-out migration preserve-source step failed for {}: {}",
            plan.source_database_path.display(),
            error
        ),
        repair: Some(
            "Inspect the legacy database file permissions and disk space, then rerun `ee migrate shard-fanout --dry-run --json` before retrying the apply path."
                .to_owned(),
        ),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopyScope {
    WorkspaceColumn(&'static str),
    SharedPolicy,
    MemoryChild,
    SentinelResult,
    RuleSourceMemories,
    RuleTags,
    PackItemOrOmission,
    PackChild,
    MemoryLinks,
    ArtifactLinks,
    RationaleTraceLinks,
    RecorderRunsWithLinks,
    RecorderEvents,
    RecorderEventsWithLinks,
    Skip,
}

fn annotate_workspace_row_counts(
    source: &DbConnection,
    source_tables: &BTreeSet<String>,
    plan: &mut ShardFanoutMigrationPlan,
) -> Result<(), DomainError> {
    for workspace in &mut plan.workspaces {
        let mut counts =
            workspace_row_counts(source, source_tables, &workspace.workspace_id, None)?;
        // Keep explicit zeroes in the plan. Normal target counting still
        // checks both tables, including on a previously catalogued copy.
        for table in REBUILD_ON_SHARD {
            if let Some(count) = counts.get_mut(table) {
                *count = 0;
            }
        }
        workspace.planned_row_count = Some(counts.values().copied().sum());
        workspace.row_counts_by_table = counts;
    }
    // Counting and copying use the same predicate. A link across workspaces
    // can therefore vanish from every shard and still match every plan.
    // Compare independently with the unfiltered source for rows that must
    // belong to exactly one shard. Global and shared rows are excluded.
    for table in [
        "memories",
        "memory_links",
        "memory_tags",
        "memory_seals",
        "memory_anchors",
        "memory_code_anchor_sources",
        "memory_sentinel_specs",
        "memory_sentinel_results",
        "procedural_rules",
        "rule_source_memories",
        "rule_tags",
        "sessions",
        "session_exclusions",
        "evidence_spans",
        "pack_records",
        "pack_items",
        "pack_omissions",
        "pack_rule_items",
        "pack_evidence_items",
    ] {
        if !source_tables.contains(table) {
            continue;
        }
        let total = source
            .count_table_rows(table)
            .map_err(|_| storage_error(format!("Cannot count source rows in {table}."), None))?;
        let assigned: i128 = plan
            .workspaces
            .iter()
            .filter_map(|workspace| workspace.row_counts_by_table.get(table))
            .map(|count| i128::from(*count))
            .sum();
        if assigned != i128::from(total) {
            return Err(storage_error(
                format!("Shard fan-out assigned {assigned} of {total} source rows in {table}."),
                Some("Inspect missing or cross-workspace references before retrying.".to_owned()),
            ));
        }
    }
    Ok(())
}

fn check_migration_references(db: &DbConnection, role: &str) -> Result<(), DomainError> {
    let refusal = |reason: &str| {
        storage_error(
            format!(
                "Cannot verify {role} links and pack references before shard fan-out completes. {reason}"
            ),
            Some(format!(
                "Preserve the {role} database. Run `ee diag integrity --database PATH --json` with PATH set to the {role} file."
            )),
        )
    };
    // Ownership joins can only check parents that exist. A dangling
    // native reference still counts as a row assigned to its pack's shard.
    let keys = db
        .check_foreign_keys()
        .map_err(|_| refusal("The foreign key check could not run."))?;
    if !keys.passed {
        return Err(refusal("The foreign key check found missing references."));
    }
    let report = db
        .check_reference_integrity()
        .map_err(|_| refusal("The logical reference check could not run."))?;
    if let Some(issue) = report.issues.first() {
        // Only expose the stable code, never a stored ID, raw row or SQL error.
        return Err(refusal(&format!(
            "The logical reference check reported {}.",
            issue.code.as_str()
        )));
    }
    Ok(())
}

fn destination_exists(path: &Path) -> Result<bool, DomainError> {
    shard::ensure_standalone_database(path)
        .map_err(|error| storage_error(error.to_string(), None))?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(_) => Err(storage_error(
            format!("Expected a regular file at {}.", path.display()),
            Some("Choose a separate, empty migration directory.".to_owned()),
        )),
        Err(error) => Err(storage_error(
            format!("Cannot inspect {}: {error}", path.display()),
            None,
        )),
    }
}

fn fence_destination(path: &Path) -> Result<super::WriteOwnerGuard<'static>, DomainError> {
    super::lock_file_write_owner_gate(&super::DatabaseLocation::File(path.to_owned())).map_err(
        |error| storage_error(format!("Cannot fence migration destination: {error}"), None),
    )
}

fn migration_catalog_hash(path: &Path) -> Result<String, DomainError> {
    check_migration_database(path)?;
    blake3_file_hash(path)
        .map(|(hash, _)| hash)
        .map_err(|error| storage_error(format!("Cannot hash shard catalog: {error}"), None))
}

fn open_migration_catalog(
    path: &Path,
    inspected_hash: Option<&str>,
) -> Result<DbConnection, DomainError> {
    let _guard = fence_destination(path)?;
    // The inspection may have accepted receipts for some shards and found
    // others vacant. Do not combine those decisions with a different catalog.
    let exists = destination_exists(path)?;
    if exists != inspected_hash.is_some()
        || (exists && Some(migration_catalog_hash(path)?.as_str()) != inspected_hash)
    {
        return Err(storage_error(
            "Catalog destination changed during migration.".to_owned(),
            Some("Inspect the catalog and rerun the migration plan.".to_owned()),
        ));
    }
    let catalog = DbConnection::open_file(path).map_err(|error| {
        storage_error(
            format!(
                "Failed to open shard fan-out catalog {}: {error}",
                path.display()
            ),
            Some("Inspect catalog directory permissions and rerun the migration.".to_owned()),
        )
    })?;
    if !exists {
        ensure_catalog_schema(&catalog)?;
    }
    Ok(catalog)
}

fn check_migration_database(path: &Path) -> Result<(), DomainError> {
    if let Some((code, reason)) = super::unreadable_database_file(path) {
        return Err(storage_error(
            format!(
                "Shard migration withheld for {} ({}). {reason}",
                path.display(),
                code.id
            ),
            Some(
                "Preserve the database and its sidecars. Review backups before retrying."
                    .to_owned(),
            ),
        ));
    }
    Ok(())
}

fn check_migration_integrity(db: &DbConnection, role: &str) -> Result<(), DomainError> {
    // A valid header and matching row counts can conceal damaged secondary
    // indexes. Keep raw issue text and stored values out of CLI errors.
    let code = match db.quick_check() {
        Ok(result) if result.passed => return Ok(()),
        Ok(_) => crate::models::error_codes::DATABASE_CORRUPTED,
        Err(_) => crate::models::error_codes::DATABASE_UNAVAILABLE,
    };
    Err(storage_error(
        format!(
            "Shard migration withheld. The {role} did not pass SQLite quick_check ({}).",
            code.id
        ),
        Some("Preserve the database and its sidecars. Review backups before retrying.".to_owned()),
    ))
}

#[derive(Default)]
struct DestinationInspection {
    catalog_hash: Option<String>,
    verified: BTreeMap<usize, ShardFanoutMigrationWorkspaceOutcome>,
    blockers: Vec<(usize, shard::ShardFanoutDegradation)>,
}

// The catalog is a sibling of the shard directory. Even with no workspaces
// and no files on disk yet, mkdir must not occupy a future database or WAL.
fn check_migration_layout(
    plan: &ShardFanoutMigrationPlan,
    root: &Path,
    catalog: &Path,
) -> Result<(), DomainError> {
    let root = shard::normalize_shard_root(root)
        .map_err(|error| storage_error(format!("Unsafe shard root: {error:?}"), None))?;
    let conflict = || {
        storage_error(
            "Shard destination conflicts with another path required by the migration.".to_owned(),
            Some("Choose a separate shard directory and retry the preview.".to_owned()),
        )
    };
    let mut reserved = BTreeSet::new();
    let databases = [
        plan.source_database_path.as_path(),
        plan.preserved_source_database_path.as_path(),
        catalog,
    ];
    let shards = plan
        .workspaces
        .iter()
        .filter_map(|w| w.shard_path.as_deref());
    for database in databases.into_iter().chain(shards) {
        let path = std::path::absolute(database)
            .map_err(|error| storage_error(error.to_string(), None))?;
        let path = super::normalized_write_owner_file_key(&path);
        // The writer publishes a fixed-width epoch here. A source named
        // catalog.write.lock must never double as the catalog's lock file.
        let lock = super::database_write_lock_path(&path);
        if root.starts_with(&lock) || !reserved.insert(lock) {
            return Err(conflict());
        }
        for suffix in std::iter::once("").chain(shard::DATABASE_SIDECAR_SUFFIXES) {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            let file = PathBuf::from(file);
            if root.starts_with(&file) || !reserved.insert(file) {
                return Err(conflict());
            }
        }
    }
    match fs::symlink_metadata(&root) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(conflict()),
        Err(error) => Err(storage_error(
            format!("Cannot inspect shard directory {}: {error}", root.display()),
            None,
        )),
    }
}

fn inspect_destinations(
    inventory: &MigrationInventory,
) -> Result<DestinationInspection, DomainError> {
    let plan = &inventory.plan;
    let mut inspection = DestinationInspection::default();
    let Some(catalog_path) = plan.catalog_path.as_ref() else {
        return Ok(inspection);
    };
    if let Some(root) = &plan.shard_root {
        check_migration_layout(plan, root, catalog_path)?;
    }
    let catalog = if destination_exists(catalog_path)? {
        inspection.catalog_hash = Some(migration_catalog_hash(catalog_path)?);
        let catalog = DbConnection::open_file_read_only(catalog_path)
            .map_err(|error| storage_error(format!("Cannot open shard catalog: {error}"), None))?;
        check_migration_integrity(&catalog, "catalog")?;
        if !source_user_tables(&catalog)?.contains(CATALOG_TABLE) {
            return Err(storage_error(
                format!("Expected a shard catalog at {}.", catalog_path.display()),
                Some("Choose a separate, empty migration directory.".to_owned()),
            ));
        }
        Some(catalog)
    } else {
        None
    };
    for (index, workspace) in plan.workspaces.iter().enumerate() {
        let Some(shard_path) = workspace.shard_path.as_ref() else {
            continue;
        };
        match inspect_shard_destination(catalog.as_ref(), workspace, shard_path)? {
            ShardDestination::Vacant => {}
            ShardDestination::Blocked(blocker) => inspection.blockers.push((index, blocker)),
            ShardDestination::Verified(hash) => {
                check_migration_database(shard_path)?;
                let target = DbConnection::open_file_read_only(shard_path).map_err(|error| {
                    storage_error(format!("Cannot verify existing shard: {error}"), None)
                })?;
                check_migration_integrity(&target, "existing shard")?;
                let counts = workspace_row_counts_excluding_migration_audit(
                    &target,
                    &source_user_tables(&target)?,
                    &workspace.workspace_id,
                    None,
                )?;
                verify_workspace_counts(workspace, &counts)?;
                verify_shard_inventory(
                    &target,
                    workspace,
                    inventory.policies.as_deref(),
                    inventory.revisions_for(&workspace.workspace_id)?,
                )?;
                let unchanged = counts.into_keys().map(|table| (table, 0)).collect();
                inspection
                    .verified
                    .insert(index, workspace_outcome(workspace, unchanged, hash));
            }
        }
    }
    Ok(inspection)
}

enum ShardCopyError {
    Database(DbError),
    Verification(DomainError),
}

impl From<DbError> for ShardCopyError {
    fn from(error: DbError) -> Self {
        Self::Database(error)
    }
}

fn copy_workspace_to_shard(
    plan: &ShardFanoutMigrationPlan,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    preserved_source: &ShardFanoutPreservedSourceReport,
    source_tables: &BTreeSet<String>,
    policies: Option<&[StoredCurationTtlPolicy]>,
    revisions: &WorkspaceRevisions,
    catalog: &DbConnection,
) -> Result<ShardFanoutMigrationWorkspaceOutcome, DomainError> {
    let shard_path = workspace.shard_path.as_ref().ok_or_else(|| {
        storage_error(
            format!(
                "Shard fan-out migration cannot apply workspace {} without a target shard path.",
                workspace.workspace_id
            ),
            Some(
                "Rerun `ee migrate shard-fanout --dry-run --json` and resolve blockers.".to_owned(),
            ),
        )
    })?;
    let shard_id = workspace.shard_id.as_ref().ok_or_else(|| {
        storage_error(
            format!(
                "Shard fan-out migration cannot apply workspace {} without a shard id.",
                workspace.workspace_id
            ),
            Some(
                "Rerun `ee migrate shard-fanout --dry-run --json` and resolve blockers.".to_owned(),
            ),
        )
    })?;

    if let Some(parent) = shard_path.parent() {
        create_dir_all(parent)?;
    }

    // A competing migration can pass the same preview. Keep the last
    // vacancy check and the replacement of schema defaults under one lock.
    let guard = fence_destination(shard_path)?;
    if !matches!(
        inspect_shard_destination(Some(catalog), workspace, shard_path)?,
        ShardDestination::Vacant
    ) {
        return Err(storage_error(
            format!(
                "Shard destination changed during migration: {}",
                shard_path.display()
            ),
            Some("Inspect the catalog and rerun the migration plan.".to_owned()),
        ));
    }

    let target = DbConnection::open_file(shard_path).map_err(|error| {
        storage_error(
            format!(
                "Failed to open shard database {}: {error}",
                shard_path.display()
            ),
            Some("Inspect shard directory permissions and rerun the migration.".to_owned()),
        )
    })?;
    apply_schema_migrations_deterministically(&target)?;

    let target_tables = source_user_tables(&target)?;
    attach_source_database(&target, &preserved_source.preserved_path)?;
    let copy_result = target.with_transaction_error(|| {
        let counts = || {
            workspace_row_counts_excluding_migration_audit(
                &target,
                &target_tables,
                &workspace.workspace_id,
                Some("main"),
            )
            .map_err(ShardCopyError::Verification)
        };
        let mut before_counts = counts()?;
        if let Some(policies) = policies {
            // Schema creation seeds defaults. Replace them on this fresh
            // target before copying candidates, in the same transaction.
            target.restore_curation_ttl_policies(policies)?;
            before_counts.remove(POLICY_TABLE);
        }
        for table in ordered_copy_tables(source_tables, &target_tables) {
            if table == "audit_log"
                || table == POLICY_TABLE
                || table == GENERATION_TABLE
                || REBUILD_ON_SHARD.contains(&table.as_str())
            {
                continue;
            }
            copy_table_for_workspace(
                &target,
                &table,
                &workspace.workspace_id,
                source_tables,
                &target_tables,
            )?;
        }
        // The schema migrations ran on an empty shard. V125 must see the
        // actual chains to distinguish a superseded row from an author expiry.
        if revisions.needs_supersession_backfill {
            target.execute_raw(super::V125_SUPERSESSION_REDERIVE.sql())?;
        }
        copy_rechained_audit_log_for_workspace(
            &target,
            plan,
            workspace,
            shard_id,
            source_tables,
            &target_tables,
        )?;
        // Workspace creation seeds this row. Child insert triggers then
        // increment it, so the generic INSERT OR IGNORE loses the source
        // counter. Restore the exact revision after the last source write.
        if let Some(stamp) = &revisions.generation {
            target.execute(
                "UPDATE workspace_generations SET generation = ?1, updated_at = ?2 WHERE workspace_id = ?3",
                &[
                    Value::BigInt(stamp.generation),
                    Value::Text(stamp.updated_at.clone()),
                    Value::Text(workspace.workspace_id.clone()),
                ],
            )?;
        }
        let after_counts = counts()?;
        verify_workspace_counts(workspace, &after_counts).map_err(ShardCopyError::Verification)?;
        verify_shard_inventory(&target, workspace, policies, revisions)
            .map_err(ShardCopyError::Verification)?;
        diff_counts(&before_counts, &after_counts).map_err(ShardCopyError::Verification)
    });
    let detach_result = target.execute_raw("DETACH DATABASE \"source\"");
    let copied_row_counts_by_table = copy_result.map_err(|error| match error {
        ShardCopyError::Verification(error) => error,
        ShardCopyError::Database(error) => storage_error(
            format!("Failed to copy workspace {} into shard: {error}", workspace.workspace_id),
            Some("Inspect the source and shard databases, then rerun `ee migrate shard-fanout --dry-run --json`.".to_owned()),
        ),
    })?;
    detach_result.map_err(|error| {
        storage_error(
            format!("Failed to detach source database after shard fan-out copy: {error}"),
            Some("Rerun `ee doctor --json` before retrying the migration.".to_owned()),
        )
    })?;

    target
        .wal_checkpoint(WalCheckpointMode::Truncate)
        .map_err(|error| {
            storage_error(
                format!(
                    "Failed to checkpoint shard {}: {error}",
                    shard_path.display()
                ),
                None,
            )
        })?;
    check_migration_integrity(&target, "new shard")?;
    shard::ensure_standalone_database(shard_path)
        .map_err(|error| storage_error(error.to_string(), None))?;
    let (target_hash, _) = blake3_file_hash(shard_path).map_err(|error| {
        storage_error(
            format!(
                "Failed to hash shard database {}: {error}",
                shard_path.display()
            ),
            Some("Inspect the shard database file and rerun the migration.".to_owned()),
        )
    })?;

    // ee does not permit nested write ownership across databases.
    drop(target);
    drop(guard);
    write_catalog_row(catalog, plan, workspace, shard_id, shard_path, &target_hash)?;

    Ok(workspace_outcome(
        workspace,
        copied_row_counts_by_table,
        target_hash,
    ))
}

fn workspace_outcome(
    workspace: &ShardFanoutMigrationWorkspacePlan,
    copied_row_counts_by_table: BTreeMap<String, u64>,
    target_hash: String,
) -> ShardFanoutMigrationWorkspaceOutcome {
    let copied_row_count = copied_row_counts_by_table.values().copied().sum();

    ShardFanoutMigrationWorkspaceOutcome {
        workspace_id: workspace.workspace_id.clone(),
        workspace_root: workspace.workspace_root.clone(),
        shard_id: workspace.shard_id.clone(),
        shard_path: workspace.shard_path.clone(),
        row_copy_status: if copied_row_count == 0 {
            "already_present"
        } else {
            "copied"
        },
        planned_row_count: workspace.planned_row_count,
        row_counts_by_table: workspace.row_counts_by_table.clone(),
        copied_row_counts_by_table,
        copied_row_count,
        source_hash: workspace.source_hash.clone(),
        target_database_hash: Some(target_hash),
        audit_event_id: Some(migration_audit_id(&workspace.workspace_id)),
        blocker_count: workspace.blockers.len(),
    }
}

fn source_user_tables(conn: &DbConnection) -> Result<BTreeSet<String>, DomainError> {
    conn.list_user_tables()
        .map(|tables| tables.into_iter().collect())
        .map_err(|error| storage_error(format!("Failed to list database tables: {error}"), None))
}

fn workspace_row_counts(
    conn: &DbConnection,
    tables: &BTreeSet<String>,
    workspace_id: &str,
    schema: Option<&str>,
) -> Result<BTreeMap<String, u64>, DomainError> {
    workspace_row_counts_with_excluded_audit_id(conn, tables, workspace_id, schema, None)
}

fn workspace_row_counts_excluding_migration_audit(
    conn: &DbConnection,
    tables: &BTreeSet<String>,
    workspace_id: &str,
    schema: Option<&str>,
) -> Result<BTreeMap<String, u64>, DomainError> {
    let excluded_audit_id = migration_audit_id(workspace_id);
    workspace_row_counts_with_excluded_audit_id(
        conn,
        tables,
        workspace_id,
        schema,
        Some(&excluded_audit_id),
    )
}

fn workspace_row_counts_with_excluded_audit_id(
    conn: &DbConnection,
    tables: &BTreeSet<String>,
    workspace_id: &str,
    schema: Option<&str>,
    excluded_audit_id: Option<&str>,
) -> Result<BTreeMap<String, u64>, DomainError> {
    let mut counts = BTreeMap::new();
    for table in ordered_count_tables(tables) {
        let source_columns = table_columns(conn, &table)?;
        let scope =
            copy_scope_for_table(&table, &source_columns, tables.contains("recorder_links"));
        if scope == CopyScope::Skip {
            continue;
        }
        let Some(predicate) = workspace_predicate(scope, workspace_id, schema) else {
            continue;
        };
        let predicate = if table == "audit_log" {
            excluded_audit_id.map_or(predicate.clone(), |audit_id| {
                format!(
                    "({predicate}) AND row.\"id\" != {}",
                    sqlite_string_literal(audit_id)
                )
            })
        } else {
            predicate
        };
        let sql = format!(
            "SELECT COALESCE(COUNT(*), 0) FROM {} AS row WHERE {}",
            table_ref(schema, &table),
            predicate
        );
        let rows = conn.query(&sql, &[]).map_err(|error| {
            storage_error(
                format!("Failed to count {table} rows for workspace {workspace_id}: {error}"),
                None,
            )
        })?;
        let count = rows
            .first()
            .and_then(|row| row.get(0).and_then(sql_count_value_to_u64))
            .ok_or_else(|| {
                storage_error(
                    format!("Failed to read {table} row count for workspace {workspace_id}"),
                    None,
                )
            })?;
        counts.insert(table, count);
    }
    Ok(counts)
}

fn sql_count_value_to_u64(value: &Value) -> Option<u64> {
    value
        .as_i64()
        .and_then(|count| u64::try_from(count).ok())
        .or_else(|| value.as_str().and_then(|raw| raw.parse::<u64>().ok()))
        .or_else(|| {
            let count = value.as_f64()?;
            if count.is_finite() && count >= 0.0 && count.fract() == 0.0 {
                format!("{count:.0}").parse::<u64>().ok()
            } else {
                None
            }
        })
}

fn apply_schema_migrations_deterministically(conn: &DbConnection) -> Result<(), DomainError> {
    conn.execute_raw(MIGRATION_TABLE_DDL)
        .and_then(|()| conn.execute_raw(MIGRATION_TABLE_NAME_INDEX_DDL))
        .map_err(|error| {
            storage_error(
                format!("Failed to initialize shard migration table: {error}"),
                None,
            )
        })?;

    for migration in MIGRATIONS {
        let already_applied = conn.has_migration(migration.version()).map_err(|error| {
            storage_error(
                format!("Failed to inspect shard migration state: {error}"),
                None,
            )
        })?;
        if already_applied {
            continue;
        }
        let record = MigrationRecord::new(
            migration.version(),
            migration.name(),
            migration.checksum(),
            DETERMINISTIC_MIGRATION_APPLIED_AT,
        )
        .map_err(|error| {
            storage_error(format!("Failed to prepare migration record: {error}"), None)
        })?;
        conn.with_transaction(|| {
            if conn.has_migration(migration.version())? {
                return Ok(());
            }
            conn.execute_raw(migration.sql())?;
            conn.record_migration(&record)
        })
        .map_err(|error| {
            storage_error(
                format!(
                    "Failed to apply deterministic shard schema migration v{} ({}): {error}",
                    migration.version(),
                    migration.name()
                ),
                None,
            )
        })?;
    }
    Ok(())
}

fn ensure_catalog_schema(catalog: &DbConnection) -> Result<(), DomainError> {
    catalog.execute_raw(CATALOG_DDL).map_err(|error| {
        storage_error(format!("Failed to initialize shard catalog: {error}"), None)
    })
}

enum ShardDestination {
    Vacant,
    Verified(String),
    Blocked(shard::ShardFanoutDegradation),
}

fn inspect_shard_destination(
    catalog: Option<&DbConnection>,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    shard_path: &Path,
) -> Result<ShardDestination, DomainError> {
    let exists = destination_exists(shard_path)?;
    let recorded = match catalog {
        Some(catalog) => catalog_target_hash(catalog, workspace, shard_path)?,
        None => None,
    };
    let recorded_hash = match (exists, recorded) {
        (false, None) => return Ok(ShardDestination::Vacant),
        (true, Some(hash)) => hash,
        _ => {
            let blocker = shard::ShardFanoutDegradation::new(
                "shard_fanout_target_unverified",
                "high",
                "The shard file and its completed catalog receipt must either both exist or both be absent.",
                "Preserve the existing files and inspect the catalog. Use a separate empty destination for a new copy.",
            );
            return Ok(ShardDestination::Blocked(blocker));
        }
    };
    let (current_hash, _) = blake3_file_hash(shard_path).map_err(|error| {
        storage_error(
            format!(
                "Failed to hash existing shard {}: {error}",
                shard_path.display()
            ),
            None,
        )
    })?;
    if recorded_hash == current_hash {
        return Ok(ShardDestination::Verified(current_hash));
    }
    let blocker = shard::ShardFanoutDegradation::new(
        SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE,
        "high",
        "Existing shard database hash does not match the hash recorded in shard_fanout_catalog.",
        "Preserve both copies and inspect the changes before retrying the migration.",
    );
    Ok(ShardDestination::Blocked(blocker))
}

fn catalog_target_hash(
    catalog: &DbConnection,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    shard_path: &Path,
) -> Result<Option<String>, DomainError> {
    let Some((source, target)) = completed_shard_hashes(
        catalog,
        &workspace.workspace_id,
        &workspace.workspace_root,
        workspace.shard_id.as_deref(),
        shard_path,
        &workspace.source_database_path,
    )?
    else {
        return Ok(None);
    };
    if workspace.source_hash.as_deref() != Some(source.as_str()) {
        return Err(storage_error(
            format!(
                "Source hash differs from the shard receipt for workspace {}.",
                workspace.workspace_id
            ),
            Some("Preserve both stores and inspect the source before retrying.".to_owned()),
        ));
    }
    Ok(Some(target))
}

// A copy receipt binds the original source and target together. Migration
// additionally requires today's source to match. Doctor can check the copy
// even after legitimate writes to the still-authoritative legacy database.
fn completed_shard_hashes(
    catalog: &DbConnection,
    workspace_id: &str,
    workspace_root: &Path,
    shard_id: Option<&str>,
    shard_path: &Path,
    source_path: &Path,
) -> Result<Option<(String, String)>, DomainError> {
    let sql = format!(
        "SELECT target_database_hash, migration_state, shard_path, source_database_path, source_database_hash, shard_id, catalog_schema_version, rollback_available, last_verified_hashes, preserved_source_path, workspace_registry_mirror, shard_generation FROM {} WHERE workspace_id = ?1 LIMIT 2",
        sqlite_identifier(CATALOG_TABLE)
    );
    let rows = catalog
        .query(&sql, &[Value::Text(workspace_id.to_owned())])
        .map_err(|error| {
            storage_error(format!("Failed to inspect shard catalog: {error}"), None)
        })?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let field = |index| row.get(index).and_then(|value| value.as_str());
    let rollback_path = shard::preserved_legacy_database_path(source_path);
    let digest = |index| {
        field(index).filter(|hash| {
            hash.strip_prefix("blake3:").is_some_and(|hex| {
                hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
        })
    };
    if rows.len() == 1
        && field(1) == Some("completed")
        && field(2) == Some(path_string(shard_path)?.as_str())
        && field(3) == Some(path_string(source_path)?.as_str())
        && let Some(source) = digest(4)
        && shard_id.is_some()
        && field(5) == shard_id
        && row.get(6).and_then(sql_count_value_to_u64)
            == Some(u64::from(SHARD_FANOUT_CATALOG_SCHEMA_VERSION))
        && row.get(7).and_then(sql_count_value_to_u64) == Some(1)
        && let Some(hash) = digest(0)
        && let Some(hashes) =
            field(8).and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        && hashes["targetDatabaseHash"].as_str() == Some(hash)
        && hashes["sourceDatabaseHash"].as_str() == field(4)
        && hashes["preservedSourceHash"].as_str() == field(4)
        && field(9) == Some(path_string(&rollback_path)?.as_str())
        && let Some(mirror) =
            field(10).and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        && mirror["workspaceId"].as_str() == Some(workspace_id)
        && mirror["workspaceRoot"].as_str() == Some(path_string(workspace_root)?.as_str())
        && row.get(11).and_then(sql_count_value_to_u64) == Some(1)
    {
        return Ok(Some((source.to_owned(), hash.to_owned())));
    }
    Err(storage_error(
        format!("Incomplete or mismatched shard receipt for workspace {workspace_id}."),
        Some("Preserve the catalog and shards. Check the source and destination paths and the source hash.".to_owned()),
    ))
}

/// Inspect only the resolver-selected destination. Never open a path read
/// from the catalog. Even a read-only engine open can write namespace
/// sidecars, so query a private bounded copy and stream the shard as bytes.
/// None means the comparison was inconclusive, never a mismatch.
pub(crate) fn shard_copy_matches_receipt(
    report: &shard::ShardFanoutStatusReport,
    source_path: &Path,
) -> Option<bool> {
    const CATALOG_LIMIT: u64 = 8 * 1024 * 1024;
    const SHARD_LIMIT: u64 = 64 * 1024 * 1024;

    let shard_path = report.shard_path.as_deref()?;
    let catalog_path = &report.catalog_path;
    // Only the catalog goes through the engine. A readable empty or
    // truncated shard is itself evidence of drift, even without a header.
    if super::unreadable_database_file(catalog_path).is_some() {
        return None;
    }
    let (catalog, catalog_meta) = open_copy_probe(catalog_path, CATALOG_LIMIT)?;
    let (target, target_meta) = open_copy_probe(shard_path, SHARD_LIMIT)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = builder.prefix("ee-shard-check-").tempdir().ok()?;
    let snapshot = temp.path().join("catalog.db");
    let mut output = File::create_new(&snapshot).ok()?;
    if io::copy(&mut catalog.take(catalog_meta.len() + 1), &mut output).ok()? != catalog_meta.len()
    {
        return None;
    }
    drop(output);
    let db = DbConnection::open_file_read_only(snapshot).ok()?;
    if !source_user_tables(&db).ok()?.contains(CATALOG_TABLE) {
        return None;
    }
    let (_, expected) = completed_shard_hashes(
        &db,
        report.workspace_id.as_deref()?,
        report.workspace_root.as_deref()?,
        report.shard_id.as_deref(),
        shard_path,
        source_path,
    )
    .ok()??;
    let (actual, bytes) = blake3_reader_hash(target.take(target_meta.len() + 1)).ok()?;
    if bytes != target_meta.len()
        || !copy_probe_unchanged(shard_path, &target_meta)
        || !copy_probe_unchanged(catalog_path, &catalog_meta)
    {
        return None;
    }
    Some(actual == expected)
}

fn open_copy_probe(path: &Path, limit: u64) -> Option<(File, fs::Metadata)> {
    super::validate_file_database_open_path(path, DbOperation::OpenReadOnly).ok()?;
    if !destination_exists(path).ok()? {
        return None;
    }
    let file = super::open_database_probe(path).ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= limit).then_some((file, meta))
}

fn copy_probe_unchanged(path: &Path, before: &fs::Metadata) -> bool {
    let Ok(after) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return false;
        }
    }
    after.is_file()
        && before.len() == after.len()
        && before
            .modified()
            .is_ok_and(|time| after.modified().ok() == Some(time))
        && shard::ensure_standalone_database(path).is_ok()
}

fn attach_source_database(target: &DbConnection, source_path: &Path) -> Result<(), DomainError> {
    let sql = format!(
        "ATTACH DATABASE {} AS {}",
        sqlite_string_literal(&path_string(source_path)?),
        sqlite_identifier("source")
    );
    target.execute_raw(&sql).map_err(|error| {
        storage_error(
            format!(
                "Failed to attach source database {}: {error}",
                source_path.display()
            ),
            None,
        )
    })
}

fn copy_table_for_workspace(
    target: &DbConnection,
    table: &str,
    workspace_id: &str,
    source_tables: &BTreeSet<String>,
    target_tables: &BTreeSet<String>,
) -> crate::db::Result<()> {
    if !source_tables.contains(table) || !target_tables.contains(table) {
        return Ok(());
    }
    let source_columns = table_columns_db(target, table, Some("source"))?;
    let target_columns = table_columns_db(target, table, None)?;
    let scope = copy_scope_for_table(
        table,
        &source_columns,
        source_tables.contains("recorder_links"),
    );
    if scope == CopyScope::Skip {
        return Ok(());
    }
    let Some(predicate) = workspace_predicate(scope, workspace_id, Some("source")) else {
        return Ok(());
    };
    let target_column_set = target_columns.iter().collect::<BTreeSet<_>>();
    let columns = source_columns
        .iter()
        .filter(|column| target_column_set.contains(column))
        .cloned()
        .collect::<Vec<_>>();
    if columns.is_empty() {
        return Ok(());
    }
    let insert_columns = columns
        .iter()
        .map(|column| sqlite_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    let select_columns = columns
        .iter()
        .map(|column| format!("row.{}", sqlite_identifier(column)))
        .collect::<Vec<_>>()
        .join(", ");
    // The pack ledger is consumed in admission order. Sorting by ID changes
    // that order for backdated or caller-supplied identifiers.
    let order_by = if table == "pack_records" {
        "row.rowid"
    } else {
        select_columns.as_str()
    };
    let sql = format!(
        "INSERT OR IGNORE INTO {} ({}) SELECT {} FROM {} AS row WHERE {} ORDER BY {}",
        sqlite_identifier(table),
        insert_columns,
        select_columns,
        table_ref(Some("source"), table),
        predicate,
        order_by
    );
    target.execute_raw(&sql)
}

// Match stored_audit_from_row, projecting absent pre-V033 columns as NULL.
fn audit_source_projection(columns: &[String]) -> String {
    [
        "id",
        "workspace_id",
        "timestamp",
        "actor",
        "action",
        "target_type",
        "target_id",
        "details",
        "surface",
        "mutation_kind",
        "before_hash",
        "after_hash",
        "prev_row_hash",
        "this_row_hash",
    ]
    .map(|column| {
        if columns.iter().any(|name| name == column) {
            format!("row.{}", sqlite_identifier(column))
        } else {
            "NULL".to_owned()
        }
    })
    .join(", ")
}

// The source chain spans workspaces and global events. Check it before
// splitting it into independent chains, while the source writer is fenced.
// Page in append order so tied timestamps and caller-supplied IDs do not
// reorder events, and checking all workspaces does not hold every payload.
fn verify_source_audit(source: &DbConnection) -> Result<(), DomainError> {
    const PAGE_SIZE: usize = 256;
    const FIELD_COUNT: usize = super::AUDIT_INSERT_VALUE_COUNT;
    let invalid = || {
        storage_error(
            "Cannot verify the source audit log before shard fan-out.".to_owned(),
            Some("Preserve the source and inspect its audit history before retrying.".to_owned()),
        )
    };
    let columns = table_columns(source, "audit_log")?;
    if columns.iter().any(|name| name == "prev_row_hash")
        != columns.iter().any(|name| name == "this_row_hash")
    {
        return Err(invalid());
    }
    let projection = audit_source_projection(&columns);
    let sql = format!(
        "SELECT {projection}, row.rowid FROM audit_log AS row WHERE row.rowid >= ?1 ORDER BY row.rowid LIMIT {PAGE_SIZE}"
    );
    let mut cursor = i64::MIN;
    let mut previous = None;
    loop {
        let page = source
            .query(&sql, &[Value::BigInt(cursor)])
            .map_err(|_| invalid())?;
        for row in &page {
            let id = row
                .get(FIELD_COUNT)
                .and_then(Value::as_i64)
                .ok_or_else(invalid)?;
            if id < cursor
                || (0..FIELD_COUNT)
                    .any(|i| !matches!(row.get(i), Some(Value::Null | Value::Text(_))))
            {
                return Err(invalid());
            }
            let entry = super::stored_audit_from_row(row).map_err(|_| invalid())?;
            if chrono::DateTime::parse_from_rfc3339(&entry.timestamp).is_err()
                || entry.prev_row_hash != previous
                || entry
                    .workspace_id
                    .as_deref()
                    .is_some_and(|workspace| entry.id == migration_audit_id(workspace))
            {
                return Err(invalid());
            }
            match &entry.this_row_hash {
                // V033 left existing history unhashed. Once hashing starts,
                // a missing hash must not silently reset the chain.
                None if previous.is_none() => {}
                Some(hash) if *hash == compute_audit_row_hash(&entry) => {
                    previous = entry.this_row_hash;
                }
                _ => return Err(invalid()),
            }
            let Some(next) = id.checked_add(1) else {
                return Ok(());
            };
            cursor = next;
        }
        if page.len() < PAGE_SIZE {
            return Ok(());
        }
    }
}

fn copy_rechained_audit_log_for_workspace(
    target: &DbConnection,
    plan: &ShardFanoutMigrationPlan,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    shard_id: &str,
    source_tables: &BTreeSet<String>,
    target_tables: &BTreeSet<String>,
) -> crate::db::Result<()> {
    if !target_tables.contains("audit_log") {
        return Ok(());
    }

    let mut entries = vec![migration_audit_event(plan, workspace, shard_id)];
    if source_tables.contains("audit_log") {
        let columns = table_columns_db(target, "audit_log", Some("source"))?;
        if columns.iter().any(|column| column == "workspace_id") {
            let sql = format!(
                "SELECT {} FROM {} AS row WHERE row.\"workspace_id\" = ?1",
                audit_source_projection(&columns),
                table_ref(Some("source"), "audit_log"),
            );
            for row in target.query(&sql, &[Value::Text(workspace.workspace_id.clone())])? {
                entries.push(super::stored_audit_from_row(&row)?);
            }
        }
    }

    sort_shard_audit(&mut entries);
    let mut prev_row_hash = None;
    for mut entry in entries {
        entry.prev_row_hash = prev_row_hash;
        prev_row_hash = Some(target.insert_prepared_audit_entry(&entry)?);
    }

    Ok(())
}

// Match audit verify within a single workspace. The synthetic event can
// tie with or follow real history, even at the Unix epoch.
fn sort_shard_audit(entries: &mut [StoredAuditEntry]) {
    entries.sort_unstable_by(|a, b| (&a.timestamp, &a.id).cmp(&(&b.timestamp, &b.id)));
}

fn migration_audit_event(
    plan: &ShardFanoutMigrationPlan,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    shard_id: &str,
) -> StoredAuditEntry {
    let details = serde_json::json!({
        "schema": SHARD_FANOUT_MIGRATION_AUDIT_SCHEMA_V1,
        "workspace_id": workspace.workspace_id.clone(),
        "workspace_path": workspace.workspace_root.display().to_string(),
        "shard_id": shard_id,
        "catalog_path": plan.catalog_path.as_ref().map(|path| path.display().to_string()),
        "source_db_path": plan.source_database_path.display().to_string(),
        "target_db_path": workspace.shard_path.as_ref().map(|path| path.display().to_string()),
        "preserved_source_path": plan.preserved_source_database_path.display().to_string(),
        "source_db_hash": plan.source_database_hash.clone(),
        "target_db_hash": serde_json::Value::Null,
        "migration_phase": "audit_written",
        "dry_run": false,
        "actor": MIGRATION_ACTOR,
        "elapsed_ms": 0,
        "row_counts": workspace.row_counts_by_table.clone(),
        "rollback_available": true,
        "degraded_codes": [],
        "recovery": [],
        "message": "Shard fan-out migration copied workspace rows and preserved source database."
    });
    StoredAuditEntry {
        id: migration_audit_id(&workspace.workspace_id),
        workspace_id: Some(workspace.workspace_id.clone()),
        timestamp: MIGRATION_AUDIT_TIMESTAMP.to_owned(),
        actor: Some(MIGRATION_ACTOR.to_owned()),
        action: MIGRATION_AUDIT_ACTION.to_owned(),
        target_type: Some("workspace".to_owned()),
        target_id: Some(workspace.workspace_id.clone()),
        details: Some(details.to_string()),
        surface: "shard_fanout".to_owned(),
        mutation_kind: "migration".to_owned(),
        before_hash: None,
        after_hash: None,
        prev_row_hash: None,
        this_row_hash: None,
    }
}

fn write_catalog_row(
    catalog: &DbConnection,
    plan: &ShardFanoutMigrationPlan,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    shard_id: &str,
    shard_path: &Path,
    target_hash: &str,
) -> Result<(), DomainError> {
    let workspace_registry_mirror = serde_json::json!({
        "workspaceId": workspace.workspace_id.clone(),
        "workspaceRoot": workspace.workspace_root.display().to_string(),
    });
    let verified_hashes = serde_json::json!({
        "sourceDatabaseHash": plan.source_database_hash.clone(),
        "targetDatabaseHash": target_hash,
        "preservedSourceHash": plan.source_database_hash.clone(),
    });
    let sql = format!(
        "INSERT INTO {} (workspace_id, workspace_registry_mirror, shard_id, shard_path, catalog_schema_version, shard_generation, migration_state, last_verified_hashes, rollback_available, preserved_source_path, source_database_path, source_database_hash, target_database_hash, migrated_at) VALUES ({}, {}, {}, {}, {}, 1, 'completed', {}, 1, {}, {}, {}, {}, {})",
        sqlite_identifier(CATALOG_TABLE),
        sqlite_string_literal(&workspace.workspace_id),
        sqlite_string_literal(&workspace_registry_mirror.to_string()),
        sqlite_string_literal(shard_id),
        sqlite_string_literal(&path_string(shard_path)?),
        SHARD_FANOUT_CATALOG_SCHEMA_VERSION,
        sqlite_string_literal(&verified_hashes.to_string()),
        sqlite_string_literal(&path_string(&plan.preserved_source_database_path)?),
        sqlite_string_literal(&path_string(&plan.source_database_path)?),
        optional_sqlite_string_literal(plan.source_database_hash.as_deref()),
        sqlite_string_literal(target_hash),
        sqlite_string_literal(MIGRATION_AUDIT_TIMESTAMP)
    );
    catalog.execute_raw(&sql).map_err(|error| {
        storage_error(
            format!(
                "Failed to write shard catalog row for workspace {}: {error}",
                workspace.workspace_id
            ),
            None,
        )
    })
}

// Scoped counts alone cannot distinguish a mixed shard or a missing migration
// event. Check both fresh copies and replayed receipts against the stored rows.
fn verify_shard_inventory(
    target: &DbConnection,
    workspace: &ShardFanoutMigrationWorkspacePlan,
    policies: Option<&[StoredCurationTtlPolicy]>,
    revisions: &WorkspaceRevisions,
) -> Result<(), DomainError> {
    let id = &workspace.workspace_id;
    let workspaces = target
        .list_workspaces()
        .map_err(|error| storage_error(format!("Cannot verify shard workspace: {error}"), None))?;
    if !matches!(workspaces.as_slice(), [row] if &row.id == id && Path::new(&row.path) == workspace.workspace_root)
    {
        return Err(storage_error(
            format!("Shard workspace inventory does not match {id}."),
            None,
        ));
    }
    check_migration_references(target, "shard")?;
    if let Some(expected) = &revisions.generation
        && &workspace_generation(target, id)? != expected
    {
        return Err(storage_error(
            "Shard workspace generation does not match the source.".to_owned(),
            Some("Preserve both copies and retry in an empty destination.".to_owned()),
        ));
    }
    // A receipt from an older copier can match the file hash and every
    // count even if an obsolete revision is still marked as a live head.
    if revisions.needs_supersession_backfill {
        let invalid = || {
            storage_error(
                "Cannot verify legacy memory supersession in the shard.".to_owned(),
                Some("Preserve both copies and retry in an empty destination.".to_owned()),
            )
        };
        let missed = target
            .query(
                "SELECT 1 FROM memories AS prior
                 WHERE prior.superseded_at IS NULL AND prior.valid_to IS NOT NULL
                   AND EXISTS (SELECT 1 FROM memories AS newer
                               WHERE newer.workspace_id = prior.workspace_id
                                 AND newer.logical_id = prior.logical_id
                                 AND (julianday(newer.created_at) > julianday(prior.created_at)
                                      OR (julianday(newer.created_at) = julianday(prior.created_at)
                                          AND newer.id > prior.id)))
                 LIMIT 1",
                &[],
            )
            .map_err(|_| invalid())?;
        if !missed.is_empty() {
            return Err(invalid());
        }
    }
    if let Some(expected) = policies {
        let actual = target.list_curation_ttl_policies().map_err(|error| {
            storage_error(
                format!("Cannot verify shard curation policies: {error}"),
                None,
            )
        })?;
        if actual != expected {
            return Err(storage_error(
                format!("Shard curation policies do not match the source for {id}."),
                Some("Preserve both copies and retry in an empty destination.".to_owned()),
            ));
        }
    }
    let mut entries = target
        .list_audit_entries(None, None)
        .map_err(|error| storage_error(format!("Cannot verify shard audit log: {error}"), None))?;
    let event = migration_audit_id(id);
    sort_shard_audit(&mut entries);
    if !entries
        .iter()
        .any(|row| row.id == event && row.action == MIGRATION_AUDIT_ACTION)
    {
        return Err(storage_error(
            format!("Missing migration event for {id}."),
            None,
        ));
    }
    let mut previous = None;
    for row in &entries {
        if row.workspace_id.as_ref() != Some(id)
            || chrono::DateTime::parse_from_rfc3339(&row.timestamp).is_err()
            || row.prev_row_hash.as_ref() != previous
            || row.this_row_hash.as_deref() != Some(compute_audit_row_hash(row).as_str())
        {
            return Err(storage_error(
                format!("Invalid shard audit chain for {id}."),
                None,
            ));
        }
        previous = row.this_row_hash.as_ref();
    }
    Ok(())
}

fn verify_workspace_counts(
    workspace: &ShardFanoutMigrationWorkspacePlan,
    actual: &BTreeMap<String, u64>,
) -> Result<(), DomainError> {
    for (table, expected) in &workspace.row_counts_by_table {
        let actual_count = actual.get(table).copied().unwrap_or_default();
        if actual_count != *expected {
            return Err(storage_error(
                format!(
                    "Shard row-count verification failed for workspace {} table {}: expected {}, found {}.",
                    workspace.workspace_id, table, expected, actual_count
                ),
                Some("Inspect the source and shard databases, then rerun `ee migrate shard-fanout --dry-run --json`.".to_owned()),
            ));
        }
    }
    Ok(())
}

fn diff_counts(
    before: &BTreeMap<String, u64>,
    after: &BTreeMap<String, u64>,
) -> Result<BTreeMap<String, u64>, DomainError> {
    let mut copied = BTreeMap::new();
    for (table, after_count) in after {
        let before_count = before.get(table).copied().unwrap_or_default();
        let copied_count = after_count.checked_sub(before_count).ok_or_else(|| {
            storage_error(
                format!(
                    "Shard row-count regression for table {table}: before {before_count}, after {after_count}."
                ),
                Some(
                    "Inspect the shard database for concurrent mutation or corruption before retrying `ee migrate shard-fanout --json`."
                        .to_owned(),
                ),
            )
        })?;
        copied.insert(table.clone(), copied_count);
    }
    Ok(copied)
}

fn ordered_count_tables(tables: &BTreeSet<String>) -> Vec<String> {
    ordered_copy_tables(tables, tables)
}

fn ordered_copy_tables(
    source_tables: &BTreeSet<String>,
    target_tables: &BTreeSet<String>,
) -> Vec<String> {
    const KNOWN_ORDER: &[&str] = &[
        "workspaces",
        "agents",
        "memories",
        "audit_log",
        "memory_tags",
        "memory_seals",
        "memory_anchors",
        "memory_code_anchor_sources",
        "memory_sentinel_specs",
        "memory_sentinel_results",
        "curation_candidates",
        "procedural_rules",
        "rule_source_memories",
        "rule_tags",
        "search_index_jobs",
        "pack_records",
        "memory_links",
        "sessions",
        "session_exclusions",
        "evidence_spans",
        // Native pack rows validate both the owner and the rule or session evidence
        // with insertion triggers. Copy them only after all source parents exist.
        "pack_items",
        "pack_omissions",
        "pack_evidence_items",
        "pack_rule_items",
        "import_ledger",
        "feedback_events",
        "task_episodes",
        "model_registry",
        "graph_snapshots",
        "graph_algorithm_witnesses",
        "graph_algorithm_results",
        "agent_installations",
        "agent_history_sources",
        "artifacts",
        "artifact_links",
        "feedback_quarantine",
        "tripwires",
        "tripwire_check_events",
        "rationale_traces",
        "rationale_trace_links",
        "recorder_runs",
        "recorder_events",
        "recorder_links",
        "certificates",
        "trust_quarantine",
        "learning_observations",
        "procedures",
        "procedure_events",
        "plan_recipes",
        "causal_evidence",
        "ee_wal_holds",
        "preflight_bypass_tokens",
        "agent_context_profiles",
        "mesh_peers",
        "mesh_peer_cursors",
        "mesh_import_ledger",
        "mesh_memory_mappings",
        "mesh_body_cache_metadata",
    ];
    let mut ordered = Vec::new();
    let mut seen = BTreeSet::new();
    for table in KNOWN_ORDER {
        if source_tables.contains(*table) && target_tables.contains(*table) {
            ordered.push((*table).to_owned());
            seen.insert((*table).to_owned());
        }
    }
    for table in source_tables.intersection(target_tables) {
        if !seen.contains(table) && table != "ee_schema_migrations" && table != "ee_advisory_locks"
        {
            ordered.push(table.clone());
        }
    }
    ordered
}

fn copy_scope_for_table(table: &str, columns: &[String], has_recorder_links: bool) -> CopyScope {
    match table {
        "ee_schema_migrations" | "ee_advisory_locks" => CopyScope::Skip,
        "workspaces" => CopyScope::WorkspaceColumn("id"),
        "situation_records" => CopyScope::WorkspaceColumn("workspace_scope"),
        POLICY_TABLE => CopyScope::SharedPolicy,
        "memory_tags"
        | "memory_seals"
        | "memory_anchors"
        | "memory_code_anchor_sources"
        | "memory_sentinel_specs" => CopyScope::MemoryChild,
        "memory_sentinel_results" => CopyScope::SentinelResult,
        "rule_source_memories" => CopyScope::RuleSourceMemories,
        "rule_tags" => CopyScope::RuleTags,
        "pack_items" | "pack_omissions" => CopyScope::PackItemOrOmission,
        "pack_evidence_items" | "pack_rule_items" => CopyScope::PackChild,
        "memory_links" => CopyScope::MemoryLinks,
        "artifact_links" => CopyScope::ArtifactLinks,
        "rationale_trace_links" => CopyScope::RationaleTraceLinks,
        "recorder_runs" if has_recorder_links => CopyScope::RecorderRunsWithLinks,
        "recorder_events" if has_recorder_links => CopyScope::RecorderEventsWithLinks,
        "recorder_events" => CopyScope::RecorderEvents,
        _ if columns.iter().any(|column| column == "workspace_id") => {
            CopyScope::WorkspaceColumn("workspace_id")
        }
        _ => CopyScope::Skip,
    }
}

fn workspace_predicate(
    scope: CopyScope,
    workspace_id: &str,
    schema: Option<&str>,
) -> Option<String> {
    let workspace = sqlite_string_literal(workspace_id);
    let memories = table_ref(schema, "memories");
    let rules = table_ref(schema, "procedural_rules");
    let packs = table_ref(schema, "pack_records");
    let artifacts = table_ref(schema, "artifacts");
    let traces = table_ref(schema, "rationale_traces");
    let recorder_runs = table_ref(schema, "recorder_runs");
    let recorder_links = table_ref(schema, "recorder_links");
    match scope {
        CopyScope::WorkspaceColumn(column) => Some(format!("row.\"{column}\" = {workspace}")),
        CopyScope::SharedPolicy => Some("1 = 1".to_owned()),
        CopyScope::MemoryChild => Some(format!(
            "EXISTS (SELECT 1 FROM {memories} AS m WHERE m.\"id\" = row.\"memory_id\" AND m.\"workspace_id\" = {workspace})"
        )),
        CopyScope::SentinelResult => {
            let specs = table_ref(schema, "memory_sentinel_specs");
            Some(format!(
                "row.spec_hash IN (SELECT spec_hash FROM {specs} WHERE memory_id IN (SELECT id FROM {memories} WHERE workspace_id = {workspace}))"
            ))
        }
        CopyScope::RuleSourceMemories => Some(format!(
            "EXISTS (SELECT 1 FROM {rules} AS r WHERE r.\"id\" = row.\"rule_id\" AND r.\"workspace_id\" = {workspace}) AND EXISTS (SELECT 1 FROM {memories} AS m WHERE m.\"id\" = row.\"memory_id\" AND m.\"workspace_id\" = {workspace})"
        )),
        CopyScope::RuleTags => Some(format!(
            "EXISTS (SELECT 1 FROM {rules} AS r WHERE r.\"id\" = row.\"rule_id\" AND r.\"workspace_id\" = {workspace})"
        )),
        CopyScope::PackItemOrOmission => Some(format!(
            "EXISTS (SELECT 1 FROM {packs} AS p WHERE p.id = row.pack_id AND p.workspace_id = {workspace}) AND (row.memory_id IS NULL OR EXISTS (SELECT 1 FROM {memories} AS m WHERE m.id = row.memory_id AND m.workspace_id = {workspace}))"
        )),
        CopyScope::PackChild => Some(format!(
            "EXISTS (SELECT 1 FROM {packs} AS p WHERE p.id = row.pack_id AND p.workspace_id = {workspace})"
        )),
        CopyScope::MemoryLinks => Some(format!(
            "EXISTS (SELECT 1 FROM {memories} AS src WHERE src.\"id\" = row.\"src_memory_id\" AND src.\"workspace_id\" = {workspace}) AND EXISTS (SELECT 1 FROM {memories} AS dst WHERE dst.\"id\" = row.\"dst_memory_id\" AND dst.\"workspace_id\" = {workspace})"
        )),
        CopyScope::ArtifactLinks => Some(format!(
            "EXISTS (SELECT 1 FROM {artifacts} AS a WHERE a.\"id\" = row.\"artifact_id\" AND a.\"workspace_id\" = {workspace})"
        )),
        CopyScope::RationaleTraceLinks => Some(format!(
            "EXISTS (SELECT 1 FROM {traces} AS t WHERE t.\"trace_id\" = row.\"trace_id\" AND t.\"workspace_id\" = {workspace})"
        )),
        CopyScope::RecorderRunsWithLinks => Some(format!(
            "row.\"workspace_id\" = {workspace} OR (row.\"workspace_id\" IS NULL AND EXISTS (SELECT 1 FROM {recorder_links} AS l WHERE l.\"run_id\" = row.\"run_id\" AND l.\"workspace_id\" = {workspace}))"
        )),
        CopyScope::RecorderEventsWithLinks => Some(format!(
            "EXISTS (SELECT 1 FROM {recorder_runs} AS r WHERE r.\"run_id\" = row.\"run_id\" AND (r.\"workspace_id\" = {workspace} OR (r.\"workspace_id\" IS NULL AND EXISTS (SELECT 1 FROM {recorder_links} AS l WHERE l.\"run_id\" = r.\"run_id\" AND l.\"workspace_id\" = {workspace}))))"
        )),
        CopyScope::RecorderEvents => Some(format!(
            "EXISTS (SELECT 1 FROM {recorder_runs} AS r WHERE r.\"run_id\" = row.\"run_id\" AND r.\"workspace_id\" = {workspace})"
        )),
        CopyScope::Skip => None,
    }
}

fn table_columns(conn: &DbConnection, table: &str) -> Result<Vec<String>, DomainError> {
    table_columns_db(conn, table, None)
        .map_err(|error| storage_error(format!("Failed to inspect table {table}: {error}"), None))
}

fn table_columns_db(
    conn: &DbConnection,
    table: &str,
    schema: Option<&str>,
) -> crate::db::Result<Vec<String>> {
    let sql = match schema {
        Some(schema) => format!(
            "PRAGMA {}.table_info({})",
            sqlite_identifier(schema),
            sqlite_string_literal(table)
        ),
        None => format!("PRAGMA table_info({})", sqlite_string_literal(table)),
    };
    let rows = conn.query(&sql, &[])?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            row.get(1)
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
        .collect())
}

fn table_ref(schema: Option<&str>, table: &str) -> String {
    match schema {
        Some(schema) => format!("{}.{}", sqlite_identifier(schema), sqlite_identifier(table)),
        None => sqlite_identifier(table),
    }
}

fn sqlite_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn sqlite_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn optional_sqlite_string_literal(value: Option<&str>) -> String {
    value.map_or_else(|| "NULL".to_owned(), sqlite_string_literal)
}

fn path_string(path: &Path) -> Result<String, DomainError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        storage_error(
            format!("Path is not valid UTF-8: {}", path.display()),
            Some("Use UTF-8 source and destination paths for shard fan-out migration.".to_owned()),
        )
    })
}

fn create_dir_all(path: &Path) -> Result<(), DomainError> {
    fs::create_dir_all(path).map_err(|error| {
        storage_error(
            format!("Failed to create directory {}: {error}", path.display()),
            Some("Inspect directory permissions and available disk space.".to_owned()),
        )
    })
}

fn blake3_file_hash(path: &Path) -> io::Result<(String, u64)> {
    blake3_reader_hash(super::open_database_probe(path)?)
}

fn blake3_reader_hash(mut file: impl Read) -> io::Result<(String, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut bytes = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        bytes = checked_add_file_hash_bytes(bytes, read)?;
    }
    Ok((format!("blake3:{}", hasher.finalize().to_hex()), bytes))
}

fn checked_add_file_hash_bytes(total: u64, read: usize) -> io::Result<u64> {
    let read_len = u64::try_from(read).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file hash read length {read} does not fit u64"),
        )
    })?;
    total.checked_add(read_len).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "file hash byte count exceeds u64",
        )
    })
}

fn migration_audit_id(workspace_id: &str) -> String {
    let hash = blake3::hash(format!("bd-f6jfs.4:{workspace_id}:audit_written").as_bytes());
    format!("audit_{}", &hash.to_hex()[..26])
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn storage_error(message: String, repair: Option<String>) -> DomainError {
    DomainError::Storage { message, repair }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DbConnection;
    use crate::db::shard::{
        SHARD_FANOUT_CATALOG_SCHEMA_VERSION, SHARD_FANOUT_MIGRATION_AUDIT_SCHEMA_V1,
        SHARD_FANOUT_MIGRATION_PLAN_SCHEMA_V1, ShardFanoutDegradation,
        ShardFanoutMigrationWorkspacePlan,
    };

    type TestResult = Result<(), String>;

    const WSP_A: &str = "wsp_aaaaaaaaaaaaaaaaaaaaaaaaaa";
    const WSP_B: &str = "wsp_bbbbbbbbbbbbbbbbbbbbbbbbbb";
    const MEM_A: &str = "mem_aaaaaaaaaaaaaaaaaaaaaaaaaa";
    const MEM_B: &str = "mem_bbbbbbbbbbbbbbbbbbbbbbbbbb";
    const PACK_A: &str = "pack_aaaaaaaaaaaaaaaaaaaaaaaaaa";
    const PACK_B: &str = "pack_bbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HASH_A: &str = "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "blake3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn file_hash_byte_count_overflow_is_rejected() {
        assert_eq!(checked_add_file_hash_bytes(41, 1).unwrap(), 42);
        let error = checked_add_file_hash_bytes(u64::MAX, 1)
            .expect_err("overflowing file byte count must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("exceeds u64"));
    }

    #[test]
    fn diff_counts_rejects_decreasing_table_counts() -> TestResult {
        let before = BTreeMap::from([("memories".to_string(), 2), ("pack_items".to_string(), 4)]);
        let after = BTreeMap::from([("memories".to_string(), 5), ("pack_items".to_string(), 4)]);
        let copied = diff_counts(&before, &after).map_err(|error| error.to_string())?;
        assert_eq!(copied.get("memories"), Some(&3));
        assert_eq!(copied.get("pack_items"), Some(&0));

        let regressed = BTreeMap::from([("memories".to_string(), 1)]);
        let error =
            diff_counts(&before, &regressed).expect_err("decreasing table counts must fail closed");
        assert!(error.to_string().contains("row-count regression"));
        assert!(error.to_string().contains("memories"));
        Ok(())
    }

    #[test]
    fn workspace_counts_exclude_deterministic_migration_audit_row() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.execute_raw(
            "CREATE TABLE audit_log (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL
            )",
        )
        .map_err(|error| error.to_string())?;
        let migration_audit_id = migration_audit_id(WSP_A);
        conn.execute_raw(&format!(
            "INSERT INTO audit_log (id, workspace_id) VALUES \
             ('audit_source_event_aaaaaaaaaaaa', '{WSP_A}'), \
             ({}, '{WSP_A}'), \
             ('audit_other_workspace_bbbbbbbbbb', '{WSP_B}')",
            sqlite_string_literal(&migration_audit_id)
        ))
        .map_err(|error| error.to_string())?;
        let tables = BTreeSet::from(["audit_log".to_owned()]);

        let raw_counts =
            workspace_row_counts(&conn, &tables, WSP_A, None).map_err(|error| error.to_string())?;
        assert_eq!(raw_counts.get("audit_log"), Some(&2));

        let filtered_counts =
            workspace_row_counts_excluding_migration_audit(&conn, &tables, WSP_A, None)
                .map_err(|error| error.to_string())?;
        assert_eq!(filtered_counts.get("audit_log"), Some(&1));

        let workspace = ShardFanoutMigrationWorkspacePlan {
            workspace_id: WSP_A.to_owned(),
            workspace_root: PathBuf::from("/tmp/workspace-a"),
            shard_id: Some("shard_a".to_owned()),
            shard_path: Some(PathBuf::from("/tmp/shard-a.db")),
            source_database_path: PathBuf::from("/tmp/source.db"),
            planned_row_count: Some(1),
            row_counts_by_table: BTreeMap::from([("audit_log".to_owned(), 1)]),
            source_hash: None,
            expected_audit_rows: Vec::new(),
            blockers: Vec::new(),
        };
        verify_workspace_counts(&workspace, &filtered_counts).map_err(|error| error.to_string())
    }

    fn blocking_plan() -> ShardFanoutMigrationPlan {
        ShardFanoutMigrationPlan {
            schema: SHARD_FANOUT_MIGRATION_PLAN_SCHEMA_V1,
            dry_run: false,
            routing_mode_after_apply: shard::DbShardRoutingMode::Legacy,
            source_database_path: PathBuf::from("/tmp/ee-test-source.db"),
            preserved_source_database_path: PathBuf::from(
                "/tmp/ee-test-source.pre-shard-fanout.db",
            ),
            source_database_hash: None,
            shard_root: None,
            catalog_path: None,
            catalog_schema_version: SHARD_FANOUT_CATALOG_SCHEMA_VERSION,
            workspaces: Vec::new(),
            expected_audit_rows: vec![shard::ShardFanoutMigrationAuditRowPlan {
                schema: SHARD_FANOUT_MIGRATION_AUDIT_SCHEMA_V1,
                event: "preserve_legacy_database",
                workspace_id: None,
                source_path: PathBuf::from("/tmp/ee-test-source.db"),
                target_path: PathBuf::from("/tmp/ee-test-source.pre-shard-fanout.db"),
            }],
            blockers: vec![ShardFanoutDegradation {
                code: "shards_dir_unresolved",
                severity: "warning",
                message: "shards directory could not be resolved from configuration",
                repair: "set EE_SHARDS_DIR or pass --shards-dir",
            }],
        }
    }

    #[test]
    fn shard_directory_cannot_occupy_a_database_or_sidecar_even_without_workspaces() -> TestResult {
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = temp.path().canonicalize().map_err(|e| e.to_string())?;
        let source = root.join("ee.db");
        let db = DbConnection::open_file(&source).map_err(|e| e.to_string())?;
        apply_schema_migrations_deterministically(&db).map_err(|e| e.to_string())?;
        db.wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|e| e.to_string())?;
        drop(db);
        let preview = |dir| plan_shard_fanout_migration_from_database(source.clone(), Some(dir));
        let image = shard::preserved_legacy_database_path(&source);
        for dir in [
            root.join("new/catalog.db"),
            root.join("new/catalog.db-wal"),
            root.join("new/catalog.db-journal"),
            root.join("new/catalog.write.lock"),
            image.clone(),
            root.join(".pre-shard-fanout.db-shm/nested"),
        ] {
            let error = preview(dir.clone()).expect_err("conflicting shard directory");
            assert!(error.to_string().contains("conflicts"), "{dir:?}: {error}");
            assert!(!dir.exists() && !image.exists() && !root.join("new").exists());
        }
        let dir = root.join("catalog.db-copies");
        let plan = preview(dir.clone()).map_err(|e| e.to_string())?;
        assert!(plan.workspaces.is_empty() && plan.blockers.is_empty());
        fs::write(&dir, b"unrelated").map_err(|e| e.to_string())?;
        let error = apply_shard_fanout_migration(&plan).expect_err("late file conflict");
        assert!(error.to_string().contains("conflicts"), "{error}");
        assert!(!image.exists() && !root.join("catalog.db").exists());
        assert_eq!(fs::read(dir).map_err(|e| e.to_string())?, b"unrelated");
        Ok(())
    }

    #[test]
    fn migration_refuses_a_source_at_the_catalog_lock_path() -> TestResult {
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = temp.path().canonicalize().map_err(|e| e.to_string())?;
        let source = root.join("catalog.write.lock");
        let db = DbConnection::open_file(&source).map_err(|e| e.to_string())?;
        apply_schema_migrations_deterministically(&db).map_err(|e| e.to_string())?;
        db.wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|e| e.to_string())?;
        drop(db);
        let before = blake3_file_hash(&source).map_err(|e| e.to_string())?;
        let error =
            plan_shard_fanout_migration_from_database(source.clone(), Some(root.join("shards")))
                .expect_err("the catalog lock would overwrite the source");
        assert!(error.to_string().contains("conflicts"), "{error}");
        assert_eq!(
            blake3_file_hash(&source).map_err(|e| e.to_string())?,
            before
        );
        assert!(!root.join("catalog.db").exists());
        assert!(!shard::preserved_legacy_database_path(&source).exists());
        Ok(())
    }

    #[test]
    fn catalog_open_preserves_a_file_created_after_inspection() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("catalog.db");
        assert!(!destination_exists(&path).expect("empty destination"));
        fs::write(&path, b"other writer")?;
        let result = open_migration_catalog(&path, None);
        assert!(matches!(result, Err(error) if error.to_string().contains("destination changed")));
        assert_eq!(fs::read(&path)?, b"other writer");
        Ok(())
    }

    #[test]
    fn catalog_open_rejects_a_changed_valid_database() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("catalog.db");
        let catalog = open_migration_catalog(&path, None)?;
        catalog.wal_checkpoint(WalCheckpointMode::Truncate)?;
        drop(catalog);
        let inspected = migration_catalog_hash(&path)?;

        let other = DbConnection::open_file(&path)?;
        other.execute_raw("CREATE TABLE another_writer (id INTEGER PRIMARY KEY)")?;
        other.wal_checkpoint(WalCheckpointMode::Truncate)?;
        drop(other);
        let changed = migration_catalog_hash(&path)?;
        assert_ne!(inspected, changed);
        let result = open_migration_catalog(&path, Some(&inspected));
        assert!(matches!(result, Err(error) if error.to_string().contains("destination changed")));
        assert_eq!(migration_catalog_hash(&path)?, changed);
        let fresh = open_migration_catalog(&path, Some(&changed))?;
        assert!(source_user_tables(&fresh)?.contains("another_writer"));
        Ok(())
    }

    #[test]
    fn apply_rejects_redirected_and_duplicate_targets_before_preservation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = temp.path().canonicalize().map_err(|e| e.to_string())?;
        let source = root.join("ee.db");
        let db = DbConnection::open_file(&source).map_err(|e| e.to_string())?;
        apply_schema_migrations_deterministically(&db).map_err(|e| e.to_string())?;
        seed_two_workspace_source(&db)?;
        db.wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|e| e.to_string())?;
        drop(db);

        let plan = plan_shard_fanout_migration_from_database(
            source.clone(),
            Some(root.join("copies/shards")),
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(plan.workspaces.len(), 2);
        assert!(plan.blockers.is_empty());
        let refused = |changed: &ShardFanoutMigrationPlan| {
            apply_shard_fanout_migration(changed).expect_err("inconsistent destination plan");
            assert!(!plan.preserved_source_database_path.exists());
            assert!(!root.join("copies").exists() && !root.join("other").exists());
        };
        let mut changed = plan.clone();
        changed.workspaces[1].shard_path = Some(root.join("other/redirect.db"));
        refused(&changed);
        let mut changed = plan.clone();
        changed.catalog_path = Some(root.join("other/catalog.db"));
        refused(&changed);
        let mut changed = plan.clone();
        changed.workspaces.push(plan.workspaces[0].clone());
        refused(&changed);
        let mut changed = plan.clone();
        changed.workspaces[1].source_hash = Some(HASH_B.to_owned());
        refused(&changed);
        let mut changed = plan.clone();
        changed.workspaces[1].shard_id = None;
        refused(&changed);
        let mut changed = plan.clone();
        changed.workspaces.truncate(1);
        changed.expected_audit_rows.truncate(2);
        refused(&changed);
        let mut changed = plan.clone();
        changed.workspaces[1].row_counts_by_table.clear();
        refused(&changed);
        let mut changed = plan.clone();
        changed.workspaces[1].workspace_root = root.join("other");
        refused(&changed);
        let mut changed = plan.clone();
        changed.catalog_schema_version += 1;
        refused(&changed);
        // A genuine layout-only plan remains usable. The inventory must
        // supply all the missing counts before the first write.
        let layout = shard::plan_shard_fanout_migration(ShardFanoutMigrationPlanInput {
            source_database_path: source.clone(),
            shards_dir_override: plan.shard_root.clone(),
            workspaces: plan
                .workspaces
                .iter()
                .map(|workspace| ShardFanoutMigrationWorkspaceInput {
                    workspace_id: workspace.workspace_id.clone(),
                    workspace_root: workspace.workspace_root.clone(),
                })
                .collect(),
        });
        assert_ne!(layout, plan);
        assert_eq!(
            inventory_migration(source.clone(), plan.shard_root.clone(), Some(&layout))
                .map_err(|e| e.to_string())?
                .plan,
            plan
        );
        assert_eq!(
            blake3_file_hash(&source).map_err(|e| e.to_string())?.0,
            plan.source_database_hash.ok_or("missing source digest")?
        );
        Ok(())
    }

    #[test]
    fn apply_rechecks_a_rollback_created_after_preview_before_creating_directories() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = temp.path().canonicalize().map_err(|e| e.to_string())?;
        let source = root.join("ee.db");
        let destination = root.join("copies");
        let db = DbConnection::open_file(&source).map_err(|error| error.to_string())?;
        apply_schema_migrations_deterministically(&db).map_err(|error| error.to_string())?;
        db.wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|e| e.to_string())?;
        drop(db);
        let plan = plan_shard_fanout_migration_from_database(
            source.clone(),
            Some(destination.join("shards")),
        )
        .map_err(|error| error.to_string())?;
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        let image = &plan.preserved_source_database_path;
        fs::write(image, b"other generation").map_err(|e| e.to_string())?;
        let error = apply_shard_fanout_migration(&plan).expect_err("late rollback conflict");
        assert!(
            error.to_string().contains("does not match source"),
            "{error}"
        );
        assert!(!destination.exists());
        assert_eq!(
            fs::read(image).map_err(|e| e.to_string())?,
            b"other generation"
        );
        assert_eq!(
            blake3_file_hash(&source).map_err(|e| e.to_string())?.0,
            plan.source_database_hash.ok_or("missing source hash")?
        );
        Ok(())
    }

    #[test]
    fn shard_fanout_missing_source_blocks_before_creating_destinations() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let source = temp.path().join("absent.db");
        let destination = temp.path().join("data");
        let plan = plan_shard_fanout_migration_from_database(
            source.clone(),
            Some(destination.join("shards")),
        )
        .map_err(|error| error.to_string())?;
        let report = apply_shard_fanout_migration(&plan).map_err(|error| error.to_string())?;
        assert_eq!(report.outcome, ShardFanoutMigrationOutcome::Blocked);
        assert_eq!(report.degraded[0].code, "shard_fanout_source_missing");
        assert!(!source.exists() && !destination.exists());
        Ok(())
    }

    #[test]
    fn apply_refuses_to_advance_when_plan_blockers_present() {
        let plan = blocking_plan();
        let report =
            apply_shard_fanout_migration(&plan).expect("apply should succeed structurally");

        assert_eq!(report.schema, SHARD_FANOUT_MIGRATION_APPLY_REPORT_SCHEMA_V1);
        assert_eq!(report.outcome, ShardFanoutMigrationOutcome::Blocked);
        assert!(report.preserved_source.is_none());
        assert!(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == "shards_dir_unresolved")
        );
        assert!(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == SHARD_FANOUT_APPLY_PLAN_BLOCKED_CODE)
        );
        assert_eq!(report.catalog_rows_written, 0);
        assert_eq!(report.routing_mode, shard::DbShardRoutingMode::Legacy);
    }

    #[test]
    fn shard_fanout_migration_outcome_serializes_to_stable_snake_case() {
        assert_eq!(ShardFanoutMigrationOutcome::Applied.as_str(), "applied");
        assert_eq!(
            ShardFanoutMigrationOutcome::AlreadyApplied.as_str(),
            "already_applied"
        );
        assert_eq!(ShardFanoutMigrationOutcome::Blocked.as_str(), "blocked");

        let json = serde_json::to_value(ShardFanoutMigrationOutcome::Applied).expect("serialize");
        assert_eq!(json, serde_json::json!("applied"));
    }

    #[test]
    fn fanout_refuses_invalid_source_history_even_with_a_fresh_layout()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_source_refused(
            &format!(
                "INSERT INTO audit_log (id, workspace_id, timestamp, action, details, this_row_hash) \
                 VALUES ('audit_cccccccccccccccccccccccccc', '{WSP_B}', '2026-01-02T00:00:00Z', \
                 'memory.update', 'PRIVATE_AUDIT_CANARY', '{HASH_A}')"
            ),
            "source audit log",
        )
    }

    #[test]
    fn pack_conflicts_cannot_hide_behind_matching_counts() -> Result<(), Box<dyn std::error::Error>>
    {
        let db = DbConnection::open_memory()?;
        apply_schema_migrations_deterministically(&db)?;
        seed_two_workspace_source(&db)?;
        // The exact mirror in each pack represents one selection.
        assert!(db.check_reference_integrity()?.is_clean());
        // Move one rule to another rank. In the other pack add a different
        // entity at the existing evidence rank. Both totals still match.
        db.execute_raw(&format!(
            "UPDATE pack_rule_items SET rank = 3 WHERE pack_id = '{PACK_A}';
             INSERT INTO pack_rule_items (pack_id, rule_id, entity_revision, rank, section, \
                 estimated_tokens, relevance, utility, why, provenance_json, trust_class) \
             SELECT '{PACK_B}', id, '{HASH_B}', 2, 'procedural_rules', 5, 1, 1, \
                 'check release', '{{}}', 'human_explicit' FROM procedural_rules WHERE workspace_id = '{WSP_B}';
             UPDATE pack_records SET item_count = 3, used_tokens = 15"
        ))?;
        let report = db.check_reference_integrity()?;
        assert_eq!(report.issues.len(), 2);
        for (issue, (pack, observed)) in report.issues.iter().zip([
            (PACK_A, "3 ranks, 2 entities"),
            (PACK_B, "2 ranks, 3 entities"),
        ]) {
            assert_eq!(issue.code.as_str(), "pack_selection_conflict");
            assert_eq!(issue.owner_id, pack);
            assert_eq!(issue.actual.as_deref(), Some(observed));
        }
        assert!(check_migration_references(&db, "source").is_err());
        Ok(())
    }

    #[test]
    fn fanout_refuses_displaced_native_rule_before_copying()
    -> Result<(), Box<dyn std::error::Error>> {
        // V126's pack parent guard predates the native-only rule table.
        // This move leaves all foreign keys, ranks and counts intact.
        let pack = "pack_cccccccccccccccccccccccccc";
        assert_source_refused(
            &format!(
                "INSERT INTO pack_records (id, workspace_id, query, profile, max_tokens, used_tokens, item_count, omitted_count, pack_hash, created_at) \
                 VALUES ('{pack}', '{WSP_A}', 'native only', 'compact', 100, 5, 1, 0, '{HASH_A}', '2026-01-02T00:00:00Z');
                 INSERT INTO pack_rule_items (pack_id, rule_id, entity_revision, rank, section, \
                     estimated_tokens, relevance, utility, why, provenance_json, trust_class) \
                 SELECT '{pack}', id, '{HASH_A}', 1, 'procedural_rules', 5, 1, 1, \
                     'PRIVATE_AUDIT_CANARY', '{{}}', 'human_explicit' FROM procedural_rules WHERE workspace_id = '{WSP_A}';
                 UPDATE pack_records SET workspace_id = '{WSP_B}' WHERE id = '{pack}'"
            ),
            "cross_workspace_pack_item",
        )
    }

    #[test]
    fn fanout_refuses_orphaned_omission_before_copying() -> Result<(), Box<dyn std::error::Error>> {
        // Imported history can contain a missing rule despite correct counts.
        // Damage only the test fixture, leaving no replacement rule behind.
        assert_source_refused(
            "PRAGMA foreign_keys = OFF;
             DROP TRIGGER pack_omissions_native_workspace_update;
             UPDATE pack_omissions SET rule_id = 'rule_cccccccccccccccccccccccccc';
             PRAGMA foreign_keys = ON",
            "foreign key check found missing references",
        )
    }

    #[test]
    fn native_pack_ownership_checks_mirrors_omissions_and_sessions()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = DbConnection::open_memory()?;
        apply_schema_migrations_deterministically(&db)?;
        seed_two_workspace_source(&db)?;
        assert!(db.check_reference_integrity()?.is_clean());

        // Simulate an imported database with damaged ownership in memory.
        // A and B each have a mirrored selection. B also omitted a rule.
        // Add an evidence omission in A whose span belongs to B but whose
        // session now belongs to A. Neither ownership check can substitute
        // for the other.
        db.execute_raw(&format!(
            "DROP TRIGGER procedural_rules_pack_workspace_update;
             DROP TRIGGER sessions_pack_workspace_update;
             DROP TRIGGER pack_omissions_native_workspace_insert;
             UPDATE procedural_rules SET workspace_id = CASE workspace_id \
                 WHEN '{WSP_A}' THEN '{WSP_B}' ELSE '{WSP_A}' END;
             UPDATE sessions SET workspace_id = '{WSP_A}' WHERE id = 'sess_bbbbbbbbbbbbbbbbbbbbbbbbbb';
             INSERT INTO pack_omissions (pack_id, evidence_span_id, estimated_tokens, reason) \
                 VALUES ('{PACK_A}', 'ev_bbbbbbbbbbbbbbbbbbbbbbbbbb', 5, 'excluded_by_filter');
             UPDATE pack_records SET omitted_count = 1 WHERE id = '{PACK_A}'"
        ))?;
        assert!(db.check_foreign_keys()?.passed);
        let report = db.check_reference_integrity()?;
        let evidence = "ev_bbbbbbbbbbbbbbbbbbbbbbbbbb";
        let expected = [
            (PACK_A, "rule_aaaaaaaaaaaaaaaaaaaaaaaaaa", "rule", false),
            (PACK_A, evidence, "evidence", true),
            (PACK_B, evidence, "evidence session", false),
            (PACK_B, "rule_bbbbbbbbbbbbbbbbbbbbbbbbbb", "rule", true),
        ];
        assert_eq!(report.issues.len(), expected.len(), "{report:?}");
        for (issue, (pack, id, kind, omitted)) in report.issues.iter().zip(expected) {
            let (owner, actual) = if pack == PACK_A {
                (WSP_A, WSP_B)
            } else {
                (WSP_B, WSP_A)
            };
            assert_eq!(issue.owner_id, pack);
            assert_eq!(issue.referenced_id.as_deref(), Some(id));
            assert_eq!(issue.expected.as_deref(), Some(owner));
            assert_eq!(issue.actual.as_deref(), Some(actual));
            assert!(issue.detail.contains(kind), "{issue:?}");
            assert_eq!(
                issue.code.as_str(),
                if omitted {
                    "cross_workspace_pack_omission"
                } else {
                    "cross_workspace_pack_item"
                }
            );
        }
        let error = check_migration_references(&db, "shard").expect_err("damaged shard");
        let repair = error.repair().ok_or("missing recovery guidance")?;
        assert!(repair.contains("ee diag integrity --database PATH --json"));
        assert!(repair.contains("shard file"));
        Ok(())
    }

    #[test]
    fn fanout_refuses_unassigned_links_and_miscounted_packs()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_source_refused(
            &format!(
                "INSERT INTO memory_links (id, src_memory_id, dst_memory_id, relation, created_at) \
                 VALUES ('link_cccccccccccccccccccccccccc', '{MEM_A}', '{MEM_B}', 'related', '2026-01-02T00:00:00Z')"
            ),
            "assigned 0 of 1 source rows in memory_links",
        )?;
        assert_source_refused(
            &format!(
                "INSERT INTO rule_source_memories (rule_id, memory_id) \
                 SELECT id, '{MEM_B}' FROM procedural_rules WHERE workspace_id = '{WSP_A}'"
            ),
            "assigned 0 of 1 source rows in rule_source_memories",
        )?;
        // Same rank as the mirrored evidence selection, different entity.
        // All rows have an owner, but the pack now has three selections.
        assert_source_refused(
            &format!(
                "INSERT INTO pack_rule_items (pack_id, rule_id, entity_revision, rank, section, \
                 estimated_tokens, relevance, utility, why, provenance_json, trust_class) \
                 SELECT '{PACK_B}', id, '{HASH_B}', 2, 'procedural_rules', 5, 1, 1, \
                 'PRIVATE_AUDIT_CANARY', '{{}}', 'human_explicit' FROM procedural_rules WHERE workspace_id = '{WSP_B}'"
            ),
            "source links and pack references",
        )
    }

    fn assert_source_refused(
        corruption: &str,
        reason: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let path = root.join("ee.db");
        let source = DbConnection::open_file(&path)?;
        apply_schema_migrations_deterministically(&source)?;
        seed_two_workspace_source(&source)?;
        assert!(source.check_reference_integrity()?.is_clean());
        source.execute_raw(corruption)?;
        source.wal_checkpoint(WalCheckpointMode::Truncate)?;
        drop(source);

        let before = blake3_file_hash(&path)?;
        let destination = root.join("copies");
        let shards = destination.join("shards");
        let preview = plan_shard_fanout_migration_from_database(path.clone(), Some(shards.clone()))
            .expect_err("invalid source inventory must block the preview");
        // The public layout-only planner can supply the correct file digest
        // without examining any rows. Apply must check the source itself.
        let layout = shard::plan_shard_fanout_migration(ShardFanoutMigrationPlanInput {
            source_database_path: path.clone(),
            shards_dir_override: Some(shards),
            workspaces: [(WSP_A, "/tmp/workspace-a"), (WSP_B, "/tmp/workspace-b")]
                .map(|(id, root)| ShardFanoutMigrationWorkspaceInput {
                    workspace_id: id.to_owned(),
                    workspace_root: PathBuf::from(root),
                })
                .to_vec(),
        });
        assert!(layout.blockers.is_empty());
        assert_eq!(layout.source_database_hash.as_ref(), Some(&before.0));
        let apply = apply_shard_fanout_migration(&layout).expect_err("layout bypass");
        for error in [preview, apply] {
            let message = error.to_string();
            assert!(message.contains(reason), "{message}");
            assert!(!message.contains("PRIVATE_AUDIT_CANARY"));
            if message.contains("source links and pack references") {
                let repair = error.repair().ok_or("missing recovery guidance")?;
                assert!(repair.contains("ee diag integrity --database PATH --json"));
                assert!(repair.contains("source file"));
            }
        }
        assert_eq!(blake3_file_hash(&path)?, before);
        assert!(!layout.preserved_source_database_path.exists());
        assert!(!destination.exists());
        Ok(())
    }

    #[test]
    fn source_audit_checks_global_links_across_pages() -> Result<(), Box<dyn std::error::Error>> {
        let source = DbConnection::open_memory()?;
        apply_schema_migrations_deterministically(&source)?;
        seed_two_workspace_source(&source)?;
        let events = [Some(WSP_A), None, Some(WSP_B)]
            .into_iter()
            .cycle()
            .take(255)
            .enumerate()
            .map(|(index, workspace)| {
                (
                    format!("audit_{index:026}"),
                    crate::db::CreateAuditInput {
                        workspace_id: workspace.map(str::to_owned),
                        actor: None,
                        action: "memory.update".to_owned(),
                        target_type: None,
                        target_id: None,
                        details: None,
                    },
                )
            })
            .collect::<Vec<_>>();
        source.insert_audit_batch(&events)?;
        // Two unhashed legacy events precede 255 hashed rows.
        verify_source_audit(&source)?;
        let (tail, _) = events.last().ok_or("missing events")?;
        let mut fork = source.get_audit(tail)?.ok_or("missing tail")?;
        fork.id = "audit_dddddddddddddddddddddddddd".to_owned();
        // Its own hash is correct, but it repeats the tail's predecessor.
        source.insert_prepared_audit_entry(&fork)?;
        assert!(verify_source_audit(&source).is_err());
        Ok(())
    }

    #[test]
    fn source_audit_accepts_legacy_columns_and_rejects_event_collision()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = DbConnection::open_memory()?;
        source.execute_raw(&format!(
            "CREATE TABLE audit_log (id TEXT PRIMARY KEY, workspace_id TEXT, timestamp TEXT, action TEXT);
             INSERT INTO audit_log VALUES ('legacy', '{WSP_A}', '2025-01-01T00:00:00Z', 'memory.create')"
        ))?;
        verify_source_audit(&source)?;
        source.execute_raw(&format!(
            "INSERT INTO audit_log VALUES ('{}', '{WSP_A}', '2025-01-02T00:00:00Z', 'memory.update')",
            migration_audit_id(WSP_A)
        ))?;
        assert!(verify_source_audit(&source).is_err());
        Ok(())
    }

    #[test]
    fn source_audit_rejects_unreadable_legacy_timestamps() -> Result<(), Box<dyn std::error::Error>>
    {
        let source = DbConnection::open_memory()?;
        source.execute_raw(&format!(
            "CREATE TABLE audit_log (id TEXT PRIMARY KEY, workspace_id TEXT, timestamp TEXT, action TEXT);
             INSERT INTO audit_log VALUES ('legacy', '{WSP_A}', 'PRIVATE_TIMESTAMP', 'memory.create')"
        ))?;
        let error =
            verify_source_audit(&source).expect_err("audit verify must parse each timestamp");
        assert!(!error.to_string().contains("PRIVATE_TIMESTAMP"));
        Ok(())
    }

    #[test]
    fn shard_affinity_rebuilds_once_from_local_pack_positions()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::core::retrieval_affinity::accumulate_retrieval_affinity;

        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let path = root.join("source.db");
        let source = DbConnection::open_file(&path)?;
        apply_schema_migrations_deterministically(&source)?;
        seed_two_workspace_source(&source)?;
        let now = "2026-01-02T00:00:00Z";
        let second = "mem_cccccccccccccccccccccccccc";
        let beyond_cap = "mem_dddddddddddddddddddddddddd";
        let later_pack = "pack_00000000000000000000000001";
        // Rank two is occupied by a native rule. Rank 33 must stay outside
        // the pair budget even when the memory-only projection is short.
        for (id, rank) in [(second, 3), (beyond_cap, 33)] {
            source.execute_raw(&format!(
                "INSERT INTO memories (id, workspace_id, level, kind, content, confidence, utility, importance, created_at, updated_at) \
                 VALUES ('{id}', '{WSP_A}', 'semantic', 'fact', 'item {rank}', 1, 1, 1, '{now}', '{now}');
                 INSERT INTO pack_items (pack_id, memory_id, rank, section, estimated_tokens, relevance, utility, why) \
                 VALUES ('{PACK_A}', '{id}', {rank}, 'decisions', 5, 1, 1, 'ranked memory')"
            ))?;
        }
        // A later admission sorts first by ID. The last search observation
        // belongs to B, so its rowid cannot be a valid cursor in A.
        source.execute_raw(&format!(
            "UPDATE pack_records SET item_count = 4, used_tokens = 20 WHERE id = '{PACK_A}';
             INSERT INTO pack_records (id, workspace_id, query, profile, max_tokens, used_tokens, item_count, omitted_count, pack_hash, created_at) \
             VALUES ('{later_pack}', '{WSP_A}', 'empty', 'compact', 100, 0, 0, 0, '{HASH_B}', '{now}');
             INSERT INTO audit_log (id, workspace_id, timestamp, actor, action, target_type, target_id, details) \
             VALUES ('audit_cccccccccccccccccccccccccc', '{WSP_B}', '{now}', 'tester', 'search.returned_mem', 'memory', '{MEM_B}', '{{\"queryHash\":\"other\",\"rank\":1}}')"
        ))?;
        let original = accumulate_retrieval_affinity(&source, WSP_A, now)?;
        assert_eq!(
            (original.pack_records_consumed, original.pairs_updated),
            (2, 1)
        );
        assert!(original.search_cursor > 0);
        let expected = source.list_retrieval_affinity_edges(WSP_A)?;
        assert_eq!(expected.len(), 1);
        assert_eq!(
            (expected[0].0.as_str(), expected[0].1.as_str()),
            (MEM_A, second)
        );
        assert!((expected[0].2 - 1.0 / 3.0).abs() < 1e-9);
        source.wal_checkpoint(WalCheckpointMode::Truncate)?;
        drop(source);

        let plan = plan_shard_fanout_migration_from_database(path, Some(root.join("shards")))?;
        let workspace = plan
            .workspaces
            .iter()
            .find(|w| w.workspace_id == WSP_A)
            .ok_or("missing A")?;
        for table in REBUILD_ON_SHARD {
            assert_eq!(workspace.row_counts_by_table.get(table), Some(&0));
        }
        let report = apply_shard_fanout_migration(&plan)?;
        assert_eq!(report.outcome, ShardFanoutMigrationOutcome::Applied);
        assert_eq!(
            apply_shard_fanout_migration(&plan)?.outcome,
            ShardFanoutMigrationOutcome::AlreadyApplied
        );
        // Exercise writes on a disposable copy. The catalogued image stays sealed.
        let scratch = root.join("rebuild.db");
        fs::copy(
            workspace.shard_path.as_ref().ok_or("missing path")?,
            &scratch,
        )?;
        let shard = DbConnection::open_file(&scratch)?;
        assert_eq!(shard.retrieval_affinity_cursor(WSP_A)?, (0, 0));
        assert!(shard.list_retrieval_affinity_edges(WSP_A)?.is_empty());
        assert_eq!(
            shard.list_pack_record_ids_for_recovery(WSP_A)?,
            [PACK_A, later_pack]
        );
        let drift = shard.list_pack_items_for_memory_drift(WSP_A, 2)?;
        assert_eq!(
            drift.iter().map(|row| row.2.rank).collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(matches!(
            shard.get_pack_history_for_recovery(PACK_A),
            Err(DbError::MalformedRow { message, .. }) if message.contains("memory_id")
        ));
        let local = accumulate_retrieval_affinity(&shard, WSP_A, now)?;
        assert_eq!((local.pack_records_consumed, local.pairs_updated), (2, 1));
        assert!(local.pack_cursor < original.pack_cursor);
        assert_eq!(local.search_cursor, 0);
        let replay = accumulate_retrieval_affinity(&shard, WSP_A, now)?;
        assert_eq!((replay.pack_records_consumed, replay.pairs_updated), (0, 0));
        assert_eq!(shard.list_retrieval_affinity_edges(WSP_A)?, expected);
        // The first new row can reuse the old source cursor's number.
        let fresh = "pack_00000000000000000000000002";
        shard.execute_raw(&format!(
            "INSERT INTO pack_records (id, workspace_id, query, profile, max_tokens, used_tokens, item_count, omitted_count, pack_hash, created_at) \
             VALUES ('{fresh}', '{WSP_A}', 'new pair', 'compact', 100, 10, 2, 0, '{HASH_A}', '{now}');
             INSERT INTO pack_items (pack_id, memory_id, rank, section, estimated_tokens, relevance, utility, why) VALUES \
             ('{fresh}', '{MEM_A}', 1, 'decisions', 5, 1, 1, 'first'), \
             ('{fresh}', '{second}', 2, 'decisions', 5, 1, 1, 'second')"
        ))?;
        let next = accumulate_retrieval_affinity(&shard, WSP_A, now)?;
        assert_eq!((next.pack_records_consumed, next.pairs_updated), (1, 1));
        assert_eq!(next.pack_cursor, original.pack_cursor);
        let updated = shard.list_retrieval_affinity_edges(WSP_A)?;
        assert_eq!(updated.len(), 1);
        assert!((updated[0].2 - (1.0 / 3.0 + 0.5)).abs() < 1e-9);
        let idle = accumulate_retrieval_affinity(&shard, WSP_A, now)?;
        assert_eq!((idle.pack_records_consumed, idle.pairs_updated), (0, 0));
        assert_eq!(shard.list_retrieval_affinity_edges(WSP_A)?, updated);
        Ok(())
    }

    #[test]
    fn shard_copy_reads_preserved_content_after_live_source_changes() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = temp.path().join("ee.db");
        let source = DbConnection::open_file(&path).map_err(|error| error.to_string())?;
        apply_schema_migrations_deterministically(&source).map_err(|error| error.to_string())?;
        source
            .with_transaction(|| source.restore_curation_ttl_policies(&[]))
            .map_err(|error| error.to_string())?;
        seed_two_workspace_source(&source)?;
        source
            .execute_raw(&format!(
                "INSERT INTO audit_log (id, workspace_id, timestamp, action) VALUES \
                 ('audit_00000000000000000000000000', '{WSP_A}', '1969-12-31T23:59:59Z', 'memory.create'), \
                 ('audit_00000000000000000000000001', '{WSP_A}', '{MIGRATION_AUDIT_TIMESTAMP}', 'memory.update')"
            ))
            .map_err(|error| error.to_string())?;
        let audit_id = "audit_cccccccccccccccccccccccccc";
        source
            .insert_audit_with_mutation_kind(
                audit_id,
                &crate::db::CreateAuditInput {
                    workspace_id: Some(WSP_A.to_owned()),
                    actor: Some("tester".to_owned()),
                    action: "memory.update".to_owned(),
                    target_type: Some("memory".to_owned()),
                    target_id: Some(MEM_A.to_owned()),
                    details: Some("reviewer's note".to_owned()),
                },
                "",
            )
            .map_err(|error| error.to_string())?;
        let mut original = source
            .get_audit(audit_id)
            .map_err(|error| error.to_string())?
            .ok_or("missing source audit")?;
        source
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        drop(source);

        let plan = plan_shard_fanout_migration_from_database(
            path.clone(),
            Some(temp.path().join("shards")),
        )
        .map_err(|error| error.to_string())?;
        let image = shard::preserve_shard_fanout_source_database(&plan)
            .map_err(|error| error.to_string())?;
        let workspace = plan
            .workspaces
            .iter()
            .find(|row| row.workspace_id == WSP_A)
            .ok_or("missing workspace A")?;
        let current = DbConnection::open_file(&path).map_err(|error| error.to_string())?;
        current
            .execute_raw(&format!(
                "UPDATE memories SET content = 'later rule' WHERE id = '{MEM_A}'"
            ))
            .map_err(|error| error.to_string())?;
        let later = format!(
            "SELECT COUNT(*) FROM memories WHERE id = '{MEM_A}' AND content = 'later rule'"
        );
        assert_eq!(scalar_count(&current, &later)?, 1);
        current
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        drop(current);

        let preserved = DbConnection::open_file_read_only(&image.preserved_path)
            .map_err(|error| error.to_string())?;
        let tables = source_user_tables(&preserved).map_err(|error| error.to_string())?;
        let policies = preserved
            .list_curation_ttl_policies()
            .map_err(|error| error.to_string())?;
        let generation = workspace_generation(&preserved, WSP_A).map_err(|e| e.to_string())?;
        let revisions = WorkspaceRevisions {
            generation: Some(generation),
            needs_supersession_backfill: false,
        };
        drop(preserved);
        let catalog = DbConnection::open_memory().map_err(|error| error.to_string())?;
        ensure_catalog_schema(&catalog).map_err(|error| error.to_string())?;
        copy_workspace_to_shard(
            &plan,
            workspace,
            &image,
            &tables,
            Some(&policies),
            &revisions,
            &catalog,
        )
        .map_err(|error| error.to_string())?;

        let target = DbConnection::open_file_read_only(
            workspace.shard_path.as_ref().ok_or("missing shard path")?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(scalar_count(&target, &later)?, 0);
        assert_eq!(
            Some(workspace_generation(&target, WSP_A).map_err(|e| e.to_string())?),
            revisions.generation
        );
        let verification = crate::core::audit::verify_sharded_audit(
            &crate::core::audit::ShardedAuditVerifyOptions {
                shards: vec![crate::core::audit::AuditShardEntries {
                    shard_id: workspace.shard_id.clone().ok_or("missing shard ID")?,
                    entries: target
                        .list_audit_entries(None, None)
                        .map_err(|e| e.to_string())?,
                }],
                ..Default::default()
            },
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(verification.rows, 5);
        assert!(verification.integrity_ok, "{:?}", verification.issues);
        let copied = target
            .get_audit(audit_id)
            .map_err(|error| error.to_string())?
            .ok_or("missing shard audit")?;
        assert_ne!(copied.prev_row_hash, original.prev_row_hash);
        original.prev_row_hash.clone_from(&copied.prev_row_hash);
        original.this_row_hash = Some(compute_audit_row_hash(&original));
        assert_eq!(copied, original);
        assert_eq!(workspace.row_counts_by_table.get(POLICY_TABLE), Some(&0));
        assert_eq!(
            scalar_count(&target, "SELECT COUNT(*) FROM curation_ttl_policies")?,
            0,
            "an empty source policy set must not acquire schema defaults"
        );
        assert_eq!(
            scalar_count(
                &target,
                &format!(
                    "SELECT COUNT(*) FROM memories WHERE id = '{MEM_A}' AND content = 'alpha rule'"
                )
            )?,
            1
        );
        shard::ensure_standalone_database(&image.preserved_path)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            blake3_file_hash(&image.preserved_path).map_err(|error| error.to_string())?,
            (image.preserved_hash, image.preserved_size_bytes)
        );
        Ok(())
    }

    #[test]
    fn fanout_refuses_to_register_a_shard_containing_another_workspace() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let source_path = temp.path().join("ee.db");
        let shard_root = temp.path().join("shards");
        let source = DbConnection::open_file(&source_path).map_err(|error| error.to_string())?;
        apply_schema_migrations_deterministically(&source).map_err(|error| error.to_string())?;
        seed_two_workspace_source(&source)?;
        source
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        drop(source);

        let plan = plan_shard_fanout_migration_from_database(source_path.clone(), Some(shard_root))
            .map_err(|error| error.to_string())?;
        assert_eq!(plan.workspaces.len(), 2);
        let target_path = plan.workspaces[1]
            .shard_path
            .as_ref()
            .ok_or("missing shard")?;
        create_dir_all(target_path.parent().ok_or("missing parent")?)
            .map_err(|error| error.to_string())?;
        // Every planned row is present, as are the rows of a second workspace.
        // There is no catalog receipt to detect this destination by file hash.
        fs::copy(&source_path, target_path).map_err(|error| error.to_string())?;
        let before = blake3_file_hash(target_path).map_err(|error| error.to_string())?;
        let error = apply_shard_fanout_migration(&plan).expect_err("mixed workspace shard");
        assert!(error.to_string().contains("catalog receipt"));
        assert!(!plan.preserved_source_database_path.exists());
        let catalog = plan.catalog_path.as_ref().ok_or("missing catalog")?;
        let first = plan.workspaces[0]
            .shard_path
            .as_ref()
            .ok_or("missing first")?;
        assert!(!catalog.exists() && !first.exists());
        let replanned =
            plan_shard_fanout_migration_from_database(source_path, plan.shard_root.clone())
                .map_err(|error| error.to_string())?;
        assert_eq!(replanned.blockers[0].code, "shard_fanout_target_unverified");
        assert!(replanned.workspaces[0].blockers.is_empty());
        assert_eq!(replanned.workspaces[1].blockers, replanned.blockers);
        let after = blake3_file_hash(target_path).map_err(|error| error.to_string())?;
        assert_eq!(after, before);
        let target =
            DbConnection::open_file_read_only(target_path).map_err(|error| error.to_string())?;
        assert_eq!(scalar_count(&target, "SELECT COUNT(*) FROM workspaces")?, 2);
        assert_eq!(scalar_count(&target, "SELECT COUNT(*) FROM memories")?, 2);
        assert_eq!(
            scalar_count(
                &target,
                "SELECT COUNT(*) FROM audit_log WHERE action = 'migration.shard_fanout'",
            )?,
            0
        );
        Ok(())
    }

    #[test]
    fn shard_copy_probe_refuses_unstable_or_non_standalone_files() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("shard.db");
        assert!(open_copy_probe(&path, 16).is_none());
        assert!(open_copy_probe(temp.path(), 16).is_none());
        fs::write(&path, b"copy")?;
        assert!(open_copy_probe(&path, 3).is_none());
        let (_, meta) = open_copy_probe(&path, 4).expect("exact byte limit");
        assert!(copy_probe_unchanged(&path, &meta));
        fs::write(&path, b"larger copy")?;
        assert!(!copy_probe_unchanged(&path, &meta));
        let (_, meta) = open_copy_probe(&path, 16).expect("stable file");
        fs::write(temp.path().join("shard.db-wal"), [0; 32])?;
        assert!(open_copy_probe(&path, 16).is_none());
        assert!(!copy_probe_unchanged(&path, &meta));
        fs::write(temp.path().join("shard.db-wal"), [0; 33])?;
        assert!(open_copy_probe(&path, 16).is_none());
        assert!(!copy_probe_unchanged(&path, &meta));
        #[cfg(unix)]
        {
            let link = temp.path().join("alias.db");
            std::os::unix::fs::symlink(&path, &link)?;
            assert!(open_copy_probe(&link, 16).is_none());
        }
        Ok(())
    }

    #[test]
    fn fanout_refuses_missing_workspace_generation() -> Result<(), Box<dyn std::error::Error>> {
        assert_source_refused(
            &format!("DELETE FROM workspace_generations WHERE workspace_id = '{WSP_B}'"),
            "Cannot verify the workspace generation",
        )
    }

    #[test]
    fn fanout_refuses_missing_tables_before_copy() -> Result<(), Box<dyn std::error::Error>> {
        for table in [
            GENERATION_TABLE,
            POLICY_TABLE,
            "audit_log",
            "session_exclusions",
        ] {
            assert_source_refused(
                &format!("ALTER TABLE {table} RENAME TO unavailable_table"),
                &format!("requires the missing table {table}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn fanout_refuses_to_discard_memory_and_exclusion_columns()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_source_refused(
            "UPDATE memories SET tombstoned_at = '2026-01-02T00:00:00Z';
             ALTER TABLE memories RENAME COLUMN tombstoned_at TO archived_date",
            "Source table memories columns do not match",
        )?;
        assert_source_refused(
            "ALTER TABLE session_exclusions RENAME COLUMN status TO former_status",
            "Source table session_exclusions columns do not match",
        )
    }

    #[test]
    fn fanout_refuses_incomplete_source_history() -> Result<(), Box<dyn std::error::Error>> {
        for fault in [
            "ALTER TABLE ee_schema_migrations RENAME TO unavailable_history",
            "DELETE FROM ee_schema_migrations",
            "DELETE FROM ee_schema_migrations WHERE version = 71",
        ] {
            assert_source_refused(fault, "Cannot verify the source migration history")?;
        }
        Ok(())
    }

    #[test]
    fn fanout_preserves_legacy_revisions_before_workspace_generations()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let path = root.join("ee.db");
        let source = DbConnection::open_file(&path)?;
        source.ensure_migration_table()?;
        for migration in MIGRATIONS {
            if migration.version() == crate::db::V071_WORKSPACE_GENERATIONS.version() {
                break;
            }
            source.apply_migration(migration, DETERMINISTIC_MIGRATION_APPLIED_AT)?;
        }
        source.execute_raw(&format!(
            "INSERT INTO workspaces (id, path, created_at, updated_at) VALUES \
             ('{WSP_A}', '/tmp/workspace-a', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')"
        ))?;
        // Same second, mixed spellings. Lexical order puts the old row last.
        source.execute_raw(&format!(
            "INSERT INTO memories (id, workspace_id, logical_id, level, kind, content,
             confidence, utility, importance, created_at, updated_at, valid_to) VALUES
             ('{MEM_A}', '{WSP_A}', '{MEM_A}', 'semantic', 'fact', 'first', 1, 1, 1,
              '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00.500Z'),
             ('{MEM_B}', '{WSP_A}', '{MEM_A}', 'semantic', 'fact', 'second', 1, 1, 1,
              '2026-01-01T00:00:00.500Z', '2026-01-01T00:00:00.500Z', '2099-01-01T00:00:00Z')"
        ))?;
        source.wal_checkpoint(WalCheckpointMode::Truncate)?;
        drop(source);

        let before = blake3_file_hash(&path)?;
        let shards = root.join("shards");
        let plan = plan_shard_fanout_migration_from_database(path.clone(), Some(shards.clone()))?;
        assert!(plan.blockers.is_empty());
        let inventory = inventory_migration(path.clone(), Some(shards.clone()), Some(&plan))?;
        assert_eq!(inventory.plan.workspaces.len(), 1);
        let revisions = inventory.revisions_for(WSP_A)?;
        assert!(revisions.generation.is_none());
        assert!(revisions.needs_supersession_backfill);
        assert_eq!(blake3_file_hash(&path)?, before);
        assert!(!plan.preserved_source_database_path.exists());
        assert!(!shards.exists());

        let workspace = &plan.workspaces[0];
        let shard_path = workspace.shard_path.as_ref().ok_or("missing shard")?;
        for outcome in [
            ShardFanoutMigrationOutcome::Applied,
            ShardFanoutMigrationOutcome::AlreadyApplied,
        ] {
            assert_eq!(apply_shard_fanout_migration(&plan)?.outcome, outcome);
            assert_eq!(blake3_file_hash(&path)?, before);
            let shard = DbConnection::open_file_read_only(shard_path)?;
            assert_eq!(
                shard.get_memory_superseded_at(MEM_A)?.as_deref(),
                Some("2026-01-01T00:00:00.500Z")
            );
            assert_eq!(
                shard.filter_current_memory_ids(&[MEM_A.to_owned(), MEM_B.to_owned()])?,
                BTreeSet::from([MEM_B.to_owned()])
            );
            assert_eq!(
                scalar_count(
                    &shard,
                    "SELECT COUNT(*) FROM memories WHERE valid_to = '2099-01-01T00:00:00Z'"
                )?,
                1
            );
        }
        let writable = root.join("old-copy.db");
        fs::copy(shard_path, &writable)?;
        let stale = DbConnection::open_file(&writable)?;
        stale.execute_raw("UPDATE memories SET superseded_at = NULL")?;
        let error = verify_shard_inventory(&stale, workspace, None, revisions)
            .expect_err("a previously copied live predecessor cannot be reused");
        assert!(error.to_string().contains("legacy memory supersession"));
        Ok(())
    }

    #[test]
    fn fanout_preserves_workspace_revisions_through_replay_and_next_write()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let path = root.join("ee.db");
        let source = DbConnection::open_file(&path)?;
        apply_schema_migrations_deterministically(&source)?;
        seed_two_workspace_source(&source)?;
        let excluded = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaa";
        source.execute_raw(&format!(
            "INSERT INTO session_exclusions (workspace_id, session_id, source_identity_hash,
             reason, excluded_at, excluded_audit_id, updated_at) VALUES
             ('{WSP_A}', '{excluded}', '{HASH_A}', 'private', '2026-01-01T00:00:00Z',
              'audit_aaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-01-01T00:00:00Z')"
        ))?;
        let original = workspace_generation(&source, WSP_A)?;
        for day in [2, 3] {
            source.execute_raw(&format!(
                "UPDATE memories SET content = 'revision {day}', \
                 updated_at = '2026-01-0{day}T00:00:00Z' WHERE id = '{MEM_A}'"
            ))?;
        }
        // Last change time need not equal any surviving row timestamp.
        source.execute_raw(&format!(
            "UPDATE workspace_generations SET updated_at = '2026-01-04T00:00:00Z' \
             WHERE workspace_id = '{WSP_B}'"
        ))?;
        let a = workspace_generation(&source, WSP_A)?;
        let b = workspace_generation(&source, WSP_B)?;
        assert_eq!(a.generation, original.generation + 2);
        assert_ne!(a, b);
        source.wal_checkpoint(WalCheckpointMode::Truncate)?;
        drop(source);
        let before = blake3_file_hash(&path)?;
        let plan =
            plan_shard_fanout_migration_from_database(path.clone(), Some(root.join("shards")))?;
        assert_eq!(plan.workspaces.len(), 2);
        for outcome in [
            ShardFanoutMigrationOutcome::Applied,
            ShardFanoutMigrationOutcome::AlreadyApplied,
        ] {
            assert_eq!(apply_shard_fanout_migration(&plan)?.outcome, outcome);
            assert_eq!(blake3_file_hash(&path)?, before);
            for workspace in &plan.workspaces {
                let shard = DbConnection::open_file_read_only(
                    workspace.shard_path.as_ref().ok_or("missing shard path")?,
                )?;
                let id = workspace.workspace_id.as_str();
                let expected = if id == WSP_A { &a } else { &b };
                assert_eq!(&workspace_generation(&shard, id)?, expected);
                assert_eq!(
                    shard.is_cass_session_excluded(id, excluded, None)?,
                    id == WSP_A
                );
                assert_eq!(
                    scalar_count(&shard, "SELECT COUNT(*) FROM session_exclusions")?,
                    i64::from(id == WSP_A)
                );
            }
        }

        let workspace = plan
            .workspaces
            .iter()
            .find(|w| w.workspace_id == WSP_A)
            .ok_or("missing workspace A")?;
        let writable = root.join("writable.db");
        std::fs::copy(
            workspace.shard_path.as_ref().ok_or("missing shard path")?,
            &writable,
        )?;
        let shard = DbConnection::open_file(&writable)?;
        shard.execute_raw(&format!(
            "UPDATE memories SET content = 'next write' WHERE id = '{MEM_A}'"
        ))?;
        assert_eq!(
            workspace_generation(&shard, WSP_A)?.generation,
            a.generation + 1
        );
        let revisions = WorkspaceRevisions {
            generation: Some(a),
            needs_supersession_backfill: false,
        };
        let error = verify_shard_inventory(&shard, workspace, None, &revisions)
            .expect_err("same row counts cannot prove the revision matches");
        assert!(error.to_string().contains("Shard workspace generation"));
        Ok(())
    }

    #[test]
    fn apply_partitions_workspace_rows_and_is_idempotent() -> TestResult {
        let temp = tempfile::Builder::new()
            .prefix("ee-shard-fanout-apply")
            .tempdir()
            .map_err(|error| error.to_string())?;
        let source_path = temp.path().join("workspace/.ee/ee.db");
        let shard_root = temp.path().join("data/shards");
        std::fs::create_dir_all(
            source_path
                .parent()
                .ok_or_else(|| "source path should have parent".to_owned())?,
        )
        .map_err(|error| error.to_string())?;

        let source = DbConnection::open_file(&source_path).map_err(|error| error.to_string())?;
        apply_schema_migrations_deterministically(&source).map_err(|error| error.to_string())?;
        seed_two_workspace_source(&source)?;
        seed_recorder_link_fanout(&source)?;
        for workspace in [WSP_A, WSP_B] {
            source
                .execute_raw(&format!(
                    "INSERT INTO situation_records (situation_id, workspace_scope, schema_version,
                     input_hash, category, confidence, confidence_score, adopted_by, created_at,
                     adopted_at, classifier_algorithm, classifier_version, build_version)
                     VALUES ('sit_{workspace}', '{workspace}', 'v1', '{HASH_A}', 'debugging',
                     'high', 0.9, 'operator', '{MIGRATION_AUDIT_TIMESTAMP}',
                     '{MIGRATION_AUDIT_TIMESTAMP}', 'rules', '1', '1')"
                ))
                .map_err(|error| error.to_string())?;
        }
        // A fresh shard seeds its own defaults. Row counts alone cannot
        // distinguish them from a policy changed in the source.
        source
            .execute_raw(
                "UPDATE curation_ttl_policies SET threshold_seconds = 1234
                 WHERE id = 'curation.proposed.default'",
            )
            .map_err(|error| error.to_string())?;
        let policies = source
            .list_curation_ttl_policies()
            .map_err(|error| error.to_string())?;
        let policy_count = u64::try_from(policies.len()).map_err(|error| error.to_string())?;
        assert!(policies.iter().any(|row| row.threshold_seconds == 1234));
        let surface = crate::models::CreateMemoryAnchorInput::from_stored_code_surface(
            MEM_A,
            crate::models::MemoryAnchorKind::Path,
            "src/alpha.rs",
            crate::models::MemoryAnchorSource::Explicit,
            "memory.anchors",
        )
        .ok_or_else(|| "invalid test locator".to_owned())?;
        source
            .with_transaction(|| source.attach_memory_code_anchor_sources(WSP_A, MEM_A, &[surface]))
            .map_err(|error| error.to_string())?;
        source
            .execute_raw(&format!(
                "UPDATE memories SET content = '{}' WHERE id = '{MEM_B}'",
                crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT,
            ))
            .map_err(|error| error.to_string())?;
        let seal = crate::models::MemorySeal {
            memory_id: MEM_B.to_owned(),
            content_commitment: crate::models::memory_seal_commitment(b"unrevealed beta"),
            sealed_at: "2026-01-01T00:00:00Z".to_owned(),
            revealed_at: None,
            reveal_verified: None,
        };
        source
            .insert_memory_seal_for_recovery(&seal)
            .map_err(|error| error.to_string())?;
        // Fan-out refuses a source with a non-empty WAL (1bf15e2ce), as the
        // sibling tests already account for.
        source
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        drop(source);

        let plan = plan_shard_fanout_migration_from_database(
            source_path.clone(),
            Some(shard_root.clone()),
        )
        .map_err(|error| error.to_string())?;
        let workspace_a = plan
            .workspaces
            .iter()
            .find(|workspace| workspace.workspace_id == WSP_A)
            .ok_or_else(|| "workspace A should be planned".to_owned())?;
        assert_eq!(workspace_a.row_counts_by_table.get("memories"), Some(&1));
        assert_eq!(
            workspace_a.row_counts_by_table.get("pack_records"),
            Some(&1)
        );
        assert_eq!(
            workspace_a
                .row_counts_by_table
                .get("agent_context_profiles"),
            Some(&1)
        );

        for table in ["memory_anchors", "memory_code_anchor_sources"] {
            assert_eq!(workspace_a.row_counts_by_table.get(table), Some(&1));
        }

        let interrupted = plan_shard_fanout_migration_from_database(
            source_path.clone(),
            Some(temp.path().join("interrupted/shards")),
        )
        .map_err(|error| error.to_string())?;
        assert_unverified_shard_is_rolled_back(&interrupted)?;
        assert!(apply_shard_fanout_migration(&interrupted).is_err());
        let first = apply_shard_fanout_migration(&plan).map_err(|error| error.to_string())?;
        assert_eq!(first.outcome, ShardFanoutMigrationOutcome::Applied);
        assert_eq!(
            plan.routing_mode_after_apply,
            shard::DbShardRoutingMode::Legacy
        );
        assert_eq!(first.routing_mode, shard::DbShardRoutingMode::Legacy);
        let status = shard::resolve_shard_fanout_status(shard::ShardFanoutResolverInput {
            enabled: true,
            workspace_id: Some(WSP_A.to_owned()),
            workspace_root: Some(workspace_a.workspace_root.clone()),
            shards_dir_override: Some(shard_root.clone()),
        });
        assert!(status.catalog_exists && status.shard_exists);
        assert_eq!(status.migration_state, "blocked");
        assert_eq!(
            status.degraded[0].code,
            shard::SHARD_FANOUT_ROUTING_UNSUPPORTED_CODE
        );
        assert_eq!(first.catalog_rows_written, 2);
        assert_eq!(
            shard_copy_matches_receipt(&status, &source_path),
            Some(true)
        );
        assert_eq!(shard_copy_matches_receipt(&status, temp.path()), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in plan.catalog_path.iter().chain(
                plan.workspaces
                    .iter()
                    .filter_map(|row| row.shard_path.as_ref()),
            ) {
                let meta = fs::metadata(path).map_err(|error| error.to_string())?;
                assert_eq!(meta.permissions().mode() & 0o077, 0, "{}", path.display());
            }
        }
        assert!(
            first
                .preserved_source
                .as_ref()
                .is_some_and(|report| report.rollback_ready)
        );

        let shard_a = DbConnection::open_file(shard_root.join(format!("{WSP_A}.db")))
            .map_err(|error| error.to_string())?;
        let shard_b = DbConnection::open_file(shard_root.join(format!("{WSP_B}.db")))
            .map_err(|error| error.to_string())?;
        for (shard, workspace, own_run, foreign_run) in [
            (&shard_a, WSP_A, "run_alpha", "run_bravo"),
            (&shard_b, WSP_B, "run_bravo", "run_alpha"),
        ] {
            let situation = shard
                .get_situation_record(&format!("sit_{workspace}"))
                .map_err(|error| error.to_string())?;
            let copied_policies = shard
                .list_curation_ttl_policies()
                .map_err(|error| error.to_string())?;
            assert_eq!(
                (situation.is_some(), copied_policies == policies),
                (true, true),
                "the adopted situation and exact curation policies must survive fan-out"
            );
            let situation = situation.ok_or("missing adopted situation")?;
            assert_eq!(situation.workspace_scope, workspace);
            assert_eq!(situation.adopted_by.as_deref(), Some("operator"));
            assert_eq!(
                scalar_count(shard, "SELECT COUNT(*) FROM situation_records")?,
                1
            );
            let receipt = first
                .workspaces
                .iter()
                .find(|row| row.workspace_id == workspace)
                .ok_or("missing workspace copy receipt")?;
            for (table, count) in [
                ("situation_records", 1),
                ("curation_ttl_policies", policy_count),
            ] {
                assert_eq!(receipt.row_counts_by_table.get(table), Some(&count));
                assert_eq!(receipt.copied_row_counts_by_table.get(table), Some(&count));
            }
            let runs = shard
                .list_recorder_runs_for_recovery(workspace)
                .map_err(|error| error.to_string())?;
            assert_eq!(runs.len(), 2, "own run and explicitly linked unscoped run");
            assert!(runs.iter().any(|run| run.run_id == own_run));
            assert!(
                runs.iter()
                    .any(|run| run.run_id == "run_shared" && run.workspace_id.is_none())
            );
            assert!(
                !runs
                    .iter()
                    .any(|run| run.run_id == foreign_run || run.run_id == "run_unrelated")
            );
            let links = shard
                .list_recorder_links_for_recovery(workspace)
                .map_err(|error| error.to_string())?;
            assert_eq!(links.len(), 2);
            assert!(links.iter().all(|link| link.workspace_id == workspace));
            assert_eq!(
                scalar_count(shard, "SELECT COUNT(*) FROM recorder_events")?,
                2
            );
            assert_eq!(
                scalar_count(shard, "SELECT COUNT(*) FROM recorder_links")?,
                2
            );
        }
        assert_eq!(
            scalar_count(&shard_a, "SELECT COUNT(*) FROM workspaces")?,
            1
        );
        assert_eq!(scalar_count(&shard_a, "SELECT COUNT(*) FROM memories")?, 1);
        assert_eq!(
            scalar_count(
                &shard_a,
                "SELECT COUNT(*) FROM memories WHERE workspace_id = 'wsp_bbbbbbbbbbbbbbbbbbbbbbbbbb'"
            )?,
            0
        );
        for (shard, pack, native_table, foreign_table) in [
            (&shard_a, PACK_A, "pack_rule_items", "pack_evidence_items"),
            (&shard_b, PACK_B, "pack_evidence_items", "pack_rule_items"),
        ] {
            assert_eq!(scalar_count(shard, "SELECT COUNT(*) FROM pack_items")?, 2);
            assert_eq!(
                scalar_count(
                    shard,
                    &format!("SELECT COUNT(*) FROM {native_table} WHERE pack_id = '{pack}'"),
                )?,
                1
            );
            assert_eq!(
                scalar_count(shard, &format!("SELECT COUNT(*) FROM {foreign_table}"))?,
                0
            );
        }
        assert_eq!(
            scalar_count(
                &shard_b,
                "SELECT COUNT(*) FROM pack_omissions WHERE rule_id IS NOT NULL",
            )?,
            1
        );
        assert_eq!(
            scalar_count(&shard_a, "SELECT COUNT(*) FROM graph_snapshots")?,
            1
        );
        assert_eq!(
            scalar_count(&shard_a, "SELECT COUNT(*) FROM agent_context_profiles")?,
            1
        );
        assert_eq!(scalar_count(&shard_b, "SELECT COUNT(*) FROM memories")?, 1);
        let anchors = shard_a
            .list_memory_code_anchor_sources(MEM_A)
            .map_err(|error| error.to_string())?;
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].normalized_value, "src/alpha.rs");
        for table in ["memory_anchors", "memory_code_anchor_sources"] {
            assert_eq!(
                scalar_count(&shard_b, &format!("SELECT COUNT(*) FROM {table}"))?,
                0
            );
        }
        assert_eq!(
            scalar_count(&shard_a, "SELECT COUNT(*) FROM memory_seals")?,
            0
        );
        assert_eq!(
            shard_b
                .get_effective_memory_seal(MEM_B)
                .map_err(|error| error.to_string())?,
            Some(seal)
        );
        for (shard, spec_hash, status) in [(&shard_a, HASH_A, "fail"), (&shard_b, HASH_B, "pass")] {
            for table in ["memory_sentinel_specs", "memory_sentinel_results"] {
                assert_eq!(workspace_a.row_counts_by_table.get(table), Some(&1));
                assert_eq!(
                    scalar_count(shard, &format!("SELECT COUNT(*) FROM {table}"))?,
                    1
                );
            }
            let result = shard
                .latest_memory_sentinel_result(spec_hash)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "shard lost sentinel result".to_owned())?;
            assert_eq!(result.status.as_str(), status);
        }
        assert_shard_audit_chain(&shard_a, WSP_A, MEM_A)?;
        assert_shard_audit_chain(&shard_b, WSP_B, MEM_B)?;
        let mut different = policies.clone();
        let changed = different
            .first_mut()
            .ok_or("missing test curation policy")?;
        changed.auto_promote_enabled = !changed.auto_promote_enabled;
        let revisions = WorkspaceRevisions {
            generation: None,
            needs_supersession_backfill: false,
        };
        let error = verify_shard_inventory(&shard_a, workspace_a, Some(&different), &revisions)
            .expect_err("an old copy with the same policy count must fail verification");
        assert!(error.to_string().contains("curation policies"));
        drop(shard_a);
        drop(shard_b);

        let file_hashes = || {
            plan.catalog_path
                .iter()
                .chain(plan.workspaces.iter().filter_map(|w| w.shard_path.as_ref()))
                .map(|path| blake3_file_hash(path).map_err(|error| error.to_string()))
                .collect::<Result<Vec<_>, _>>()
        };
        let before_retry = file_hashes()?;
        let second = apply_shard_fanout_migration(&plan).map_err(|error| error.to_string())?;
        assert_eq!(second.outcome, ShardFanoutMigrationOutcome::AlreadyApplied);
        assert_eq!(second.catalog_rows_written, 0);
        assert_eq!(file_hashes()?, before_retry);
        assert!(
            second
                .workspaces
                .iter()
                .all(|workspace| workspace.copied_row_count == 0)
        );

        let shard_a_tampered = DbConnection::open_file(shard_root.join(format!("{WSP_A}.db")))
            .map_err(|error| error.to_string())?;
        shard_a_tampered
            .execute_raw(&format!(
                "UPDATE memories SET content = 'tampered after migration' WHERE id = '{MEM_A}'"
            ))
            .map_err(|error| error.to_string())?;
        shard_a_tampered
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        drop(shard_a_tampered);

        assert_eq!(
            shard_copy_matches_receipt(&status, &source_path),
            Some(false)
        );
        let other = shard::resolve_shard_fanout_status(shard::ShardFanoutResolverInput {
            enabled: true,
            workspace_id: Some(WSP_B.to_owned()),
            workspace_root: Some(PathBuf::from("/tmp/workspace-b")),
            shards_dir_override: Some(shard_root.clone()),
        });
        assert_eq!(shard_copy_matches_receipt(&other, &source_path), Some(true));
        let drifted_plan = plan_shard_fanout_migration_from_database(
            source_path.clone(),
            Some(shard_root.clone()),
        )
        .map_err(|error| error.to_string())?;
        assert!(
            drifted_plan
                .blockers
                .iter()
                .any(|blocker| blocker.code == SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE),
            "planner must emit SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE when shard bytes drift from catalog"
        );
        let drifted_apply =
            apply_shard_fanout_migration(&drifted_plan).map_err(|error| error.to_string())?;
        assert_eq!(drifted_apply.outcome, ShardFanoutMigrationOutcome::Blocked);
        assert!(
            drifted_apply
                .degraded
                .iter()
                .any(|entry| entry.code == SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE),
            "apply report must surface SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE in degraded[]"
        );

        // A matching target file alone cannot override contradictory
        // receipts. Break only the hash record for the untouched workspace.
        let catalog = DbConnection::open_file(plan.catalog_path.as_ref().ok_or("no catalog")?)
            .map_err(|error| error.to_string())?;
        for assignment in [
            "preserved_source_path = 'different.db'",
            "workspace_registry_mirror = '{}'",
            "shard_generation = 2",
        ] {
            let isolated = DbConnection::open_memory().map_err(|error| error.to_string())?;
            ensure_catalog_schema(&isolated).map_err(|error| error.to_string())?;
            let path = workspace_a.shard_path.as_ref().ok_or("missing path")?;
            let shard_id = workspace_a.shard_id.as_deref().ok_or("missing id")?;
            write_catalog_row(&isolated, &plan, workspace_a, shard_id, path, HASH_A)
                .map_err(|error| error.to_string())?;
            assert_eq!(
                catalog_target_hash(&isolated, workspace_a, path)
                    .map_err(|error| error.to_string())?
                    .as_deref(),
                Some(HASH_A)
            );
            let mut changed = workspace_a.clone();
            changed.source_hash = Some(HASH_B.to_owned());
            assert!(catalog_target_hash(&isolated, &changed, path).is_err());
            changed.source_hash = None;
            assert!(catalog_target_hash(&isolated, &changed, path).is_err());
            isolated
                .execute_raw(&format!("UPDATE shard_fanout_catalog SET {assignment}"))
                .map_err(|error| error.to_string())?;
            assert!(
                catalog_target_hash(&isolated, workspace_a, path).is_err(),
                "{assignment}"
            );
        }
        catalog
            .execute_raw(&format!(
                "UPDATE shard_fanout_catalog SET last_verified_hashes = '{{}}' WHERE workspace_id = '{WSP_B}'"
            ))
            .map_err(|error| error.to_string())?;
        catalog
            .wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        drop(catalog);
        assert_eq!(shard_copy_matches_receipt(&other, &source_path), None);
        let error = apply_shard_fanout_migration(&plan).expect_err("inconsistent receipt");
        assert!(error.to_string().contains("mismatched shard receipt"));
        Ok(())
    }

    fn assert_unverified_shard_is_rolled_back(plan: &ShardFanoutMigrationPlan) -> TestResult {
        let mut inconsistent = plan.clone();
        inconsistent
            .workspaces
            .first_mut()
            .ok_or("missing planned workspace")?
            .row_counts_by_table
            .insert("memories".to_owned(), 2);
        let error = apply_shard_fanout_migration(&inconsistent)
            .expect_err("the source contains only one memory per workspace");
        assert!(
            error.to_string().contains("current source inventory"),
            "{error}"
        );
        let root = plan.shard_root.as_ref().ok_or("missing shard root")?;
        let catalog_path = plan.catalog_path.as_ref().ok_or("missing catalog")?;
        assert!(!plan.preserved_source_database_path.exists());
        assert!(!root.exists() && !catalog_path.exists());

        // Apply now catches a bad count before creating any files. Exercise
        // the independent in-transaction check with the same mismatch.
        let image = shard::preserve_shard_fanout_source_database(plan)
            .map_err(|error| error.to_string())?;
        let preserved = DbConnection::open_file_read_only(&image.preserved_path)
            .map_err(|error| error.to_string())?;
        let tables = source_user_tables(&preserved).map_err(|error| error.to_string())?;
        let policies = preserved
            .list_curation_ttl_policies()
            .map_err(|error| error.to_string())?;
        let workspace = &inconsistent.workspaces[0];
        let generation = workspace_generation(&preserved, &workspace.workspace_id)
            .map_err(|error| error.to_string())?;
        drop(preserved);
        let catalog = DbConnection::open_memory().map_err(|error| error.to_string())?;
        ensure_catalog_schema(&catalog).map_err(|error| error.to_string())?;
        let error = copy_workspace_to_shard(
            plan,
            workspace,
            &image,
            &tables,
            Some(&policies),
            &WorkspaceRevisions {
                generation: Some(generation),
                needs_supersession_backfill: false,
            },
            &catalog,
        )
        .expect_err("copy must verify the actual row count before committing");
        assert!(
            error
                .to_string()
                .contains("Shard row-count verification failed"),
            "{error}"
        );
        assert_eq!(
            scalar_count(&catalog, "SELECT COUNT(*) FROM shard_fanout_catalog")?,
            0
        );
        let shard_path = workspace.shard_path.as_ref().ok_or("missing shard path")?;
        let shard =
            DbConnection::open_file_read_only(shard_path).map_err(|error| error.to_string())?;
        for table in [
            "workspaces",
            "memories",
            "pack_items",
            "audit_log",
            "situation_records",
        ] {
            assert_eq!(
                scalar_count(&shard, &format!("SELECT COUNT(*) FROM {table}"))?,
                0,
                "failed verification committed rows in {table}"
            );
        }
        assert_eq!(
            scalar_count(
                &shard,
                "SELECT COUNT(*) FROM curation_ttl_policies WHERE threshold_seconds = 1234",
            )?,
            0
        );
        Ok(())
    }

    fn seed_recorder_link_fanout(conn: &DbConnection) -> TestResult {
        for (run_id, workspace_id) in [
            ("run_alpha", Some(WSP_A)),
            ("run_bravo", Some(WSP_B)),
            ("run_shared", None),
            ("run_unrelated", None),
        ] {
            conn.insert_recorder_run(
                run_id,
                &crate::db::CreateRecorderRunInput {
                    workspace_id: workspace_id.map(str::to_owned),
                    agent_id: "agent-fixture".to_owned(),
                    session_id: None,
                    source_type: "synthetic".to_owned(),
                    source_id: None,
                    // Events append only to an open run; it is finished below.
                    status: "active".to_owned(),
                    started_at: "2026-11-30T00:00:00Z".to_owned(),
                    ended_at: None,
                    event_count: 0,
                    redacted_count: 0,
                    payload_bytes: 0,
                    chain_complete: false,
                },
            )
            .map_err(|error| error.to_string())?;
            conn.insert_recorder_event(
                &format!("evt_{run_id}"),
                &crate::db::CreateRecorderEventInput {
                    run_id: run_id.to_owned(),
                    sequence: 1,
                    event_type: "tool_result".to_owned(),
                    timestamp: "2026-11-30T00:00:30Z".to_owned(),
                    payload_hash: None,
                    payload_bytes: 0,
                    redaction_status: "clean".to_owned(),
                    redacted_bytes: 0,
                    previous_event_hash: None,
                    event_hash: HASH_A.to_owned(),
                    chain_status: "root".to_owned(),
                    source_span_id: None,
                    source_line_start: None,
                    source_line_end: None,
                },
            )
            .map_err(|error| error.to_string())?;
            conn.finish_recorder_run(
                run_id,
                &crate::db::FinishRecorderRunInput {
                    status: crate::models::RecorderRunStatus::Completed,
                    ended_at: "2026-11-30T00:01:00Z".to_owned(),
                    event_count: 1,
                    redacted_count: 0,
                    payload_bytes: 0,
                    chain_complete: true,
                },
            )
            .map_err(|error| error.to_string())?;
        }
        for (workspace, run, pack) in [
            (WSP_A, "run_alpha", PACK_A),
            (WSP_B, "run_bravo", PACK_B),
            (WSP_A, "run_shared", PACK_A),
            (WSP_B, "run_shared", PACK_B),
        ] {
            conn.insert_recorder_link(&crate::db::StoredRecorderLink {
                link_id: format!("rlink-{workspace}-{run}"),
                workspace_id: workspace.to_owned(),
                run_id: run.to_owned(),
                link_type: "context_pack".to_owned(),
                artifact_id: pack.to_owned(),
                metadata: None,
                created_at: "2026-11-30T00:02:00Z".to_owned(),
            })
            .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn seed_two_workspace_source(conn: &DbConnection) -> TestResult {
        conn.execute_raw(&format!(
            "INSERT INTO workspaces (id, path, created_at, updated_at) VALUES \
             ('{WSP_A}', '/tmp/workspace-a', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'), \
             ('{WSP_B}', '/tmp/workspace-b', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')"
        ))
        .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "INSERT INTO memories (id, workspace_id, level, kind, content, confidence, utility, importance, created_at, updated_at) VALUES \
             ('{MEM_A}', '{WSP_A}', 'procedural', 'rule', 'alpha rule', 0.9, 0.8, 0.7, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'), \
             ('{MEM_B}', '{WSP_B}', 'semantic', 'fact', 'beta fact', 0.9, 0.8, 0.7, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')"
        ))
        .map_err(|error| error.to_string())?;
        for (memory, hash, status) in [(MEM_A, HASH_A, "fail"), (MEM_B, HASH_B, "pass")] {
            conn.execute_raw(&format!(
                "INSERT INTO memory_sentinel_specs (spec_hash, memory_id, sentinel_kind, target, expected_predicate, safety_class, provenance, created_at, updated_at) VALUES \
                 ('{hash}', '{memory}', 'path_exists', 'src/lib.rs', 'exists', 'pure_predicate', 'migration test', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')"
            ))
            .map_err(|error| error.to_string())?;
            conn.execute_raw(&format!(
                "INSERT INTO memory_sentinel_results (result_hash, spec_hash, status, checked_at, evidence_summary, created_at) VALUES \
                 ('{hash}', '{hash}', '{status}', '2026-01-01T00:00:00Z', 'checked path', '2026-01-01T00:00:00Z')"
            ))
            .map_err(|error| error.to_string())?;
        }
        conn.execute_raw(&format!(
            "INSERT INTO audit_log (id, workspace_id, timestamp, actor, action, target_type, target_id, details) VALUES \
             ('audit_aaaaaaaaaaaaaaaaaaaaaaaaaa', '{WSP_A}', '2026-01-01T00:00:00Z', 'tester', 'memory.create', 'memory', '{MEM_A}', '{{\"ok\":true}}'), \
             ('audit_bbbbbbbbbbbbbbbbbbbbbbbbbb', '{WSP_B}', '2026-01-01T00:00:00Z', 'tester', 'memory.create', 'memory', '{MEM_B}', '{{\"ok\":true}}')"
        ))
        .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "INSERT INTO pack_records (id, workspace_id, query, profile, max_tokens, used_tokens, item_count, omitted_count, pack_hash, created_at) VALUES \
             ('{PACK_A}', '{WSP_A}', 'alpha', 'compact', 100, 10, 2, 0, '{HASH_A}', '2026-01-01T00:00:00Z'), \
             ('{PACK_B}', '{WSP_B}', 'beta', 'compact', 100, 10, 2, 1, '{HASH_B}', '2026-01-01T00:00:00Z')"
        ))
        .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "INSERT INTO pack_items (pack_id, memory_id, rank, section, estimated_tokens, relevance, utility, why) VALUES \
             ('{PACK_A}', '{MEM_A}', 1, 'procedural_rules', 5, 0.9, 0.8, 'alpha why'), \
             ('{PACK_B}', '{MEM_B}', 1, 'decisions', 5, 0.9, 0.8, 'beta why')"
        ))
        .map_err(|error| error.to_string())?;
        seed_native_pack_history(conn)?;
        conn.execute_raw(&format!(
            "INSERT INTO graph_snapshots (id, workspace_id, snapshot_version, schema_version, graph_type, node_count, edge_count, metrics_json, content_hash, source_generation, created_at) VALUES \
             ('gsnap_aaaaaaaaaaaaaaaaaaaaaaaaa', '{WSP_A}', 1, 'ee.graph.snapshot.v1', 'memory_links', 1, 0, '{{}}', '{HASH_A}', 1, '2026-01-01T00:00:00Z'), \
             ('gsnap_bbbbbbbbbbbbbbbbbbbbbbbbb', '{WSP_B}', 1, 'ee.graph.snapshot.v1', 'memory_links', 1, 0, '{{}}', '{HASH_B}', 1, '2026-01-01T00:00:00Z')"
        ))
        .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "INSERT INTO agent_context_profiles (workspace_id, agent_name, memory_id, last_seen_at) VALUES \
             ('{WSP_A}', 'tester', '{MEM_A}', '2026-01-01T00:00:00Z'), \
             ('{WSP_B}', 'tester', '{MEM_B}', '2026-01-01T00:00:00Z')"
        ))
        .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn seed_native_pack_history(conn: &DbConnection) -> TestResult {
        let rule_a = "rule_aaaaaaaaaaaaaaaaaaaaaaaaaa";
        let rule_b = "rule_bbbbbbbbbbbbbbbbbbbbbbbbbb";
        let session = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbb";
        let evidence = "ev_bbbbbbbbbbbbbbbbbbbbbbbbbb";
        let time = "2026-01-01T00:00:00Z";
        for (workspace, rule) in [(WSP_A, rule_a), (WSP_B, rule_b)] {
            conn.execute_raw(&format!(
                "INSERT INTO procedural_rules (id, workspace_id, content, confidence, utility, importance, trust_class, created_at, updated_at) VALUES \
                 ('{rule}', '{workspace}', 'Check release artifacts', 1, 1, 1, 'human_explicit', '{time}', '{time}')"
            ))
            .map_err(|error| error.to_string())?;
        }
        for sql in [
            format!(
                "INSERT INTO sessions (id, workspace_id, cass_session_id, content_hash, imported_at, updated_at) VALUES ('{session}', '{WSP_B}', '{HASH_B}', '{HASH_B}', '{time}', '{time}')"
            ),
            format!(
                "INSERT INTO evidence_spans (id, workspace_id, session_id, cass_span_id, span_kind, start_line, end_line, excerpt, content_hash, created_at, updated_at) VALUES ('{evidence}', '{WSP_B}', '{session}', '{HASH_B}', 'message', 1, 1, 'Artifact verified', '{HASH_B}', '{time}', '{time}')"
            ),
            format!(
                "INSERT INTO pack_rule_items (pack_id, rule_id, entity_revision, rank, section, estimated_tokens, relevance, utility, why, provenance_json, trust_class) VALUES ('{PACK_A}', '{rule_a}', '{HASH_A}', 2, 'procedural_rules', 5, 1, 1, 'Release rule', '{{}}', 'human_explicit')"
            ),
            format!(
                "INSERT INTO pack_evidence_items (pack_id, evidence_id, entity_revision, rank, section, estimated_tokens, relevance, utility, why, provenance_json, trust_class) VALUES ('{PACK_B}', '{evidence}', '{HASH_B}', 2, 'evidence', 5, 1, 1, 'Release evidence', '{{}}', 'cass_evidence')"
            ),
            format!(
                "INSERT INTO pack_items (pack_id, rule_id, rank, section, estimated_tokens, relevance, utility, why) VALUES ('{PACK_A}', '{rule_a}', 2, 'procedural_rules', 5, 1, 1, 'Release rule')"
            ),
            format!(
                "INSERT INTO pack_items (pack_id, evidence_span_id, rank, section, estimated_tokens, relevance, utility, why) VALUES ('{PACK_B}', '{evidence}', 2, 'evidence', 5, 1, 1, 'Release evidence')"
            ),
            format!(
                "INSERT INTO pack_omissions (pack_id, rule_id, estimated_tokens, reason) VALUES ('{PACK_B}', '{rule_b}', 12, 'token_budget_exceeded')"
            ),
        ] {
            conn.execute_raw(&sql).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn scalar_count(conn: &DbConnection, sql: &str) -> Result<i64, String> {
        let rows = conn.query(sql, &[]).map_err(|error| error.to_string())?;
        rows.first()
            .and_then(|row| row.get(0).and_then(|value| value.as_i64()))
            .ok_or_else(|| format!("query returned no count: {sql}"))
    }

    fn assert_shard_audit_chain(
        conn: &DbConnection,
        workspace_id: &str,
        expected_memory_id: &str,
    ) -> TestResult {
        let mut rows = conn
            .list_audit_entries(None, None)
            .map_err(|error| error.to_string())?;
        rows.sort_by(|left, right| {
            left.timestamp
                .cmp(&right.timestamp)
                .then_with(|| left.workspace_id.cmp(&right.workspace_id))
                .then_with(|| left.id.cmp(&right.id))
        });

        assert_eq!(
            rows.len(),
            2,
            "shard should contain the migration audit row plus the copied workspace audit row"
        );
        assert_eq!(rows[0].id, migration_audit_id(workspace_id));
        assert_eq!(rows[0].prev_row_hash, None);
        assert_eq!(rows[1].target_id, Some(expected_memory_id.to_owned()));

        let mut expected_prev_hash = None;
        for row in &rows {
            assert_eq!(row.workspace_id, Some(workspace_id.to_owned()));
            assert_eq!(
                row.prev_row_hash, expected_prev_hash,
                "shard-local audit row {} must point at the previous local row",
                row.id
            );
            let computed = compute_audit_row_hash(row);
            assert_eq!(
                row.this_row_hash.as_deref(),
                Some(computed.as_str()),
                "shard-local audit row {} must carry its canonical hash",
                row.id
            );
            expected_prev_hash = row.this_row_hash.clone();
        }

        Ok(())
    }
}
