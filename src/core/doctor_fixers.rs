//! Repair and guidance dispatchers use the `doctor_runtime::mutate()` chokepoint.
//! Database access failures, migration drift and confirmed data damage have
//! separate guidance-only paths; inability to open a store does not establish
//! corruption (bd-ixxzq). Each
//! fixer maps a specific repair-spec finding code to the `Op` that the doctor
//! should call `mutate()` with.
//!
//! Only `Op::is_writing` Ops change the filesystem. Index rebuild executes
//! through reversible primitives. Other unwired subsystem operations record
//! guidance, and `ee doctor --fix` reports them as
//! `guidance_recorded`, never `applied`.
//!
//! The fixers are pure dispatchers — they return the
//! `(path, Op)` pair the caller will hand to `mutate()`. They do NOT call
//! `mutate()` themselves so the test surface stays free of `RunContext`
//! setup. Index repair builds from a read-only canonical source snapshot and
//! journals each real mutation with hash-checked backups and inverse actions.
//!
//! The 13 auto-fixable fixers cover the eight docs/doctor/repair-specs/ subsystems
//! (agent_coordination, cass_integration, graph_subsystem, policy_safety,
//! schema_migrations, search_indexes, state_files, workspace_config) plus
//! WAL checkpoint and snapshot-backup as cross-cutting Ops. Each fixer
//! references the stable finding code agents already emit through
//! `Op::EmitDiagnostic { code, severity }` so the detector and fixer
//! layers stay symmetric.

use std::path::{Path, PathBuf};

use super::doctor_runtime::Op;

/// One auto-fix dispatch: the path the fix targets plus the [`Op`] the
/// caller should hand to `mutate()`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixerDispatch {
    /// Stable finding code the detector emitted.
    pub finding_code: &'static str,
    /// Doctor severity (matches the detector's emission).
    pub severity: &'static str,
    /// Target path for `mutate(ctx, path, op)`.
    pub path: PathBuf,
    /// The `Op` to dispatch through the mutate chokepoint.
    pub op: Op,
}

impl FixerDispatch {
    fn manual(
        finding_code: &'static str,
        severity: &'static str,
        path: impl Into<PathBuf>,
        steps: &[&str],
    ) -> Self {
        Self {
            finding_code,
            severity,
            path: path.into(),
            op: Op::Manual {
                steps: steps.iter().map(|step| (*step).to_string()).collect(),
            },
        }
    }
}

/// FM-SI-01: the search index generation is stale relative to the source
/// corpus. The runtime stages a validated generation and journals
/// every live-file change so the repair can be undone without source writes.
#[must_use]
pub fn fix_search_index_stale(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch {
        finding_code: "search_index_stale",
        severity: "warning",
        path: search_index_dir(workspace_root),
        op: Op::RunIndexRebuild {
            steps: search_index_repair_steps(workspace_root),
        },
    }
}

/// FM-SI (EE-E300): the search index is missing while the source database
/// exists. Distinct from [`fix_search_index_stale`]: there is no manifest to
/// compare, so the follow-up check is that doctor stops reporting EE-E300.
#[must_use]
pub fn fix_search_index_missing(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch {
        finding_code: "search_index_missing",
        severity: "warning",
        path: search_index_dir(workspace_root),
        op: Op::RunIndexRebuild {
            steps: search_index_repair_steps(workspace_root),
        },
    }
}

// Manual guidance needs a display target. If selection failed, identify
// the workspace without guessing a database that could be unsafe to open.
fn database_guidance_path(workspace_root: &Path) -> PathBuf {
    super::doctor::doctor_database_path(workspace_root)
        .unwrap_or_else(|_| workspace_root.to_path_buf())
}

/// bd-wswg0 (EE-E206): the database file is empty (0 bytes), so the
/// workspace's data is not present. Migrating or rebuilding over it would build
/// a fresh store and hide the loss, so this records guidance only.
#[must_use]
pub fn fix_database_empty(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "database_empty",
        "error",
        database_guidance_path(workspace_root),
        &[
            "Do not run `ee init` or a migration over the empty file. Preserve it and its sidecars together.",
            "List backups with `ee backup list --workspace .`.",
            "Use `ee backup restore` in a separate location and verify the recovered store before replacing anything.",
        ],
    )
}

/// bd-xa6ud (EE-E202): the database has positive evidence of damage (e.g.
/// a truncated header), not merely an open failure. Records guidance only.
#[must_use]
pub fn fix_database_corrupted(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "database_corrupted",
        "error",
        database_guidance_path(workspace_root),
        &[
            "Keep the damaged file and its sidecars together before any recovery attempt.",
            "Do not run `ee index rebuild` or a migration against the damaged store.",
            "List backups with `ee backup list --workspace .`. Use `ee backup restore` in a separate location and verify the recovered store before replacing anything.",
        ],
    )
}

/// A live writer owns the store: wait or coordinate with its owner, never
/// unlink its lock/sidecars or replace a healthy database (bd-ixxzq).
#[must_use]
pub fn fix_database_locked(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "database_locked",
        "error",
        database_guidance_path(workspace_root),
        &[
            "The database could not be inspected because a writer holds its lock; this is not evidence of data loss.",
            "Identify the active writer and wait for it to finish. If it is stuck, coordinate an orderly stop with its owner before retrying.",
            "Leave the lock file, database and all sidecars in place; removing a lock file can let two writers operate concurrently.",
            "After the holder releases the lock, rerun `ee doctor --workspace . --json` before considering any repair.",
        ],
    )
}

/// Unclassified access/I/O failures require diagnosis, not destructive recovery.
#[must_use]
pub fn fix_database_unavailable(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "database_unavailable",
        "error",
        database_guidance_path(workspace_root),
        &[
            "Database inspection failed, so neither readiness nor corruption has been established.",
            "Inspect the reported access, permission, storage or runtime failure and coordinate with any active writer.",
            "Preserve the database and its sidecars together; do not replace the store or rewrite its migration ledger to clear an unknown error.",
            "After resolving the underlying failure, rerun `ee doctor --workspace . --json` before any dependent index repair.",
        ],
    )
}

/// A drifted ledger is not a missing schema and must not be migrated blindly.
#[must_use]
pub fn fix_database_migration_drift(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "database_migration_drift",
        "error",
        database_guidance_path(workspace_root),
        &[
            "The applied migration checksums differ from this binary's expected history; this does not establish database-file corruption.",
            "Preserve the database and all sidecars. Compare the binary revision and recorded migration history with the known source of this store.",
            "Do not rewrite checksums or run a migration merely to suppress the mismatch; resolve the history discrepancy first.",
            "After reconciling the binary and history, rerun `ee doctor --workspace . --json`; dependent repairs remain blocked until inspection succeeds.",
        ],
    )
}

/// Record guidance only. Use the same evidence as the missing-store detector
/// even if a sidecar or an unreadable directory is the only remaining clue.
#[must_use]
pub fn fix_database_missing(workspace_root: &Path) -> FixerDispatch {
    let Ok(path) = super::doctor::doctor_database_path(workspace_root) else {
        return fix_database_unavailable(workspace_root);
    };
    if let Some(reason) = super::doctor::missing_store_recovery_reason(workspace_root, &path) {
        FixerDispatch::manual(
            "database_missing",
            "warning",
            path,
            &[
                &format!("Review the store because {reason}."),
                "Do not run `ee init` or a migration. Preserve the store and its sidecars together.",
                "List backups with `ee backup list --workspace .`. Verify any restore in a separate location before replacing anything.",
            ],
        )
    } else {
        FixerDispatch::manual(
            "database_missing",
            "warning",
            path,
            &[
                "No prior store evidence was found. Confirm this is a new workspace first.",
                "If it once held data, inspect backups with `ee backup list --workspace .` before initializing.",
                "Create the store: `ee init --workspace .`. Only use this for a new workspace.",
            ],
        )
    }
}

/// The index directory the doctor's `search_index` detector inspects: no
/// database or index override, so the workspace default (`.ee/index`).
fn search_index_dir(workspace_root: &Path) -> PathBuf {
    crate::config::workspace::resolve_store_index_dir(workspace_root, None, None)
}

fn search_index_repair_steps(workspace_root: &Path) -> Vec<String> {
    let workspace = shell_quote_arg(&workspace_root.to_string_lossy());
    vec![
        format!("ee index rebuild --workspace {workspace} --json"),
        format!("ee index status --workspace {workspace} --json"),
        "Confirm the index is ready and its source and index generations agree.".to_owned(),
    ]
}

/// FM-GS-01: graph snapshot is missing, stale, invalid, or unverified.
/// The database owns snapshots, archives, and audit rows. Until doctor has a
/// transaction-aware database undo operation, this records refresh guidance;
/// the existing graph command performs the audited publication itself.
#[must_use]
pub fn fix_graph_snapshot_stale(workspace_root: &Path) -> FixerDispatch {
    let workspace = shell_quote_arg(&workspace_root.to_string_lossy());
    FixerDispatch {
        finding_code: "graph_snapshot_stale",
        severity: "warning",
        path: workspace_root.join(".ee/ee.db"),
        op: Op::RunGraphRefresh {
            steps: vec![
                format!("ee graph centrality-refresh --workspace {workspace} --json"),
                format!("ee doctor --workspace {workspace} --json"),
                "Confirm the graph_snapshot check reports that the selected source links match the snapshot. Refresh publication archives the prior snapshot and invalidates its algorithm cache.".to_owned(),
            ],
        },
    }
}

/// FM-SF-01: WAL has accumulated frames beyond the configured checkpoint
/// threshold. Auto-fix dispatches a TRUNCATE checkpoint plan.
#[must_use]
pub fn fix_wal_checkpoint_pending(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch {
        finding_code: "wal_checkpoint_pending",
        severity: "warning",
        path: workspace_root.join(".ee/ee.db-wal"),
        op: Op::RunWalCheckpoint {
            mode: "truncate".to_string(),
            steps: vec![
                "ee maintenance wal-checkpoint --workspace . --mode truncate --json".to_string(),
                "Verify `.ee/ee.db-wal` shrinks back to the truncation floor.".to_string(),
            ],
        },
    }
}

/// FM-SM-01: schema_migrations table reports a version below the binary's
/// canonical target. Auto-fix dispatches a pending-migration plan; the
/// existing `ee migrate run` command performs the actual mutation under
/// the schema-version actor.
#[must_use]
pub fn fix_schema_migration_pending(
    workspace_root: &Path,
    target_version: impl Into<String>,
) -> FixerDispatch {
    FixerDispatch {
        finding_code: "schema_migration_pending",
        severity: "error",
        path: workspace_root.join(".ee/ee.db"),
        op: Op::RunMigration {
            target_version: target_version.into(),
            steps: vec![
                "ee migrate run --workspace . --json".to_string(),
                "Confirm schema_migrations.version matches the binary's MIGRATIONS::TARGET."
                    .to_string(),
            ],
        },
    }
}

/// FM-SF-02: `.beads/issues.jsonl` content has drifted from the canonical
/// SQLite source of truth. Auto-fix dispatches a deterministic JSONL
/// rewrite from the DB.
#[must_use]
pub fn fix_beads_jsonl_drift(workspace_root: &Path, expected_row_count: usize) -> FixerDispatch {
    FixerDispatch {
        finding_code: "beads_jsonl_drift",
        severity: "warning",
        path: workspace_root.join(".beads/issues.jsonl"),
        op: Op::RewriteJsonl {
            row_count: expected_row_count,
            steps: vec![
                "br sync --flush-only".to_string(),
                "Confirm `br doctor` reports `counts.db_vs_jsonl: Both have N records`."
                    .to_string(),
            ],
        },
    }
}

/// FM-WC-04: workspace config TOML is malformed beyond `toml_edit` repair.
/// Auto-fix quarantines the bad file under the run dir so the operator
/// can hand-recover; the doctor never deletes (AGENTS.md RULE 1).
#[must_use]
pub fn fix_workspace_config_malformed_toml(workspace_root: &Path) -> FixerDispatch {
    let path = workspace_root.join(".ee/config.toml");
    FixerDispatch {
        finding_code: "workspace_config_malformed_toml",
        severity: "error",
        path,
        op: Op::QuarantineByRename {
            dest_under_quarantine: PathBuf::from("config.toml"),
        },
    }
}

/// FM-WC-08: workspace config TOML is structurally valid but a doctor
/// repair needs to add or update a key in a format-preserving way. Auto-fix
/// dispatches the atomic rewrite plan; the toml_edit actor performs the
/// mutation in a follow-up wiring bead.
#[must_use]
pub fn fix_workspace_config_atomic_rewrite(workspace_root: &Path, summary: &str) -> FixerDispatch {
    FixerDispatch {
        finding_code: "workspace_config_atomic_rewrite_needed",
        severity: "warning",
        path: workspace_root.join(".ee/config.toml"),
        op: Op::AtomicRewriteToml {
            steps: vec![
                format!("doctor will rewrite config.toml: {summary}"),
                "Verify the resulting file parses under ConfigFile::parse.".to_string(),
            ],
        },
    }
}

/// FM-AC-01: Agent Mail file_reservations row is past its TTL but still
/// holds an exclusive lease. Auto-fix dispatches a quarantine of the
/// reservation marker; the operator must explicitly authorise any
/// repository state mutation that the stale lease was guarding.
#[must_use]
pub fn fix_agent_coordination_stale_lease(
    workspace_root: &Path,
    reservation_marker: &Path,
) -> FixerDispatch {
    let rel = reservation_marker
        .strip_prefix(workspace_root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| reservation_marker.to_path_buf());
    FixerDispatch {
        finding_code: "agent_coordination_stale_lease",
        severity: "warning",
        path: reservation_marker.to_path_buf(),
        op: Op::QuarantineByRename {
            dest_under_quarantine: rel,
        },
    }
}

/// FM-CI-01: CASS integration cache drift. Auto-fix is advisory because
/// CASS owns its own derived-asset rebuild path; the doctor records
/// guidance in actions.jsonl.
#[must_use]
pub fn fix_cass_integration_drift(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "cass_integration_drift",
        "warning",
        workspace_root.join(".ee/cass"),
        &[
            "Run `ee import cass --dry-run --json` to preview the affected workspace import.",
            "Run `ee import cass --json` to refresh imported CASS evidence from the source corpus.",
        ],
    )
}

/// FM-PS-01: the running binary rejected a workspace policy setting.
/// Record guidance so the operator can preserve the intended policy.
#[must_use]
pub fn fix_policy_safety_inconsistent(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "policy_safety_inconsistent",
        "error",
        workspace_root.join(".ee/config.toml"),
        &[
            "Review the policy section identified by the workspace check in .ee/config.toml.",
            &format!(
                "After correcting it, verify the configuration with ee config show --workspace {} --json.",
                shell_quote_arg(&workspace_root.to_string_lossy())
            ),
        ],
    )
}

/// FM-SF-03: a critical-section snapshot backup is owed before further
/// mutation (e.g. before a pending schema migration). Auto-fix dispatches
/// the snapshot-backup plan; the backup writer actor lands in a follow-up
/// slice.
#[must_use]
pub fn fix_snapshot_backup_owed(workspace_root: &Path, label: impl Into<String>) -> FixerDispatch {
    let label = label.into();
    let backup_command = format!(
        "ee backup create --workspace . --label {} --json",
        shell_quote_arg(&label)
    );
    FixerDispatch {
        finding_code: "snapshot_backup_owed",
        severity: "warning",
        path: workspace_root.join(".ee"),
        op: Op::SnapshotBackup {
            label: label.clone(),
            steps: vec![
                backup_command,
                "Verify the backup manifest hash matches the pre-mutation source.".to_string(),
            ],
        },
    }
}

fn shell_quote_arg(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// FM-SF-04: group/other access to a sensitive state file. The runtime caps
/// its mode at 0600 without adding permissions, and journals the exact old mode.
#[must_use]
pub fn fix_state_file_permission_drift(path: impl Into<PathBuf>) -> FixerDispatch {
    FixerDispatch {
        finding_code: "state_file_permission_drift",
        severity: "warning",
        path: path.into(),
        op: Op::TightenPermissions { mode: 0o600 },
    }
}

/// FM-SF-04: group/other access to the private state directory. Preserve
/// deliberately restrictive owner permissions while removing external access.
#[must_use]
pub fn fix_state_directory_permission_drift(workspace_root: &Path) -> FixerDispatch {
    FixerDispatch {
        finding_code: "state_directory_permission_drift",
        severity: "warning",
        path: workspace_root.join(".ee"),
        op: Op::TightenPermissions { mode: 0o700 },
    }
}

/// GH #75 (bd-reality-core-convergence-1azkt.81): quarantine sufficiently old
/// abandoned model download staging directories with a confirmed dead PID.
/// Live or unknown PIDs are preserved; the rename is reversible through undo.
#[must_use]
pub fn fix_model_staging_dirs_abandoned(workspace_root: &Path) -> FixerDispatch {
    let workspace = shell_quote_arg(&workspace_root.to_string_lossy());
    FixerDispatch {
        finding_code: "model_staging_dirs_abandoned",
        severity: "warning",
        path: super::index_download_backoff::staging_reclaim_root(),
        op: Op::ReclaimModelStagingDirs {
            steps: vec![
                format!("ee model status --workspace {workspace} --json"),
                "Quarantine abandoned directories with a confirmed dead PID; live or unknown PIDs are preserved. Use ee doctor --undo <run-id> to restore."
                    .to_owned(),
            ],
        },
    }
}

/// The closed set of fixer codes this module exposes. bd-tu4s8 delivered 12;
/// bd-pbyay split `search_index_missing` out of `search_index_stale`, because a
/// missing index was being repaired as stale; bd-xa6ud / bd-wswg0 added the
/// guidance-only `database_empty` and `database_corrupted`. A contract test
/// derives the codes from every fixer above and from the `ee doctor --fix`
/// dispatch ([`fix_dispatch_for_finding`] and [`FIX_DISPATCHED_FINDINGS`]), so
/// this list cannot drift from either (bd-ynfuu).
pub const FIXER_FINDING_CODES: &[&str] = &[
    "search_index_stale",
    "search_index_missing",
    "database_empty",
    "database_corrupted",
    "database_locked",
    "database_unavailable",
    "database_migration_drift",
    "graph_snapshot_stale",
    "wal_checkpoint_pending",
    "schema_migration_pending",
    "beads_jsonl_drift",
    "workspace_config_malformed_toml",
    "workspace_config_atomic_rewrite_needed",
    "agent_coordination_stale_lease",
    "cass_integration_drift",
    "policy_safety_inconsistent",
    "snapshot_backup_owed",
    "state_file_permission_drift",
    "state_directory_permission_drift",
    "database_missing",
    "model_staging_dirs_abandoned",
];

/// Every finding [`fix_finding_for_check`] can return: what `ee doctor --fix`
/// actually dispatches, as opposed to every fixer this module defines.
/// `ee doctor --capabilities` reports these (bd-223vl M5); a unit test proves
/// the table never returns a finding outside this list.
pub const FIX_DISPATCHED_FINDINGS: &[&str] = &[
    "database_empty",
    "database_corrupted",
    "database_locked",
    "database_unavailable",
    "database_migration_drift",
    "database_missing",
    "search_index_missing",
    "search_index_stale",
    "schema_migration_pending",
    "graph_snapshot_stale",
    "cass_integration_drift",
    // bd-223vl joined this one; it is listed because fix_finding_for_check can
    // now return it.
    "wal_checkpoint_pending",
    // bd-bigu7.
    "workspace_config_malformed_toml",
    // bd-reality-core-convergence-1azkt.81.
    "model_staging_dirs_abandoned",
    "state_file_permission_drift",
    "state_directory_permission_drift",
    "policy_safety_inconsistent",
];

/// How `ee doctor --fix` treats one failing doctor check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FixMode {
    /// `--fix` dispatches a writing fixer that repairs the finding.
    AutoRepair,
    /// `--fix` dispatches an advisory fixer: it records guidance and repairs
    /// nothing, so the finding is still reported afterwards.
    AutoGuidance,
    /// `--fix` dispatches nothing; only the check's repair hint applies.
    Manual,
}

impl FixMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoRepair => "auto_repair",
            Self::AutoGuidance => "auto_guidance",
            Self::Manual => "manual",
        }
    }
}

/// A readable store can still belong to another workspace. Block dependent
/// repairs until the database is both accessible and bound to this workspace.
/// `checks` yields each check's name and error code.
#[must_use]
pub fn store_unreadable<'a>(checks: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> bool {
    checks.into_iter().any(|(name, code)| {
        name == "database"
            && matches!(
                code,
                Some(
                    "EE-E103"
                        | "EE-E200"
                        | "EE-E201"
                        | "EE-E202"
                        | "EE-E204"
                        | "EE-E206"
                        | "EE-E207"
                        | "EE-E702"
                )
            )
    })
}

/// The finding `ee doctor --fix` dispatches for a failing doctor check.
/// `--fix` and `--fix-plan` both read this one table, so the plan cannot call
/// a step fixable that `--fix` never touches (bd-223vl M3).
///
/// An empty, unreadable or missing store (see [`store_unreadable`]) gets
/// guidance for the database, and the repairs that read it (index rebuild,
/// migration) are skipped: running them crashes or builds over lost data
/// (bd-xa6ud; bd-rnqxs for the missing store).
/// Otherwise the finding is keyed on the error code, and any other coded
/// `search_index` failure is repaired as stale. An unmeasured check without a
/// code has no repair to dispatch.
#[must_use]
pub fn fix_finding_for_check(
    error_code: Option<&str>,
    check_name: &str,
    store_unreadable: bool,
) -> Option<&'static str> {
    if check_name == "database" {
        match error_code {
            Some("EE-E206") => return Some("database_empty"),
            Some("EE-E202") => return Some("database_corrupted"),
            Some("EE-E201") => return Some("database_locked"),
            Some("EE-E207") => return Some("database_unavailable"),
            Some("EE-E702") => return Some("database_migration_drift"),
            Some("EE-E200") => return Some("database_missing"),
            _ => {}
        }
    }
    if store_unreadable
        && (matches!(check_name, "search_index" | "graph_snapshot")
            || matches!(
                error_code,
                Some("EE-E300" | "EE-E301" | "EE-E304" | "EE-E700" | "EE-E205")
            ))
    {
        return None;
    }
    match error_code {
        Some("EE-E300") => Some("search_index_missing"),
        Some("EE-E301") => Some("search_index_stale"),
        Some("EE-E304") if check_name == "graph_snapshot" => Some("graph_snapshot_stale"),
        // bd-tgz18: EE-E700 is MIGRATION_REQUIRED, and the advisory
        // `shard_fanout` check reuses it for "the catalog or workspace shard
        // is not ready" (src/core/doctor.rs:3448). Unguarded, that routed a
        // missing shard catalog to fix_schema_migration_pending, so
        // `ee doctor --fix` recorded run_migration guidance for a problem no
        // migration addresses -- a real code dispatched to the wrong fixer,
        // which is worse than no dispatch because the guidance looks
        // authoritative.
        //
        // Shard readiness has no fixer, so the honest answer is no dispatch:
        // fix_mode_for_check then reports Manual. Guarded on this one arm
        // rather than excluding the check wholesale, so that if shard_fanout
        // ever emits a code that genuinely has a fixer, this does not swallow
        // it silently. Whoever adds a shard fixer removes this guard.
        Some("EE-E700") if check_name != "shard_fanout" => Some("schema_migration_pending"),
        Some("EE-E507") => Some("cass_integration_drift"),
        // bd-223vl: EE-E205 is WAL_EXCEEDS_DATABASE, emitted by the
        // `wal_pressure` check at src/core/doctor.rs:3591, and
        // `fix_wal_checkpoint_pending` was written for exactly it -- same
        // "warning" severity, the same `--mode truncate` checkpoint the error
        // code carries as its own `default_repair`, and a `path` of
        // `.ee/ee.db-wal`, the artifact the check measures. The detector and
        // its repair were both finished and simply never joined, so
        // `ee doctor --fix` reported Manual and withheld a repair the error
        // code already names.
        //
        // The op is ADVISORY (`Op::RunWalCheckpoint` is in `is_advisory`), so
        // this dispatches AutoGuidance, not AutoRepair: nothing is mutated,
        // there is no undo to contract, and `unresolved_core_checks` keeps
        // listing the check -- now with a finding and steps instead of
        // nothing. That matches the check's own doc ("Advisory: retrieval
        // still returns correct results, it just pays for the replay").
        //
        // Guarded above on `store_unreadable` as well. `check_wal_pressure`
        // already refuses to inspect a damaged store and returns `ok` there,
        // so that arm is belt-and-braces for a divergence between its own
        // `database_unreadable` probe and the aggregate posture -- offering a
        // checkpoint for a store another check calls unreadable would be the
        // bd-tgz18 failure again: authoritative-looking guidance for a problem
        // it does not address.
        Some("EE-E205") => Some("wal_checkpoint_pending"),
        // bd-bigu7: EE-E101 is CONFIG_PARSE_ERROR, emitted by `check_workspace`
        // (src/core/doctor.rs) when `.ee/config.toml` exists and is not valid
        // TOML. `fix_workspace_config_malformed_toml` was written for exactly
        // that -- same "warning" severity, a `path` of `.ee/config.toml`, and
        // a quarantine of the unreadable file -- and the two were never
        // joined, so `--fix` reported Manual and withheld a repair while the
        // detector did not even exist. The detector landed in 628fd43eb; this
        // is the join.
        //
        // GUARDED on the check name, following bd-tgz18. EE-E101 has exactly
        // one emitter today, so an unguarded arm would behave identically --
        // but the moment another check reuses CONFIG_PARSE_ERROR for its own
        // config complaint, an unguarded arm would quarantine
        // `.ee/config.toml` for a problem in some other file. That is the
        // wrong-fixer failure this function already carries two guards
        // against. Whoever adds a second EE-E101 emitter decides explicitly
        // whether it belongs here.
        //
        // Unlike the WAL arm this is NOT advisory: `Op::QuarantineByRename` is
        // in `Op::is_writing`, so `fix_mode_for_check` reports AutoRepair and
        // `--fix` moves the file. That is deliberate and it is the only
        // repair available: a config that does not parse cannot be read at
        // all, so `ee` cannot proceed on it, and the quarantine RENAMES rather
        // than deletes -- the operator's bytes survive under the quarantine
        // directory. `--fix` is opt-in, and a detector whose repair never runs
        // is the gap this bead exists to close.
        Some("EE-E101") if check_name == "workspace" => Some("workspace_config_malformed_toml"),
        Some("EE-E102") if check_name == "workspace" => Some("policy_safety_inconsistent"),
        Some("EE-E305") if check_name == "model_staging_dirs" => {
            Some("model_staging_dirs_abandoned")
        }
        // These findings concern filesystem metadata, so an unreadable store
        // does not suppress them or turn them into a database repair. Guard
        // each path separately: the same code from another check must never
        // authorize chmod of an unrelated state artifact.
        Some("EE-E208") if check_name == "state_directory_permissions" => {
            Some("state_directory_permission_drift")
        }
        Some("EE-E208") if check_name == "state_file_permissions" => {
            Some("state_file_permission_drift")
        }
        Some(_) if check_name == "search_index" => Some("search_index_stale"),
        _ => None,
    }
}

/// The dispatch for a finding [`fix_finding_for_check`] returns; `None` for
/// any other finding.
#[must_use]
pub fn fix_dispatch_for_finding(workspace_root: &Path, finding: &str) -> Option<FixerDispatch> {
    match finding {
        "database_empty" => Some(fix_database_empty(workspace_root)),
        "database_corrupted" => Some(fix_database_corrupted(workspace_root)),
        "database_locked" => Some(fix_database_locked(workspace_root)),
        "database_unavailable" => Some(fix_database_unavailable(workspace_root)),
        "database_migration_drift" => Some(fix_database_migration_drift(workspace_root)),
        "database_missing" => Some(fix_database_missing(workspace_root)),
        "search_index_missing" => Some(fix_search_index_missing(workspace_root)),
        "search_index_stale" => Some(fix_search_index_stale(workspace_root)),
        "graph_snapshot_stale" => Some(fix_graph_snapshot_stale(workspace_root)),
        "schema_migration_pending" => {
            Some(fix_schema_migration_pending(workspace_root, "V_LATEST"))
        }
        "cass_integration_drift" => Some(fix_cass_integration_drift(workspace_root)),
        "policy_safety_inconsistent" => Some(fix_policy_safety_inconsistent(workspace_root)),
        // bd-223vl. Takes only `workspace_root`, which is why this one of the
        // nine unwired fixers fits the table as it stands. FIVE of the others
        // need check-derived arguments (a row count, a summary, a label, a
        // path) that this signature cannot carry.
        //
        // EDITING THIS BODY: never write a fixer name immediately followed by
        // an open paren inside a comment here. `dispatched_fixers` in the test
        // module scans this body for any `fix_` token directly followed by one,
        // and counts it as dispatched -- so a parenthesised mention of an
        // unwired fixer would make the guard believe it is wired. That is why
        // the two names above are written bare.
        "wal_checkpoint_pending" => Some(fix_wal_checkpoint_pending(workspace_root)),
        // bd-bigu7. Also takes only `workspace_root`, so like the WAL fixer it
        // fits this signature as it stands.
        "workspace_config_malformed_toml" => {
            Some(fix_workspace_config_malformed_toml(workspace_root))
        }
        "model_staging_dirs_abandoned" => Some(fix_model_staging_dirs_abandoned(workspace_root)),
        "state_directory_permission_drift" => {
            Some(fix_state_directory_permission_drift(workspace_root))
        }
        "state_file_permission_drift" => Some(fix_state_file_permission_drift(
            workspace_root.join(".ee").join("ee.db"),
        )),
        _ => None,
    }
}

/// What `ee doctor --fix` does for a failing check, and the finding it
/// dispatches, if any. The Op kind does not depend on the workspace path.
#[must_use]
pub fn fix_mode_for_check(
    error_code: Option<&str>,
    check_name: &str,
    store_unreadable: bool,
) -> (FixMode, Option<&'static str>) {
    let Some(finding) = fix_finding_for_check(error_code, check_name, store_unreadable) else {
        return (FixMode::Manual, None);
    };
    // Database guidance depends on the addressed store. Construct it only at
    // dispatch, never by inspecting the caller's current directory for a plan.
    if finding.starts_with("database_") {
        return (FixMode::AutoGuidance, Some(finding));
    }
    match fix_dispatch_for_finding(Path::new("."), finding) {
        Some(dispatch) if dispatch.op.is_advisory() => (FixMode::AutoGuidance, Some(finding)),
        Some(_) => (FixMode::AutoRepair, Some(finding)),
        None => (FixMode::Manual, None),
    }
}

/// A required core check that this run cannot repair. Keep this separate from
/// fixer receipts: an undispatched check has no mutation, action sequence or
/// undo operation. Only static diagnostic metadata is exposed, never the
/// check's potentially private message or source content.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnresolvedCoreCheck {
    pub name: &'static str,
    pub severity: &'static str,
    pub error_code: Option<&'static str>,
    pub repair: Option<&'static str>,
    pub fix_mode: &'static str,
    pub fix_finding: Option<&'static str>,
}

/// Report all unhealthy core checks that receive only guidance or no dispatch.
/// Use the same dispatch and tier contracts as `--fix-plan` and the top-line
/// health verdict. In particular, missing optional CASS tooling is advisory,
/// while a damaged database or unavailable required capability remains pending.
#[must_use]
pub fn unresolved_core_checks(checks: &[super::doctor::CheckResult]) -> Vec<UnresolvedCoreCheck> {
    let unreadable = store_unreadable(
        checks
            .iter()
            .map(|check| (check.name, check.error_code.map(|code| code.id))),
    );
    checks
        .iter()
        .filter(|check| !check.is_topline_healthy())
        .filter_map(|check| {
            let error_code = check.error_code.map(|code| code.id);
            let (mode, finding) = fix_mode_for_check(error_code, check.name, unreadable);
            if mode == FixMode::AutoRepair {
                return None;
            }
            Some(UnresolvedCoreCheck {
                name: check.name,
                severity: check.severity.as_str(),
                error_code,
                repair: check.repair,
                fix_mode: mode.as_str(),
                fix_finding: finding,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolved_core_checks_retain_undispatched_and_guidance_failures_only() {
        use crate::core::doctor::{CheckResult, CheckSeverity};
        use crate::models::error_codes::{CASS_DEGRADED, INDEX_NOT_FOUND, MIGRATION_REQUIRED};

        let mut uncoded = CheckResult::ok("runtime", "PRIVATE-CHECK-MESSAGE");
        uncoded.severity = CheckSeverity::Error;
        let checks = [
            CheckResult::ok("configuration", "ready"),
            CheckResult::warning("search_index", "rebuildable", INDEX_NOT_FOUND),
            CheckResult::warning("cass", "optional", CASS_DEGRADED).advisory(),
            CheckResult::error("database", "PRIVATE-MIGRATION-MESSAGE", MIGRATION_REQUIRED),
            uncoded,
        ];
        let pending = unresolved_core_checks(&checks);
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].name, "database");
        assert_eq!(pending[0].fix_mode, "auto_guidance");
        assert_eq!(pending[0].fix_finding, Some("schema_migration_pending"));
        assert_eq!(pending[1].name, "runtime");
        assert_eq!(pending[1].fix_mode, "manual");
        assert_eq!(pending[1].error_code, None);
        assert_eq!(pending[1].repair, None);
        let json = serde_json::to_string(&pending).expect("serializable pending checks");
        assert!(!json.contains("PRIVATE"));
        assert_eq!(pending, unresolved_core_checks(&checks));
    }

    #[test]
    fn unresolved_core_checks_keep_suppressed_repairs_without_dispatching_them() {
        use crate::core::doctor::CheckResult;
        use crate::models::error_codes::{DATABASE_CORRUPTED, INDEX_NOT_FOUND, MIGRATION_REQUIRED};

        let pending = unresolved_core_checks(&[
            CheckResult::error("database", "damaged store", DATABASE_CORRUPTED),
            CheckResult::warning("search_index", "no safe source", INDEX_NOT_FOUND),
            CheckResult::error("migration", "no safe source", MIGRATION_REQUIRED),
        ]);
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[0].fix_finding, Some("database_corrupted"));
        for check in &pending[1..] {
            assert_eq!(check.fix_mode, "manual");
            assert_eq!(check.fix_finding, None);
        }
    }

    #[test]
    fn unresolved_core_checks_follow_health_tiers_not_severity_alone() {
        use crate::core::doctor::CheckResult;
        use crate::models::error_codes::RUNTIME_UNAVAILABLE;

        let core = CheckResult::warning("runtime", "required", RUNTIME_UNAVAILABLE);
        assert_eq!(unresolved_core_checks(&[core]).len(), 1);
        let advisory = CheckResult::error("runtime", "optional", RUNTIME_UNAVAILABLE).advisory();
        assert!(unresolved_core_checks(&[advisory]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn search_index_repair_commands_preserve_the_selected_workspace_as_one_argument() {
        for workspace in [
            "/tmp/doctor workspace",
            "/tmp/agent's store",
            "/tmp/$(exit 99); literal",
        ] {
            for dispatch in [
                fix_search_index_missing(Path::new(workspace)),
                fix_search_index_stale(Path::new(workspace)),
            ] {
                let Op::RunIndexRebuild { steps } = dispatch.op else {
                    panic!("expected a real index rebuild");
                };
                for (step, verb) in [(&steps[0], "rebuild"), (&steps[1], "status")] {
                    // Parse the quoted command with the real shell without
                    // executing ee or any interpolated workspace content.
                    let output = std::process::Command::new("sh")
                        .args(["-c", &format!("set -- {step}; printf '%s\\0' \"$@\"")])
                        .output()
                        .expect("shell argument probe");
                    assert!(output.status.success());
                    let args: Vec<_> = output
                        .stdout
                        .split(|byte| *byte == 0)
                        .filter(|arg| !arg.is_empty())
                        .collect();
                    let expected = ["ee", "index", verb, "--workspace", workspace, "--json"];
                    assert_eq!(args, expected.map(str::as_bytes));
                }
                assert!(!steps.join(" ").contains("manifest.last_built_at"));
            }
        }
    }

    #[test]
    fn every_fix_finding_constructs_a_dispatch_with_that_code() {
        let checks = [
            (Some("EE-E300"), "search_index", false),
            (Some("EE-E301"), "search_index", false),
            (Some("EE-E304"), "graph_snapshot", false),
            (Some("EE-E700"), "database", false),
            (Some("EE-E507"), "cass", false),
            (Some("EE-E999"), "search_index", false),
            (Some("EE-E206"), "database", true),
            (Some("EE-E202"), "database", true),
            (Some("EE-E201"), "database", true),
            (Some("EE-E207"), "database", true),
            (Some("EE-E702"), "database", true),
            (Some("EE-E200"), "database", true),
            (Some("EE-E208"), "state_directory_permissions", false),
            (Some("EE-E208"), "state_file_permissions", false),
        ];
        for (code, name, unreadable) in checks {
            let finding =
                fix_finding_for_check(code, name, unreadable).expect("dispatched finding");
            let dispatch = fix_dispatch_for_finding(&root(), finding).expect("dispatch");
            assert_eq!(dispatch.finding_code, finding);
            let mode = if dispatch.op.is_advisory() {
                FixMode::AutoGuidance
            } else {
                FixMode::AutoRepair
            };
            assert_eq!(
                fix_mode_for_check(code, name, unreadable),
                (mode, Some(finding))
            );
        }
        assert_eq!(
            fix_finding_for_check(Some("EE-E102"), "shard_fanout", false),
            None
        );
        // bd-tgz18. The shard_fanout check reuses EE-E700 for an unready
        // shard catalog, which is not a pending schema migration. Observed on
        // a release binary before the fix: `ee doctor --fix` returned
        // fixerResults [{findingCode: schema_migration_pending, operation:
        // run_migration, outcome: guidance_recorded}] for an empty
        // EE_SHARDS_DIR.
        assert_eq!(
            fix_finding_for_check(Some("EE-E700"), "shard_fanout", false),
            None,
            "an unready shard catalog must not be routed to the schema-migration fixer"
        );
        // The positive control for that guard: the SAME code from any other
        // check still reaches the migration fixer, so the guard is narrow
        // rather than a blanket suppression of EE-E700.
        assert_eq!(
            fix_finding_for_check(Some("EE-E700"), "schema_migrations", false),
            Some("schema_migration_pending"),
            "EE-E700 outside shard_fanout must still dispatch the migration fixer"
        );
        assert_eq!(
            fix_mode_for_check(Some("EE-E700"), "shard_fanout", false),
            (FixMode::Manual, None),
            "with no dispatch, --fix must report the shard problem as Manual"
        );
        assert_eq!(fix_finding_for_check(None, "database", false), None);
        assert_eq!(fix_finding_for_check(None, "search_index", false), None);
        assert_eq!(
            fix_mode_for_check(None, "search_index", false),
            (FixMode::Manual, None),
            "an unmeasured index must not trigger a rebuild"
        );
        assert_eq!(
            fix_finding_for_check(Some("EE-E304"), "database", false),
            None
        );
        assert_eq!(
            fix_finding_for_check(Some("EE-E207"), "graph_snapshot", false),
            None
        );
    }

    /// Exhaustive over the error-code registry: the dispatch table can only
    /// return listed findings, and every listed finding is reachable.
    #[test]
    fn fix_dispatched_findings_is_exactly_what_the_table_returns() {
        let codes = std::iter::once(None).chain(
            crate::models::error_codes::ALL_ERROR_CODES
                .iter()
                .map(|code| Some(code.id)),
        );
        let mut reached = std::collections::BTreeSet::new();
        for code in codes {
            // bd-bigu7 added "workspace": fix_finding_for_check's EE-E101 arm
            // is GUARDED on that check name, so without it here the sweep
            // cannot reach workspace_config_malformed_toml and the
            // reached-equals-listed assertion below fails. Any future arm
            // guarded on a new check name must extend this list too -- that
            // coupling is the point of the assertion.
            for name in [
                "database",
                "search_index",
                "graph_snapshot",
                "cass",
                "runtime",
                "workspace",
                "model_staging_dirs",
                "state_directory_permissions",
                "state_file_permissions",
            ] {
                for unreadable in [false, true] {
                    if let Some(finding) = fix_finding_for_check(code, name, unreadable) {
                        assert!(
                            FIX_DISPATCHED_FINDINGS.contains(&finding),
                            "{finding} ({code:?}, {name}) is dispatched but not listed"
                        );
                        reached.insert(finding);
                    }
                }
            }
        }
        let listed = FIX_DISPATCHED_FINDINGS
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(reached, listed, "every listed finding must be reachable");
        for finding in FIX_DISPATCHED_FINDINGS {
            assert!(
                fix_dispatch_for_finding(&root(), finding).is_some(),
                "{finding}"
            );
        }
    }

    #[test]
    fn unreadable_store_skips_the_repairs_that_read_it() {
        assert!(store_unreadable([
            ("search_index", Some("EE-E300")),
            ("database", Some("EE-E202")),
        ]));
        assert!(store_unreadable([("database", Some("EE-E206"))]));
        // bd-rnqxs: a missing store is unusable too; EE-E300 beside it was
        // dispatched to an index repair that opened the missing ee.db.
        assert!(store_unreadable([
            ("database", Some("EE-E200")),
            ("search_index", Some("EE-E300")),
        ]));
        assert!(!store_unreadable([("database", Some("EE-E700"))]));
        assert!(!store_unreadable([("search_index", Some("EE-E202"))]));
        for binding_error in ["EE-E103", "EE-E204"] {
            let blocked = store_unreadable([
                ("database", Some(binding_error)),
                ("search_index", Some("EE-E300")),
            ]);
            assert!(blocked);
            assert_eq!(
                fix_mode_for_check(Some("EE-E300"), "search_index", blocked),
                (FixMode::Manual, None)
            );
            assert!(!store_unreadable([("search_index", Some(binding_error))]));
        }
        for (code, name) in [
            (Some("EE-E300"), "search_index"),
            (Some("EE-E301"), "search_index"),
            (Some("EE-E304"), "graph_snapshot"),
            (Some("EE-E999"), "search_index"),
            (Some("EE-E700"), "database"),
        ] {
            assert_eq!(
                fix_finding_for_check(code, name, true),
                None,
                "{code:?} {name}"
            );
        }
        // CASS drift does not read the store, so it is still dispatched.
        assert_eq!(
            fix_finding_for_check(Some("EE-E507"), "cass", true),
            Some("cass_integration_drift")
        );
    }

    #[test]
    fn fix_mode_separates_repairs_from_guidance_and_manual_steps() {
        assert_eq!(
            fix_mode_for_check(Some("EE-E300"), "search_index", false),
            (FixMode::AutoRepair, Some("search_index_missing"))
        );
        assert_eq!(
            fix_mode_for_check(Some("EE-E301"), "search_index", false),
            (FixMode::AutoRepair, Some("search_index_stale"))
        );
        // Op::RunMigration is advisory: --fix records `ee migrate run` as
        // guidance and migrates nothing, so a pending migration is NOT fixable.
        assert_eq!(
            fix_mode_for_check(Some("EE-E700"), "database", false),
            (FixMode::AutoGuidance, Some("schema_migration_pending"))
        );
        // cass_integration_drift is an Op::Manual dispatch: guidance only.
        assert_eq!(
            fix_mode_for_check(Some("EE-E507"), "cass", false),
            (FixMode::AutoGuidance, Some("cass_integration_drift"))
        );
        // bd-xa6ud: an unopenable store gets guidance, never a repair, and
        // the index it would feed is left alone.
        assert_eq!(
            fix_mode_for_check(Some("EE-E202"), "database", true),
            (FixMode::AutoGuidance, Some("database_corrupted"))
        );
        assert_eq!(
            fix_mode_for_check(Some("EE-E300"), "search_index", true),
            (FixMode::Manual, None)
        );
        // bd-rnqxs: a missing store is guidance-only, like an empty one.
        assert_eq!(
            fix_mode_for_check(Some("EE-E200"), "database", true),
            (FixMode::AutoGuidance, Some("database_missing"))
        );
        assert_eq!(
            fix_mode_for_check(Some("EE-E102"), "shard_fanout", false),
            (FixMode::Manual, None)
        );
    }

    /// bd-223vl: the `wal_pressure` check and `fix_wal_checkpoint_pending` were
    /// both finished and never joined, so `ee doctor --fix` reported Manual for
    /// a WAL-bloated store and withheld a repair that
    /// `WAL_EXCEEDS_DATABASE.default_repair` already names.
    ///
    /// This test IS the regression guard for that wiring: before the two match
    /// arms it covers, the first assertion returned `(Manual, None)`.
    #[test]
    fn wal_pressure_dispatches_the_checkpoint_fixer_written_for_it() {
        use crate::models::error_codes::WAL_EXCEEDS_DATABASE;

        // POSITIVE. AutoGuidance and not AutoRepair, because RunWalCheckpoint
        // is advisory -- nothing is mutated and there is no undo to contract.
        assert_eq!(
            fix_mode_for_check(Some("EE-E205"), "wal_pressure", false),
            (FixMode::AutoGuidance, Some("wal_checkpoint_pending"))
        );

        // CONTROL sharing the mechanism: an unreadable store must get NO
        // checkpoint guidance. `check_wal_pressure` already returns `ok` in
        // that case, so this pins the belt-and-braces guard against a
        // divergence between its own probe and the aggregate posture. Offering
        // a checkpoint for a store another check calls unreadable is the
        // bd-tgz18 failure: authoritative guidance for a problem it does not
        // address.
        assert_eq!(
            fix_mode_for_check(Some("EE-E205"), "wal_pressure", true),
            (FixMode::Manual, None)
        );

        // ANTI-WEAKENING: the dispatch must stay advisory. If it ever becomes a
        // real mutation, AutoRepair here would ship a fixer with no undo, so
        // this is the assertion that forces that change to be deliberate.
        let dispatch = fix_dispatch_for_finding(Path::new("/tmp/ws"), "wal_checkpoint_pending")
            .expect("wal_checkpoint_pending must dispatch");
        assert!(dispatch.op.is_advisory());
        assert_eq!(dispatch.finding_code, "wal_checkpoint_pending");
        assert_eq!(dispatch.severity, "warning");
        assert_eq!(dispatch.path, Path::new("/tmp/ws").join(".ee/ee.db-wal"));

        // The fixer's command must still agree with the code's advertised
        // repair. Compared by CONTENT, not by spelling: the two differ in
        // argument order and the fixer adds --json, so an equality assertion
        // here would red on a harmless reordering and teach the next reader to
        // delete it.
        let advertised = WAL_EXCEEDS_DATABASE
            .default_repair
            .expect("EE-E205 must advertise a repair");
        assert!(advertised.contains("wal-checkpoint"));
        assert!(advertised.contains("--mode truncate"));
        match &dispatch.op {
            Op::RunWalCheckpoint { mode, steps } => {
                assert_eq!(mode, "truncate");
                assert!(
                    steps.iter().any(|step| step.contains("wal-checkpoint")),
                    "the checkpoint command must appear in the recorded steps: {steps:?}"
                );
            }
            other => panic!("expected RunWalCheckpoint, got {other:?}"),
        }
    }

    /// A surviving index, a sidecar or an inconclusive inspection rules out
    /// recommending initialization, including in manual instructions.
    #[test]
    fn missing_database_guidance_depends_on_prior_data_evidence() {
        let steps = |dispatch: &FixerDispatch| match &dispatch.op {
            Op::Manual { steps } => steps.join("\n"),
            other => panic!("database_missing must be guidance-only, got {other:?}"),
        };

        let never_used = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(never_used.path().join(".ee")).expect("bare .ee");
        let dispatch = fix_database_missing(never_used.path());
        assert_eq!(dispatch.finding_code, "database_missing");
        assert!(dispatch.op.is_advisory());
        let text = steps(&dispatch);
        assert!(
            text.contains("Create the store: `ee init --workspace .`"),
            "{text}"
        );
        assert!(!text.contains("Do not run `ee init`"), "{text}");

        let lost = tempfile::tempdir().expect("tempdir");
        let index = crate::config::workspace::resolve_store_index_dir(lost.path(), None, None);
        std::fs::create_dir_all(&index).expect("index dir");
        std::fs::write(index.join("segment"), b"x").expect("index entry");
        let text = steps(&fix_database_missing(lost.path()));
        assert!(text.contains("Do not run `ee init`"), "{text}");
        assert!(text.contains("ee backup list --workspace ."), "{text}");
        assert!(!text.contains("ee init --workspace"), "{text}");

        for entry in [
            "ee.db-wal",
            "ee.db-shm",
            "ee.db-journal",
            "ee.db-fsqlite-ns-use",
            "index.previous.002",
            "backups",
        ] {
            let root = tempfile::tempdir().expect("tempdir");
            let store = root.path().join(".ee");
            std::fs::create_dir(&store).expect("store");
            std::fs::write(store.join(entry), b"").expect("empty file");
            let dispatch = fix_database_missing(root.path());
            assert!(dispatch.op.is_advisory());
            let text = steps(&dispatch);
            assert!(text.contains("ee backup list --workspace ."), "{entry}");
            assert!(!text.contains("ee init --workspace"), "{entry}");
            assert!(!store.join("ee.db").exists());
        }

        // Simulate a store appearing after the detector reported it missing.
        // The guidance must be based on the state at dispatch.
        let store = never_used.path().join(".ee");
        for bytes in [b"".as_slice(), b"new store"] {
            let path = store.join("ee.db");
            std::fs::write(&path, bytes).expect("appeared store");
            let text = steps(&fix_database_missing(never_used.path()));
            assert!(text.contains("occupied"), "{text}");
            assert!(!text.contains("ee init --workspace"), "{text}");
            assert_eq!(std::fs::read(&path).expect("preserved store"), bytes);
        }
    }

    fn root() -> PathBuf {
        PathBuf::from("/tmp/doctor-fixers-test")
    }

    // The registered set itself is pinned by
    // `fixer_codes_match_every_fixer_and_every_dispatch`, which derives it from
    // the source; a hard-coded count here is what let two fixers go
    // unregistered (bd-ynfuu).
    #[test]
    fn fixer_codes_are_unique() {
        let mut sorted = FIXER_FINDING_CODES.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            FIXER_FINDING_CODES.len(),
            "codes must be unique"
        );
    }

    #[test]
    fn search_index_stale_dispatches_run_index_rebuild() {
        let dispatch = fix_search_index_stale(&root());
        assert_eq!(dispatch.finding_code, "search_index_stale");
        let Op::RunIndexRebuild { steps } = &dispatch.op else {
            panic!("expected RunIndexRebuild");
        };
        assert_eq!(
            steps[0],
            "ee index rebuild --workspace '/tmp/doctor-fixers-test' --json"
        );
        assert_eq!(dispatch.op.kind_str(), "run_index_rebuild");
        assert!(!dispatch.op.is_advisory());
        assert!(dispatch.op.is_writing());
    }

    #[test]
    fn search_index_fixers_target_the_directory_the_detector_inspects() {
        // bd-pbyay: the fixer used to target `.ee/indexes`, a path nothing
        // else in the crate reads; the index lives at `.ee/index`.
        let workspace = root();
        let expected = crate::config::workspace::resolve_store_index_dir(&workspace, None, None);
        assert!(expected.ends_with(".ee/index"), "{}", expected.display());
        for dispatch in [
            fix_search_index_stale(&workspace),
            fix_search_index_missing(&workspace),
        ] {
            assert_eq!(dispatch.path, expected, "{}", dispatch.finding_code);
        }
    }

    #[test]
    fn search_index_missing_is_its_own_finding() {
        let dispatch = fix_search_index_missing(&root());
        assert_eq!(dispatch.finding_code, "search_index_missing");
        let Op::RunIndexRebuild { steps } = &dispatch.op else {
            panic!("expected RunIndexRebuild");
        };
        assert_eq!(
            steps[0],
            "ee index rebuild --workspace '/tmp/doctor-fixers-test' --json"
        );
        assert_eq!(
            steps[1],
            "ee index status --workspace '/tmp/doctor-fixers-test' --json"
        );
        assert!(!dispatch.op.is_advisory());
        assert!(dispatch.op.is_writing());
    }

    #[test]
    fn graph_snapshot_stale_dispatches_run_graph_refresh() {
        let dispatch = fix_graph_snapshot_stale(&root());
        let Op::RunGraphRefresh { steps } = &dispatch.op else {
            panic!("expected RunGraphRefresh");
        };
        assert_eq!(dispatch.path, root().join(".ee/ee.db"));
        assert_eq!(
            steps[0],
            "ee graph centrality-refresh --workspace '/tmp/doctor-fixers-test' --json"
        );
        assert_eq!(
            steps[1],
            "ee doctor --workspace '/tmp/doctor-fixers-test' --json"
        );
        assert!(!steps.join(" ").contains("high_watermark"));
        assert_eq!(dispatch.op.kind_str(), "run_graph_refresh");
        assert!(dispatch.op.is_advisory());
        assert!(!dispatch.op.is_writing());
        assert_eq!(
            fix_mode_for_check(Some("EE-E304"), "graph_snapshot", false),
            (FixMode::AutoGuidance, Some("graph_snapshot_stale")),
        );
    }

    #[test]
    fn wal_checkpoint_pending_dispatches_run_wal_checkpoint() {
        let dispatch = fix_wal_checkpoint_pending(&root());
        let Op::RunWalCheckpoint {
            ref mode,
            ref steps,
        } = dispatch.op
        else {
            panic!("expected RunWalCheckpoint");
        };
        assert_eq!(mode, "truncate");
        assert_eq!(
            steps[0],
            "ee maintenance wal-checkpoint --workspace . --mode truncate --json"
        );
        assert_eq!(dispatch.op.kind_str(), "run_wal_checkpoint");
    }

    /// bd-bigu7: the detector's error code must now reach the fixer. Before
    /// this join, `check_workspace` emitted EE-E101 and `--fix` still reported
    /// Manual, so the repair existed and could not run.
    #[test]
    fn config_parse_error_dispatches_the_malformed_toml_quarantine_bd_bigu7() {
        assert_eq!(
            fix_finding_for_check(Some("EE-E101"), "workspace", false),
            Some("workspace_config_malformed_toml")
        );
        assert_eq!(
            fix_mode_for_check(Some("EE-E101"), "workspace", false),
            (FixMode::AutoRepair, Some("workspace_config_malformed_toml")),
            "QuarantineByRename is a writing op, so this is a repair and not guidance"
        );
        let dispatch = fix_dispatch_for_finding(&root(), "workspace_config_malformed_toml")
            .expect("the finding must dispatch");
        assert!(matches!(dispatch.op, Op::QuarantineByRename { .. }));
        assert!(
            dispatch.op.is_writing(),
            "the operator's bytes move, so this must not be mis-declared advisory"
        );
    }

    #[test]
    fn config_read_unavailability_never_dispatches_quarantine() {
        let code = crate::models::error_codes::CONFIG_UNAVAILABLE.id;
        for store_unreadable in [false, true] {
            assert_eq!(
                fix_finding_for_check(Some(code), "workspace", store_unreadable),
                None,
            );
            assert_eq!(
                fix_mode_for_check(Some(code), "workspace", store_unreadable),
                (FixMode::Manual, None),
            );
        }
        assert_eq!(
            fix_mode_for_check(Some("EE-E101"), "workspace", false),
            (FixMode::AutoRepair, Some("workspace_config_malformed_toml")),
            "a confirmed TOML syntax error retains the existing opt-in quarantine",
        );
    }

    /// NEGATIVE CONTROL for the guard: EE-E101 from any OTHER check must not
    /// quarantine `.ee/config.toml`.
    ///
    /// This is the bd-tgz18 failure in miniature -- a real code dispatched to
    /// the wrong fixer, which is worse than no dispatch because the repair
    /// looks authoritative. Today EE-E101 has exactly one emitter, so an
    /// UNGUARDED arm would pass every other test in this file; only this
    /// control fails if the guard is dropped.
    #[test]
    fn config_parse_error_from_another_check_does_not_quarantine_bd_bigu7() {
        for name in [
            "database",
            "search_index",
            "cass",
            "runtime",
            "shard_fanout",
        ] {
            assert_ne!(
                fix_finding_for_check(Some("EE-E101"), name, false),
                Some("workspace_config_malformed_toml"),
                "EE-E101 on the {name} check must not reach the workspace config quarantine"
            );
        }
    }

    #[test]
    fn schema_migration_pending_dispatches_run_migration() {
        let dispatch = fix_schema_migration_pending(&root(), "V099");
        let Op::RunMigration {
            ref target_version,
            ref steps,
        } = dispatch.op
        else {
            panic!("expected RunMigration");
        };
        assert_eq!(target_version, "V099");
        assert_eq!(steps[0], "ee migrate run --workspace . --json");
        assert_eq!(dispatch.severity, "error");
    }

    #[test]
    fn beads_jsonl_drift_dispatches_rewrite_jsonl() {
        let dispatch = fix_beads_jsonl_drift(&root(), 2317);
        let Op::RewriteJsonl { row_count, .. } = dispatch.op else {
            panic!("expected RewriteJsonl");
        };
        assert_eq!(row_count, 2317);
    }

    #[test]
    fn workspace_config_malformed_toml_dispatches_quarantine() {
        let dispatch = fix_workspace_config_malformed_toml(&root());
        assert!(matches!(dispatch.op, Op::QuarantineByRename { .. }));
        assert!(dispatch.op.is_writing());
    }

    #[test]
    fn workspace_config_atomic_rewrite_dispatches_atomic_rewrite_toml() {
        let dispatch = fix_workspace_config_atomic_rewrite(&root(), "set runtime.profile = swarm");
        assert!(matches!(dispatch.op, Op::AtomicRewriteToml { .. }));
        assert_eq!(dispatch.op.kind_str(), "atomic_rewrite_toml");
    }

    #[test]
    fn agent_coordination_stale_lease_dispatches_quarantine_under_workspace() {
        let workspace = root();
        let marker = workspace.join(".agent-mail/file_reservations/abc.json");
        let dispatch = fix_agent_coordination_stale_lease(&workspace, &marker);
        let Op::QuarantineByRename {
            ref dest_under_quarantine,
        } = dispatch.op
        else {
            panic!("expected QuarantineByRename");
        };
        assert_eq!(
            dest_under_quarantine,
            &PathBuf::from(".agent-mail/file_reservations/abc.json")
        );
    }

    #[test]
    fn cass_integration_drift_is_manual() {
        let dispatch = fix_cass_integration_drift(&root());
        let Op::Manual { steps } = &dispatch.op else {
            panic!("expected Manual");
        };
        assert_eq!(
            steps,
            &[
                "Run `ee import cass --dry-run --json` to preview the affected workspace import.",
                "Run `ee import cass --json` to refresh imported CASS evidence from the source corpus.",
            ]
        );
        assert!(
            steps.iter().all(|step| !step.contains("ee cass")),
            "manual CASS repair steps must use the shipped `ee import cass` surface"
        );
        assert!(dispatch.op.is_advisory());
    }

    #[test]
    fn policy_safety_inconsistent_is_manual_error() {
        let dispatch = fix_policy_safety_inconsistent(&root());
        assert!(matches!(dispatch.op, Op::Manual { .. }));
        assert_eq!(dispatch.severity, "error");
    }

    #[test]
    fn snapshot_backup_owed_dispatches_snapshot_backup() {
        let dispatch = fix_snapshot_backup_owed(&root(), "doctor pre ' migration");
        let Op::SnapshotBackup { ref label, .. } = dispatch.op else {
            panic!("expected SnapshotBackup");
        };
        assert_eq!(label, "doctor pre ' migration");
    }

    #[test]
    fn snapshot_backup_owed_uses_workspace_json_command_and_quotes_label() {
        let dispatch = fix_snapshot_backup_owed(&root(), "doctor pre ' migration");
        let Op::SnapshotBackup { ref steps, .. } = dispatch.op else {
            panic!("expected SnapshotBackup");
        };
        assert_eq!(
            steps[0],
            "ee backup create --workspace . --label 'doctor pre '\\'' migration' --json"
        );
    }

    #[test]
    fn state_file_permission_drift_caps_permissions_at_0600() {
        let dispatch = fix_state_file_permission_drift(root().join(".ee/secrets.json"));
        let Op::TightenPermissions { mode } = dispatch.op else {
            panic!("expected TightenPermissions");
        };
        assert_eq!(mode, 0o600);
        assert!(dispatch.op.is_writing());
    }

    #[test]
    fn private_state_permission_findings_are_constrained_to_canonical_paths() {
        for (check, finding, relative_path, mode) in [
            (
                "state_directory_permissions",
                "state_directory_permission_drift",
                ".ee",
                0o700,
            ),
            (
                "state_file_permissions",
                "state_file_permission_drift",
                ".ee/ee.db",
                0o600,
            ),
        ] {
            for unreadable in [false, true] {
                assert_eq!(
                    fix_finding_for_check(Some("EE-E208"), check, unreadable),
                    Some(finding)
                );
                assert_eq!(
                    fix_mode_for_check(Some("EE-E208"), check, unreadable),
                    (FixMode::AutoRepair, Some(finding))
                );
                assert_eq!(
                    fix_finding_for_check(Some("EE-E209"), check, unreadable),
                    None
                );
            }
            let dispatch =
                fix_dispatch_for_finding(&root(), finding).expect("canonical permission dispatch");
            assert_eq!(dispatch.path, root().join(relative_path));
            assert_eq!(dispatch.op, Op::TightenPermissions { mode });
        }
        for unrelated_check in ["database", "workspace", "runtime", "arbitrary_state_file"] {
            assert_eq!(
                fix_finding_for_check(Some("EE-E208"), unrelated_check, false),
                None
            );
        }
        assert!(
            fix_dispatch_for_finding(&root(), "state_file_permission_drift/../../outside")
                .is_none()
        );
    }

    #[test]
    fn permission_repair_does_not_claim_to_repair_an_unreadable_store() {
        use crate::core::doctor::CheckResult;
        use crate::models::error_codes::{DATABASE_UNAVAILABLE, STATE_PERMISSIONS_TOO_PERMISSIVE};

        let checks = [
            CheckResult::error(
                "database",
                "store could not be inspected",
                DATABASE_UNAVAILABLE,
            ),
            CheckResult::warning(
                "state_directory_permissions",
                "exposed directory",
                STATE_PERMISSIONS_TOO_PERMISSIVE,
            ),
            CheckResult::warning(
                "state_file_permissions",
                "exposed database",
                STATE_PERMISSIONS_TOO_PERMISSIVE,
            ),
        ];
        let pending = unresolved_core_checks(&checks);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].name, "database");
        assert_eq!(pending[0].fix_finding, Some("database_unavailable"));
        assert_eq!(pending[0].fix_mode, "auto_guidance");
    }

    #[test]
    fn every_registered_code_emits_a_dispatch_for_its_finding() {
        let workspace = root();
        let dispatches: Vec<&'static str> = vec![
            fix_search_index_stale(&workspace).finding_code,
            fix_search_index_missing(&workspace).finding_code,
            fix_database_empty(&workspace).finding_code,
            fix_database_corrupted(&workspace).finding_code,
            fix_database_locked(&workspace).finding_code,
            fix_database_unavailable(&workspace).finding_code,
            fix_database_migration_drift(&workspace).finding_code,
            fix_database_missing(&workspace).finding_code,
            fix_graph_snapshot_stale(&workspace).finding_code,
            fix_wal_checkpoint_pending(&workspace).finding_code,
            fix_schema_migration_pending(&workspace, "V001").finding_code,
            fix_beads_jsonl_drift(&workspace, 0).finding_code,
            fix_workspace_config_malformed_toml(&workspace).finding_code,
            fix_workspace_config_atomic_rewrite(&workspace, "noop").finding_code,
            fix_agent_coordination_stale_lease(&workspace, &workspace.join("a.json")).finding_code,
            fix_cass_integration_drift(&workspace).finding_code,
            fix_policy_safety_inconsistent(&workspace).finding_code,
            fix_snapshot_backup_owed(&workspace, "x").finding_code,
            fix_state_file_permission_drift(workspace.join("a")).finding_code,
            fix_state_directory_permission_drift(&workspace).finding_code,
            fix_model_staging_dirs_abandoned(&workspace).finding_code,
        ];
        let mut sorted = dispatches.clone();
        sorted.sort();
        let mut expected = FIXER_FINDING_CODES.to_vec();
        expected.sort();
        assert_eq!(sorted, expected);
    }

    /// Every `pub fn fix_*` in the non-test part of a fixer module's source,
    /// mapped to the finding code it emits: the `finding_code: "..."` field,
    /// or the first argument of `FixerDispatch::manual(`. A `fix_*` function
    /// that builds no dispatch itself (the dispatch-table helpers) maps to
    /// `None`. A line belongs to the most recent function definition only.
    fn fixer_codes_in_source(source: &str) -> std::collections::BTreeMap<String, Option<String>> {
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        let mut codes = std::collections::BTreeMap::new();
        let mut current: Option<String> = None;
        let mut awaiting_manual_code = false;
        for line in production.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("pub fn fix_") {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                let name = format!("fix_{name}");
                codes.insert(name.clone(), None);
                current = Some(name);
                awaiting_manual_code = false;
                continue;
            }
            if trimmed.starts_with("fn ")
                || (trimmed.starts_with("pub") && trimmed.contains(" fn "))
            {
                current = None;
                continue;
            }
            let Some(name) = current.clone() else {
                continue;
            };
            if codes.get(&name).is_some_and(Option::is_some) {
                continue;
            }
            let literal = |text: &str| text.split('"').nth(1).map(str::to_owned);
            if let Some(rest) = trimmed.strip_prefix("finding_code: ") {
                if let Some(code) = literal(rest) {
                    codes.insert(name, Some(code));
                }
            } else if trimmed.starts_with("FixerDispatch::manual(") {
                awaiting_manual_code = true;
            } else if awaiting_manual_code && trimmed.starts_with('"') {
                if let Some(code) = literal(trimmed) {
                    codes.insert(name, Some(code));
                }
                awaiting_manual_code = false;
            }
        }
        codes
    }

    /// Every `fix_*` function called in the body of the top-level function
    /// whose definition line starts with `header` (up to its closing `}` in
    /// column 0).
    fn dispatched_fixers(source: &str, header: &str) -> std::collections::BTreeSet<String> {
        let Some(start) = source.find(&format!("\n{header}")) else {
            return std::collections::BTreeSet::new();
        };
        let body = &source[start + 1 + header.len()..];
        let body = body.find("\n}").map_or(body, |end| &body[..end]);
        let mut called = std::collections::BTreeSet::new();
        let mut rest = body;
        while let Some(at) = rest.find("fix_") {
            let preceded_by_ident = rest[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            let tail = &rest[at..];
            let name: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !preceded_by_ident && tail[name.len()..].starts_with('(') {
                called.insert(name.clone());
            }
            rest = &tail[name.len().max(1)..];
        }
        called
    }

    #[test]
    fn fixer_source_scanners_see_planted_fixers_and_dispatches() {
        let module = r#"
pub fn fix_planted_field(root: &Path) -> FixerDispatch {
    FixerDispatch {
        finding_code: "planted_field",
    }
}
pub fn fix_planted_manual(root: &Path) -> FixerDispatch {
    FixerDispatch::manual(
        "planted_manual",
        "error",
    )
}
pub fn fix_planted_table(root: &Path, finding: &str) -> Option<FixerDispatch> {
    match finding {
        "planted_field" => Some(fix_planted_field(root)),
        _ => None,
    }
}
pub fn not_a_fixer() -> FixerDispatch {
    FixerDispatch {
        finding_code: "stray",
    }
}
#[cfg(test)]
pub fn fix_test_only() -> FixerDispatch { finding_code: "test_only" }
"#;
        let codes = fixer_codes_in_source(module);
        let code = |name: &str| codes.get(name).cloned();
        assert_eq!(
            code("fix_planted_field"),
            Some(Some("planted_field".to_owned()))
        );
        assert_eq!(
            code("fix_planted_manual"),
            Some(Some("planted_manual".to_owned()))
        );
        // A table helper is a fix_* function with no code of its own, and the
        // next function's code is not attributed to it.
        assert_eq!(code("fix_planted_table"), Some(None), "{codes:?}");
        assert!(!codes.contains_key("not_a_fixer"), "{codes:?}");
        assert!(!codes.contains_key("fix_test_only"), "{codes:?}");
        let table = dispatched_fixers(module, "pub fn fix_planted_table(");
        assert_eq!(
            table.into_iter().collect::<Vec<_>>(),
            vec!["fix_planted_field".to_owned()]
        );
        let cli = "\nfn other() { fix_elsewhere(x) }\nfn doctor_fix_json(w: &Path) {\n    Some(fix_planted_field(w));\n    prefix_fix_not_a_call(w);\n}\nfn after() { fix_after(x) }\n";
        let called = dispatched_fixers(cli, "fn doctor_fix_json(");
        assert_eq!(
            called.into_iter().collect::<Vec<_>>(),
            vec!["fix_planted_field".to_owned()]
        );
        assert!(dispatched_fixers(cli, "fn absent(").is_empty());
    }

    #[test]
    fn fixer_codes_match_every_fixer_and_every_dispatch() {
        let module = include_str!("doctor_fixers.rs");
        let fixers = fixer_codes_in_source(module);
        let derived: std::collections::BTreeSet<&str> =
            fixers.values().flatten().map(String::as_str).collect();
        let registered: std::collections::BTreeSet<&str> =
            FIXER_FINDING_CODES.iter().copied().collect();
        assert_eq!(
            derived, registered,
            "FIXER_FINDING_CODES must equal the codes the fix_* functions emit"
        );
        let dispatched_unregistered: Vec<&str> = FIX_DISPATCHED_FINDINGS
            .iter()
            .copied()
            .filter(|finding| !registered.contains(finding))
            .collect();
        assert!(
            dispatched_unregistered.is_empty(),
            "findings --fix dispatches that are not in FIXER_FINDING_CODES: {dispatched_unregistered:?}"
        );

        // The --fix dispatch table (bd-223vl M3): every fixer it calls emits a
        // registered code.
        let table = dispatched_fixers(module, "pub fn fix_dispatch_for_finding(");
        assert!(
            !table.is_empty(),
            "fix_dispatch_for_finding must be found and dispatch at least one fixer"
        );
        let table_violations: Vec<(&String, Option<&Option<String>>)> = table
            .iter()
            .map(|name| (name, fixers.get(name)))
            .filter(
                |(_, code)| !matches!(code, Some(Some(code)) if registered.contains(code.as_str())),
            )
            .collect();
        assert!(
            table_violations.is_empty(),
            "fix_dispatch_for_finding calls fixers with no registered code: {table_violations:?}"
        );

        // `ee doctor --fix` routes through that table, whichever CLI function
        // holds the call. A fixer called directly cannot dispatch an
        // unregistered code: the first assertion registers every fixer's code.
        assert!(
            include_str!("../cli/mod.rs").contains("fix_dispatch_for_finding("),
            "src/cli/mod.rs must dispatch --fix through fix_dispatch_for_finding"
        );
    }

    #[test]
    fn model_staging_dirs_abandoned_dispatches_only_for_model_staging_dirs_check() {
        assert_eq!(
            fix_finding_for_check(Some("EE-E305"), "model_staging_dirs", false),
            Some("model_staging_dirs_abandoned")
        );
        assert_eq!(
            fix_finding_for_check(Some("EE-E305"), "workspace", false),
            None
        );
        let dispatch = fix_dispatch_for_finding(&root(), "model_staging_dirs_abandoned")
            .expect("model_staging_dirs_abandoned dispatch");
        assert_eq!(dispatch.finding_code, "model_staging_dirs_abandoned");
        assert!(matches!(dispatch.op, Op::ReclaimModelStagingDirs { .. }));
        assert!(dispatch.op.is_writing());
        assert!(!dispatch.op.is_advisory());
    }
}
