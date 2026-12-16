//! Doctor command handler (EE-025, EE-241).
//!
//! Performs health checks on workspace subsystems and returns a structured
//! report with issues and repair suggestions.
//!
//! The `--fix-plan` flag (EE-241) outputs a structured repair plan that
//! agents can execute step-by-step.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::Serialize;
#[cfg(unix)]
use std::os::unix::{fs::FileTypeExt, net::UnixStream};

use crate::config::{EmbeddingTrapEnvVar, EnvVar, read_env_var, read_env_var_os, workspace_config};
use crate::core::agent_detect::{AgentInventoryReport, AgentInventoryStatus};
use crate::db::{
    CreateMemoryInput, DbConnection, ForeignKeyCheckResult, IntegrityCheckResult,
    ProvenanceSampleVerificationReport, ReferenceIntegrityReport, SqliteMasterRowOrderCheckResult,
    shard::{
        ShardFanoutPosture, ShardFanoutResolverInput, resolve_shard_fanout_status,
        shard_fanout_enabled_from_env_value,
    },
};
use crate::graph::numa_pin::{
    NUMA_PIN_DISABLE_ENV, NUMA_PIN_LINUX_NOT_IMPLEMENTED_CODE, NUMA_PIN_NODE_ENV,
    NUMA_PIN_POPULATE_ENV, NumaPinConfig, NumaPinPlatform, NumaPinResult, pin_snapshot_blob,
};
use crate::mesh::hello_responder::HelloResponderStatusReport;
use crate::mesh::repair_action_graph::{
    ActionKind, ExecutionContext, ExpectedOutcome, Priority, REPAIR_ACTION_GRAPH_SCHEMA_V1,
    RepairAction, RepairActionGraph, build_repair_action_graph,
};
use crate::models::error_codes::{self, ErrorCode};
use crate::models::{
    DomainError, EMBEDDING_POSTURE_MODE_NEURAL_LOCAL_PENDING, SingleFlightPostureReport, TrustClass,
};
use crate::search::lexical_ram_tier::{
    LEXICAL_RAM_TIER_HUGEPAGES_ENV, LEXICAL_RAM_TIER_PIN_RAM_ENV, LexicalRamTierConfig,
    LexicalRamTierResult, pin_lexical_index_files,
};

use super::budget_delta_recommender::{
    HostCalibrationPostureReport, gather_host_calibration_posture,
};
use super::build_cli_runtime;
use super::curate::stable_workspace_id;
use super::index::{
    DEFAULT_INDEX_SUBDIR, IndexHealth, IndexStatusError, IndexStatusOptions, IndexStatusReport,
    SemanticReadiness, get_index_status_with_connection,
};
use super::qos::{QosLaneSummary, summarize_qos_lane_registry};
use super::search::{RegisteredRerankerResolution, resolve_registered_reranker};
use super::singleflight::singleflight_posture_report;
use super::status::{
    DegradationReport, FlightRecorderStatusReport, default_workspace_path,
    gather_flight_recorder_status, gather_rch_verify_ledger_status, gather_rch_worker_pressure,
    probe_cass_capability,
};
use super::swarm_brief::RchWorkerPressureReport;
use super::tailscale_probe::{
    SystemTailscaleCliProbeRunner, SystemTailscaleSocketProbeRunner, TailscaleCliProbeConfig,
    TailscaleLocalReport, TailscalePlatform, TailscaleSocketProbeConfig,
    probe_tailscale_local_with_runners, tailscale_probe_timeout_ms_from_env_value,
};
use super::verify::{VerificationPostureReport, gather_verification_posture};
use super::verify_ledger::RchVerifyLedgerStatusReport;

pub const DEPENDENCY_DIAGNOSTICS_SCHEMA_V1: &str = "ee.diag.dependencies.v1";
pub const FRANKEN_HEALTH_SCHEMA_V1: &str = "ee.doctor.franken_health.v1";
pub const INTEGRITY_DIAGNOSTICS_SCHEMA_V1: &str = "ee.diag.integrity.v1";
pub const DEPENDENCY_MATRIX_REVISION: u32 = 4;
pub const DEPENDENCY_MATRIX_SOURCE_BEAD: &str = "eidetic_engine_cli-ilcq";
pub const DEPENDENCY_MATRIX_SOURCE_PLAN_ITEM: &str = "EE-307";
pub const DEPENDENCY_MATRIX_DEFAULT_FEATURE_PROFILE: &str = "default";
pub const INTEGRITY_CANARY_MEMORY_ID: &str = "mem_integritycanary00000000000";
const INTEGRITY_CANARY_CONTENT: &str = "EE integrity canary memory. Safe to ignore; verifies memory table write/read/provenance chain.";
pub const DOCTOR_MESH_AUTO_ENROLLMENT_SCHEMA_V1: &str = "ee.doctor.mesh_auto_enrollment.v1";
const CASS_LIMITED_ADVISORY_CODE: &str = "cass_limited";
const RCH_WORKER_PRESSURE_ADVISORY_CODE: &str = "rch_worker_pressure_advisory";

pub const FORBIDDEN_CRATES: &[&str] = &[
    "tokio",
    "tokio-util",
    "async-std",
    "smol",
    "rusqlite",
    "sqlx",
    "diesel",
    "sea-orm",
    "petgraph",
    "hyper",
    "axum",
    "tower",
    "reqwest",
];

/// Severity of a doctor check issue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckSeverity {
    Ok,
    Warning,
    Error,
}

impl CheckSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    #[must_use]
    pub const fn is_healthy(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Whether a doctor check participates in the top-line memory health verdict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckTier {
    Core,
    Advisory,
}

impl CheckTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Advisory => "advisory",
        }
    }
}

/// Three-state aggregate posture for `ee doctor` / `ee status`.
///
/// Bead bd-17c65.5.1 (E1). Replaces the boolean `healthy` field that
/// conflated "everything is perfect" with "the operation succeeded but a
/// fallback was taken". `healthy: bool` is kept alongside `posture` for
/// the v0.1 → v0.2 transition window (consumers reading `healthy` can
/// continue; new consumers should read
/// `posture` instead. Bead bd-17c65.5.1 (E1).
///
/// Aggregation rule (`Posture::from_checks`):
/// - any core check `severity == Error` (critical) → [`Posture::Blocked`]
/// - any core check `severity == Warning` (and not marked transient) →
///   [`Posture::DegradedRecoverable`]
/// - else → [`Posture::Ok`]
///
/// Advisory checks remain visible in `checks[]` but do not drive the top-line
/// memory-recall verdict. They cover operator ergonomics and optional
/// subsystem posture such as PATH shadowing.
///
/// Transient warnings (e.g. an index that is 100ms behind writes and
/// resolves itself on the next sync) are marked at the check site;
/// they DO NOT downgrade the aggregate posture below `ok`. The check
/// remains visible in `checks[]` for diagnostic readers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Posture {
    /// Every check is `ok` (or `info` with `transient: true`).
    Ok,
    /// At least one non-transient warning; no critical errors. The
    /// operation completed and produced honest results, but a fallback
    /// or repair signal is active.
    DegradedRecoverable,
    /// At least one critical error. The operation could not complete.
    Blocked,
}

impl Posture {
    /// Stable lowercase wire form. Do not rename without contract bump.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::DegradedRecoverable => "degraded_recoverable",
            Self::Blocked => "blocked",
        }
    }

    /// Aggregate checks into a single posture.
    ///
    /// `transient_predicate` returns `true` for checks that are
    /// transient and should not downgrade the aggregate (e.g. stale
    /// indexes that auto-resolve on next sync).
    /// When `None`, every warning counts.
    #[must_use]
    pub fn from_checks(
        checks: &[CheckResult],
        transient_predicate: Option<&dyn Fn(&CheckResult) -> bool>,
    ) -> Self {
        let mut any_warning = false;
        for check in checks {
            if check.tier == CheckTier::Advisory {
                continue;
            }
            match check.severity {
                CheckSeverity::Error => return Self::Blocked,
                CheckSeverity::Warning => {
                    let is_transient = transient_predicate.is_some_and(|pred| pred(check));
                    if !is_transient {
                        any_warning = true;
                    }
                }
                CheckSeverity::Ok => {}
            }
        }
        if any_warning {
            Self::DegradedRecoverable
        } else {
            Self::Ok
        }
    }
}

/// Result of a single health check.
#[derive(Clone, Debug)]
pub struct CheckResult {
    pub name: &'static str,
    pub severity: CheckSeverity,
    pub message: String,
    pub error_code: Option<ErrorCode>,
    pub repair: Option<&'static str>,
    pub tier: CheckTier,
    pub fix_evidence: Option<super::doctor_fixers::FixEvidence>,
}

impl CheckResult {
    fn matches_selector(&self, selector: &str) -> bool {
        self.name == selector || self.error_code.is_some_and(|code| code.id == selector)
    }

    #[must_use]
    pub fn ok(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            severity: CheckSeverity::Ok,
            message: message.into(),
            error_code: None,
            repair: None,
            tier: CheckTier::Core,
            fix_evidence: None,
        }
    }

    #[must_use]
    pub fn warning(name: &'static str, message: impl Into<String>, error_code: ErrorCode) -> Self {
        Self {
            name,
            severity: CheckSeverity::Warning,
            message: message.into(),
            error_code: Some(error_code),
            repair: error_code.default_repair,
            tier: CheckTier::Core,
            fix_evidence: None,
        }
    }

    #[must_use]
    pub fn error(name: &'static str, message: impl Into<String>, error_code: ErrorCode) -> Self {
        Self {
            name,
            severity: CheckSeverity::Error,
            message: message.into(),
            error_code: Some(error_code),
            repair: error_code.default_repair,
            tier: CheckTier::Core,
            fix_evidence: None,
        }
    }

    #[must_use]
    pub fn advisory(mut self) -> Self {
        self.tier = CheckTier::Advisory;
        self
    }

    #[must_use]
    pub fn with_fix_evidence(mut self, evidence: super::doctor_fixers::FixEvidence) -> Self {
        self.fix_evidence = Some(evidence);
        self
    }

    #[must_use]
    pub fn is_topline_healthy(&self) -> bool {
        self.tier == CheckTier::Advisory || self.severity.is_healthy()
    }

    #[must_use]
    pub fn is_permanent_capability_gap(&self) -> bool {
        self.name == "reranker_posture" && self.message.starts_with("Permanent capability gap:")
    }
}

/// Full doctor report.
#[derive(Clone, Debug)]
pub struct DoctorReport {
    pub version: &'static str,
    /// Legacy boolean (`true` when every check is `ok`). Kept for the
    /// v0.1 → v0.2 transition window. New consumers should read
    /// `posture` instead. Bead bd-17c65.5.1 (E1).
    pub overall_healthy: bool,
    /// Three-state aggregate posture (E1). Authoritative going forward.
    pub posture: Posture,
    /// Redaction-safe duplicate-work coalescing posture for agent operators.
    pub singleflight_posture: SingleFlightPostureReport,
    /// Redaction-safe foreground/background QoS lane posture for agent operators.
    pub qos_posture: QosLaneSummary,
    /// Redaction-safe remote compilation worker pressure posture.
    pub rch_worker_pressure: RchWorkerPressureReport,
    /// Redaction-safe verification evidence reuse posture.
    pub verification_posture: VerificationPostureReport,
    /// Redaction-safe durable RCH verifier blocker posture.
    pub verification_ledger: RchVerifyLedgerStatusReport,
    /// Redaction-safe host calibration posture and budget-delta guidance.
    pub host_calibration: Option<HostCalibrationPostureReport>,
    /// Redaction-safe command flight-recorder posture.
    pub flight_recorder: FlightRecorderStatusReport,
    /// Measured semantic capability of a usable index, independently of
    /// storage health. `None` means no usable index posture was measured.
    pub semantic_readiness: Option<SemanticReadiness>,
    pub checks: Vec<CheckResult>,
}

impl DoctorReport {
    /// Workspace-wide retrieval diagnostics are independent of check filtering
    /// and output verbosity. Unknown or pending readiness emits no failure.
    #[must_use]
    pub fn retrieval_degradations(&self) -> Vec<DegradationReport> {
        self.semantic_readiness
            .and_then(SemanticReadiness::degradation)
            .into_iter()
            .map(DegradationReport::from)
            .collect()
    }

    /// Select report checks by stable name or an error code present in this
    /// report. Selection preserves report order and never changes workspace
    /// health: hiding a failing check must not turn the overall verdict green.
    pub fn select_checks(&self, selectors: &[String]) -> Result<Vec<&CheckResult>, DomainError> {
        let selectors = selectors
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let unknown = selectors
            .iter()
            .copied()
            .filter(|selector| {
                !self
                    .checks
                    .iter()
                    .any(|check| check.matches_selector(selector))
            })
            .collect::<Vec<_>>();
        if !unknown.is_empty() {
            return Err(DomainError::Usage {
                message: format!("Unknown doctor --only selector(s): {}", unknown.join(", ")),
                repair: Some(format!(
                    "Use a check name or an errorCode from ee doctor --full --json. Available checks: {}",
                    self.checks
                        .iter()
                        .map(|check| check.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            });
        }
        Ok(self
            .checks
            .iter()
            .filter(|check| {
                selectors.is_empty()
                    || selectors
                        .iter()
                        .any(|selector| check.matches_selector(selector))
            })
            .collect())
    }

    /// Run all health checks and return a report.
    #[must_use]
    pub fn gather() -> Self {
        let workspace_path = default_workspace_path();
        Self::gather_with_workspace(workspace_path.as_deref())
    }

    #[must_use]
    pub fn gather_for_workspace(workspace_path: &Path) -> Self {
        Self::gather_with_workspace(Some(workspace_path))
    }

    #[must_use]
    pub fn gather_with_workspace(workspace_path: Option<&Path>) -> Self {
        let canonical_workspace =
            workspace_path.map(crate::config::workspace::canonical_workspace_root_or_lexical);
        let workspace_path = canonical_workspace.as_deref();
        let singleflight_posture = singleflight_posture_report();
        let qos_posture = gather_qos_posture(workspace_path);
        let rch_worker_pressure = gather_rch_worker_pressure(workspace_path);
        let verification_posture = gather_verification_posture(workspace_path);
        let verification_ledger = gather_rch_verify_ledger_status(workspace_path);
        let host_calibration = gather_host_calibration_status(workspace_path);
        let flight_recorder = gather_flight_recorder_status(workspace_path);
        let (embedding_check, semantic_readiness) = check_embedding_posture(workspace_path);
        let mut database = check_database(workspace_path);
        let binding_error = database.error_code.filter(|code| {
            *code == error_codes::WORKSPACE_IDENTITY_MISMATCH
                || *code == error_codes::WORKSPACE_ROW_MISSING
        });
        // A missing index beside a different workspace's database is not an
        // invitation to build one here. Leave the single recovery action on
        // the database check and avoid inspecting another workspace's data.
        let bound_probe = |name, blocked, probe: fn(Option<&Path>) -> CheckResult| {
            if let Some(code) = blocked {
                let mut check = CheckResult::warning(
                    name,
                    "Not inspected until the workspace and database are verified. See the database check.",
                    code,
                );
                check.repair = None;
                check
            } else {
                probe(workspace_path)
            }
        };
        let search_index = bound_probe("search_index", binding_error, check_search_index);
        // A readable database can still expose an older snapshot than its
        // published index. Route the conflict through the same manual-only
        // store gate for the report, --fix-plan and --fix.
        let mut blocked = binding_error;
        if search_index.severity == CheckSeverity::Error
            && search_index.error_code == Some(error_codes::DATABASE_UNAVAILABLE)
        {
            blocked = search_index.error_code;
            if database.severity != CheckSeverity::Error {
                let mut message = search_index.message.clone();
                if !database.severity.is_healthy() {
                    message.push(' ');
                    message.push_str(&database.message);
                }
                database =
                    CheckResult::error("database", message, error_codes::DATABASE_UNAVAILABLE);
                database.repair = Some(super::index::REVIEW_SOURCE_BACKUPS);
            }
        }
        // CORE vs ADVISORY tiering (ADR 0081, bd-1et0v.12). CORE checks
        // (runtime / workspace / database / search index) answer the single
        // question "can ee store and retrieve memory right now?" and drive the
        // top-line posture + overall_healthy. ADVISORY checks (`.advisory()`)
        // report optional-subsystem and operator-ergonomics posture; they stay
        // visible in `checks[]` but NEVER flip the top-line unless they actually
        // break the memory loop. This call site is the single source of truth
        // for the CORE/ADVISORY split — keep it in sync with ADR 0081 and the
        // status-surface CORE subsystem set (src/core/status.rs). Check ORDER is
        // preserved (goldens assert it); the tier is what changed, not position.
        //
        // CORE:     check_runtime, check_workspace, check_database, check_search_index
        // ADVISORY: check_ee_install_path (advisory via its own builder, bd-1et0v.18),
        //           check_shard_fanout, check_flight_recorder, check_lexical_ram_tier,
        //           check_graph_snapshot, check_graph_numa_pin, check_daemon_socket_reachable,
        //           check_rch_worker_pressure, check_rch_verify_ledger, check_cass,
        //           check_wal_pressure, check_model_staging_dirs
        let fanout = if shard_fanout_enabled_from_env_value(
            read_env_var(EnvVar::ShardFanoutEnabled).as_deref(),
        ) {
            bound_probe("shard_fanout", blocked, check_shard_fanout)
        } else {
            CheckResult::ok(
                "shard_fanout",
                "Shard fan-out is disabled; legacy workspace database routing remains authoritative.",
            )
        };
        let mut checks = vec![
            check_runtime(),
            check_ee_install_path(),
            embedding_check,
            check_remote_embedding_endpoint(),
            check_reranker_posture(workspace_path),
            check_workspace(workspace_path),
            database,
            fanout.advisory(),
            check_flight_recorder(&flight_recorder).advisory(),
            search_index,
            check_lexical_ram_tier(workspace_path).advisory(),
            bound_probe("graph_snapshot", blocked, check_graph_snapshot).advisory(),
            check_graph_numa_pin(workspace_path).advisory(),
            check_daemon_socket_reachable(workspace_path).advisory(),
            check_rch_worker_pressure(&rch_worker_pressure).advisory(),
            check_rch_verify_ledger(&verification_ledger).advisory(),
            check_cass(workspace_path).advisory(),
            bound_probe("wal_pressure", blocked, check_wal_pressure).advisory(),
            check_model_staging_dirs().advisory(),
            check_state_directory_permissions(workspace_path),
            check_state_file_permissions(workspace_path),
        ];
        if let Some(beads_check) = evidence::maybe_check_beads_tracker(workspace_path) {
            checks.push(beads_check);
        }
        if let Some(coordination_check) = evidence::maybe_check_agent_coordination(workspace_path) {
            checks.push(coordination_check);
        }
        if blocked.is_none()
            && let Some(db_check) = checks
                .iter()
                .find(|check| check.name == "database")
                .cloned()
            && let Some(backup_check) =
                evidence::maybe_check_snapshot_backup_owed(workspace_path, &db_check)
        {
            checks.push(backup_check);
        }

        let overall_healthy = checks.iter().all(CheckResult::is_topline_healthy);
        // E1: aggregate into three-state posture. For now no transient
        // predicate (the existing severity calibration already moves
        // truly transient signals to `Ok`); future bead E2 / E3 can
        // refine which check codes are transient (e.g. search_index
        // stale that auto-resolves on next sync).
        let posture = Posture::from_checks(&checks, None);

        Self {
            version: env!("CARGO_PKG_VERSION"),
            overall_healthy,
            posture,
            singleflight_posture,
            qos_posture,
            rch_worker_pressure,
            verification_posture,
            verification_ledger,
            host_calibration,
            flight_recorder,
            semantic_readiness,
            checks,
        }
    }

    /// Convert the doctor report into a structured fix plan.
    #[must_use]
    pub fn to_fix_plan(&self) -> FixPlan {
        self.to_fix_plan_with_agent_inventory(&AgentInventoryReport::not_inspected())
    }

    /// Convert the doctor report into a structured fix plan with optional
    /// agent-root guidance for CASS import dry runs.
    #[must_use]
    pub fn to_fix_plan_with_agent_inventory(
        &self,
        agent_inventory: &AgentInventoryReport,
    ) -> FixPlan {
        self.to_fix_plan_for_workspace(None, agent_inventory)
    }

    /// Convert the doctor report into a structured fix plan bound to the
    /// inspected workspace so evidence-gated findings expose their exact
    /// planned operation, effective target path, and typed diagnostic evidence.
    #[must_use]
    pub fn to_fix_plan_for_workspace(
        &self,
        workspace_root: Option<&Path>,
        agent_inventory: &AgentInventoryReport,
    ) -> FixPlan {
        let canonical_workspace =
            workspace_root.map(crate::config::workspace::canonical_workspace_root_or_lexical);
        let workspace_root = canonical_workspace.as_deref();
        let store_unreadable = super::doctor_fixers::store_unreadable(
            self.checks
                .iter()
                .map(|check| (check.name, check.error_code.map(|code| code.id))),
        );
        let steps: Vec<FixStep> = self
            .checks
            .iter()
            .filter(|c| !c.severity.is_healthy() && c.repair.is_some())
            .enumerate()
            .map(|(idx, check)| {
                let (fix_mode, fix_finding) = if workspace_root.is_some() {
                    super::doctor_fixers::fix_mode_for_check_result(
                        workspace_root,
                        check,
                        store_unreadable,
                    )
                } else {
                    super::doctor_fixers::fix_mode_for_check(
                        check.error_code.map(|code| code.id),
                        check.name,
                        store_unreadable,
                    )
                };
                let dispatch = workspace_root.zip(fix_finding).and_then(|(ws, finding)| {
                    super::doctor_fixers::fix_dispatch_for_finding(
                        ws,
                        finding,
                        check.fix_evidence.as_ref(),
                    )
                });
                FixStep {
                    order: idx + 1,
                    subsystem: check.name,
                    severity: check.severity,
                    issue: check.message.clone(),
                    error_code: check.error_code,
                    command: check.repair.unwrap_or_default(),
                    fix_mode,
                    fix_finding,
                    planned_operation: dispatch.as_ref().map(|item| item.op.kind_str()),
                    target_path: dispatch.as_ref().map(|item| item.path.clone()),
                    fix_evidence: check.fix_evidence.clone(),
                }
            })
            .collect();

        let total_issues = self
            .checks
            .iter()
            .filter(|c| !c.severity.is_healthy())
            .count();
        // Fixable means `ee doctor --fix` repairs it, not that the check has
        // repair text: a step with only a hint is manual (bd-223vl M3).
        let fixable_issues = steps
            .iter()
            .filter(|step| step.fix_mode == super::doctor_fixers::FixMode::AutoRepair)
            .count();

        FixPlan {
            version: self.version,
            total_issues,
            fixable_issues,
            steps,
            cass_import_guidance: CassImportGuidance::from_agent_inventory(agent_inventory),
        }
    }
}

fn gather_host_calibration_status(
    workspace_path: Option<&Path>,
) -> Option<HostCalibrationPostureReport> {
    let workspace = workspace_path?;
    let runtime = super::profile::runtime_profile_for_workspace(workspace);
    Some(gather_host_calibration_posture(
        workspace,
        runtime.active_profile,
    ))
}

/// Doctor-local status vocabulary for SRR6.46 auto-enrollment readiness checks.
///
/// This is intentionally separate from the legacy top-level [`CheckSeverity`]:
/// the SRR6.46 doctor block needs an explicit `skipped` state when mesh is
/// disabled and a `fail` state for per-check readiness, while the existing
/// doctor aggregate keeps the historical `ok | warning | error` wire values.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorMeshAutoEnrollmentCheckStatus {
    Ok,
    Warning,
    Fail,
    Skipped,
}

impl DoctorMeshAutoEnrollmentCheckStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
        }
    }

    #[must_use]
    pub const fn needs_attention(self) -> bool {
        matches!(self, Self::Warning | Self::Fail)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshAutoEnrollmentEvidence {
    pub key: String,
    pub value: String,
}

impl DoctorMeshAutoEnrollmentEvidence {
    #[must_use]
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshAutoEnrollmentCheck {
    pub name: &'static str,
    pub status: DoctorMeshAutoEnrollmentCheckStatus,
    pub message: String,
    pub evidence: Vec<DoctorMeshAutoEnrollmentEvidence>,
    pub fix_action_id: Option<String>,
}

impl DoctorMeshAutoEnrollmentCheck {
    #[must_use]
    pub fn new(
        name: &'static str,
        status: DoctorMeshAutoEnrollmentCheckStatus,
        message: impl Into<String>,
        evidence: Vec<DoctorMeshAutoEnrollmentEvidence>,
        fix_action_id: Option<&str>,
    ) -> Self {
        Self {
            name,
            status,
            message: message.into(),
            evidence,
            fix_action_id: fix_action_id.map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshAutoEnrollmentSummary {
    pub ok: u32,
    pub warning: u32,
    pub fail: u32,
    pub skipped: u32,
    pub total: u32,
}

impl DoctorMeshAutoEnrollmentSummary {
    #[must_use]
    pub fn from_checks(checks: &[DoctorMeshAutoEnrollmentCheck]) -> Self {
        let mut summary = Self::default();
        for check in checks {
            match check.status {
                DoctorMeshAutoEnrollmentCheckStatus::Ok => summary.ok += 1,
                DoctorMeshAutoEnrollmentCheckStatus::Warning => summary.warning += 1,
                DoctorMeshAutoEnrollmentCheckStatus::Fail => summary.fail += 1,
                DoctorMeshAutoEnrollmentCheckStatus::Skipped => summary.skipped += 1,
            }
        }
        summary.total = checks.len() as u32;
        summary
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshAutoEnrollmentDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshTailscaleReadiness {
    pub schema: &'static str,
    pub installed: Option<bool>,
    pub daemon_running: Option<bool>,
    pub authenticated: Option<bool>,
    pub binary_authentic: Option<bool>,
    pub shields_up: Option<bool>,
    pub peer_count: u32,
    pub probe_method: &'static str,
    pub platform: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshHelloResponderReadiness {
    pub schema: &'static str,
    pub running: Option<bool>,
    pub crash_loop_detected: Option<bool>,
    pub listen_address: Option<String>,
    pub crash_count_24h: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshDiscoveryCacheReadiness {
    pub schema: &'static str,
    pub status: &'static str,
    pub ttl_seconds: u64,
    pub stale_beyond_workspace: Option<bool>,
    pub hit: Option<bool>,
    pub refreshed_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshMaterializedConfigReadiness {
    pub present: bool,
    pub peer_group_count: u32,
    pub peer_count: u32,
    pub consistent: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshDriftPostureReadiness {
    pub status: &'static str,
    pub new_peer_count: u32,
    pub stale_peer_count: u32,
    pub tailnet_changed: Option<bool>,
    pub node_key_changed: Option<bool>,
    pub manual_conflict_present: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorMeshAutoEnrollmentReport {
    pub schema: &'static str,
    pub enabled: bool,
    pub posture: &'static str,
    pub workspace_path: String,
    pub tailscale: DoctorMeshTailscaleReadiness,
    pub hello_responder: DoctorMeshHelloResponderReadiness,
    pub discovery_cache: DoctorMeshDiscoveryCacheReadiness,
    pub materialized_config: DoctorMeshMaterializedConfigReadiness,
    pub drift_posture: DoctorMeshDriftPostureReadiness,
    pub checks: Vec<DoctorMeshAutoEnrollmentCheck>,
    pub categorized_summary: DoctorMeshAutoEnrollmentSummary,
    pub action_graph: RepairActionGraph,
    pub degraded: Vec<DoctorMeshAutoEnrollmentDegradation>,
}

impl DoctorMeshAutoEnrollmentReport {
    #[must_use]
    pub fn gather(workspace_path: Option<&Path>) -> Self {
        let probe = DoctorMeshAutoEnrollmentProbe::gather(workspace_path);
        Self::from_probe(&probe)
    }

    fn from_probe(probe: &DoctorMeshAutoEnrollmentProbe) -> Self {
        let checks = doctor_mesh_auto_enrollment_checks(probe);
        let categorized_summary = DoctorMeshAutoEnrollmentSummary::from_checks(&checks);
        let posture = doctor_mesh_auto_enrollment_posture(&categorized_summary);
        let action_graph = doctor_mesh_auto_enrollment_action_graph(&probe.workspace_path, &checks);
        let mut degraded = doctor_mesh_auto_enrollment_degraded(&checks);
        if let Some(cache_degraded) = &probe.discovery_cache_degraded
            && !degraded
                .iter()
                .any(|existing| existing.code == cache_degraded.code)
        {
            degraded.push(cache_degraded.clone());
        }
        if let Some(body_degraded) = &probe.cached_body_hash_degraded
            && !degraded
                .iter()
                .any(|existing| existing.code == body_degraded.code)
        {
            degraded.push(body_degraded.clone());
        }

        Self {
            schema: DOCTOR_MESH_AUTO_ENROLLMENT_SCHEMA_V1,
            enabled: probe.mesh_enabled,
            posture,
            workspace_path: probe.workspace_path.clone(),
            tailscale: DoctorMeshTailscaleReadiness {
                schema: "ee.tailscale.local.v1",
                installed: probe.tailscale.as_ref().map(|report| report.installed),
                daemon_running: probe
                    .tailscale
                    .as_ref()
                    .map(|report| report.daemon_reachable),
                authenticated: probe.tailscale.as_ref().map(|report| report.authenticated),
                binary_authentic: probe
                    .tailscale
                    .as_ref()
                    .map(|report| report.binary_authentic),
                shields_up: probe
                    .tailscale
                    .as_ref()
                    .and_then(|report| report.shields_up),
                peer_count: probe.discovered_peer_count(),
                probe_method: probe
                    .tailscale
                    .as_ref()
                    .map_or("skipped", |report| report.probe_method.as_str()),
                platform: probe
                    .tailscale
                    .as_ref()
                    .map_or("other", |report| report.platform.as_str()),
            },
            hello_responder: DoctorMeshHelloResponderReadiness {
                schema: "ee.mesh.hello_responder.status.v1",
                running: probe.hello_responder.as_ref().map(|report| report.running),
                crash_loop_detected: probe
                    .hello_responder
                    .as_ref()
                    .map(|report| report.crash_count_24h >= 3),
                listen_address: probe
                    .hello_responder
                    .as_ref()
                    .and_then(|report| report.listen_address.clone()),
                crash_count_24h: probe
                    .hello_responder
                    .as_ref()
                    .map(|report| report.crash_count_24h),
            },
            discovery_cache: DoctorMeshDiscoveryCacheReadiness {
                schema: "ee.mesh.discovery_cache.status.v1",
                status: probe.discovery_cache_status,
                ttl_seconds: crate::mesh::discovery_cache::configured_discovery_cache_ttl_seconds(),
                stale_beyond_workspace: probe.discovery_cache_stale_beyond_workspace,
                hit: probe.discovery_cache_hit,
                refreshed_at: probe.discovery_cache_refreshed_at.clone(),
            },
            materialized_config: DoctorMeshMaterializedConfigReadiness {
                present: probe.materialized_peer_group_count > 0,
                peer_group_count: probe.materialized_peer_group_count,
                peer_count: probe.materialized_peer_count,
                consistent: probe.materialized_peer_group_consistent,
            },
            drift_posture: DoctorMeshDriftPostureReadiness {
                status: if !probe.mesh_enabled {
                    "skipped"
                } else if categorized_summary.fail > 0 {
                    "blocked"
                } else if categorized_summary.warning > 0 {
                    "actionable"
                } else {
                    "stable"
                },
                new_peer_count: probe.discovered_peer_count(),
                stale_peer_count: 0,
                tailnet_changed: probe.discovery_cache_tailnet_changed,
                node_key_changed: None,
                manual_conflict_present: None,
            },
            checks,
            categorized_summary,
            action_graph,
            degraded,
        }
    }
}

#[derive(Clone, Debug)]
struct DoctorMeshAutoEnrollmentProbe {
    workspace_path: String,
    mesh_enabled: bool,
    mesh_enabled_source: &'static str,
    tailscale: Option<TailscaleLocalReport>,
    hello_responder: Option<HelloResponderStatusReport>,
    audit_chain_intact: Option<bool>,
    steward_consecutive_failures_24h: Option<u64>,
    steward_state_file_readable: Option<bool>,
    discovery_cache_status: &'static str,
    discovery_cache_stale_beyond_workspace: Option<bool>,
    discovery_cache_hit: Option<bool>,
    discovery_cache_refreshed_at: Option<String>,
    discovery_cache_tailnet_changed: Option<bool>,
    discovery_cache_degraded: Option<DoctorMeshAutoEnrollmentDegradation>,
    cached_body_hash_degraded: Option<DoctorMeshAutoEnrollmentDegradation>,
    materialized_peer_group_count: u32,
    materialized_peer_count: u32,
    materialized_peer_group_consistent: Option<bool>,
    mcp_parity_present: Option<bool>,
}

impl DoctorMeshAutoEnrollmentProbe {
    fn gather(workspace_path: Option<&Path>) -> Self {
        let (mesh_enabled, mesh_enabled_source) = doctor_mesh_enabled(workspace_path);
        let ws_path = workspace_path.unwrap_or_else(|| Path::new("."));
        let tailscale = mesh_enabled.then(gather_doctor_tailscale_local_report);
        let hello_responder = if mesh_enabled {
            HelloResponderStatusReport::from_environment(true).ok()
        } else {
            None
        };
        let (materialized_peer_group_count, materialized_peer_count) =
            materialized_peer_group_counts(ws_path);
        let materialized_peer_group_consistent = mesh_enabled
            .then_some(materialized_peer_group_count == 1 && materialized_peer_count > 0);

        let (
            discovery_cache_status,
            discovery_cache_stale_beyond_workspace,
            discovery_cache_hit,
            discovery_cache_refreshed_at,
            discovery_cache_tailnet_changed,
            discovery_cache_degraded,
            cached_body_hash_degraded,
        ) = if mesh_enabled && database_unreadable(ws_path).is_none() {
            // Both the workspace binding and cached body lookup open the
            // database. Even a read-only open can change recovery evidence.
            let workspace_id = crate::core::workspace::bound_workspace_id_from_path(ws_path);
            let now_epoch = u64::try_from(Utc::now().timestamp()).unwrap_or(0);
            let observed_tailnet = tailscale
                .as_ref()
                .and_then(|report| report.tailnet_id.as_deref());
            let inspection = crate::mesh::discovery_cache::inspect_workspace_discovery_cache(
                ws_path,
                &workspace_id,
                observed_tailnet,
                now_epoch,
            );
            let tailnet_changed = matches!(
                inspection.refresh_reason,
                Some(crate::mesh::discovery_cache::DiscoveryCacheRefreshReason::TailnetChanged)
            )
            .then_some(true);
            let degraded = inspection
                .degradation
                .map(|item| DoctorMeshAutoEnrollmentDegradation {
                    code: item.code,
                    severity: item.severity.as_str(),
                    message: item.message,
                    repair: Some(item.repair),
                });
            let body_degraded = gather_doctor_cached_body_hash_degradation(ws_path, &workspace_id);
            (
                inspection.status,
                inspection.stale_beyond_workspace,
                inspection.hit,
                inspection.refreshed_at,
                tailnet_changed,
                degraded,
                body_degraded,
            )
        } else {
            ("skipped", None, None, None, None, None, None)
        };

        Self {
            workspace_path: ws_path.display().to_string(),
            mesh_enabled,
            mesh_enabled_source,
            tailscale,
            hello_responder,
            audit_chain_intact: None,
            steward_consecutive_failures_24h: None,
            steward_state_file_readable: mesh_enabled.then(steward_state_file_readable),
            discovery_cache_status,
            discovery_cache_stale_beyond_workspace,
            discovery_cache_hit,
            discovery_cache_refreshed_at,
            discovery_cache_tailnet_changed,
            discovery_cache_degraded,
            cached_body_hash_degraded,
            materialized_peer_group_count,
            materialized_peer_count,
            materialized_peer_group_consistent,
            mcp_parity_present: None,
        }
    }

    fn discovered_peer_count(&self) -> u32 {
        self.tailscale
            .as_ref()
            .map_or(0, |report| report.peers.len() as u32)
    }
}

fn gather_doctor_cached_body_hash_degradation(
    workspace_path: &Path,
    workspace_id: &str,
) -> Option<DoctorMeshAutoEnrollmentDegradation> {
    let db_path =
        crate::core::config_surface::resolve_workspace_database_path(workspace_path, None)
            .ok()
            .filter(|path| path.is_file())?;
    let connection = DbConnection::open_file_read_only(&db_path).ok()?;
    let item = crate::mesh::cache::inspect_workspace_cached_body_hashes(
        &connection,
        workspace_id,
        workspace_path,
    )
    .degradation?;
    Some(DoctorMeshAutoEnrollmentDegradation {
        code: item.code,
        severity: item.severity.as_str(),
        message: item.message,
        repair: Some(item.repair),
    })
}

fn doctor_mesh_enabled(workspace_path: Option<&Path>) -> (bool, &'static str) {
    if let Some(raw) = read_env_var(EnvVar::MeshEnabled) {
        return (
            parse_doctor_env_bool(&raw).unwrap_or(false),
            if parse_doctor_env_bool(&raw).is_some() {
                "env"
            } else {
                "env_invalid"
            },
        );
    }

    if let Some(enabled) = workspace_path
        .and_then(workspace_config)
        .and_then(|config| config.mesh.enabled)
    {
        return (enabled, "workspace_config");
    }

    (false, "default")
}

fn parse_doctor_env_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn gather_doctor_tailscale_local_report() -> TailscaleLocalReport {
    let timeout_ms = tailscale_probe_timeout_ms_from_env_value(
        read_env_var(EnvVar::TailscaleProbeTimeoutMs).as_deref(),
    );
    let mut cli_config = TailscaleCliProbeConfig::mesh_enabled();
    cli_config.timeout_ms = timeout_ms;
    cli_config.binary_override = read_env_var(EnvVar::TailscaleBinaryOverride).map(PathBuf::from);
    cli_config.platform_hint = current_doctor_tailscale_platform();

    let mut socket_config = TailscaleSocketProbeConfig::mesh_enabled();
    socket_config.timeout_ms = timeout_ms;
    socket_config.platform_hint = current_doctor_tailscale_platform();
    if let Some(override_path) = read_env_var(EnvVar::TailscaleProbeSocketOverride)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        socket_config.socket_candidates = vec![PathBuf::from(override_path)];
    }

    let mut socket_runner = SystemTailscaleSocketProbeRunner;
    let mut cli_runner = SystemTailscaleCliProbeRunner;
    probe_tailscale_local_with_runners(
        &socket_config,
        &cli_config,
        &mut socket_runner,
        &mut cli_runner,
    )
}

fn current_doctor_tailscale_platform() -> TailscalePlatform {
    if cfg!(target_os = "linux") {
        TailscalePlatform::Linux
    } else if cfg!(target_os = "macos") {
        TailscalePlatform::MacosOpen
    } else if cfg!(target_os = "windows") {
        TailscalePlatform::Windows
    } else {
        TailscalePlatform::Other
    }
}

fn materialized_peer_group_counts(path: &Path) -> (u32, u32) {
    let Some(config) = workspace_config(path) else {
        return (0, 0);
    };
    let Some(bindings) = config.mesh.peer_group_bindings.as_ref() else {
        return (0, 0);
    };
    let peer_count = bindings
        .iter()
        .map(|binding| binding.peer_ids.as_ref().map_or(0, Vec::len))
        .sum::<usize>() as u32;
    (bindings.len() as u32, peer_count)
}

fn steward_state_file_readable() -> bool {
    let Some(base) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
    else {
        return false;
    };
    // The doctor check `steward_state_file_readable` (rendered as
    // "Auto-enrollment steward state file is readable.") is a binary
    // "does this state file exist as a regular file?" probe. The
    // previous shape ran `fs::read_to_string(...).is_ok()` which
    // allocated the WHOLE file body just to discard it — a
    // peer-planted multi-GB `auto_enroll_state.json` (corrupt
    // steward write, `cat /dev/urandom > auto_enroll_state.json`,
    // hostile multi-agent host that shares $HOME) would OOM every
    // `ee doctor` invocation. Switch to `fs::metadata` + `is_file()`,
    // which returns the same "exists as a regular file" verdict
    // with no body allocation. Behavior change for one edge case:
    // a non-UTF-8 regular file now reports `true` (the steward
    // can still inspect it; the doctor check is about presence,
    // not content shape). Mirrors the bounded-read pass landed on
    // `.ee/config.toml`, `.ee/index/meta.json` (ad2d302e), and the
    // procedure verification sources (131fd011).
    let path = base.join("ee/steward/auto_enroll_state.json");
    std::fs::metadata(&path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

fn doctor_mesh_auto_enrollment_checks(
    probe: &DoctorMeshAutoEnrollmentProbe,
) -> Vec<DoctorMeshAutoEnrollmentCheck> {
    if !probe.mesh_enabled {
        return doctor_mesh_auto_enrollment_skipped_checks(probe);
    }

    let tailscale = probe.tailscale.as_ref();
    let hello = probe.hello_responder.as_ref();
    let mut checks = Vec::with_capacity(15);

    checks.push(DoctorMeshAutoEnrollmentCheck::new(
        "mesh_enabled",
        DoctorMeshAutoEnrollmentCheckStatus::Ok,
        "Mesh auto-enrollment checks are enabled for this doctor run.",
        vec![
            DoctorMeshAutoEnrollmentEvidence::new("source", probe.mesh_enabled_source),
            DoctorMeshAutoEnrollmentEvidence::new("enabled", "true"),
        ],
        None,
    ));
    checks.push(doctor_bool_check(
        "tailscale_installed",
        tailscale.map(|report| report.installed),
        true,
        "Tailscale is installed.",
        "Tailscale is not installed or the local socket was not found.",
        "Tailscale installation was not inspected.",
        "tailscale_install",
    ));
    checks.push(doctor_bool_check(
        "tailscale_daemon_running",
        tailscale.map(|report| report.daemon_reachable),
        true,
        "Tailscale daemon is reachable.",
        "Tailscale daemon is not reachable.",
        "Tailscale daemon reachability was not inspected.",
        "tailscale_up",
    ));
    checks.push(doctor_bool_check(
        "tailscale_authenticated",
        tailscale.map(|report| report.authenticated),
        true,
        "Tailscale is authenticated.",
        "Tailscale is not authenticated.",
        "Tailscale authentication was not inspected.",
        "tailscale_up",
    ));
    checks.push(doctor_bool_check(
        "tailscale_binary_authentic",
        tailscale.map(|report| report.binary_authentic),
        true,
        "Tailscale binary authenticity check passed.",
        "Tailscale binary authenticity check failed.",
        "Tailscale binary authenticity was not inspected.",
        "tailscale_install",
    ));
    checks.push(doctor_bool_check(
        "tailscale_shields_not_up",
        tailscale
            .and_then(|report| report.shields_up)
            .map(|value| !value),
        true,
        "Tailscale shields-up is disabled.",
        "Tailscale shields-up is enabled; peers cannot initiate discovery.",
        "Tailscale shields-up posture was not inspected.",
        "tailscale_disable_shields_up",
    ));
    checks.push(doctor_bool_check(
        "hello_responder_running",
        hello.map(|report| report.running),
        true,
        "The mesh hello responder is running.",
        "The mesh hello responder is not running.",
        "The mesh hello responder lifecycle was not inspected.",
        "ee_daemon_start",
    ));
    checks.push(doctor_bool_check(
        "hello_responder_no_crash_loop",
        hello.map(|report| report.crash_count_24h < 3),
        true,
        "The mesh hello responder is not crash-looping.",
        "The mesh hello responder appears to be crash-looping.",
        "The mesh hello responder crash history was not inspected.",
        "inspect_hello_responder_audit",
    ));
    checks.push(doctor_count_check(
        "discovery_returns_at_least_one_peer",
        probe.discovered_peer_count(),
        "At least one Tailscale peer is visible to discovery.",
        "No Tailscale peers were visible to auto-enrollment discovery.",
        "ee_mesh_discovery_refresh",
    ));
    checks.push(doctor_bool_check(
        "auto_enrollment_audit_chain_intact",
        probe.audit_chain_intact,
        true,
        "Auto-enrollment audit chain is intact.",
        "Auto-enrollment audit chain is not intact.",
        "Auto-enrollment audit chain was not inspected.",
        "inspect_auto_enrollment_audit",
    ));
    checks.push(doctor_bool_check(
        "auto_enrollment_no_consecutive_failures",
        probe
            .steward_consecutive_failures_24h
            .map(|failures| failures == 0),
        true,
        "Auto-enrollment steward has no consecutive failures.",
        "Auto-enrollment steward has consecutive failures.",
        "Auto-enrollment steward failure state was not inspected.",
        "inspect_steward_failures",
    ));
    checks.push(doctor_bool_check(
        "steward_state_file_readable",
        probe.steward_state_file_readable,
        true,
        "Auto-enrollment steward state file is readable.",
        "Auto-enrollment steward state file is missing or unreadable.",
        "Auto-enrollment steward state file was not inspected.",
        "inspect_steward_state",
    ));
    checks.push(doctor_bool_check(
        "discovery_cache_not_stale_beyond_workspace",
        probe
            .discovery_cache_stale_beyond_workspace
            .map(|stale| !stale),
        true,
        "Discovery cache is not stale beyond the selected workspace.",
        "Discovery cache is stale or belongs to another workspace.",
        "Discovery cache staleness was not inspected.",
        "ee_mesh_discovery_refresh",
    ));
    checks.push(doctor_bool_check(
        "materialized_peer_group_consistent",
        probe.materialized_peer_group_consistent,
        true,
        "Materialized auto-enrollment peer group is consistent.",
        "Materialized auto-enrollment peer group is missing or inconsistent.",
        "Materialized auto-enrollment peer group was not inspected.",
        "ee_mesh_auto_enroll",
    ));
    checks.push(doctor_bool_check(
        "mcp_parity_present",
        probe.mcp_parity_present,
        true,
        "MCP parity coverage for mesh auto-enrollment is present.",
        "MCP parity coverage for mesh auto-enrollment is missing.",
        "MCP parity coverage for mesh auto-enrollment was not inspected.",
        "ee_mcp_parity_check",
    ));

    checks
}

fn doctor_mesh_auto_enrollment_skipped_checks(
    probe: &DoctorMeshAutoEnrollmentProbe,
) -> Vec<DoctorMeshAutoEnrollmentCheck> {
    const CHECK_NAMES: [&str; 15] = [
        "mesh_enabled",
        "tailscale_installed",
        "tailscale_daemon_running",
        "tailscale_authenticated",
        "tailscale_binary_authentic",
        "tailscale_shields_not_up",
        "hello_responder_running",
        "hello_responder_no_crash_loop",
        "discovery_returns_at_least_one_peer",
        "auto_enrollment_audit_chain_intact",
        "auto_enrollment_no_consecutive_failures",
        "steward_state_file_readable",
        "discovery_cache_not_stale_beyond_workspace",
        "materialized_peer_group_consistent",
        "mcp_parity_present",
    ];

    CHECK_NAMES
        .into_iter()
        .map(|name| {
            DoctorMeshAutoEnrollmentCheck::new(
                name,
                DoctorMeshAutoEnrollmentCheckStatus::Skipped,
                "Mesh auto-enrollment is disabled; readiness check skipped.",
                vec![
                    DoctorMeshAutoEnrollmentEvidence::new("source", probe.mesh_enabled_source),
                    DoctorMeshAutoEnrollmentEvidence::new("enabled", "false"),
                ],
                None,
            )
        })
        .collect()
}

fn doctor_bool_check(
    name: &'static str,
    actual: Option<bool>,
    expected: bool,
    ok_message: &'static str,
    fail_message: &'static str,
    unknown_message: &'static str,
    fix_action_id: &'static str,
) -> DoctorMeshAutoEnrollmentCheck {
    match actual {
        Some(value) if value == expected => DoctorMeshAutoEnrollmentCheck::new(
            name,
            DoctorMeshAutoEnrollmentCheckStatus::Ok,
            ok_message,
            vec![DoctorMeshAutoEnrollmentEvidence::new(
                "observed",
                value.to_string(),
            )],
            None,
        ),
        Some(value) => DoctorMeshAutoEnrollmentCheck::new(
            name,
            DoctorMeshAutoEnrollmentCheckStatus::Fail,
            fail_message,
            vec![DoctorMeshAutoEnrollmentEvidence::new(
                "observed",
                value.to_string(),
            )],
            Some(fix_action_id),
        ),
        None => DoctorMeshAutoEnrollmentCheck::new(
            name,
            DoctorMeshAutoEnrollmentCheckStatus::Warning,
            unknown_message,
            vec![DoctorMeshAutoEnrollmentEvidence::new(
                "observed",
                "not_inspected",
            )],
            Some(fix_action_id),
        ),
    }
}

fn doctor_count_check(
    name: &'static str,
    count: u32,
    ok_message: &'static str,
    fail_message: &'static str,
    fix_action_id: &'static str,
) -> DoctorMeshAutoEnrollmentCheck {
    if count > 0 {
        DoctorMeshAutoEnrollmentCheck::new(
            name,
            DoctorMeshAutoEnrollmentCheckStatus::Ok,
            ok_message,
            vec![DoctorMeshAutoEnrollmentEvidence::new(
                "peerCount",
                count.to_string(),
            )],
            None,
        )
    } else {
        DoctorMeshAutoEnrollmentCheck::new(
            name,
            DoctorMeshAutoEnrollmentCheckStatus::Warning,
            fail_message,
            vec![DoctorMeshAutoEnrollmentEvidence::new("peerCount", "0")],
            Some(fix_action_id),
        )
    }
}

fn doctor_mesh_auto_enrollment_posture(summary: &DoctorMeshAutoEnrollmentSummary) -> &'static str {
    if summary.total == summary.skipped {
        "skipped"
    } else if summary.fail > 0 {
        "fail"
    } else if summary.warning > 0 {
        "warning"
    } else {
        "ok"
    }
}

fn doctor_mesh_auto_enrollment_degraded(
    checks: &[DoctorMeshAutoEnrollmentCheck],
) -> Vec<DoctorMeshAutoEnrollmentDegradation> {
    checks
        .iter()
        .filter(|check| check.status.needs_attention())
        .map(|check| DoctorMeshAutoEnrollmentDegradation {
            code: check.name,
            severity: check.status.as_str(),
            message: check.message.clone(),
            repair: check
                .fix_action_id
                .as_ref()
                .map(|id| format!("Run action graph step `{id}`.")),
        })
        .collect()
}

fn doctor_mesh_auto_enrollment_action_graph(
    workspace_path: &str,
    checks: &[DoctorMeshAutoEnrollmentCheck],
) -> RepairActionGraph {
    let mut required: BTreeSet<String> = checks
        .iter()
        .filter_map(|check| check.fix_action_id.clone())
        .collect();
    if required.is_empty() {
        return empty_doctor_repair_action_graph();
    }

    close_action_dependencies(&mut required);

    let actions = required
        .iter()
        .filter_map(|id| doctor_mesh_auto_enrollment_action(id, workspace_path, &required))
        .collect();
    build_repair_action_graph(actions).unwrap_or_else(|error| {
        tracing::warn!(
            error = %error,
            "doctor mesh auto-enrollment built an invalid repair action graph"
        );
        empty_doctor_repair_action_graph()
    })
}

fn close_action_dependencies(required: &mut BTreeSet<String>) {
    let mut changed = true;
    while changed {
        changed = false;
        let current: Vec<String> = required.iter().cloned().collect();
        for id in current {
            let deps = match id.as_str() {
                "tailscale_up" => vec!["tailscale_install"],
                "tailscale_disable_shields_up" => vec!["tailscale_up"],
                "ee_daemon_start" => vec!["tailscale_up", "tailscale_disable_shields_up"],
                "ee_mesh_discovery_refresh" => vec!["tailscale_up", "ee_daemon_start"],
                "ee_mesh_auto_enroll" => {
                    vec![
                        "ee_mesh_discovery_refresh",
                        "ee_daemon_start",
                        "ee_mesh_disable",
                    ]
                }
                "ee_mcp_parity_check" => vec!["ee_mesh_auto_enroll"],
                _ => Vec::new(),
            };
            for dep in deps {
                changed |= required.insert(dep.to_owned());
            }
        }
    }
}

fn empty_doctor_repair_action_graph() -> RepairActionGraph {
    RepairActionGraph {
        schema: REPAIR_ACTION_GRAPH_SCHEMA_V1.to_owned(),
        actions: Vec::new(),
        topologically_ordered_execution: Vec::new(),
        parallelizable_groups: Vec::new(),
        estimated_total_duration_seconds: 0,
    }
}

fn doctor_mesh_auto_enrollment_action(
    id: &str,
    workspace_path: &str,
    required: &BTreeSet<String>,
) -> Option<RepairAction> {
    let workspace_arg = doctor_shell_quote_arg(workspace_path);
    let present_deps = |deps: &[&str]| -> Vec<String> {
        deps.iter()
            .filter(|dep| required.contains(**dep))
            .map(|dep| (*dep).to_owned())
            .collect()
    };

    let action = match id {
        "tailscale_install" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::ExternalTool,
            command: "Install Tailscale from https://tailscale.com/download".to_owned(),
            human_readable: "Install the Tailscale client on this host.".to_owned(),
            prerequisites: Vec::new(),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec![
                    "tailscale_installed".to_owned(),
                    "tailscale_binary_authentic".to_owned(),
                ],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Critical,
            estimated_duration_seconds: 180,
            reversible: false,
            reversal_command: None,
            requires_user_confirmation: true,
            execution_context: ExecutionContext::ExternalTool,
        },
        "tailscale_up" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::ShellCommand,
            command: "tailscale up".to_owned(),
            human_readable: "Authenticate this host with Tailscale.".to_owned(),
            prerequisites: present_deps(&["tailscale_install"]),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec![
                    "tailscale_daemon_running".to_owned(),
                    "tailscale_authenticated".to_owned(),
                ],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Critical,
            estimated_duration_seconds: 60,
            reversible: false,
            reversal_command: None,
            requires_user_confirmation: true,
            execution_context: ExecutionContext::UserShell,
        },
        "tailscale_disable_shields_up" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::ShellCommand,
            command: "tailscale set --shields-up=false".to_owned(),
            human_readable: "Allow trusted peers to initiate Tailscale discovery.".to_owned(),
            prerequisites: present_deps(&["tailscale_up"]),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["tailscale_shields_not_up".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::High,
            estimated_duration_seconds: 5,
            reversible: true,
            reversal_command: Some("tailscale set --shields-up=true".to_owned()),
            requires_user_confirmation: false,
            execution_context: ExecutionContext::UserShell,
        },
        "ee_daemon_start" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!("ee daemon --foreground --workspace {workspace_arg}"),
            human_readable: "Start the foreground ee daemon and hello responder.".to_owned(),
            prerequisites: present_deps(&["tailscale_up", "tailscale_disable_shields_up"]),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["hello_responder_running".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::High,
            estimated_duration_seconds: 10,
            reversible: true,
            reversal_command: Some("Stop the foreground daemon with Ctrl-C.".to_owned()),
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "inspect_hello_responder_audit" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!(
                "ee audit timeline --workspace {workspace_arg} --event-type mesh.hello_responder_crashed_restarted --json"
            ),
            human_readable: "Inspect hello-responder restart audit rows.".to_owned(),
            prerequisites: Vec::new(),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["hello_responder_no_crash_loop".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::High,
            estimated_duration_seconds: 15,
            reversible: true,
            reversal_command: None,
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "ee_mesh_discovery_refresh" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!("ee mesh status --workspace {workspace_arg} --json"),
            human_readable: "Refresh the read-only mesh discovery posture.".to_owned(),
            prerequisites: present_deps(&["tailscale_up", "ee_daemon_start"]),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec![
                    "discovery_returns_at_least_one_peer".to_owned(),
                    "discovery_cache_not_stale_beyond_workspace".to_owned(),
                ],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Medium,
            estimated_duration_seconds: 5,
            reversible: true,
            reversal_command: None,
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "inspect_auto_enrollment_audit" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!("ee audit verify --workspace {workspace_arg} --json"),
            human_readable: "Verify the auto-enrollment audit chain.".to_owned(),
            prerequisites: Vec::new(),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["auto_enrollment_audit_chain_intact".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::High,
            estimated_duration_seconds: 20,
            reversible: true,
            reversal_command: None,
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "inspect_steward_failures" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!(
                "ee audit timeline --workspace {workspace_arg} --event-type mesh.steward_reconciliation_failed --json"
            ),
            human_readable: "Inspect recent steward reconciliation failures.".to_owned(),
            prerequisites: Vec::new(),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["auto_enrollment_no_consecutive_failures".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Medium,
            estimated_duration_seconds: 15,
            reversible: true,
            reversal_command: None,
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "inspect_steward_state" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::ManualStep,
            command: "Inspect ~/.local/share/ee/steward/auto_enroll_state.json".to_owned(),
            human_readable: "Inspect the local auto-enrollment steward state file.".to_owned(),
            prerequisites: Vec::new(),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["steward_state_file_readable".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Medium,
            estimated_duration_seconds: 30,
            reversible: true,
            reversal_command: None,
            requires_user_confirmation: false,
            execution_context: ExecutionContext::ExternalTool,
        },
        "ee_mesh_auto_enroll" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!("ee mesh auto-enroll --workspace {workspace_arg}"),
            human_readable: "Materialize discovered ee-capable peers into the mesh peer set."
                .to_owned(),
            prerequisites: present_deps(&[
                "ee_mesh_discovery_refresh",
                "ee_daemon_start",
                "ee_mesh_disable",
            ]),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["materialized_peer_group_consistent".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Medium,
            estimated_duration_seconds: 5,
            reversible: true,
            reversal_command: Some(format!(
                "ee mesh disable --workspace {workspace_arg} --reason \"revert auto-enrollment\""
            )),
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "ee_mesh_disable" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: format!(
                "ee mesh disable --workspace {workspace_arg} --reason \"reset inconsistent auto-enrollment\""
            ),
            human_readable: "Disable stale materialized mesh configuration before re-enrolling."
                .to_owned(),
            prerequisites: Vec::new(),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["materialized_peer_group_consistent".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::High,
            estimated_duration_seconds: 5,
            reversible: false,
            reversal_command: None,
            requires_user_confirmation: true,
            execution_context: ExecutionContext::EeSubcommand,
        },
        "ee_mcp_parity_check" => RepairAction {
            id: id.to_owned(),
            kind: ActionKind::EeSubcommand,
            command: "ee mcp manifest --json".to_owned(),
            human_readable: "Inspect MCP manifest coverage for mesh auto-enrollment surfaces."
                .to_owned(),
            prerequisites: present_deps(&["ee_mesh_auto_enroll"]),
            expected_outcome: ExpectedOutcome {
                resolves_checks: vec!["mcp_parity_present".to_owned()],
                preconditions_for_next_actions: Vec::new(),
            },
            priority: Priority::Low,
            estimated_duration_seconds: 5,
            reversible: true,
            reversal_command: None,
            requires_user_confirmation: false,
            execution_context: ExecutionContext::EeSubcommand,
        },
        _ => return None,
    };

    Some(action)
}

fn doctor_shell_quote_arg(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        if matches!(ch, '"' | '$' | '`' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

fn gather_qos_posture(workspace_path: Option<&Path>) -> QosLaneSummary {
    let workspace = workspace_path.unwrap_or_else(|| Path::new("."));
    let workspace_identity = workspace
        .to_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(".");
    let now_epoch_ms = Utc::now().timestamp_millis().try_into().unwrap_or_default();
    summarize_qos_lane_registry(workspace, workspace_identity, now_epoch_ms)
}

/// A structured repair plan generated from doctor checks.
#[derive(Clone, Debug)]
pub struct FixPlan {
    pub version: &'static str,
    pub total_issues: usize,
    pub fixable_issues: usize,
    pub steps: Vec<FixStep>,
    pub cass_import_guidance: CassImportGuidance,
}

impl FixPlan {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// A single repair step in a fix plan.
#[derive(Clone, Debug)]
pub struct FixStep {
    pub order: usize,
    pub subsystem: &'static str,
    pub severity: CheckSeverity,
    pub issue: String,
    pub error_code: Option<ErrorCode>,
    pub command: &'static str,
    /// What `ee doctor --fix` does for this step.
    pub fix_mode: super::doctor_fixers::FixMode,
    /// The finding `ee doctor --fix` dispatches for this step, if any.
    pub fix_finding: Option<&'static str>,
    /// The doctor_runtime operation kind planned for this step, if dispatched.
    pub planned_operation: Option<&'static str>,
    /// The effective filesystem target planned for this step, if dispatched.
    pub target_path: Option<PathBuf>,
    /// Typed diagnostic evidence carried from the detector, if any.
    pub fix_evidence: Option<super::doctor_fixers::FixEvidence>,
}

/// CASS import guidance status derived from agent detection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CassImportGuidanceStatus {
    AgentRootsDetected,
    NoAgentRootsDetected,
    NotInspected,
    Unavailable,
}

impl CassImportGuidanceStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentRootsDetected => "agent_roots_detected",
            Self::NoAgentRootsDetected => "no_agent_roots_detected",
            Self::NotInspected => "not_inspected",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One detected local agent source root relevant to CASS import review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CassImportRootGuidance {
    pub connector: String,
    pub root_path: String,
    pub guidance: String,
}

/// Agent-root guidance shown by `ee doctor --fix-plan`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CassImportGuidance {
    pub status: CassImportGuidanceStatus,
    pub detected_agent_count: usize,
    pub detected_root_count: usize,
    pub roots: Vec<CassImportRootGuidance>,
    pub suggested_commands: Vec<String>,
    pub message: String,
}

impl CassImportGuidance {
    #[must_use]
    pub fn from_agent_inventory(agent_inventory: &AgentInventoryReport) -> Self {
        let mut roots: Vec<CassImportRootGuidance> = agent_inventory
            .installed_agents
            .iter()
            .filter(|agent| agent.detected)
            .flat_map(|agent| {
                agent.root_paths.iter().map(|root_path| CassImportRootGuidance {
                    connector: agent.slug.clone(),
                    root_path: root_path.clone(),
                    guidance: format!(
                        "Review CASS dry-run coverage for {connector} history rooted at {root_path}.",
                        connector = agent.slug
                    ),
                })
            })
            .collect();
        roots.sort_by(|left, right| {
            left.connector
                .cmp(&right.connector)
                .then(left.root_path.cmp(&right.root_path))
        });

        let status = match agent_inventory.status {
            AgentInventoryStatus::Ready if roots.is_empty() => {
                CassImportGuidanceStatus::NoAgentRootsDetected
            }
            AgentInventoryStatus::Ready => CassImportGuidanceStatus::AgentRootsDetected,
            AgentInventoryStatus::Empty => CassImportGuidanceStatus::NoAgentRootsDetected,
            AgentInventoryStatus::NotInspected => CassImportGuidanceStatus::NotInspected,
            AgentInventoryStatus::Unavailable => CassImportGuidanceStatus::Unavailable,
        };

        let detected_root_count = roots.len();
        let suggested_commands = match status {
            CassImportGuidanceStatus::AgentRootsDetected => vec![
                "ee agent status --json".to_string(),
                "ee import cass --dry-run --json".to_string(),
                "ee import cass --json".to_string(),
            ],
            CassImportGuidanceStatus::NoAgentRootsDetected => vec![
                "ee agent scan --existing-only --json".to_string(),
                "ee import cass --dry-run --json".to_string(),
            ],
            CassImportGuidanceStatus::NotInspected => vec![
                "ee agent status --json".to_string(),
                "ee agent scan --existing-only --json".to_string(),
                "ee import cass --dry-run --json".to_string(),
            ],
            CassImportGuidanceStatus::Unavailable => vec![
                "ee agent sources --json".to_string(),
                "ee import cass --dry-run --json".to_string(),
            ],
        };

        let message = match status {
            CassImportGuidanceStatus::AgentRootsDetected => format!(
                "Detected {detected_root_count} local agent source root(s); run a CASS dry-run before importing evidence."
            ),
            CassImportGuidanceStatus::NoAgentRootsDetected => {
                "No local agent source roots were detected; CASS import can still report available sessions.".to_string()
            }
            CassImportGuidanceStatus::NotInspected => {
                "Agent source roots were not inspected for this fix plan; run agent status for root-level guidance.".to_string()
            }
            CassImportGuidanceStatus::Unavailable => {
                "Agent source root detection is unavailable; use the static source catalog and CASS dry-run output.".to_string()
            }
        };

        Self {
            status,
            detected_agent_count: agent_inventory.summary.detected_count,
            detected_root_count,
            roots,
            suggested_commands,
            message,
        }
    }
}

/// Options for `ee diag integrity`.
#[derive(Clone, Debug)]
pub struct IntegrityDiagnosticsOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    /// Supply a known workspace ID, or an empty string to resolve the addressed workspace.
    pub workspace_id: String,
    pub sample_size: u32,
    pub create_canary: bool,
    pub dry_run: bool,
}

impl IntegrityDiagnosticsOptions {
    pub fn resolved_database_path(
        &self,
    ) -> Result<PathBuf, crate::core::config_surface::ConfigSurfaceError> {
        crate::core::config_surface::resolve_workspace_database_path(
            &self.workspace_path,
            self.database_path.as_deref(),
        )
    }
}

/// Overall integrity diagnostic posture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntegrityDiagnosticsStatus {
    Ok,
    Degraded,
    Failed,
}

impl IntegrityDiagnosticsStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }
}

/// Severity for an integrity diagnostic check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntegrityDiagnosticSeverity {
    Ok,
    Warning,
    Error,
}

impl IntegrityDiagnosticSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// A single integrity check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrityDiagnosticCheck {
    pub name: &'static str,
    pub severity: IntegrityDiagnosticSeverity,
    pub message: String,
    pub repair: Option<&'static str>,
}

impl IntegrityDiagnosticCheck {
    #[must_use]
    pub fn ok(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            severity: IntegrityDiagnosticSeverity::Ok,
            message: message.into(),
            repair: None,
        }
    }

    #[must_use]
    pub fn warning(
        name: &'static str,
        message: impl Into<String>,
        repair: Option<&'static str>,
    ) -> Self {
        Self {
            name,
            severity: IntegrityDiagnosticSeverity::Warning,
            message: message.into(),
            repair,
        }
    }

    #[must_use]
    pub fn error(
        name: &'static str,
        message: impl Into<String>,
        repair: Option<&'static str>,
    ) -> Self {
        Self {
            name,
            severity: IntegrityDiagnosticSeverity::Error,
            message: message.into(),
            repair,
        }
    }
}

/// Explicit canary-memory mutation posture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntegrityCanaryStatus {
    NotRequested,
    DryRun,
    Created,
    AlreadyExists,
    Skipped,
    Failed,
}

impl IntegrityCanaryStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::DryRun => "dry_run",
            Self::Created => "created",
            Self::AlreadyExists => "already_exists",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

/// Canary-memory creation result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrityCanaryReport {
    pub requested: bool,
    pub dry_run: bool,
    pub memory_id: &'static str,
    pub status: IntegrityCanaryStatus,
    pub message: String,
    pub repair: Option<&'static str>,
}

impl IntegrityCanaryReport {
    #[must_use]
    pub fn not_requested() -> Self {
        Self {
            requested: false,
            dry_run: false,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::NotRequested,
            message: "Canary memory creation was not requested.".to_string(),
            repair: Some("Use `ee diag integrity --create-canary --json` to write one."),
        }
    }
}

/// Non-fatal integrity diagnostic degradation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrityDiagnosticDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<&'static str>,
}

/// Full `ee diag integrity` report.
#[derive(Clone, Debug)]
pub struct IntegrityDiagnosticsReport {
    pub version: &'static str,
    pub schema: &'static str,
    pub status: IntegrityDiagnosticsStatus,
    pub workspace_id: String,
    pub database_path: PathBuf,
    pub sample_size: u32,
    pub checks: Vec<IntegrityDiagnosticCheck>,
    pub provenance_sample: Option<ProvenanceSampleVerificationReport>,
    pub canary: IntegrityCanaryReport,
    pub degraded: Vec<IntegrityDiagnosticDegradation>,
}

impl IntegrityDiagnosticsReport {
    #[must_use]
    pub fn gather(options: &IntegrityDiagnosticsOptions) -> Self {
        let mut checks = Vec::new();
        let mut degraded = Vec::new();
        let mut provenance_sample = None;

        let database_path = match options.resolved_database_path() {
            Ok(path) => path,
            Err(error) => {
                let reason = database_resolution_failure(&error);
                let repair = Some("ee doctor --workspace . --json");
                checks.push(IntegrityDiagnosticCheck::error(
                    "database_open",
                    reason,
                    repair,
                ));
                degraded.push(IntegrityDiagnosticDegradation {
                    code: "integrity_database_resolution_failed",
                    severity: "high",
                    message: reason.to_owned(),
                    repair,
                });
                // Only a tracked-store refusal identifies an actual database.
                // A malformed configuration may name a different file entirely.
                let refused = crate::core::config_surface::is_git_tracked_store_refusal(&error);
                return Self::finalize(
                    options,
                    refused.map(Path::to_path_buf).unwrap_or_default(),
                    checks,
                    None,
                    canary_for_open_failure(options),
                    degraded,
                );
            }
        };
        let exists = database_path.try_exists();
        if matches!(exists, Ok(false)) {
            let missing = missing_database_check(&options.workspace_path, &database_path);
            checks.push(IntegrityDiagnosticCheck::warning(
                "database_exists",
                missing.message.clone(),
                missing.repair,
            ));
            degraded.push(IntegrityDiagnosticDegradation {
                code: "integrity_database_missing",
                severity: "medium",
                message: missing.message,
                repair: missing.repair,
            });
            let canary = canary_for_missing_database(options, missing.repair);
            return Self::finalize(
                options,
                database_path,
                checks,
                provenance_sample,
                canary,
                degraded,
            );
        }

        if exists.is_ok() {
            checks.push(IntegrityDiagnosticCheck::ok(
                "database_exists",
                format!("Database found at {}.", database_path.display()),
            ));
        }

        // Even a read-only engine open may initialize an empty store or touch
        // its sidecars. Inspect the selected file before handing it to the
        // engine, including when --database selects a non-workspace path.
        let opened = if let Err(error) = exists {
            Err((
                format!("Database left unopened: cannot inspect the selected path: {error}."),
                error_codes::DATABASE_UNAVAILABLE.default_repair,
            ))
        } else if let Some((code, reason)) = unreadable_database_file(&database_path) {
            Err((
                format!("Database left unopened: {reason}."),
                code.default_repair,
            ))
        } else {
            let result = if options.create_canary && !options.dry_run {
                DbConnection::open_file(&database_path)
            } else {
                DbConnection::open_file_read_only(&database_path)
            };
            result.map_err(|error| {
                (
                    format!("Failed to open database: {error}"),
                    Some("ee doctor --json"),
                )
            })
        };
        let connection = match opened {
            Ok(connection) => connection,
            Err((message, repair)) => {
                checks.push(IntegrityDiagnosticCheck::error(
                    "database_open",
                    message,
                    repair,
                ));
                degraded.push(IntegrityDiagnosticDegradation {
                    code: "integrity_database_open_failed",
                    severity: "high",
                    message: "The selected database could not be opened.".to_string(),
                    repair,
                });
                let canary = canary_for_open_failure(options);
                return Self::finalize(
                    options,
                    database_path,
                    checks,
                    provenance_sample,
                    canary,
                    degraded,
                );
            }
        };

        checks.push(IntegrityDiagnosticCheck::ok(
            "database_open",
            "Database opened through FrankenSQLite/SQLModel.",
        ));

        checks.push(check_sqlite_integrity(&connection));
        checks.push(check_sqlite_master_row_order(&connection));
        checks.push(check_foreign_keys(&connection));
        match connection.check_reference_integrity() {
            Ok(reference_report) => {
                checks.push(check_reference_integrity(&reference_report));
                if !reference_report.is_clean() {
                    degraded.push(IntegrityDiagnosticDegradation {
                        code: "integrity_reference_issues",
                        severity: "medium",
                        message: format!(
                            "Found {} link/pack reference integrity issue(s).",
                            reference_report.issue_count
                        ),
                        repair: Some("ee diag integrity --json"),
                    });
                }
            }
            Err(error) => {
                checks.push(IntegrityDiagnosticCheck::warning(
                    "reference_integrity",
                    format!("Could not evaluate link and pack reference integrity: {error}"),
                    Some("ee diag integrity --json"),
                ));
                degraded.push(IntegrityDiagnosticDegradation {
                    code: "integrity_reference_check_unavailable",
                    severity: "medium",
                    message: "Link and pack reference integrity checks could not be evaluated."
                        .to_string(),
                    repair: Some("ee diag integrity --json"),
                });
            }
        }

        match connection.needs_migration() {
            Ok(false) => checks.push(IntegrityDiagnosticCheck::ok(
                "schema_current",
                "Database schema is current.",
            )),
            Ok(true) => {
                checks.push(IntegrityDiagnosticCheck::warning(
                    "schema_current",
                    "Database schema has pending migrations.",
                    Some("ee init --workspace ."),
                ));
                degraded.push(IntegrityDiagnosticDegradation {
                    code: "integrity_schema_migration_required",
                    severity: "medium",
                    message: "Integrity diagnostics require the current ee schema before sampling provenance or writing the canary."
                        .to_string(),
                    repair: Some("ee init --workspace ."),
                });
                let canary = canary_for_pending_migration(options);
                return Self::finalize(
                    options,
                    database_path,
                    checks,
                    provenance_sample,
                    canary,
                    degraded,
                );
            }
            Err(error) => {
                checks.push(IntegrityDiagnosticCheck::warning(
                    "schema_current",
                    format!("Could not inspect migration state: {error}"),
                    Some("ee doctor --json"),
                ));
                degraded.push(IntegrityDiagnosticDegradation {
                    code: "integrity_schema_check_unavailable",
                    severity: "medium",
                    message: "The database migration state could not be inspected.".to_string(),
                    repair: Some("ee doctor --json"),
                });
                let canary = canary_for_pending_migration(options);
                return Self::finalize(
                    options,
                    database_path,
                    checks,
                    provenance_sample,
                    canary,
                    degraded,
                );
            }
        }

        let resolved;
        let options = if options.workspace_id.is_empty() {
            // Resolve on the inspected connection, after schema checks. A
            // shared --database must not silently sample a different workspace.
            let binding = crate::core::workspace::addressed_workspace_row(
                &connection,
                &options.workspace_path,
                &database_path,
            )
            .map_err(|error| error.message())
            .and_then(|row| {
                row.map(|workspace| workspace.id).ok_or_else(|| {
                    "The selected database has no binding for this workspace.".to_owned()
                })
            });
            let workspace_id = match binding {
                Ok(id) => id,
                Err(message) => {
                    let repair =
                        Some("Pass --workspace for a workspace registered in this database.");
                    checks.push(IntegrityDiagnosticCheck::warning(
                        "workspace_binding",
                        message.clone(),
                        repair,
                    ));
                    degraded.push(IntegrityDiagnosticDegradation {
                        code: "integrity_workspace_unresolved",
                        severity: "medium",
                        message,
                        repair,
                    });
                    let canary = if options.create_canary {
                        IntegrityCanaryReport {
                            requested: true,
                            dry_run: options.dry_run,
                            memory_id: INTEGRITY_CANARY_MEMORY_ID,
                            status: IntegrityCanaryStatus::Skipped,
                            message: "Canary skipped because its workspace could not be resolved."
                                .to_owned(),
                            repair,
                        }
                    } else {
                        IntegrityCanaryReport::not_requested()
                    };
                    return Self::finalize(
                        options,
                        database_path,
                        checks,
                        provenance_sample,
                        canary,
                        degraded,
                    );
                }
            };
            resolved = IntegrityDiagnosticsOptions {
                workspace_id,
                ..options.clone()
            };
            &resolved
        } else {
            options
        };

        match connection
            .inspect_sampled_memory_provenance(&options.workspace_id, options.sample_size)
        {
            Ok(report) => {
                checks.push(check_provenance_sample(&report));
                provenance_sample = Some(report);
            }
            Err(error) => {
                checks.push(IntegrityDiagnosticCheck::warning(
                    "provenance_sample",
                    format!("Could not inspect sampled provenance chains: {error}"),
                    Some("ee diag integrity --json"),
                ));
                degraded.push(IntegrityDiagnosticDegradation {
                    code: "integrity_provenance_sample_unavailable",
                    severity: "medium",
                    message: "The provenance-chain sample could not be inspected.".to_string(),
                    repair: Some("ee diag integrity --json"),
                });
            }
        }

        let canary = maybe_create_canary(&connection, options);
        if canary.status == IntegrityCanaryStatus::Failed {
            checks.push(IntegrityDiagnosticCheck::warning(
                "canary_memory",
                canary.message.clone(),
                canary.repair,
            ));
        }

        Self::finalize(
            options,
            database_path,
            checks,
            provenance_sample,
            canary,
            degraded,
        )
    }

    #[must_use]
    pub fn success(&self) -> bool {
        self.status != IntegrityDiagnosticsStatus::Failed
    }

    fn finalize(
        options: &IntegrityDiagnosticsOptions,
        database_path: PathBuf,
        checks: Vec<IntegrityDiagnosticCheck>,
        provenance_sample: Option<ProvenanceSampleVerificationReport>,
        canary: IntegrityCanaryReport,
        degraded: Vec<IntegrityDiagnosticDegradation>,
    ) -> Self {
        let status = if checks
            .iter()
            .any(|check| check.severity == IntegrityDiagnosticSeverity::Error)
        {
            IntegrityDiagnosticsStatus::Failed
        } else if !degraded.is_empty()
            || checks
                .iter()
                .any(|check| check.severity == IntegrityDiagnosticSeverity::Warning)
        {
            IntegrityDiagnosticsStatus::Degraded
        } else {
            IntegrityDiagnosticsStatus::Ok
        };

        Self {
            version: env!("CARGO_PKG_VERSION"),
            schema: INTEGRITY_DIAGNOSTICS_SCHEMA_V1,
            status,
            workspace_id: options.workspace_id.clone(),
            database_path,
            sample_size: options.sample_size,
            checks,
            provenance_sample,
            canary,
            degraded,
        }
    }
}

fn canary_for_missing_database(
    options: &IntegrityDiagnosticsOptions,
    repair: Option<&'static str>,
) -> IntegrityCanaryReport {
    if !options.create_canary {
        return IntegrityCanaryReport::not_requested();
    }

    if options.dry_run {
        return IntegrityCanaryReport {
            requested: true,
            dry_run: true,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::DryRun,
            message: "Would create the integrity canary after the database exists.".to_string(),
            repair,
        };
    }

    IntegrityCanaryReport {
        requested: true,
        dry_run: false,
        memory_id: INTEGRITY_CANARY_MEMORY_ID,
        status: IntegrityCanaryStatus::Skipped,
        message: "Canary creation skipped because the database is missing.".to_string(),
        repair,
    }
}

fn canary_for_open_failure(options: &IntegrityDiagnosticsOptions) -> IntegrityCanaryReport {
    if !options.create_canary {
        return IntegrityCanaryReport::not_requested();
    }

    IntegrityCanaryReport {
        requested: true,
        dry_run: options.dry_run,
        memory_id: INTEGRITY_CANARY_MEMORY_ID,
        status: IntegrityCanaryStatus::Skipped,
        message: "Canary creation skipped because the database could not be opened.".to_string(),
        repair: Some("ee doctor --json"),
    }
}

fn canary_for_pending_migration(options: &IntegrityDiagnosticsOptions) -> IntegrityCanaryReport {
    if !options.create_canary {
        return IntegrityCanaryReport::not_requested();
    }

    IntegrityCanaryReport {
        requested: true,
        dry_run: options.dry_run,
        memory_id: INTEGRITY_CANARY_MEMORY_ID,
        status: IntegrityCanaryStatus::Skipped,
        message: "Canary creation skipped until database migrations are current.".to_string(),
        repair: Some("ee init --workspace ."),
    }
}

fn check_sqlite_integrity(connection: &DbConnection) -> IntegrityDiagnosticCheck {
    match connection.check_integrity() {
        Ok(IntegrityCheckResult { passed: true, .. }) => {
            IntegrityDiagnosticCheck::ok("sqlite_integrity", "SQLite integrity_check returned ok.")
        }
        Ok(IntegrityCheckResult { issues, .. }) => IntegrityDiagnosticCheck::error(
            "sqlite_integrity",
            format!("SQLite integrity_check reported {} issue(s).", issues.len()),
            Some("Restore from backup or inspect with sqlite integrity_check."),
        ),
        Err(error) => IntegrityDiagnosticCheck::error(
            "sqlite_integrity",
            format!("Failed to run SQLite integrity_check: {error}"),
            Some("ee doctor --json"),
        ),
    }
}

fn check_sqlite_master_row_order_from_result(
    result: Result<SqliteMasterRowOrderCheckResult, crate::db::DbError>,
) -> IntegrityDiagnosticCheck {
    match result {
        Ok(SqliteMasterRowOrderCheckResult { passed: true, .. }) => IntegrityDiagnosticCheck::ok(
            "sqlite_master_row_order",
            "sqlite_master row order is compatible with stock SQLite.",
        ),
        Ok(SqliteMasterRowOrderCheckResult { issues, .. }) => {
            let preview = issues
                .iter()
                .take(3)
                .map(crate::db::SqliteMasterRowOrderIssue::summary)
                .collect::<Vec<_>>()
                .join("; ");
            IntegrityDiagnosticCheck::warning(
                "sqlite_master_row_order",
                format!(
                    "sqlite_master has {} stock-SQLite compatibility issue(s): {preview}.",
                    issues.len()
                ),
                Some("ee backup create --workspace ."),
            )
        }
        Err(error) => IntegrityDiagnosticCheck::warning(
            "sqlite_master_row_order",
            format!("Could not inspect sqlite_master row order: {error}"),
            Some("ee diag integrity --json"),
        ),
    }
}

fn check_sqlite_master_row_order(connection: &DbConnection) -> IntegrityDiagnosticCheck {
    check_sqlite_master_row_order_from_result(connection.check_sqlite_master_row_order())
}

fn check_foreign_keys(connection: &DbConnection) -> IntegrityDiagnosticCheck {
    match connection.check_foreign_keys() {
        Ok(ForeignKeyCheckResult { passed: true, .. }) => IntegrityDiagnosticCheck::ok(
            "foreign_keys",
            "SQLite foreign_key_check returned no violations.",
        ),
        Ok(ForeignKeyCheckResult { violations, .. }) => IntegrityDiagnosticCheck::error(
            "foreign_keys",
            format!(
                "SQLite foreign_key_check reported {} violation(s).",
                violations.len()
            ),
            Some("Inspect foreign_key_check output before further writes."),
        ),
        Err(error) => IntegrityDiagnosticCheck::error(
            "foreign_keys",
            format!("Failed to run SQLite foreign_key_check: {error}"),
            Some("ee doctor --json"),
        ),
    }
}

fn check_reference_integrity(report: &ReferenceIntegrityReport) -> IntegrityDiagnosticCheck {
    if report.is_clean() {
        IntegrityDiagnosticCheck::ok(
            "reference_integrity",
            "Link and pack references are internally consistent.",
        )
    } else {
        IntegrityDiagnosticCheck::warning(
            "reference_integrity",
            format!(
                "Detected {} link/pack reference integrity issue(s).",
                report.issue_count
            ),
            Some("ee diag integrity --json"),
        )
    }
}

fn check_provenance_sample(
    report: &ProvenanceSampleVerificationReport,
) -> IntegrityDiagnosticCheck {
    if report.is_clean() {
        IntegrityDiagnosticCheck::ok(
            "provenance_sample",
            format!(
                "Sampled {} memory provenance chain(s); all matched.",
                report.checked_count
            ),
        )
    } else {
        IntegrityDiagnosticCheck::warning(
            "provenance_sample",
            format!(
                "Sampled provenance found {} missing and {} mismatched chain hash(es).",
                report.missing_count, report.mismatch_count
            ),
            Some("ee diag integrity --create-canary --json"),
        )
    }
}

fn maybe_create_canary(
    connection: &DbConnection,
    options: &IntegrityDiagnosticsOptions,
) -> IntegrityCanaryReport {
    if !options.create_canary {
        return IntegrityCanaryReport::not_requested();
    }

    match connection.get_memory(INTEGRITY_CANARY_MEMORY_ID) {
        Ok(Some(memory)) if memory.workspace_id != options.workspace_id => IntegrityCanaryReport {
            requested: true,
            dry_run: options.dry_run,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::Failed,
            message: "The store's existing integrity canary belongs to another workspace."
                .to_owned(),
            repair: None,
        },
        Ok(existing) if options.dry_run => IntegrityCanaryReport {
            requested: true,
            dry_run: true,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::DryRun,
            message: if existing.is_some() {
                "Integrity canary memory already exists.".to_string()
            } else {
                "Would create the integrity canary memory.".to_string()
            },
            repair: None,
        },
        Ok(Some(_)) => IntegrityCanaryReport {
            requested: true,
            dry_run: false,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::AlreadyExists,
            message: "Integrity canary memory already exists.".to_string(),
            repair: None,
        },
        Ok(None) => insert_canary_memory(connection, &options.workspace_id),
        Err(error) => IntegrityCanaryReport {
            requested: true,
            dry_run: options.dry_run,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::Failed,
            message: format!("Could not check for existing canary memory: {error}"),
            repair: Some("ee diag integrity --json"),
        },
    }
}

fn insert_canary_memory(connection: &DbConnection, workspace_id: &str) -> IntegrityCanaryReport {
    let input = CreateMemoryInput {
        workspace_id: workspace_id.to_string(),
        level: "semantic".to_string(),
        kind: "fact".to_string(),
        content: INTEGRITY_CANARY_CONTENT.to_string(),
        workflow_id: None,
        confidence: TrustClass::AgentAssertion.initial_confidence(),
        utility: 0.0,
        importance: 0.0,
        provenance_uri: Some("ee://diag/integrity/canary/v1".to_string()),
        trust_class: TrustClass::AgentAssertion.as_str().to_string(),
        trust_subclass: Some("integrity-canary".to_string()),
        tags: vec!["ee-canary".to_string(), "integrity".to_string()],
        valid_from: None,
        valid_to: None,
    };

    match connection.insert_memory(INTEGRITY_CANARY_MEMORY_ID, &input) {
        Ok(()) => IntegrityCanaryReport {
            requested: true,
            dry_run: false,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::Created,
            message: "Created integrity canary memory.".to_string(),
            repair: None,
        },
        Err(error) => IntegrityCanaryReport {
            requested: true,
            dry_run: false,
            memory_id: INTEGRITY_CANARY_MEMORY_ID,
            status: IntegrityCanaryStatus::Failed,
            message: format!("Failed to create integrity canary memory: {error}"),
            repair: Some("ee diag integrity --json"),
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencySource {
    pub kind: &'static str,
    pub version: &'static str,
    pub path: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencyFeatureProfile {
    pub default_features: bool,
    pub features: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencyOptionalFeatureProfile {
    pub name: &'static str,
    pub features: &'static [&'static str],
    pub status: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencyBlockedFeature {
    pub name: &'static str,
    pub forbidden_crates: &'static [&'static str],
    pub action: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencyContractEntry {
    pub name: &'static str,
    pub kind: &'static str,
    pub owning_surface: &'static str,
    pub status: &'static str,
    pub enabled_by_default: bool,
    pub source: DependencySource,
    pub default_feature_profile: DependencyFeatureProfile,
    pub optional_feature_profiles: &'static [DependencyOptionalFeatureProfile],
    pub blocked_features: &'static [DependencyBlockedFeature],
    pub forbidden_transitive_dependencies: &'static [&'static str],
    pub minimum_smoke_test: &'static str,
    pub degradation_code: &'static str,
    pub status_fields: &'static [&'static str],
    pub diagnostic_command: &'static str,
    pub release_pin_decision: &'static str,
}

impl DependencyContractEntry {
    #[must_use]
    pub fn has_default_forbidden_transitives(self) -> bool {
        self.enabled_by_default
            && self
                .forbidden_transitive_dependencies
                .iter()
                .any(|candidate| FORBIDDEN_CRATES.contains(candidate))
    }

    #[must_use]
    pub fn readiness(self) -> &'static str {
        match (self.status, self.enabled_by_default) {
            ("accepted_default", true) | ("accepted_external", true) => "ready",
            ("optional_feature_gated", false) => "feature_gated",
            ("planned_not_linked", false) => "not_linked",
            _ => "review_required",
        }
    }

    #[must_use]
    pub fn is_franken_health_dependency(self) -> bool {
        matches!(
            self.name,
            "asupersync"
                | "frankensqlite"
                | "sqlmodel_rust"
                | "frankensearch"
                | "franken_networkx"
                | "franken_agent_detection"
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DependencyDriftPolicy {
    pub cargo_update_dry_run: &'static str,
    pub fail_conditions: &'static [&'static str],
    pub runtime_diagnostic_owner: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DependencyDiagnosticsSummary {
    pub total_dependencies: usize,
    pub accepted_default_count: usize,
    pub accepted_external_count: usize,
    pub optional_feature_gated_count: usize,
    pub planned_not_linked_count: usize,
    pub default_enabled_count: usize,
    pub forbidden_default_hit_count: usize,
    pub blocked_feature_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DependencyDiagnosticsReport {
    pub version: &'static str,
    pub schema: &'static str,
    pub matrix_revision: u32,
    pub source_bead: &'static str,
    pub source_plan_item: &'static str,
    pub default_feature_profile: &'static str,
    pub forbidden_crates: &'static [&'static str],
    pub entries: &'static [DependencyContractEntry],
    pub drift_policy: DependencyDriftPolicy,
    pub summary: DependencyDiagnosticsSummary,
}

impl DependencyDiagnosticsReport {
    #[must_use]
    pub fn gather() -> Self {
        let entries = DEPENDENCY_CONTRACT_ENTRIES;
        Self {
            version: env!("CARGO_PKG_VERSION"),
            schema: DEPENDENCY_DIAGNOSTICS_SCHEMA_V1,
            matrix_revision: DEPENDENCY_MATRIX_REVISION,
            source_bead: DEPENDENCY_MATRIX_SOURCE_BEAD,
            source_plan_item: DEPENDENCY_MATRIX_SOURCE_PLAN_ITEM,
            default_feature_profile: DEPENDENCY_MATRIX_DEFAULT_FEATURE_PROFILE,
            forbidden_crates: FORBIDDEN_CRATES,
            entries,
            drift_policy: DEPENDENCY_DRIFT_POLICY,
            summary: DependencyDiagnosticsSummary::from_entries(entries),
        }
    }
}

impl DependencyDiagnosticsSummary {
    #[must_use]
    pub fn from_entries(entries: &[DependencyContractEntry]) -> Self {
        Self {
            total_dependencies: entries.len(),
            accepted_default_count: count_status(entries, "accepted_default"),
            accepted_external_count: count_status(entries, "accepted_external"),
            optional_feature_gated_count: count_status(entries, "optional_feature_gated"),
            planned_not_linked_count: count_status(entries, "planned_not_linked"),
            default_enabled_count: entries
                .iter()
                .filter(|entry| entry.enabled_by_default)
                .count(),
            forbidden_default_hit_count: entries
                .iter()
                .filter(|entry| entry.has_default_forbidden_transitives())
                .count(),
            blocked_feature_count: entries
                .iter()
                .map(|entry| entry.blocked_features.len())
                .sum(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrankenHealthSummary {
    pub total_dependencies: usize,
    pub ready_count: usize,
    pub feature_gated_count: usize,
    pub not_linked_count: usize,
    pub default_enabled_count: usize,
    pub local_source_count: usize,
    pub forbidden_default_hit_count: usize,
    pub blocked_feature_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrankenDependencyHealth {
    pub name: &'static str,
    pub owning_surface: &'static str,
    pub status: &'static str,
    pub readiness: &'static str,
    pub enabled_by_default: bool,
    pub source: DependencySource,
    pub default_feature_profile: DependencyFeatureProfile,
    pub blocked_features: &'static [DependencyBlockedFeature],
    pub forbidden_transitive_dependencies: &'static [&'static str],
    pub degradation_code: &'static str,
    pub diagnostic_command: &'static str,
    pub minimum_smoke_test: &'static str,
    pub release_pin_decision: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrankenHealthReport {
    pub version: &'static str,
    pub schema: &'static str,
    pub healthy: bool,
    pub summary: FrankenHealthSummary,
    pub dependencies: Vec<FrankenDependencyHealth>,
}

impl FrankenHealthReport {
    #[must_use]
    pub fn gather() -> Self {
        let dependencies: Vec<FrankenDependencyHealth> = DEPENDENCY_CONTRACT_ENTRIES
            .iter()
            .copied()
            .filter(|entry| entry.is_franken_health_dependency())
            .map(FrankenDependencyHealth::from_entry)
            .collect();
        let summary = FrankenHealthSummary::from_dependencies(&dependencies);
        let healthy = summary.forbidden_default_hit_count == 0 && summary.not_linked_count == 0;

        Self {
            version: env!("CARGO_PKG_VERSION"),
            schema: FRANKEN_HEALTH_SCHEMA_V1,
            healthy,
            summary,
            dependencies,
        }
    }
}

impl FrankenDependencyHealth {
    #[must_use]
    pub fn from_entry(entry: DependencyContractEntry) -> Self {
        Self {
            name: entry.name,
            owning_surface: entry.owning_surface,
            status: entry.status,
            readiness: entry.readiness(),
            enabled_by_default: entry.enabled_by_default,
            source: entry.source,
            default_feature_profile: entry.default_feature_profile,
            blocked_features: entry.blocked_features,
            forbidden_transitive_dependencies: entry.forbidden_transitive_dependencies,
            degradation_code: entry.degradation_code,
            diagnostic_command: entry.diagnostic_command,
            minimum_smoke_test: entry.minimum_smoke_test,
            release_pin_decision: entry.release_pin_decision,
        }
    }
}

impl FrankenHealthSummary {
    #[must_use]
    pub fn from_dependencies(dependencies: &[FrankenDependencyHealth]) -> Self {
        Self {
            total_dependencies: dependencies.len(),
            ready_count: dependencies
                .iter()
                .filter(|dependency| dependency.readiness == "ready")
                .count(),
            feature_gated_count: dependencies
                .iter()
                .filter(|dependency| dependency.readiness == "feature_gated")
                .count(),
            not_linked_count: dependencies
                .iter()
                .filter(|dependency| dependency.readiness == "not_linked")
                .count(),
            default_enabled_count: dependencies
                .iter()
                .filter(|dependency| dependency.enabled_by_default)
                .count(),
            local_source_count: dependencies
                .iter()
                .filter(|dependency| {
                    matches!(dependency.source.kind, "path_dependency" | "path_patch")
                })
                .count(),
            forbidden_default_hit_count: dependencies
                .iter()
                .filter(|dependency| {
                    dependency.enabled_by_default
                        && dependency
                            .forbidden_transitive_dependencies
                            .iter()
                            .any(|candidate| FORBIDDEN_CRATES.contains(candidate))
                })
                .count(),
            blocked_feature_count: dependencies
                .iter()
                .map(|dependency| dependency.blocked_features.len())
                .sum(),
        }
    }
}

fn check_runtime() -> CheckResult {
    runtime_check_result(build_cli_runtime().map(drop))
}

fn runtime_check_result(result: crate::core::RuntimeResult<()>) -> CheckResult {
    match result {
        Ok(()) => CheckResult::ok("runtime", "Asupersync runtime initialized successfully."),
        Err(error) => CheckResult::error(
            "runtime",
            format!("Asupersync runtime initialization failed: {error}"),
            error_codes::RUNTIME_UNAVAILABLE,
        ),
    }
}

fn check_ee_install_path() -> CheckResult {
    let options = super::install::InstallCheckOptions {
        offline: true,
        ..Default::default()
    };
    let report = super::install::check_install(&options);
    ee_install_path_check_from_report(&report)
}

fn ee_install_path_check_from_report(report: &crate::models::InstallCheckReport) -> CheckResult {
    let findings = report
        .findings
        .iter()
        .filter(|finding| ee_install_path_finding_is_doctor_advisory(finding.code))
        .collect::<Vec<_>>();

    if findings.is_empty() {
        return CheckResult::ok(
            "ee_install_path",
            format!(
                "ee install posture is advisory-only and local: {}, PATH status {}, no shadowed or stale ee binary detected.",
                ee_install_path_version_summary(report),
                report.path.status.as_str()
            ),
        )
        .advisory();
    }

    let finding_summary = findings
        .iter()
        .take(3)
        .map(|finding| format!("{}: {}", finding.code.as_str(), finding.message))
        .collect::<Vec<_>>()
        .join("; ");
    let omitted = findings.len().saturating_sub(3);
    let finding_summary = if omitted == 0 {
        finding_summary
    } else {
        format!("{finding_summary}; {omitted} additional install advisory finding(s) omitted")
    };

    CheckResult {
        name: "ee_install_path",
        severity: CheckSeverity::Warning,
        message: format!(
            "Advisory-only ee install posture needs attention: {finding_summary}. {}; PATH status {}; {}. This check uses only local PATH/source evidence and performs no network lookup.",
            ee_install_path_version_summary(report),
            report.path.status.as_str(),
            ee_install_path_binary_summary(report)
        ),
        error_code: None,
        repair: Some(
            "Run `ee install check --json --offline` and fix PATH ordering or adopt a verified release artifact; do not use local Cargo.",
        ),
        tier: CheckTier::Advisory,
        fix_evidence: None,
    }
}

fn ee_install_path_finding_is_doctor_advisory(code: crate::models::InstallFindingCode) -> bool {
    use crate::models::InstallFindingCode;
    matches!(
        code,
        InstallFindingCode::BinaryNotOnPath
            | InstallFindingCode::CurrentBinaryShadowed
            | InstallFindingCode::DuplicatePathBinary
            | InstallFindingCode::InstalledBinaryStale
            | InstallFindingCode::InstalledVersionUnknown
            | InstallFindingCode::PathBinaryVersionMismatch
    )
}

fn ee_install_path_binary_summary(report: &crate::models::InstallCheckReport) -> String {
    if report.path.binaries.is_empty() {
        return "No ee binary was found on PATH".to_owned();
    }

    let rendered = report
        .path
        .binaries
        .iter()
        .take(4)
        .map(|binary| {
            let version = binary.version.as_deref().map_or_else(
                || {
                    format!(
                        "version {}",
                        binary.version_status.as_deref().unwrap_or("unknown")
                    )
                },
                |version| format!("version {version}"),
            );
            let current = if binary.is_current_binary {
                ", current process"
            } else {
                ""
            };
            format!("#{} {} ({version}{current})", binary.ordinal, binary.path)
        })
        .collect::<Vec<_>>()
        .join("; ");
    let omitted = report.path.binaries.len().saturating_sub(4);
    if omitted == 0 {
        format!("PATH ee binaries: {rendered}")
    } else {
        format!(
            "PATH ee binaries: {rendered}; {omitted} additional PATH ee binary/binaries omitted"
        )
    }
}

fn ee_install_path_version_summary(report: &crate::models::InstallCheckReport) -> String {
    let source = &report.freshness.source_version;
    let installed = &report.freshness.installed_version;
    format!(
        "running version {}; local source version {} via {}{}; installed/current version {} via {}{}; freshness {}",
        report.version,
        source.version.as_deref().unwrap_or("unknown"),
        source.source,
        source
            .path
            .as_deref()
            .map(|path| format!(" at {path}"))
            .unwrap_or_default(),
        installed.version.as_deref().unwrap_or("unknown"),
        installed.source,
        installed
            .path
            .as_deref()
            .map(|path| format!(" at {path}"))
            .unwrap_or_default(),
        report.freshness.verdict.as_str()
    )
}

fn check_workspace(workspace_path: Option<&Path>) -> CheckResult {
    let Some(workspace_path) = workspace_path else {
        return CheckResult::warning(
            "workspace",
            "No workspace path was provided for inspection.",
            error_codes::WORKSPACE_NOT_SPECIFIED,
        );
    };

    if !workspace_path.join(".ee").exists() {
        return CheckResult::warning(
            "workspace",
            format!(
                "Selected workspace has no .ee state at {}.",
                workspace_path.display()
            ),
            error_codes::WORKSPACE_NOT_SPECIFIED,
        );
    }

    // bd-bigu7: CONFIG_PARSE_ERROR's first production emitter, which is what
    // makes `fix_workspace_config_malformed_toml` (doctor_fixers.rs:309)
    // reachable. That fixer and its quarantine op shipped with no detector, so
    // a repair existed for a fault nothing could report.
    //
    // Folded into this check rather than added to the `checks` vec: a new row
    // would change all four doctor goldens, and a broken config IS a property
    // of the workspace, which is what this check already reports on.
    //
    // The read goes through `read_workspace_config_contents`, never a direct
    // open: that helper already refuses symlinked paths and caps the read, so
    // a peer-planted giant or symlinked `.ee/config.toml` cannot turn
    // `ee doctor` into the attack.
    //
    // `Ok(None)` means absent, symlinked, or not-a-file, and MUST stay
    // silent. `.ee/config.toml` is OPTIONAL -- `ee init` never writes one --
    // so reporting its absence would fire on every correctly initialized
    // workspace. That is also why CONFIG_FILE_NOT_FOUND gets no emitter here.
    let config_path = workspace_path.join(".ee").join("config.toml");
    match crate::config::read_workspace_config_contents(workspace_path) {
        Ok(Some(contents)) => {
            use crate::config::{ConfigFile, ConfigParseError};
            match ConfigFile::parse(&contents) {
                Err(ConfigParseError::Toml { message }) => {
                    return CheckResult::error(
                        "workspace",
                        format!(
                            "Workspace config at {} is not valid TOML: {message}",
                            config_path.display()
                        ),
                        error_codes::CONFIG_PARSE_ERROR,
                    );
                }
                Err(ConfigParseError::RetiredKey { key, migration }) => {
                    if let Some(section) = crate::config::file::policy_section(&key) {
                        return CheckResult::error(
                            "workspace",
                            format!(
                                "Workspace config at {} has an invalid setting in [{section}]. Review this section and validate the corrected file with ee config show.",
                                config_path.display()
                            ),
                            error_codes::CONFIG_INVALID_VALUE,
                        );
                    }
                    let summary = evidence::retired_config_rewrite_summary(&key, migration);
                    return CheckResult::error(
                        "workspace",
                        format!(
                            "Workspace config at {} uses retired key `{key}` and requires a format-preserving update: {summary}",
                            config_path.display()
                        ),
                        error_codes::CONFIG_ATOMIC_REWRITE_NEEDED,
                    )
                    .with_fix_evidence(evidence::config_atomic_rewrite_evidence(
                        workspace_path,
                        &config_path,
                        &contents,
                        &key,
                        migration,
                    ));
                }
                Err(
                    ConfigParseError::InvalidType { key, .. }
                    | ConfigParseError::InvalidValue { key, .. }
                    | ConfigParseError::UnknownKey { key, .. },
                ) => {
                    // An unknown key or rejected value may be private. Only the
                    // recognized section name belongs in the diagnostic.
                    if let Some(section) = crate::config::file::policy_section(&key) {
                        return CheckResult::error(
                            "workspace",
                            format!(
                                "Workspace config at {} has an invalid setting in [{section}]. Review this section and validate the corrected file with ee config show.",
                                config_path.display()
                            ),
                            error_codes::CONFIG_INVALID_VALUE,
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(None) => {}
        // Only a successful read followed by a TOML syntax error may authorize
        // quarantine. Access failures, invalid UTF-8 and the bounded-read cap
        // do not establish malformed TOML and must preserve the existing file.
        Err(error) => {
            return CheckResult::error(
                "workspace",
                format!(
                    "Workspace config at {} could not be read: {error}. Preserve the file and resolve the read failure before retrying; automatic quarantine is unavailable.",
                    config_path.display()
                ),
                error_codes::CONFIG_UNAVAILABLE,
            );
        }
    }

    CheckResult::ok(
        "workspace",
        format!("Workspace inspected at {}.", workspace_path.display()),
    )
}

fn check_state_directory_permissions(workspace_path: Option<&Path>) -> CheckResult {
    check_private_state_permissions(workspace_path, "state_directory_permissions", None)
}

fn check_state_file_permissions(workspace_path: Option<&Path>) -> CheckResult {
    check_private_state_permissions(workspace_path, "state_file_permissions", Some("ee.db"))
}

/// Inspect only the canonical state directory and database. Metadata probes
/// reject symlinks at either component, and never open the database.
/// Missing state is diagnosed by the workspace/database checks; it is not a
/// permission finding and must not manufacture a chmod target.
#[cfg(unix)]
fn check_private_state_permissions(
    workspace_path: Option<&Path>,
    check_name: &'static str,
    file_name: Option<&str>,
) -> CheckResult {
    use std::os::unix::fs::PermissionsExt;

    let Some(workspace_path) = workspace_path else {
        return CheckResult::ok(
            check_name,
            "No workspace selected; permission inspection skipped.",
        );
    };
    let state_directory = workspace_path.join(".ee");
    let unavailable = |path: &Path, reason: &str| {
        CheckResult::warning(
            check_name,
            format!(
                "Cannot safely inspect private state permissions at {}: {reason}. No automatic permission repair is offered.",
                path.display()
            ),
            error_codes::STATE_PERMISSIONS_UNAVAILABLE,
        )
    };
    let absent = |path: &Path| {
        CheckResult::ok(
            check_name,
            format!(
                "{} is absent; permission inspection skipped.",
                path.display()
            ),
        )
    };
    let directory_metadata = match std::fs::symlink_metadata(&state_directory) {
        Ok(metadata) if metadata.is_dir() => metadata,
        Ok(_) => {
            return unavailable(
                &state_directory,
                "expected a directory, not a symlink or other entry",
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return absent(&state_directory);
        }
        Err(error) => return unavailable(&state_directory, &error.to_string()),
    };
    let (path, metadata) = match file_name {
        Some(file_name) => {
            let path = state_directory.join(file_name);
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => metadata,
                Ok(_) => {
                    return unavailable(
                        &path,
                        "expected a regular file, not a symlink or other entry",
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return absent(&path),
                Err(error) => return unavailable(&path, &error.to_string()),
            };
            (path, metadata)
        }
        None => (state_directory, directory_metadata),
    };
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & 0o077 != 0 {
        return CheckResult::warning(
            check_name,
            format!(
                "Private state at {} has mode {mode:04o}, granting group or other users access. Opt-in repair removes those permissions without adding owner permissions.",
                path.display()
            ),
            error_codes::STATE_PERMISSIONS_TOO_PERMISSIVE,
        );
    }
    CheckResult::ok(
        check_name,
        format!(
            "Private state at {} grants no group or other permissions.",
            path.display()
        ),
    )
}

#[cfg(not(unix))]
fn check_private_state_permissions(
    _workspace_path: Option<&Path>,
    check_name: &'static str,
    _file_name: Option<&str>,
) -> CheckResult {
    CheckResult::ok(
        check_name,
        "Unix state permissions are not inspected on this platform.",
    )
}

#[path = "doctor_database_failure.rs"]
mod database_failure;
#[path = "doctor_evidence.rs"]
mod evidence;

pub(crate) use evidence::revalidate_fix_evidence;

fn database_resolution_failure(
    error: &crate::core::config_surface::ConfigSurfaceError,
) -> &'static str {
    if crate::core::config_surface::is_git_tracked_store_refusal(error).is_some() {
        "Refusing to inspect a git-tracked workspace database or sidecar. Review the store before explicitly selecting a trusted database."
    } else {
        "Database path resolution failed. Check the storage configuration and filesystem boundary before retrying."
    }
}

pub(super) fn doctor_database_path(
    workspace_path: &Path,
) -> Result<PathBuf, (ErrorCode, &'static str)> {
    crate::core::config_surface::resolve_workspace_database_path(workspace_path, None).map_err(
        |error| {
            // Project config is refused before a database is selected when
            // .ee is a link. Distinguish a dangling directory using metadata
            // alone, without probing a guessed database under that link.
            let store = workspace_path.join(".ee");
            if let crate::core::config_surface::ConfigSurfaceError::Read { path, source } = &error
                && source.kind() == std::io::ErrorKind::PermissionDenied
                && *path == store.join("config.toml")
                && store.is_symlink()
            {
                if matches!(store.try_exists(), Ok(false)) {
                    return (
                        error_codes::DATABASE_NOT_FOUND,
                        "The workspace store directory is a dangling symbolic link. Preserve the link and review backups before recovery. Do not run ee init.",
                    );
                }
                return (
                    error_codes::DATABASE_UNAVAILABLE,
                    "The workspace store directory is a symbolic link. The database was left unopened.",
                );
            }
            (
                error_codes::DATABASE_UNAVAILABLE,
                database_resolution_failure(&error),
            )
        },
    )
}

fn check_database(workspace_path: Option<&Path>) -> CheckResult {
    let Some(workspace_path) = workspace_path else {
        return CheckResult::warning(
            "database",
            "Database could not be inspected without a workspace path.",
            error_codes::DATABASE_NOT_FOUND,
        );
    };
    let database_path = match doctor_database_path(workspace_path) {
        Ok(path) => path,
        Err((code, reason)) => {
            if code == error_codes::DATABASE_NOT_FOUND {
                let mut check = CheckResult::warning("database", reason, code);
                check.repair = Some("ee backup list --workspace .");
                return check;
            }
            return CheckResult::error("database", reason, code);
        }
    };
    if matches!(database_path.try_exists(), Ok(false)) {
        return missing_database_check(workspace_path, &database_path);
    }
    // bd-wswg0 / bd-xa6ud: a zero-byte file opens as a valid empty database and
    // would read as pending migrations, but it is a store whose data is gone; a
    // truncated file fails the open below only after touching its sidecars.
    // Judge both from the header, before any open, so this never writes to them.
    if let Some((code, reason)) = unreadable_database_file(&database_path) {
        let message = if code == error_codes::DATABASE_UNAVAILABLE {
            format!(
                "Database readiness check failed at {}: {reason}.",
                database_path.display()
            )
        } else if code == error_codes::DATABASE_EMPTY {
            empty_database_message(workspace_path, &database_path)
        } else {
            format!(
                "Database readiness check failed because {reason}. Preserve the file and its sidecars. Inspect backups with ee backup list --workspace ."
            )
        };
        return CheckResult::error("database", message, code);
    }

    if let Some(check) = check_database_write_lock(workspace_path, &database_path) {
        return check;
    }

    match DbConnection::open_file_read_only(&database_path) {
        Ok(connection) => {
            if let Err(error) = connection.ping() {
                return database_failure::check(&error);
            }
            match connection.needs_migration() {
                Ok(true) => {
                    let current_version = connection.schema_version().ok().flatten().unwrap_or(0);
                    let target_version = crate::db::MIGRATIONS
                        .last()
                        .map(|migration| format!("V{:03}", migration.version()))
                        .unwrap_or_else(|| "V000".to_owned());
                    CheckResult::warning(
                        "database",
                        "Database opened but schema migrations are pending.",
                        error_codes::MIGRATION_REQUIRED,
                    )
                    .with_fix_evidence(
                        super::doctor_fixers::FixEvidence::SchemaMigration {
                            current_version,
                            target_version,
                        },
                    )
                }
                Ok(false) => match crate::core::workspace::addressed_workspace_row(
                    &connection,
                    workspace_path,
                    &database_path,
                ) {
                    Ok(Some(_)) => match connection.check_sqlite_master_row_order() {
                        Ok(SqliteMasterRowOrderCheckResult {
                            passed: false,
                            issues,
                        }) => {
                            let preview = issues
                                .iter()
                                .take(3)
                                .map(crate::db::SqliteMasterRowOrderIssue::summary)
                                .collect::<Vec<_>>()
                                .join("; ");
                            let mut check = CheckResult::warning(
                                "database",
                                format!(
                                    "Database opened and schema is current at {}, but sqlite_master has {} stock-SQLite row-order compatibility issue(s): {preview}. Create a backup before rebuilding.",
                                    database_path.display(),
                                    issues.len()
                                ),
                                error_codes::DATABASE_CORRUPTED,
                            );
                            check.repair = Some("ee backup create --workspace .");
                            check
                        }
                        _ => CheckResult::ok(
                            "database",
                            format!(
                                "Database opened and schema is current at {}.",
                                database_path.display()
                            ),
                        ),
                    },
                    Ok(None) => CheckResult::warning(
                        "database",
                        format!(
                            "Database opened and schema is current at {}, but no workspace row matched this path. Writes may fail with FOREIGN KEY constraint failed.",
                            database_path.display()
                        ),
                        error_codes::WORKSPACE_ROW_MISSING,
                    ),
                    Err(error @ crate::models::DomainError::WorkspaceIdentityMismatch { .. }) => {
                        CheckResult::warning(
                            "database",
                            format!(
                                "{} Read recovery: {}",
                                error.message(),
                                error.repair().unwrap_or_default()
                            ),
                            error_codes::WORKSPACE_IDENTITY_MISMATCH,
                        )
                    }
                    Err(error) => database_failure::check(&error),
                },
                Err(error) => database_failure::check(&error),
            }
        }
        Err(error) => database_failure::check(&error),
    }
}

/// Observe the existing writer lock without entering the write-owner gate.
/// A diagnostic must not spend a writer's patience budget before it can tell
/// the operator why writes are blocked. The probe never creates a lock file,
/// advances its epoch, reclaims a holder, or changes database state.
#[cfg(unix)]
fn check_database_write_lock(workspace_path: &Path, database_path: &Path) -> Option<CheckResult> {
    match database_write_lock_held(workspace_path, database_path) {
        Ok(false) => None,
        Ok(true) => {
            let mut check = CheckResult::error(
                "database",
                "Database write lock is currently held by another writer; diagnostics did not wait for it. This is not evidence of data loss.",
                error_codes::DATABASE_LOCKED,
            );
            check.repair = Some(
                "Wait for the active writer to finish, then rerun `ee doctor --workspace . --json`; leave the database, sidecars and lock file in place",
            );
            Some(check)
        }
        Err(error) => Some(CheckResult::error(
            "database",
            format!("Database writer availability could not be inspected: {error}"),
            error_codes::DATABASE_UNAVAILABLE,
        )),
    }
}

#[cfg(not(unix))]
fn check_database_write_lock(_workspace_path: &Path, _database_path: &Path) -> Option<CheckResult> {
    // The Unix flock gate has no counterpart on this platform. The normal
    // read-only database inspection below retains its typed storage errors.
    None
}

#[cfg(unix)]
fn database_write_lock_held(workspace_path: &Path, database_path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    use rustix::fs::{FlockOperation, OFlags, flock};
    use rustix::io::Errno;

    // Canonicalize workspace aliases, but never follow a redirected store
    // directory or lock leaf. NONBLOCK also prevents a substituted FIFO from
    // turning the inspection itself into a hang.
    let canonical_workspace = workspace_path.canonicalize()?;
    let directory = match database_path.parent() {
        Some(parent) => {
            if let Ok(rel) = parent.strip_prefix(workspace_path) {
                canonical_workspace.join(rel)
            } else if let Ok(rel) = parent.strip_prefix(&canonical_workspace) {
                canonical_workspace.join(rel)
            } else {
                parent.to_path_buf()
            }
        }
        None => canonical_workspace.join(".ee"),
    };
    if !std::fs::symlink_metadata(&directory)?.file_type().is_dir() {
        return Err(std::io::Error::other(
            "store directory is not a real directory",
        ));
    }
    let path = directory.join("ee.write.lock");
    let expected = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !expected.file_type().is_file() {
        return Err(std::io::Error::other(
            "database write lock is not a regular file",
        ));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(&path)?;
    let opened = file.metadata()?;
    let current = std::fs::symlink_metadata(&path)?;
    if !opened.file_type().is_file()
        || !current.file_type().is_file()
        || expected.dev() != opened.dev()
        || expected.ino() != opened.ino()
        || current.dev() != opened.dev()
        || current.ino() != opened.ino()
    {
        return Err(std::io::Error::other(
            "database write lock changed during inspection",
        ));
    }
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(false),
        Err(error) if error == Errno::WOULDBLOCK || error == Errno::AGAIN => Ok(true),
        Err(error) => Err(error.into()),
    }
}

/// Reuse index readiness logic without its standalone write-capable open.
/// Both embedding and search diagnostics must remain available behind a held
/// writer, and inspecting a healthy store must not advance its writer epoch.
fn doctor_index_status(
    options: &IndexStatusOptions,
) -> Result<IndexStatusReport, IndexStatusError> {
    let connection = DbConnection::open_file_read_only(options.resolve_database_path())?;
    get_index_status_with_connection(options, Some(&connection))
}

/// Recheck at dispatch time too. A writer can create the store between the
/// missing-file probe and the manual fix, and exists() hides broken links.
pub(super) fn missing_store_recovery_reason(
    workspace_path: &Path,
    database_path: &Path,
) -> Option<&'static str> {
    match std::fs::symlink_metadata(database_path) {
        Ok(_) => Some("the store path is occupied and should be checked again"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            store_recovery_reason(workspace_path, database_path)
        }
        Err(_) => Some("the store path cannot be inspected"),
    }
}

/// Return the first reason to preserve state for review. Even an empty WAL
/// or an unreadable directory rules out assuming this is a fresh workspace.
/// Neither proves that user data was lost or that a backup is recoverable.
fn store_recovery_reason(workspace_path: &Path, database_path: &Path) -> Option<&'static str> {
    use std::io::ErrorKind::NotFound;

    let store = workspace_path.join(".ee");
    match std::fs::symlink_metadata(&store) {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == NotFound => {}
        _ => return Some("the workspace store directory cannot be inspected safely"),
    }
    // Append to the entire filename, including any non-UTF-8 components.
    // Never open a sidecar, follow its symlink, or replay it to classify it.
    for (suffix, reason) in [
        ("-wal", "a WAL sidecar remains"),
        ("-shm", "a shared-memory sidecar remains"),
        ("-journal", "a rollback journal remains"),
        ("-wal-cert", "a WAL certificate remains"),
        ("-wal-cert-head", "a WAL certificate head remains"),
        ("-fsqlite-ns-gate", "a database namespace gate remains"),
        ("-fsqlite-ns-use", "a database namespace record remains"),
        (".fsqlite-migration-state", "a migration record remains"),
    ] {
        let mut sidecar = database_path.as_os_str().to_owned();
        sidecar.push(suffix);
        match std::fs::symlink_metadata(sidecar) {
            Ok(_) => return Some(reason),
            Err(error) if error.kind() == NotFound => {}
            Err(_) => return Some("database sidecars cannot be inspected"),
        }
    }
    let Ok(index) = crate::core::config_surface::resolve_workspace_index_dir(
        workspace_path,
        Some(database_path),
        None,
    ) else {
        return Some("the configured search index path cannot be resolved");
    };
    let retained = index.with_added_extension("previous");
    let backups = store.join("backups");
    for (path, reason) in [
        (&retained, "a retained search index contains files"),
        (&index, "the search index contains files"),
        (&backups, "the backup directory contains files"),
    ] {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == NotFound => continue,
            Ok(metadata) if metadata.is_dir() => {}
            _ => return Some("the index or backup directory cannot be inspected safely"),
        }
        match std::fs::read_dir(path).and_then(|mut entries| entries.next().transpose()) {
            Ok(Some(_)) => return Some(reason),
            Ok(None) => {}
            Err(_) => return Some("the index or backup directory cannot be read"),
        }
    }
    let workspace = crate::config::workspace::canonical_workspace_root_or_lexical(workspace_path);
    if database_path != workspace.join(".ee/ee.db") {
        return Some("the selected store is outside the default database path");
    }
    numbered_index_recovery_reason(&retained)
}

/// Retention can leave gaps, including a missing unnumbered generation.
/// A numbered name warrants review even if its contents are unreadable.
/// Never open it or infer that it can be restored.
fn numbered_index_recovery_reason(retained: &Path) -> Option<&'static str> {
    let Some(parent) = retained.parent() else {
        return Some("the index location cannot be determined");
    };
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some("retained search indexes cannot be inspected"),
    };
    // Use the same directory scan budget as bounded index publication.
    for (position, entry) in entries.enumerate() {
        if position >= 512 {
            return Some("the retained search index scan was incomplete");
        }
        let Ok(entry) = entry else {
            return Some("retained search indexes cannot be inspected");
        };
        let path = entry.path();
        if path.file_stem() == retained.file_name()
            && path.extension().is_some_and(|suffix| {
                let bytes = suffix.as_encoded_bytes();
                bytes.len() >= 3 && bytes.iter().all(u8::is_ascii_digit)
            })
        {
            return Some("a numbered retained search index may remain");
        }
    }
    None
}

fn missing_database_check(workspace_path: &Path, database_path: &Path) -> CheckResult {
    let mut check = CheckResult::warning(
        "database",
        format!("Database file not found at {}.", database_path.display()),
        error_codes::DATABASE_NOT_FOUND,
    );
    if let Some(reason) = missing_store_recovery_reason(workspace_path, database_path) {
        check.message = format!(
            "Database unavailable at {}. Recovery review is needed because {reason}. Preserve the store and its sidecars together. Do not run ee init. Inspect backups with ee backup list --workspace .",
            database_path.display()
        );
        check.repair = Some("ee backup list --workspace .");
    }
    check
}

fn empty_database_message(workspace_path: &Path, database_path: &Path) -> String {
    let history = store_recovery_reason(workspace_path, database_path)
        .unwrap_or("ee cannot tell from a 0-byte file whether it ever held data");
    format!(
        "Database file {} is empty (0 bytes). Note that {history}. Preserve the file and its sidecars. Do not run ee init or a migration over it. Inspect backups with ee backup list --workspace .",
        database_path.display()
    )
}

/// Block dependent probes on an empty, visibly damaged or lost store.
/// Judge damage from the length and 100-byte SQLite header (bd-xa6ud, bd-wswg0).
/// Opening it, even read-only, writes its sidecars (`-wal`, `-shm`,
/// `-fsqlite-ns-use`) and can initialise a 0-byte file, so every check that
/// would open the store must consult this first and stay away when it answers.
/// A fresh workspace retains its ordinary setup checks. If there are signs
/// of a prior store, do not report a missing index or zero WAL bytes just
/// because the engine cannot inspect them without the main database.
pub(crate) fn database_unreadable(workspace_path: &Path) -> Option<(ErrorCode, String)> {
    probe_database_path(workspace_path).err()
}

// Return the exact path we checked so dependent probes never re-resolve it
// through a best-effort default after a refusal or a configuration change.
fn probe_database_path(workspace_path: &Path) -> Result<PathBuf, (ErrorCode, String)> {
    let database_path =
        doctor_database_path(workspace_path).map_err(|(code, reason)| (code, reason.to_owned()))?;
    if matches!(database_path.try_exists(), Ok(false)) {
        if let Some(reason) = missing_store_recovery_reason(workspace_path, &database_path) {
            return Err((
                error_codes::DATABASE_NOT_FOUND,
                format!("the database is unavailable and {reason}"),
            ));
        }
    } else if let Some(failure) = unreadable_database_file(&database_path) {
        return Err(failure);
    }
    Ok(database_path)
}

pub(crate) fn unreadable_database_file(database_path: &Path) -> Option<(ErrorCode, String)> {
    use std::io::Read as _;

    // Match the engine's path policy before interpreting any bytes. A
    // redirected or unreadable path tells us nothing about store integrity.
    let unavailable = |reason| Some((error_codes::DATABASE_UNAVAILABLE, reason));
    match super::path_safety::path_has_symlink_component(database_path) {
        Ok(true) => return unavailable("the database path traverses a symbolic link".to_owned()),
        Err(error) => return unavailable(format!("cannot inspect the database path: {error}")),
        Ok(false) => {}
    }
    let metadata = match std::fs::symlink_metadata(database_path) {
        Ok(metadata) => metadata,
        Err(error) => return unavailable(format!("cannot inspect the database file: {error}")),
    };
    if !metadata.is_file() {
        return unavailable("the database path is not a regular file".to_owned());
    }
    let len = metadata.len();
    if len == 0 {
        return Some((
            error_codes::DATABASE_EMPTY,
            "the database is empty (0 bytes)".to_owned(),
        ));
    }
    if len < 100 {
        return Some((
            error_codes::DATABASE_CORRUPTED,
            format!("the database is {len} bytes, shorter than its 100-byte header"),
        ));
    }
    let mut header = [0_u8; 100];
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        use rustix::fs::OFlags;
        // A link or FIFO substituted after the metadata check must not
        // redirect the header read or block the entire report.
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    if let Err(error) = options
        .open(database_path)
        .and_then(|mut file| file.read_exact(&mut header))
    {
        return unavailable(format!("cannot read the database header: {error}"));
    }
    if &header[..16] != b"SQLite format 3\0" {
        return Some((
            error_codes::DATABASE_CORRUPTED,
            "the database does not start with the SQLite file header".to_owned(),
        ));
    }
    let page_size = match u16::from_be_bytes([header[16], header[17]]) {
        1 => 65_536_u32,
        size if size >= 512 && size.is_power_of_two() => u32::from(size),
        size => {
            return Some((
                error_codes::DATABASE_CORRUPTED,
                format!("the SQLite file header encodes an invalid page size ({size})"),
            ));
        }
    };
    let word = |at: usize| {
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let (change_counter, header_pages, valid_for) = (word(24), word(28), word(92));
    if valid_for == change_counter && u64::from(header_pages) * u64::from(page_size) > len {
        return Some((
            error_codes::DATABASE_CORRUPTED,
            format!(
                "the database is truncated: its header records {header_pages} pages of {page_size} bytes, but the file holds {len} bytes"
            ),
        ));
    }
    // Reject redirects and inconsistent WALs before an engine open can
    // create or recover a sidecar. A partial write may be transient, so leave
    // the store intact and do not infer corruption or recommend a reset.
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut path = database_path.as_os_str().to_owned();
        path.push(suffix);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_file() => {
                return unavailable(format!("the {suffix} sidecar is not a regular file"));
            }
            Ok(meta) if suffix == "-wal" && (1..32).contains(&meta.len()) => {
                return unavailable(format!(
                    "the WAL sidecar has an incomplete header ({} bytes). Preserve the store and retry after writers finish",
                    meta.len()
                ));
            }
            Ok(meta) if suffix == "-wal" && meta.len() >= 32 => {
                let mut wal_header = [0_u8; 32];
                if let Err(error) = options
                    .open(&path)
                    .and_then(|mut file| file.read_exact(&mut wal_header))
                {
                    return unavailable(format!("cannot read the WAL header: {error}"));
                }
                if let Err(reason) =
                    crate::db::validate_wal_layout(&wal_header, meta.len(), page_size)
                {
                    return unavailable(format!(
                        "{reason}. Preserve the store and retry after writers finish"
                    ));
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return unavailable(format!("cannot inspect the {suffix} sidecar: {error}"));
            }
        }
    }
    None
}

/// The search index cannot be judged while the database is empty or unreadable.
/// Report the database as the blocker instead of a missing index.
fn search_index_blocked_by_database((code, reason): (ErrorCode, String)) -> CheckResult {
    let mut check = CheckResult::warning(
        "search_index",
        format!("Search index not inspected: {reason}; see the database check."),
        code,
    );
    if code == error_codes::DATABASE_NOT_FOUND || code == error_codes::DATABASE_UNAVAILABLE {
        // Only the database check can recommend the next step when the
        // selected path is inaccessible or prior store evidence survives.
        check.repair = None;
    }
    check
}

/// Presence-only scan of the foreign embedding-config env vars (never reads a
/// value, so it is redaction-safe).
fn present_embedding_trap_env_vars() -> Vec<&'static str> {
    EmbeddingTrapEnvVar::all()
        .iter()
        .copied()
        .filter(|var| var.is_present())
        .map(EmbeddingTrapEnvVar::name)
        .collect()
}

/// Build the "EMBEDDING_MODEL is set but ee ignores it" disclosure note, or
/// `None` when no foreign embedding-config var is present.
fn embedding_env_trap_note(trap_present: &[&str], mode: &str) -> Option<String> {
    if trap_present.is_empty() {
        return None;
    }
    let names = trap_present.join(", ");
    let pronoun = if trap_present.len() == 1 {
        "it"
    } else {
        "them"
    };
    Some(format!(
        "Note: {names} set but ee does not consume {pronoun} — ee uses its own bundled local embedder (current retrieval mode: {mode})."
    ))
}

/// Render the advisory embedding-posture check from already-resolved posture
/// facts. Pure and deterministic (no DB, no env) so the rendering is unit
/// testable; the `*_present` trap list is injected by the caller.
///
/// Always [`CheckTier::Advisory`] — it discloses the active retrieval mode and
/// the env trap but MUST NOT flip the top-line memory-health verdict (per the
/// doctor-health tiering leaf, bd-1et0v.12). Semantic-ready is `Ok` (info);
/// hash fallback and pending first-use downloads are `Warning` (still advisory).
fn embedding_posture_check_result(
    readiness: SemanticReadiness,
    mode: &str,
    fast_model_id: &str,
    fast_dimension: usize,
    deterministic: bool,
    trap_present: &[&str],
) -> CheckResult {
    let trap_note = embedding_env_trap_note(trap_present, mode);
    let mut check = if let Some(degradation) = readiness.degradation() {
        CheckResult {
            name: "embedding_posture",
            severity: CheckSeverity::Warning,
            message: format!(
                "{} Active embedding mode: {mode} ({fast_model_id}, {fast_dimension}d). Degraded code: {}.",
                degradation.message, degradation.code
            ),
            error_code: None,
            repair: Some(degradation.repair),
            tier: CheckTier::Advisory,
            fix_evidence: None,
        }
    } else if readiness == SemanticReadiness::Available {
        let determinism = if deterministic { ", deterministic" } else { "" };
        let message = format!(
            "Semantic retrieval: ready ({mode}, {fast_model_id}, {fast_dimension}d{determinism}). Inspect the active mode with `ee model status` / `ee index status`."
        );
        CheckResult::ok("embedding_posture", message)
    } else if readiness == SemanticReadiness::Pending
        && mode == EMBEDDING_POSTURE_MODE_NEURAL_LOCAL_PENDING
    {
        let message = format!(
            "Semantic retrieval: bundled neural model pending first-use download (mode={mode}, {fast_model_id}, {fast_dimension}d). This is degraded-but-improving and is not deterministic-hash fallback."
        );
        CheckResult {
            name: "embedding_posture",
            severity: CheckSeverity::Warning,
            message,
            error_code: None,
            repair: Some(
                "Run an embedding operation or pre-download the bundled model with `ee model fetch`; EE_EMBED_DOWNLOAD=off prohibits network downloads while retaining verified local models, with deterministic hash/lexical fallback only when none exists.",
            ),
            tier: CheckTier::Advisory,
            fix_evidence: None,
        }
    } else if readiness == SemanticReadiness::Pending {
        CheckResult {
            name: "embedding_posture",
            severity: CheckSeverity::Warning,
            message: format!(
                "Semantic retrieval: remote model dimensions have not been probed (mode={mode}, {fast_model_id}). Model availability is pending inspection."
            ),
            error_code: None,
            repair: Some(
                "Inspect the remote endpoint with `ee model status`, then run `ee index rebuild --workspace .` to probe dimensions and embed the corpus.",
            ),
            tier: CheckTier::Advisory,
            fix_evidence: None,
        }
    } else {
        CheckResult::ok(
            "embedding_posture",
            format!(
                "Semantic retrieval: local model activation is unconfirmed (mode={mode}, {fast_model_id}, {fast_dimension}d). Inspect with `ee model status` / `ee index status`."
            ),
        )
    };
    if let Some(note) = trap_note {
        check.message.push(' ');
        check.message.push_str(&note);
    }
    // Belt-and-suspenders: this check never participates in top-line health.
    check.advisory()
}

/// bd-h1xbv: a present bundled model whose `.verified` receipt is missing or
/// stale is re-hashed by every process that loads it. Say so on the embedding
/// check, advisory only (results are unaffected), and point at the re-mint.
/// Join the configured `search.semantic_weight` to the ACTIVE vector tier
/// (bd-2vq2z.15).
///
/// `lint_semantic_weight_without_neural_tier` has existed in
/// `core::config_explain` with zero callers. Both facts it needs were already
/// computed inside this check and nothing joined them: the tier arrives as
/// `posture.deterministic` from `get_index_status`, and the weight is one
/// `workspace_config` read away, which this module already does elsewhere
/// (`materialized_peer_group_counts`, :890).
///
/// Without the join, an operator who sets `search.semantic_weight = 0.45` on a
/// deterministic-hash box is told nothing at all: the posture check reports the
/// tier without mentioning the weight, and `ee config explain` is not a surface
/// anyone runs before being confused. That silence is the exact trap this bead
/// was filed for -- `semantic_weight` reads as "turn on neural semantic
/// search", and setting it on a hash-fallback tier does no such thing.
///
/// `neural_tier_active` is `!deterministic`: the lint's own message says the
/// condition is "the active vector tier is deterministic hash, not neural".
fn with_semantic_weight_lint_advisory(
    mut check: CheckResult,
    workspace_path: &Path,
    deterministic_tier: bool,
) -> CheckResult {
    let configured_weight =
        workspace_config(workspace_path).and_then(|config| config.search.semantic_weight);
    let Some(finding) = crate::core::config_explain::lint_semantic_weight_without_neural_tier(
        configured_weight,
        !deterministic_tier,
    ) else {
        return check;
    };
    check.message.push_str(&format!(
        " Advisory code: {}. {}",
        finding.code, finding.message
    ));
    if matches!(check.severity, CheckSeverity::Ok) {
        check.severity = CheckSeverity::Warning;
    }
    check.advisory()
}

fn with_model_receipt_stale_advisory(mut check: CheckResult, receipt_stale: bool) -> CheckResult {
    if !receipt_stale {
        return check;
    }
    check.message.push_str(&format!(
        " Advisory code: {}. {}",
        super::status::EMBED_MODEL_RECEIPT_STALE_CODE,
        super::status::EMBED_MODEL_RECEIPT_STALE_MESSAGE
    ));
    if matches!(check.severity, CheckSeverity::Ok) {
        check.severity = CheckSeverity::Warning;
    }
    if check.repair.is_none() {
        check.repair = Some(super::status::EMBED_MODEL_RECEIPT_STALE_REPAIR);
    }
    check.advisory()
}

/// Advisory result for when the active retrieval mode cannot be determined
/// (no workspace, or the index status read failed). Still `Ok`/advisory and
/// still discloses the env trap; points to the canonical inspection surfaces.
fn embedding_posture_unavailable_check(trap_present: &[&str], reason: &str) -> CheckResult {
    let mut message = format!(
        "Semantic retrieval mode could not be determined ({reason}); inspect with `ee model status` / `ee index status`."
    );
    if let Some(note) = embedding_env_trap_note(trap_present, "unknown") {
        message.push(' ');
        message.push_str(&note);
    }
    CheckResult::ok("embedding_posture", message).advisory()
}

/// Advisory doctor check (bd-1et0v.8): honestly disclose the active retrieval
/// mode (neural_local vs deterministic-hash) and warn when a foreign
/// `EMBEDDING_MODEL` / `OPENAI_API_KEY` is set that ee silently ignores.
/// Reuses the bd-1et0v.6 `EmbeddingPosture` helper (one source of truth) via
/// [`get_index_status_with_connection`]. Never flips top-line health.
fn check_embedding_posture(
    workspace_path: Option<&Path>,
) -> (CheckResult, Option<SemanticReadiness>) {
    let trap_present = present_embedding_trap_env_vars();
    let Some(workspace_path) = workspace_path else {
        return (
            embedding_posture_unavailable_check(&trap_present, "no workspace path"),
            None,
        );
    };
    // bd-xa6ud / bd-wswg0: even a read-only open can touch sidecars. This
    // check runs before check_database, so leave an empty or damaged store
    // untouched and report the posture as unavailable instead.
    let database_path = match probe_database_path(workspace_path) {
        Ok(path) => path,
        Err((_, reason)) => {
            return (
                embedding_posture_unavailable_check(
                    &trap_present,
                    &format!("{reason}; see the database check"),
                ),
                None,
            );
        }
    };
    let options = IndexStatusOptions {
        workspace_path: workspace_path.to_path_buf(),
        database_path: Some(database_path),
        index_dir: None,
    };
    if !options.resolve_database_path().exists() && !options.resolve_index_dir().exists() {
        return (
            embedding_posture_unavailable_check(
                &trap_present,
                "search index is missing; see the search_index check",
            ),
            None,
        );
    }
    match doctor_index_status(&options) {
        Ok(report) if report.health != IndexHealth::Ready => (
            embedding_posture_unavailable_check(
                &trap_present,
                &format!(
                    "search index is {}; see the search_index check",
                    report.health.as_str()
                ),
            ),
            None,
        ),
        Ok(report) => match &report.embedding {
            Some(posture) => {
                let readiness = posture.semantic_readiness();
                let check = with_semantic_weight_lint_advisory(
                    with_model_receipt_stale_advisory(
                        embedding_posture_check_result(
                            readiness,
                            posture.mode,
                            &posture.fast_model_id,
                            posture.fast_dimension,
                            posture.deterministic,
                            &trap_present,
                        ),
                        !super::index::stale_receipt_potion_model_dirs().is_empty(),
                    ),
                    workspace_path,
                    posture.deterministic,
                );
                (check, Some(readiness))
            }
            None => (
                embedding_posture_unavailable_check(
                    &trap_present,
                    "index has no embedding posture yet (run `ee index rebuild`)",
                ),
                None,
            ),
        },
        Err(error) => (
            embedding_posture_unavailable_check(&trap_present, &format!("index status: {error}")),
            None,
        ),
    }
}

/// Render the remote embedding endpoint check from already-resolved facts.
///
/// Pure and deterministic (no env, no network) so the rendering is unit
/// testable; the caller injects the probe outcome.
///
/// Always [`CheckTier::Advisory`]: a broken remote endpoint degrades retrieval
/// to the deterministic hash tier, which is the same "still works, worse"
/// posture the embedding check reports, and must not flip top-line health.
fn remote_embedding_endpoint_check_result(outcome: &RemoteEndpointProbe) -> CheckResult {
    let check = match outcome {
        RemoteEndpointProbe::NotConfigured => CheckResult::ok(
            "remote_embedding_endpoint",
            "Remote embedding endpoint: not configured (EE_EMBED_BACKEND=local). ee uses its bundled local embedder."
                .to_owned(),
        ),
        RemoteEndpointProbe::Misconfigured { reason, repair } => CheckResult {
            name: "remote_embedding_endpoint",
            severity: CheckSeverity::Warning,
            message: format!(
                "Remote embedding endpoint: EE_EMBED_BACKEND=remote but the configuration is incomplete ({reason}). Retrieval runs on the deterministic-hash tier until this is fixed."
            ),
            error_code: None,
            repair: Some(repair),
            tier: CheckTier::Advisory,
            fix_evidence: None,
        },
        RemoteEndpointProbe::Unreachable { endpoint, reason } => CheckResult {
            name: "remote_embedding_endpoint",
            severity: CheckSeverity::Warning,
            message: format!(
                "Remote embedding endpoint {endpoint} did not answer ({reason}). Retrieval runs on the deterministic-hash tier until it does."
            ),
            error_code: None,
            repair: Some(
                "Confirm the server is up and serving /v1/embeddings, e.g. `curl $EE_EMBED_REMOTE_URL/embeddings`; for Ollama, `ollama serve` plus `ollama pull <model>`.",
            ),
            tier: CheckTier::Advisory,
            fix_evidence: None,
        },
        RemoteEndpointProbe::Ready {
            endpoint,
            model,
            dimension,
        } => CheckResult::ok(
            "remote_embedding_endpoint",
            format!(
                "Remote embedding endpoint {endpoint} answered for model {model} ({dimension}d). Switching model or dimension needs `ee index rebuild`."
            ),
        ),
    };
    check.advisory()
}

/// Resolved facts about the configured remote embedding endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
enum RemoteEndpointProbe {
    /// `EE_EMBED_BACKEND` is not `remote`; nothing to probe.
    NotConfigured,
    /// `remote` was requested but the URL/model/dimension is missing or bad.
    Misconfigured {
        reason: String,
        repair: &'static str,
    },
    /// The endpoint is configured but did not serve a usable response.
    Unreachable { endpoint: String, reason: String },
    /// The endpoint answered and reported its dimension.
    Ready {
        endpoint: String,
        model: String,
        dimension: usize,
    },
}

/// Advisory doctor check (GH #34): report and actively probe the configured
/// OpenAI-compatible remote embedding endpoint.
///
/// The probe only runs when the operator actually selected the remote backend,
/// so the default local install performs no network I/O in `ee doctor`.
fn check_remote_embedding_endpoint() -> CheckResult {
    remote_embedding_endpoint_check_result(&probe_remote_embedding_endpoint())
}

fn probe_remote_embedding_endpoint() -> RemoteEndpointProbe {
    use crate::core::remote_embed::{
        EmbedBackendSelection, RemoteEmbedSettings, configured_embed_backend,
        probe_dimension_blocking,
    };

    if configured_embed_backend() != EmbedBackendSelection::Remote {
        return RemoteEndpointProbe::NotConfigured;
    }
    let settings = match RemoteEmbedSettings::from_env() {
        Ok(settings) => settings,
        Err(error) => {
            return RemoteEndpointProbe::Misconfigured {
                reason: error.to_string(),
                repair: error.repair(),
            };
        }
    };
    let endpoint = settings.redacted_endpoint();
    // A configured dimension is a claim about the endpoint, not a substitute
    // for reaching it, so doctor probes either way.
    match probe_dimension_blocking(&settings) {
        Ok(dimension) => RemoteEndpointProbe::Ready {
            endpoint,
            model: settings.model.clone(),
            dimension,
        },
        Err(error) => RemoteEndpointProbe::Unreachable {
            endpoint,
            reason: error.to_string(),
        },
    }
}

/// Build the stable doctor projection for the optional reranker capability.
///
/// A missing reranker is a permanent capability gap for the current process,
/// not a transient failure of the memory loop. It therefore stays advisory
/// and never changes the top-line doctor posture. Network fetch remains
/// unavailable, but the operator can import a verified artifact explicitly.
fn reranker_posture_check_result(available: Option<bool>, reason: Option<&str>) -> CheckResult {
    match available {
        Some(true) => CheckResult::ok(
            "reranker_posture",
            "Verified local reranker artifacts loaded. This is a model-readiness check; run `ee search '<query>' --explain --json` to verify query execution and inspect any inference-budget fallback.",
        )
        .advisory(),
        Some(false) => CheckResult {
            name: "reranker_posture",
            severity: CheckSeverity::Warning,
            message: "Permanent capability gap: no usable local reranker is registered. Search uses fusion-only ranking. Network download and bundled installation are unavailable, but a verified offline artifact can be imported explicitly."
                .to_owned(),
            error_code: None,
            repair: None,
            tier: CheckTier::Advisory,
            fix_evidence: None,
        },
        None => CheckResult::ok(
            "reranker_posture",
            format!(
                "Reranker capability could not be inspected ({}); run `ee model status --workspace . --json` after workspace initialization.",
                reason.unwrap_or("workspace model registry unavailable")
            ),
        )
        .advisory(),
    }
}

fn reranker_transient_failure_check(reason: &'static str) -> CheckResult {
    CheckResult {
        name: "reranker_posture",
        severity: CheckSeverity::Warning,
        message: format!(
            "Transient reranker failure: {reason} Search uses fusion-only ranking for affected queries; retry or inspect with `ee model status --workspace . --json`."
        ),
        error_code: None,
        repair: None,
        tier: CheckTier::Advisory,
        fix_evidence: None,
    }
}

/// Read-only doctor check for the local reranker registry posture.
fn check_reranker_posture(workspace_path: Option<&Path>) -> CheckResult {
    let Some(workspace_path) = workspace_path else {
        return reranker_posture_check_result(None, Some("no workspace path"));
    };
    // bd-xa6ud / bd-wswg0: even a read-only open writes the store's sidecars and
    // can initialise a 0-byte file; this runs before check_database.
    let database_path = match probe_database_path(workspace_path) {
        Ok(path) => path,
        Err((_, reason)) => {
            return reranker_posture_check_result(
                None,
                Some(&format!("{reason}; see the database check")),
            );
        }
    };
    if !database_path.is_file() {
        return reranker_posture_check_result(None, Some("workspace database not found"));
    }
    let connection = match DbConnection::open_file_read_only(&database_path) {
        Ok(connection) => connection,
        Err(_error) => {
            tracing::warn!(
                target: "ee::doctor::reranker",
                event = "reranker_registry_open_failed",
            );
            return reranker_transient_failure_check(
                "the local model registry could not be opened.",
            );
        }
    };
    let workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        &connection,
        &stable_workspace_id(workspace_path),
        &[workspace_path],
    )
    .unwrap_or_else(|_| stable_workspace_id(workspace_path));
    match resolve_registered_reranker(&connection, &workspace_id) {
        Ok(RegisteredRerankerResolution::Absent) => {
            reranker_posture_check_result(Some(false), None)
        }
        Ok(RegisteredRerankerResolution::Loaded(_)) => {
            reranker_posture_check_result(Some(true), None)
        }
        Ok(RegisteredRerankerResolution::HashRejected) => {
            tracing::warn!(
                target: "ee::doctor::reranker",
                event = "registered_reranker_hash_rejected",
            );
            reranker_posture_check_result(Some(false), None)
        }
        Ok(RegisteredRerankerResolution::Unloadable) => {
            tracing::warn!(
                target: "ee::doctor::reranker",
                event = "registered_reranker_load_failed",
            );
            reranker_transient_failure_check(
                "registered local reranker artifacts could not be loaded.",
            )
        }
        Err(_error) => {
            tracing::warn!(
                target: "ee::doctor::reranker",
                event = "reranker_registry_query_failed",
            );
            reranker_transient_failure_check("the local model registry could not be queried.")
        }
    }
}

fn check_shard_fanout(workspace_path: Option<&Path>) -> CheckResult {
    let workspace_root = workspace_path.map(Path::to_path_buf);
    // bd-xa6ud / bd-wswg0: resolving the bound workspace id opens the store,
    // and even a read-only open writes its namespace-use sidecar. Leave an
    // empty or damaged store alone.
    let source = workspace_path.and_then(|path| probe_database_path(path).ok());
    let workspace_id = workspace_path
        .filter(|_| source.is_some())
        .map(crate::core::workspace::bound_workspace_id_from_path);
    let report = resolve_shard_fanout_status(ShardFanoutResolverInput {
        enabled: true,
        workspace_id,
        workspace_root,
        shards_dir_override: read_env_var_os(EnvVar::ShardsDir).map(PathBuf::from),
    });

    let mut check = shard_fanout_check_result(&report);
    if report.degraded.first().is_some_and(|reason| {
        reason.code == crate::db::shard::SHARD_FANOUT_ROUTING_UNSUPPORTED_CODE
    }) {
        let matches = source.as_deref().and_then(|source| {
            let target = report.shard_path.as_deref()?;
            if unreadable_database_file(&report.catalog_path).is_some()
                || unreadable_database_file(target).is_some()
            {
                return None;
            }
            crate::db::migrate::shard_copy_matches_receipt(&report, source)
        });
        match matches {
            Some(false) => {
                check.error_code = Some(error_codes::SHARD_COPY_DRIFT);
                check.message = format!(
                    "{} The selected shard copy differs from its completed catalog receipt ({}). Preserve both stores and inspect the changes.",
                    check.message,
                    crate::db::migrate::SHARD_FANOUT_TARGET_HASH_MISMATCH_CODE,
                );
            }
            Some(true) => check.message.push_str(" The selected shard matches its catalog receipt."),
            None => check.message.push_str(
                " The bounded check could not verify the shard copy. Preserve both stores and inspect the migration preview.",
            ),
        }
    }
    check
}

fn shard_fanout_check_result(report: &crate::db::shard::ShardFanoutStatusReport) -> CheckResult {
    match report.posture {
        ShardFanoutPosture::Disabled => CheckResult::ok(
            "shard_fanout",
            "Shard fan-out is disabled; legacy workspace database routing remains authoritative.",
        ),
        ShardFanoutPosture::Enabled => CheckResult::ok(
            "shard_fanout",
            format!(
                "Shard fan-out is enabled for {}.",
                report
                    .shard_path
                    .as_ref()
                    .map_or_else(|| "<unknown>".into(), |path| path.display().to_string())
            ),
        ),
        ShardFanoutPosture::MigrationRequired | ShardFanoutPosture::Degraded => {
            let code = if report.posture == ShardFanoutPosture::MigrationRequired {
                error_codes::MIGRATION_REQUIRED
            } else {
                error_codes::CONFIG_INVALID_VALUE
            };
            let mut check = CheckResult::warning(
                "shard_fanout",
                report
                    .degraded
                    .first()
                    .map_or("Shard routing is blocked.", |entry| entry.message),
                code,
            );
            // A schema migration cannot repair shard routing.
            check.repair = report
                .recovery
                .first()
                .map(|action| action.command)
                .or_else(|| report.degraded.first().map(|entry| entry.repair));
            check
        }
        ShardFanoutPosture::NotInspected => CheckResult::warning(
            "shard_fanout",
            "Shard fan-out is enabled but no workspace was selected for inspection.",
            error_codes::WORKSPACE_NOT_SPECIFIED,
        ),
    }
}

fn check_flight_recorder(report: &FlightRecorderStatusReport) -> CheckResult {
    let posture = report.posture.as_str();
    let detail = format!(
        "posture={posture}; retentionDays={}; maxBytes={}; redaction={}; directory={}",
        report.retention_days,
        report.max_bytes,
        report.redaction_level,
        report.directory.display()
    );
    match report.posture {
        crate::obs::FlightRecorderPosture::NotCollected => CheckResult::ok(
            "flight_recorder",
            format!("Flight recorder filesystem posture was not collected; {detail}."),
        ),
        crate::obs::FlightRecorderPosture::Disabled => CheckResult::ok(
            "flight_recorder",
            format!("Flight recorder is disabled by default; {detail}."),
        ),
        crate::obs::FlightRecorderPosture::Enabled => CheckResult::ok(
            "flight_recorder",
            format!("Flight recorder is enabled and writable; {detail}."),
        ),
        crate::obs::FlightRecorderPosture::RetentionOutOfRange => CheckResult::warning(
            "flight_recorder",
            format!("Flight recorder retention is outside the supported range; {detail}."),
            error_codes::CONFIG_INVALID_VALUE,
        ),
        crate::obs::FlightRecorderPosture::DirectoryUnwritable => CheckResult::warning(
            "flight_recorder",
            format!("Flight recorder directory is not writable; {detail}."),
            error_codes::CONFIG_INVALID_VALUE,
        ),
        crate::obs::FlightRecorderPosture::DirectoryInsideGit => CheckResult::warning(
            "flight_recorder",
            format!("Flight recorder directory points inside .git; {detail}."),
            error_codes::CONFIG_INVALID_VALUE,
        ),
    }
}

fn check_search_index(workspace_path: Option<&Path>) -> CheckResult {
    let Some(workspace_path) = workspace_path else {
        return CheckResult::warning(
            "search_index",
            "Search index could not be inspected without a workspace path.",
            error_codes::INDEX_NOT_FOUND,
        );
    };
    let database_path = match probe_database_path(workspace_path) {
        Ok(path) => path,
        Err(blocked) => return search_index_blocked_by_database(blocked),
    };
    let options = IndexStatusOptions {
        workspace_path: workspace_path.to_path_buf(),
        database_path: Some(database_path),
        index_dir: None,
    };
    if !options.resolve_database_path().exists() && !options.resolve_index_dir().exists() {
        return CheckResult::warning(
            "search_index",
            "Search index is missing for the current workspace.",
            error_codes::INDEX_NOT_FOUND,
        );
    }
    let status = doctor_index_status(&options);
    let conflict = match &status {
        Ok(report) => {
            super::index::source_generation_conflict(report.db_generation, report.index_generation)
        }
        Err(IndexStatusError::SourceInspectionDeferred {
            db_generation,
            index_generation,
        }) => super::index::source_generation_conflict(Some(*db_generation), *index_generation),
        Err(_) => None,
    };
    if let Some(reason) = conflict {
        let mut check =
            CheckResult::error("search_index", reason, error_codes::DATABASE_UNAVAILABLE);
        check.repair = None;
        return check;
    }
    match status {
        Ok(report) => match report.health {
            IndexHealth::Ready => CheckResult::ok(
                "search_index",
                format!("Search index is ready at {}.", report.index_dir.display()),
            ),
            IndexHealth::Stale => CheckResult::warning(
                "search_index",
                report.last_check_error.as_deref().map_or_else(
                    || "Search index exists but is stale.".to_owned(),
                    |reason| format!("Search index exists but is stale: {reason}"),
                ),
                error_codes::INDEX_STALE,
            ),
            IndexHealth::Missing => CheckResult::warning(
                "search_index",
                "Search index is missing for the current workspace.",
                error_codes::INDEX_NOT_FOUND,
            ),
            IndexHealth::Corrupt => CheckResult::error(
                "search_index",
                "Search index failed integrity checks.",
                error_codes::INDEX_CORRUPTED,
            ),
        },
        Err(error @ IndexStatusError::GenerationInspectionUnavailable(_)) => CheckResult {
            name: "search_index",
            severity: CheckSeverity::Warning,
            message: error.to_string(),
            error_code: None,
            repair: Some("ee index status --workspace . --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        Err(error) => CheckResult::warning(
            "search_index",
            format!("Search index readiness check failed: {error}"),
            error_codes::INDEX_NOT_FOUND,
        ),
    }
}

/// Flag a WAL sidecar that has outgrown the database it describes (GH #35).
///
/// Every connection open replays the WAL, so a sidecar larger than the main
/// file means each command reads more than the database is worth before doing
/// any work. A small store gets stuck there, because the automatic checkpoint
/// threshold is a flat 64 MB it never reaches. Advisory: retrieval still
/// returns correct results, it just pays for the replay every time.
fn check_wal_pressure(workspace_path: Option<&Path>) -> CheckResult {
    let Some(workspace_path) = workspace_path else {
        return CheckResult::ok(
            "wal_pressure",
            "WAL pressure was not inspected without a workspace path.",
        );
    };
    // bd-xa6ud / bd-wswg0: gathering WAL status opens the store; leave an
    // empty or damaged one untouched. The database check reports the damage.
    let path = match probe_database_path(workspace_path) {
        Ok(path) => path,
        Err((_, reason)) => {
            return CheckResult::ok(
                "wal_pressure",
                format!("WAL pressure not inspected: {reason}; see the database check."),
            );
        }
    };
    // The general status collector resolves its own path and treats failed
    // reads as zeros. Only a fresh workspace can use the empty inventory.
    let wal = if matches!(path.try_exists(), Ok(false)) {
        crate::core::status::WalStatusReport::default()
    } else {
        match DbConnection::open_file_read_only(&path).and_then(|db| db.wal_status()) {
            Ok(status) => crate::core::status::WalStatusReport::from_wal_status_with_database(
                status,
                crate::core::status::wal_checkpoint_bytes_threshold(),
                &path,
            ),
            Err(_) => {
                return CheckResult::warning(
                    "wal_pressure",
                    "WAL pressure not inspected because the selected database could not be read.",
                    error_codes::DATABASE_UNAVAILABLE,
                );
            }
        }
    };
    if !wal.exceeds_database_size() {
        return CheckResult::ok(
            "wal_pressure",
            format!(
                "WAL sidecar is {} bytes across {} frames against a {}-byte database.",
                wal.bytes, wal.frames, wal.database_bytes
            ),
        );
    }
    CheckResult::warning(
        "wal_pressure",
        format!(
            "WAL sidecar is {} bytes across {} frames, larger than the {}-byte database it describes; every connection open replays it.",
            wal.bytes, wal.frames, wal.database_bytes
        ),
        error_codes::WAL_EXCEEDS_DATABASE,
    )
}

fn check_model_staging_dirs() -> CheckResult {
    let inventory = crate::core::index_download_backoff::inspect_staging_dirs_default();
    model_staging_dirs_check_from_inventory(&inventory)
}

fn model_staging_dirs_check_from_inventory(
    inventory: &crate::core::index_download_backoff::StagingDirInventory,
) -> CheckResult {
    if inventory.reclaimable_count == 0 {
        return CheckResult::ok(
            "model_staging_dirs",
            "No abandoned model download staging directories detected.",
        );
    }
    CheckResult::warning(
        "model_staging_dirs",
        format!(
            "{} abandoned model download staging director{} with confirmed dead PIDs ({} empty, {} non-empty, {} bytes) can be quarantined reversibly.",
            inventory.reclaimable_count,
            if inventory.reclaimable_count == 1 {
                "y"
            } else {
                "ies"
            },
            inventory.abandoned_empty_count,
            inventory.abandoned_non_empty_dead_pid_count,
            inventory.reclaimable_bytes,
        ),
        error_codes::MODEL_STAGING_DIRS_ABANDONED,
    )
}

fn check_lexical_ram_tier(workspace_path: Option<&Path>) -> CheckResult {
    check_lexical_ram_tier_with_config(
        workspace_path,
        lexical_ram_tier_config_for_doctor(workspace_path),
    )
}

fn check_lexical_ram_tier_with_config(
    workspace_path: Option<&Path>,
    config: LexicalRamTierConfig,
) -> CheckResult {
    let Some(index_path) = lexical_ram_tier_index_path(workspace_path) else {
        return CheckResult::ok(
            "lexical_ram_tier",
            "Lexical RAM-tier pinning skipped because the storage path could not be resolved.",
        );
    };
    let result = pin_lexical_index_files(&index_path, &config);
    lexical_ram_tier_check_from_result(&result)
}

fn lexical_ram_tier_check_from_result(result: &LexicalRamTierResult) -> CheckResult {
    let index_path = result
        .index_path
        .as_deref()
        .map(Path::display)
        .map(|display| display.to_string())
        .unwrap_or_else(|| "unknown".to_owned());

    if !result.enabled {
        return CheckResult::ok(
            "lexical_ram_tier",
            format!("Lexical RAM-tier pinning is disabled for {index_path}."),
        );
    }

    if result.succeeded {
        return CheckResult::ok(
            "lexical_ram_tier",
            format!("Lexical RAM-tier pinning succeeded for {index_path}."),
        );
    }

    CheckResult {
        name: "lexical_ram_tier",
        severity: CheckSeverity::Warning,
        message: format!(
            "Lexical RAM-tier pinning is enabled but degraded for {index_path}; degraded codes: {}.",
            format_string_codes(&result.degraded_codes)
        ),
        error_code: None,
        repair: Some(
            "Inspect `ee status --json` search.lexicalRamTier and lexical RAM-tier env/config.",
        ),
        tier: CheckTier::Core,
        fix_evidence: None,
    }
}

fn lexical_ram_tier_config_for_doctor(workspace_path: Option<&Path>) -> LexicalRamTierConfig {
    if let Some(workspace_path) = workspace_path
        && let Ok(merged) = crate::core::config_surface::merged_workspace_config(workspace_path)
    {
        return LexicalRamTierConfig::from_config_overrides(&merged.values.search.lexical_ram_tier);
    }

    LexicalRamTierConfig::from_environment_with_reader(
        |name| match name {
            LEXICAL_RAM_TIER_PIN_RAM_ENV => read_env_var(EnvVar::LexicalIndexPinRam),
            LEXICAL_RAM_TIER_HUGEPAGES_ENV => read_env_var(EnvVar::LexicalIndexHugepages),
            _ => None,
        },
        |_name, _raw| {},
    )
}

fn lexical_ram_tier_index_path(workspace_path: Option<&Path>) -> Option<PathBuf> {
    let Some(path) = workspace_path else {
        return Some(
            PathBuf::from(".ee")
                .join(DEFAULT_INDEX_SUBDIR)
                .join("lexical"),
        );
    };
    let database_path = doctor_database_path(path).ok()?;
    let index =
        crate::core::config_surface::resolve_workspace_index_dir(path, Some(&database_path), None)
            .ok()?;
    Some(index.join("lexical"))
}

/// Inspect a stored MemoryLinks projection in one read transaction. This does
/// not run algorithms, publish a snapshot, or modify source records.
fn check_graph_snapshot(workspace_path: Option<&Path>) -> CheckResult {
    let Some(workspace_path) = workspace_path else {
        return CheckResult::ok(
            "graph_snapshot",
            "Graph snapshot was not inspected without a workspace path.",
        );
    };
    if !cfg!(feature = "graph") {
        return CheckResult::ok(
            "graph_snapshot",
            "Graph snapshot inspection is not applicable: this binary has no graph feature.",
        );
    }
    let database_path = match probe_database_path(workspace_path) {
        Ok(path) => path,
        Err((_, reason)) => {
            return CheckResult::ok(
                "graph_snapshot",
                format!("Graph snapshot not inspected: {reason}; see the database check."),
            );
        }
    };
    if !database_path.is_file() {
        return CheckResult::ok(
            "graph_snapshot",
            "Graph snapshot not inspected: the database is missing; see the database check.",
        );
    }
    let unavailable = |error: String| {
        CheckResult::warning(
            "graph_snapshot",
            format!("Graph snapshot freshness could not be measured: {error}"),
            error_codes::DATABASE_UNAVAILABLE,
        )
    };
    let connection = match DbConnection::open_file_read_only(&database_path) {
        Ok(connection) => connection,
        Err(error) => return unavailable(error.to_string()),
    };
    if let Err(error) = connection.begin_read_snapshot() {
        return unavailable(error.to_string());
    }
    let check = (|| {
        let workspace = match crate::core::workspace::addressed_workspace_row(
            &connection,
            workspace_path,
            &database_path,
        ) {
            Ok(Some(workspace)) => workspace,
            Ok(None) => {
                return unavailable("the addressed workspace row is missing".to_owned());
            }
            Err(error) => return unavailable(error.to_string()),
        };
        match crate::graph::inspect_memory_link_snapshot(&connection, &workspace.id) {
            Ok(inspection) => graph_snapshot_check_from_inspection(&inspection),
            Err(
                error @ (crate::graph::GraphError::Json { .. }
                | crate::graph::GraphError::InvalidSnapshotMetrics { .. }),
            ) => CheckResult::warning(
                "graph_snapshot",
                format!("Graph snapshot metrics cannot be validated: {error}"),
                error_codes::GRAPH_SNAPSHOT_REFRESH_REQUIRED,
            ),
            Err(error) => unavailable(error.to_string()),
        }
    })();
    if let Err(error) = connection.rollback_read_snapshot() {
        return unavailable(error.to_string());
    }
    check
}

fn graph_snapshot_check_from_inspection(
    inspection: &crate::graph::MemoryLinkSnapshotInspection,
) -> CheckResult {
    use crate::graph::SnapshotValidationResult;

    let validation = &inspection.validation;
    match validation.result {
        SnapshotValidationResult::NotFound if validation.current_generation == 0 => {
            CheckResult::ok(
                "graph_snapshot",
                "No visible memory links require a graph snapshot.",
            )
        }
        SnapshotValidationResult::Valid if inspection.source_selection_known => CheckResult::ok(
            "graph_snapshot",
            format!(
                "MemoryLinks snapshot version {} matches all {} selected source links, including endpoints, weights, confidence, and provenance.",
                validation.snapshot_version.unwrap_or(0),
                validation.current_generation,
            ),
        ),
        SnapshotValidationResult::Valid => CheckResult::warning(
            "graph_snapshot",
            "Legacy MemoryLinks snapshot has no recorded source filters; freshness is unverified. Refresh to record the source selection and enable exact comparison.",
            error_codes::GRAPH_SNAPSHOT_REFRESH_REQUIRED,
        ),
        result => CheckResult::warning(
            "graph_snapshot",
            format!(
                "MemoryLinks snapshot is {}. {}",
                result.as_str(),
                validation.repair_hint.as_deref().unwrap_or(
                    "Run `ee graph centrality-refresh` to rebuild it from the current source."
                ),
            ),
            error_codes::GRAPH_SNAPSHOT_REFRESH_REQUIRED,
        ),
    }
}

fn check_graph_numa_pin(workspace_path: Option<&Path>) -> CheckResult {
    check_graph_numa_pin_with_config(workspace_path, graph_numa_pin_config_for_doctor())
}

fn check_graph_numa_pin_with_config(
    workspace_path: Option<&Path>,
    config: NumaPinConfig,
) -> CheckResult {
    let snapshot_path = graph_numa_pin_snapshot_path(workspace_path);
    let result = pin_snapshot_blob(&snapshot_path, &config);
    graph_numa_pin_check_from_result(&result)
}

fn graph_numa_pin_check_from_result(result: &NumaPinResult) -> CheckResult {
    let snapshot_path = result
        .snapshot_path
        .as_deref()
        .map(Path::display)
        .map(|display| display.to_string())
        .unwrap_or_else(|| "unknown".to_owned());

    if !result.enabled {
        return CheckResult::ok(
            "graph_numa_pin",
            format!("Graph NUMA pinning is disabled for {snapshot_path}."),
        );
    }

    if result.succeeded {
        return CheckResult::ok(
            "graph_numa_pin",
            format!("Graph NUMA pinning succeeded for {snapshot_path}."),
        );
    }

    if graph_numa_pin_is_linux_not_applicable(result) {
        return CheckResult {
            name: "graph_numa_pin",
            severity: CheckSeverity::Ok,
            message: format!(
                "Graph NUMA pinning is not implemented on this Linux platform yet for {snapshot_path}; no effect on ee memory storage or retrieval. The graph loader falls back without functional regression. Degraded code: {NUMA_PIN_LINUX_NOT_IMPLEMENTED_CODE}."
            ),
            error_code: None,
            repair: Some(
                "Track the libc::mbind syscall slice under bd-1prrl.3 follow-ups; until that ships this not-applicable optimization has no effect on memory correctness.",
            ),
            tier: CheckTier::Core,
            fix_evidence: None,
        };
    }

    CheckResult {
        name: "graph_numa_pin",
        severity: CheckSeverity::Warning,
        message: format!(
            "Graph NUMA pinning is enabled but degraded for {snapshot_path}; degraded codes: {}.",
            format_static_codes(&result.degraded_codes)
        ),
        error_code: None,
        repair: Some(
            "No platform pins graph snapshots yet; run `EE_GRAPH_NUMA_PIN_DISABLE=1 ee doctor --json` to see this check as disabled.",
        ),
        tier: CheckTier::Core,
        fix_evidence: None,
    }
}

fn graph_numa_pin_is_linux_not_applicable(result: &NumaPinResult) -> bool {
    result.platform == NumaPinPlatform::Linux
        && result.degraded_codes.len() == 1
        && result
            .degraded_codes
            .contains(&NUMA_PIN_LINUX_NOT_IMPLEMENTED_CODE)
}

fn graph_numa_pin_config_for_doctor() -> NumaPinConfig {
    NumaPinConfig::from_environment_with_reader(
        |name| match name {
            NUMA_PIN_DISABLE_ENV => read_env_var(EnvVar::GraphNumaPinDisable),
            NUMA_PIN_NODE_ENV => read_env_var(EnvVar::GraphNumaPinNode),
            NUMA_PIN_POPULATE_ENV => read_env_var(EnvVar::GraphNumaPinPopulate),
            _ => None,
        },
        |_name, _raw| {},
    )
}

fn graph_numa_pin_snapshot_path(workspace_path: Option<&Path>) -> PathBuf {
    workspace_path
        .map(|path| path.join(".ee").join("graph"))
        .unwrap_or_else(|| PathBuf::from(".ee").join("graph"))
}

fn check_daemon_socket_reachable(workspace: Option<&Path>) -> CheckResult {
    let socket = workspace.map_or_else(
        crate::daemon::default_daemon_socket_path,
        crate::daemon::workspace_daemon_socket_path,
    );
    check_daemon_socket_reachable_at(&socket)
}

#[cfg(unix)]
fn check_daemon_socket_reachable_at(socket_path: &Path) -> CheckResult {
    match std::fs::symlink_metadata(socket_path) {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() {
                return CheckResult {
                    name: "daemon_socket_reachable",
                    severity: CheckSeverity::Warning,
                    message: format!(
                        "Daemon socket path exists but is not a Unix-domain socket at {}.",
                        socket_path.display()
                    ),
                    error_code: None,
                    repair: Some("Inspect `ee daemon status --json` and restart the daemon."),
                    tier: CheckTier::Core,
                    fix_evidence: None,
                };
            }

            match UnixStream::connect(socket_path) {
                Ok(_stream) => CheckResult::ok(
                    "daemon_socket_reachable",
                    format!(
                        "Daemon socket accepts local connections at {}.",
                        socket_path.display()
                    ),
                ),
                Err(error) => CheckResult {
                    name: "daemon_socket_reachable",
                    severity: CheckSeverity::Warning,
                    message: format!(
                        "Daemon socket exists but did not accept a local connection at {}: {error}.",
                        socket_path.display()
                    ),
                    error_code: None,
                    repair: Some("Inspect `ee daemon status --json` and restart the daemon."),
                    tier: CheckTier::Core,
                    fix_evidence: None,
                },
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CheckResult::ok(
            "daemon_socket_reachable",
            format!(
                "Optional daemon socket is not present at {}; in-process CLI execution remains authoritative.",
                socket_path.display()
            ),
        ),
        Err(error) => CheckResult {
            name: "daemon_socket_reachable",
            severity: CheckSeverity::Warning,
            message: format!(
                "Daemon socket path could not be inspected at {}: {error}.",
                socket_path.display()
            ),
            error_code: None,
            repair: Some(
                "Inspect `ee daemon status --json` and the daemon socket parent directory.",
            ),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
    }
}

#[cfg(not(unix))]
fn check_daemon_socket_reachable_at(_socket_path: &Path) -> CheckResult {
    CheckResult::ok(
        "daemon_socket_reachable",
        "Unix-domain daemon sockets are not supported on this platform.",
    )
}

fn format_string_codes(codes: &[String]) -> String {
    if codes.is_empty() {
        "none".to_owned()
    } else {
        codes.join(",")
    }
}

fn format_static_codes(codes: &[&'static str]) -> String {
    if codes.is_empty() {
        "none".to_owned()
    } else {
        codes.join(",")
    }
}

fn check_cass(workspace_path: Option<&Path>) -> CheckResult {
    cass_check_from_capability(probe_cass_capability(workspace_path))
}

fn cass_check_from_capability(capability: crate::models::CapabilityStatus) -> CheckResult {
    use crate::models::CapabilityStatus;
    match capability {
        CapabilityStatus::Ready => {
            CheckResult::ok("cass", "CASS binary discovered and accessible.")
        }
        CapabilityStatus::Degraded => CheckResult {
            name: "cass",
            severity: CheckSeverity::Ok,
            message: format!(
                "CASS binary found but capabilities are limited; optional CASS import evidence may be degraded, but explicit ee remember/search/pack remain available. Advisory code: {CASS_LIMITED_ADVISORY_CODE}."
            ),
            error_code: Some(error_codes::CASS_DEGRADED),
            repair: error_codes::CASS_DEGRADED.default_repair,
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        CapabilityStatus::Pending => CheckResult::warning(
            "cass",
            "CASS binary not found in trusted locations.",
            error_codes::CASS_NOT_FOUND,
        ),
        CapabilityStatus::Unimplemented => CheckResult::warning(
            "cass",
            "CASS integration is unavailable.",
            error_codes::CASS_UNAVAILABLE,
        ),
    }
}

fn check_rch_worker_pressure(report: &RchWorkerPressureReport) -> CheckResult {
    match report.status.as_str() {
        "pressure_clear" => CheckResult::ok(
            "rch_worker_pressure",
            format!(
                "RCH worker pressure is clear; {} of {} worker(s) usable.",
                report.usable_worker_count, report.worker_count
            ),
        ),
        "pressure_unknown" | "not_collected" => CheckResult::ok(
            "rch_worker_pressure",
            "RCH worker pressure telemetry is unavailable; no RCH pressure blocker was inferred.",
        ),
        "healthy_but_pressure_blocked" => CheckResult {
            name: "rch_worker_pressure",
            severity: CheckSeverity::Ok,
            message: format!(
                "RCH reports healthy workers, but pressure blocks admission on {} of {} worker(s). Advisory code: {RCH_WORKER_PRESSURE_ADVISORY_CODE}.",
                report.blocked_worker_count, report.worker_count
            ),
            error_code: None,
            repair: Some("rch status --workers --jobs --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        "pressure_policy_denied" => CheckResult {
            name: "rch_worker_pressure",
            severity: CheckSeverity::Ok,
            message: format!(
                "RCH worker admission was denied by pressure policy. Advisory code: {RCH_WORKER_PRESSURE_ADVISORY_CODE}."
            ),
            error_code: None,
            repair: Some("rch status --workers --jobs --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        "telemetry_stale" => CheckResult {
            name: "rch_worker_pressure",
            severity: CheckSeverity::Ok,
            message: format!(
                "RCH worker pressure telemetry is stale for {} of {} worker(s). Advisory code: {RCH_WORKER_PRESSURE_ADVISORY_CODE}.",
                report.stale_worker_count, report.worker_count
            ),
            error_code: None,
            repair: Some("rch status --workers --jobs --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        "pressure_degraded" => CheckResult {
            name: "rch_worker_pressure",
            severity: CheckSeverity::Ok,
            message: format!(
                "RCH worker pressure is degraded; {} usable, {} blocked, {} stale. Advisory code: {RCH_WORKER_PRESSURE_ADVISORY_CODE}.",
                report.usable_worker_count, report.blocked_worker_count, report.stale_worker_count
            ),
            error_code: None,
            repair: Some("rch status --workers --jobs --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        _ => CheckResult {
            name: "rch_worker_pressure",
            severity: CheckSeverity::Warning,
            message: format!(
                "RCH worker pressure returned unrecognized status '{}'.",
                report.status
            ),
            error_code: None,
            repair: Some("rch status --workers --jobs --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
    }
}

fn check_rch_verify_ledger(report: &RchVerifyLedgerStatusReport) -> CheckResult {
    match report.status {
        "active_blockers" => CheckResult {
            name: "verification_ledger",
            severity: CheckSeverity::Warning,
            message: format!(
                "RCH verifier ledger has {} active blocker(s); local fallback refused: {}.",
                report.active_blocker_count, report.local_fallback_refused
            ),
            error_code: None,
            repair: Some("ee verify rch blockers --workspace . --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
        "clear" => CheckResult::ok(
            "verification_ledger",
            "RCH verifier ledger has no active blockers.",
        ),
        "not_initialized" | "not_inspected" => CheckResult::ok(
            "verification_ledger",
            "RCH verifier ledger is not initialized for this workspace.",
        ),
        _ => CheckResult {
            name: "verification_ledger",
            severity: CheckSeverity::Warning,
            message: format!(
                "RCH verifier ledger could not be inspected (status: {}).",
                report.status
            ),
            error_code: None,
            repair: Some("ee doctor --workspace . --json"),
            tier: CheckTier::Core,
            fix_evidence: None,
        },
    }
}

fn count_status(entries: &[DependencyContractEntry], status: &str) -> usize {
    entries
        .iter()
        .filter(|entry| entry.status == status)
        .count()
}

pub const DEPENDENCY_DRIFT_POLICY: DependencyDriftPolicy = DependencyDriftPolicy {
    cargo_update_dry_run: "advisory_only",
    fail_conditions: &[
        "introduces_forbidden_crate",
        "duplicates_franken_stack_family",
        "invalidates_accepted_feature_profile",
    ],
    runtime_diagnostic_owner: "EE-308",
};

/// Shared by dependency diagnostics and the TOON output capability report.
pub const TOON_DEPENDENCY_CONTRACT: DependencyContractEntry = DependencyContractEntry {
    name: "toon_rust",
    kind: "rust_crate",
    owning_surface: "ee-output",
    status: "accepted_default",
    enabled_by_default: true,
    source: DependencySource {
        kind: "registry",
        version: "0.3.0",
        path: "https://crates.io/crates/tru",
    },
    default_feature_profile: DependencyFeatureProfile {
        default_features: false,
        features: &["serde"],
    },
    optional_feature_profiles: &[],
    blocked_features: &[],
    forbidden_transitive_dependencies: &[],
    minimum_smoke_test: "TOON renderer round-trip and golden parity tests",
    degradation_code: "toon_unavailable",
    status_fields: &["capabilities.output.toon"],
    diagnostic_command: "ee status --json",
    release_pin_decision: "Published registry packages are resolved and checksummed in Cargo.lock.",
};

pub const DEPENDENCY_CONTRACT_ENTRIES: &[DependencyContractEntry] = &[
    DependencyContractEntry {
        name: "asupersync",
        kind: "rust_crate",
        owning_surface: "ee-runtime",
        status: "accepted_default",
        enabled_by_default: true,
        source: DependencySource {
            kind: "registry",
            version: "0.6.2",
            path: "https://crates.io/crates/asupersync",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &["tracing-integration"],
        },
        optional_feature_profiles: &[DependencyOptionalFeatureProfile {
            name: "deterministic-tests",
            features: &["deterministic-mode"],
            status: "test_only",
        }],
        blocked_features: &[DependencyBlockedFeature {
            name: "sqlite",
            forbidden_crates: &["rusqlite"],
            action: "do_not_enable_in_ee",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "runtime_status_reports_asupersync_engine",
        degradation_code: "runtime_unavailable",
        status_fields: &[
            "runtime.engine",
            "runtime.profile",
            "runtime.async_boundary",
        ],
        diagnostic_command: "ee status --json",
        release_pin_decision: "Version 0.6.2 preserves the capability-checked blocking-pool API and adds runtime/cancellation/blocking-pool fixes aligned with the Franken-stack 0.6/0.5 closure; Cargo.lock fixes the selected dependency graph.",
    },
    DependencyContractEntry {
        name: "frankensqlite",
        kind: "rust_crate_family",
        owning_surface: "ee-db",
        status: "accepted_default",
        enabled_by_default: true,
        source: DependencySource {
            kind: "registry",
            version: "0.5.1",
            path: "https://crates.io/crates/fsqlite",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &["json"],
        },
        optional_feature_profiles: &[DependencyOptionalFeatureProfile {
            name: "extended-sqlite-extensions",
            features: &["rtree", "session", "icu", "misc"],
            status: "not_in_default_profile",
        }],
        blocked_features: &[],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "default_feature_tree_excludes_forbidden_crates and migration tests",
        degradation_code: "storage_unavailable",
        status_fields: &["capabilities.storage", "degraded[].code"],
        diagnostic_command: "ee doctor --json",
        release_pin_decision: "Published registry packages are resolved and checksummed in Cargo.lock.",
    },
    DependencyContractEntry {
        name: "sqlmodel_rust",
        kind: "rust_crate_family",
        owning_surface: "ee-db",
        status: "accepted_default",
        enabled_by_default: true,
        source: DependencySource {
            kind: "registry",
            version: "0.6.0",
            path: "https://crates.io/crates/sqlmodel-frankensqlite",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: true,
            features: &["sqlmodel-core", "sqlmodel-frankensqlite"],
        },
        optional_feature_profiles: &[],
        blocked_features: &[DependencyBlockedFeature {
            name: "c-sqlite-tests",
            forbidden_crates: &["rusqlite"],
            action: "parity_only_do_not_enable_in_ee",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "migration_sequence_is_contiguous and repository tests",
        degradation_code: "storage_unavailable",
        status_fields: &["capabilities.storage", "database.schema_version"],
        diagnostic_command: "ee status --json",
        release_pin_decision: "Published registry packages are resolved and checksummed in Cargo.lock.",
    },
    DependencyContractEntry {
        name: "frankensearch",
        kind: "rust_crate_family",
        owning_surface: "ee-search",
        status: "accepted_default",
        enabled_by_default: true,
        source: DependencySource {
            kind: "registry",
            version: "0.8.0",
            path: "https://crates.io/crates/frankensearch",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &[
                "hash",
                "storage",
                "model2vec",
                "download",
                "lexical-tantivy",
                "fts5",
                "rerank",
                "native",
            ],
        },
        optional_feature_profiles: &[],
        blocked_features: &[DependencyBlockedFeature {
            name: "fastembed",
            forbidden_crates: &["tokio", "tokio-util", "hyper", "tower", "reqwest"],
            action: "block_embed_quality_until_upstream_has_clean_local_profile",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "search/index smoke tests with bundled Model2Vec posture, rerank posture, and deterministic hash fallback",
        degradation_code: "search_unavailable",
        status_fields: &["capabilities.search", "index.generation", "degraded[].code"],
        diagnostic_command: "ee index status --json",
        release_pin_decision: "Published registry packages are resolved and checksummed in Cargo.lock.",
    },
    DependencyContractEntry {
        name: "franken_networkx",
        kind: "rust_crate_family",
        owning_surface: "ee-graph",
        status: "accepted_default",
        enabled_by_default: true,
        source: DependencySource {
            kind: "registry",
            version: "0.4.1",
            path: "https://crates.io/crates/fnx-algorithms",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &[
                "fnx-runtime/asupersync-integration",
                "fnx-classes",
                "fnx-algorithms",
            ],
        },
        optional_feature_profiles: &[DependencyOptionalFeatureProfile {
            name: "differential-networkx",
            features: &["differential-networkx"],
            status: "test_only",
        }],
        blocked_features: &[DependencyBlockedFeature {
            name: "ftui-integration",
            forbidden_crates: &[],
            action: "not_part_of_ee_graph_contract",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "graph projection and centrality tests",
        degradation_code: "graph_unavailable",
        status_fields: &["capabilities.graph", "graph.snapshot_generation"],
        diagnostic_command: "ee diag graph --json",
        release_pin_decision: "Published registry packages are resolved and checksummed in Cargo.lock.",
    },
    DependencyContractEntry {
        name: "coding_agent_session_search",
        kind: "external_process",
        owning_surface: "ee-cass",
        status: "accepted_external",
        enabled_by_default: true,
        source: DependencySource {
            kind: "external_binary",
            version: "0.4.1",
            path: "/dp/coding_agent_session_search",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &["cass --robot", "cass --json"],
        },
        optional_feature_profiles: &[],
        blocked_features: &[DependencyBlockedFeature {
            name: "interactive-output",
            forbidden_crates: &[],
            action: "never_parse_bare_cass_output",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "CASS fixture parsing for capabilities, health, and API version",
        degradation_code: "cass_unavailable",
        status_fields: &["capabilities.cass", "degraded[].code"],
        diagnostic_command: "ee import cass --dry-run --json",
        release_pin_decision: "External process contract is accepted; no Rust crate is linked into ee.",
    },
    TOON_DEPENDENCY_CONTRACT,
    DependencyContractEntry {
        name: "franken_mermaid",
        kind: "planned_rust_crate",
        owning_surface: "ee-diagram",
        status: "planned_not_linked",
        enabled_by_default: false,
        source: DependencySource {
            kind: "not_linked",
            version: "unresolved",
            path: "/dp/franken_mermaid",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &[],
        },
        optional_feature_profiles: &[DependencyOptionalFeatureProfile {
            name: "franken-mermaid-adapter",
            features: &["diagram-validation"],
            status: "blocked_until_repository_api_and_dependency_audit",
        }],
        blocked_features: &[DependencyBlockedFeature {
            name: "browser-or-network-renderer",
            forbidden_crates: &["tokio", "hyper", "axum", "tower", "reqwest"],
            action: "plain_mermaid_text_remains_the_default_until_adapter_tree_is_clean",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "Gate 11 Mermaid goldens plus future FrankenMermaid adapter cargo-tree audit",
        degradation_code: "diagram_backend_unavailable",
        status_fields: &["capabilities.output.diagram", "degraded[].code"],
        diagnostic_command: "ee doctor --json",
        release_pin_decision: "Do not link before /dp/franken_mermaid exists, its API is audited, and a forbidden-dependency cargo-tree gate passes.",
    },
    DependencyContractEntry {
        name: "franken_agent_detection",
        kind: "rust_crate",
        owning_surface: "ee-agent-detect",
        status: "accepted_default",
        enabled_by_default: true,
        source: DependencySource {
            kind: "registry",
            version: "0.4.1",
            path: "https://crates.io/crates/franken-agent-detection",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &[],
        },
        optional_feature_profiles: &[],
        blocked_features: &[DependencyBlockedFeature {
            name: "connector-backed-scans",
            forbidden_crates: &[],
            action: "requires_privacy_and_dependency_gates_before_default_use",
        }],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "agent detection fixture tests with root overrides",
        degradation_code: "agent_detection_unavailable",
        status_fields: &["capabilities.agent_detection"],
        diagnostic_command: "ee agent sources --json",
        release_pin_decision: "Published registry packages are resolved and checksummed in Cargo.lock.",
    },
    DependencyContractEntry {
        name: "fastmcp-rust",
        kind: "planned_rust_crate",
        owning_surface: "ee-mcp",
        status: "planned_not_linked",
        enabled_by_default: false,
        source: DependencySource {
            kind: "not_linked",
            version: "unresolved",
            path: "/dp/fastmcp-rust",
        },
        default_feature_profile: DependencyFeatureProfile {
            default_features: false,
            features: &[],
        },
        optional_feature_profiles: &[DependencyOptionalFeatureProfile {
            name: "mcp",
            features: &["stdio"],
            status: "blocked_until_dependency_audit",
        }],
        blocked_features: &[],
        forbidden_transitive_dependencies: &[],
        minimum_smoke_test: "MCP stdio initialize/tools/resources golden tests",
        degradation_code: "mcp_unavailable",
        status_fields: &["capabilities.mcp"],
        diagnostic_command: "ee doctor --json",
        release_pin_decision: "Do not link before a clean feature-tree audit and ADR-backed release pin.",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::install::{
        INSTALL_FRESHNESS_SCHEMA_V1, InstallFreshnessReport, InstallFreshnessVerdict,
        InstallVersionEvidence,
    };
    use crate::models::{
        CurrentBinary, InstallCheckReport, InstallFinding, InstallFindingCode, InstallPathAnalysis,
        InstallPathStatus, InstallPermissionCheck, InstallPermissionStatus, InstallTarget,
        PathBinary, UpdateSourcePosture,
    };

    type TestResult = Result<(), String>;
    const TEST_WORKSPACE_ID: &str = "wsp_01234567890123456789012345";

    #[test]
    fn shard_fanout_warning_preserves_the_resolvers_dry_run_guidance() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let input = ShardFanoutResolverInput {
            enabled: true,
            workspace_id: Some(TEST_WORKSPACE_ID.to_owned()),
            workspace_root: Some(root.path().join("workspace")),
            shards_dir_override: Some(root.path().join("shards")),
        };
        let missing = resolve_shard_fanout_status(input.clone());
        let check = shard_fanout_check_result(&missing);
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.repair, Some(missing.recovery[0].command));
        std::fs::create_dir_all(&missing.shard_root).map_err(|error| error.to_string())?;
        std::fs::write(&missing.catalog_path, b"catalog").map_err(|error| error.to_string())?;
        std::fs::write(missing.shard_path.ok_or("missing shard path")?, b"shard")
            .map_err(|error| error.to_string())?;
        let blocked = resolve_shard_fanout_status(input);
        let check = shard_fanout_check_result(&blocked);
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert!(check.message.contains("legacy database"));
        assert_eq!(
            check.repair,
            Some("ee migrate shard-fanout --workspace . --dry-run --json")
        );
        Ok(())
    }

    fn ensure<T: std::fmt::Debug + PartialEq>(actual: T, expected: T, ctx: &str) -> TestResult {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{ctx}: expected {expected:?}, got {actual:?}"))
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_state_permission_checks_detect_drift_without_opening_the_store() -> TestResult {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let state = temp.path().join(".ee");
        let database = state.join("ee.db");
        std::fs::create_dir(&state).map_err(|error| error.to_string())?;
        let original = b"not a database: permission inspection must not open or recover it";
        std::fs::write(&database, original).map_err(|error| error.to_string())?;
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| error.to_string())?;
        std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o644))
            .map_err(|error| error.to_string())?;

        for check in [
            check_state_directory_permissions(Some(temp.path())),
            check_state_file_permissions(Some(temp.path())),
        ] {
            ensure(
                check.severity,
                CheckSeverity::Warning,
                "exposure is reported",
            )?;
            ensure(
                check.error_code.map(|code| code.id),
                Some("EE-E208"),
                "permission finding",
            )?;
            ensure(
                check.tier,
                CheckTier::Core,
                "privacy affects workspace health",
            )?;
        }
        ensure(
            std::fs::read(&database).map_err(|error| error.to_string())?,
            original.to_vec(),
            "inspection preserves database bytes",
        )?;
        ensure(
            std::fs::metadata(&state)
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "inspection preserves directory mode",
        )?;
        ensure(
            std::fs::metadata(&database)
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777,
            0o644,
            "inspection preserves file mode",
        )?;

        for (directory_mode, file_mode) in [(0o700, 0o600), (0o500, 0o400)] {
            std::fs::set_permissions(&database, std::fs::Permissions::from_mode(file_mode))
                .map_err(|error| error.to_string())?;
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(directory_mode))
                .map_err(|error| error.to_string())?;
            let directory_check = check_state_directory_permissions(Some(temp.path()));
            let file_check = check_state_file_permissions(Some(temp.path()));
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700))
                .map_err(|error| error.to_string())?;
            ensure(
                directory_check.severity,
                CheckSeverity::Ok,
                "private directory remains healthy",
            )?;
            ensure(
                file_check.severity,
                CheckSeverity::Ok,
                "private file remains healthy",
            )?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn private_state_permission_checks_refuse_symlinks_and_unexpected_types() -> TestResult {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let external = temp.path().join("external");
        std::fs::create_dir(&external).map_err(|error| error.to_string())?;
        let external_database = external.join("ee.db");
        std::fs::write(&external_database, b"external private state")
            .map_err(|error| error.to_string())?;
        std::fs::set_permissions(&external_database, std::fs::Permissions::from_mode(0o644))
            .map_err(|error| error.to_string())?;

        let directory_link_workspace = temp.path().join("directory-link");
        std::fs::create_dir(&directory_link_workspace).map_err(|error| error.to_string())?;
        symlink(&external, directory_link_workspace.join(".ee"))
            .map_err(|error| error.to_string())?;
        let file_link_workspace = temp.path().join("file-link");
        std::fs::create_dir_all(file_link_workspace.join(".ee"))
            .map_err(|error| error.to_string())?;
        symlink(&external_database, file_link_workspace.join(".ee/ee.db"))
            .map_err(|error| error.to_string())?;
        let wrong_type_workspace = temp.path().join("wrong-type");
        std::fs::create_dir_all(wrong_type_workspace.join(".ee/ee.db"))
            .map_err(|error| error.to_string())?;

        for check in [
            check_state_directory_permissions(Some(&directory_link_workspace)),
            check_state_file_permissions(Some(&directory_link_workspace)),
            check_state_file_permissions(Some(&file_link_workspace)),
            check_state_file_permissions(Some(&wrong_type_workspace)),
        ] {
            ensure(
                check.error_code.map(|code| code.id),
                Some("EE-E209"),
                "unsafe inspection remains explicit",
            )?;
            ensure(
                super::super::doctor_fixers::fix_finding_for_check(
                    check.error_code.map(|code| code.id),
                    check.name,
                    false,
                ),
                None,
                "unsafe path has no automatic repair",
            )?;
        }
        ensure(
            std::fs::metadata(&external_database)
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777,
            0o644,
            "external target is unchanged",
        )?;
        Ok(())
    }

    #[test]
    fn missing_private_state_does_not_manufacture_permission_repairs() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        for workspace in [None, Some(temp.path())] {
            for check in [
                check_state_directory_permissions(workspace),
                check_state_file_permissions(workspace),
            ] {
                ensure(
                    check.severity,
                    CheckSeverity::Ok,
                    "missing state belongs to existing workspace/database checks",
                )?;
                ensure(
                    check.error_code,
                    None,
                    "no permission repair for missing state",
                )?;
            }
        }
        Ok(())
    }

    /// bd-2vq2z.15: the semantic-weight lint must fire on a hash tier and stay
    /// silent on a neural one.
    ///
    /// This is a unit test and not an e2e arm on purpose. The first attempt to
    /// verify the wiring through `ee doctor` could not trigger it at all: the
    /// worker had a real model installed, so `get_index_status` reported
    /// `mode: "neural_local"`, `deterministic` was false, and the lint
    /// correctly returned None. A fixture that cannot reach the condition
    /// proves nothing about the join, and forcing a hash tier end-to-end means
    /// defeating model discovery rather than testing this function.
    ///
    /// Both polarities are asserted. The negative arm is the one that matters:
    /// without it, a version of this function that appended unconditionally
    /// would pass.
    #[test]
    fn semantic_weight_lint_fires_only_on_a_hash_tier_bd_2vq2z_15() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee = temp.path().join(".ee");
        std::fs::create_dir_all(&ee).map_err(|error| error.to_string())?;
        std::fs::write(
            ee.join("config.toml"),
            "search = { semantic_weight = 0.45 }\n",
        )
        .map_err(|error| error.to_string())?;

        let base = CheckResult::ok("embedding", "posture reported");

        let hash_tier = with_semantic_weight_lint_advisory(base.clone(), temp.path(), true);
        if !hash_tier
            .message
            .contains(crate::core::config_explain::LINT_WEIGHT_WITHOUT_NEURAL_TIER)
        {
            return Err(format!(
                "a configured semantic weight on a deterministic tier must carry the lint code; got {:?}",
                hash_tier.message
            ));
        }
        if matches!(hash_tier.severity, CheckSeverity::Ok) {
            return Err("the advisory must lift an Ok severity to Warning".to_owned());
        }

        let neural_tier = with_semantic_weight_lint_advisory(base.clone(), temp.path(), false);
        if neural_tier.message != base.message {
            return Err(format!(
                "a neural tier must leave the message untouched; got {:?}",
                neural_tier.message
            ));
        }

        // Empty-world guard: no configured weight means nothing to warn about,
        // on either tier. Without this, a function that keyed off the tier
        // alone would satisfy both arms above.
        let bare = tempfile::tempdir().map_err(|error| error.to_string())?;
        let unset = with_semantic_weight_lint_advisory(base.clone(), bare.path(), true);
        if unset.message != base.message {
            return Err(format!(
                "no configured weight must produce no advisory; got {:?}",
                unset.message
            ));
        }
        Ok(())
    }

    /// bd-bigu7: a config.toml that exists and does not parse must be
    /// REPORTED, which is what gives `fix_workspace_config_malformed_toml` a
    /// reachable trigger. Before this, CONFIG_PARSE_ERROR had zero emitters
    /// anywhere outside the error catalog.
    #[test]
    fn malformed_workspace_config_is_detected_bd_bigu7() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee = temp.path().join(".ee");
        std::fs::create_dir_all(&ee).map_err(|error| error.to_string())?;
        std::fs::write(ee.join("config.toml"), "this is = = not toml\n")
            .map_err(|error| error.to_string())?;

        let result = check_workspace(Some(temp.path()));
        if !matches!(result.severity, CheckSeverity::Error) {
            return Err(format!("expected an error severity, got {result:?}"));
        }
        ensure(
            result.error_code.map(|code| code.id),
            Some("EE-E101"),
            "malformed workspace config emits CONFIG_PARSE_ERROR",
        )
    }

    #[test]
    fn workspace_config_read_failures_preserve_config_and_remain_actionable() -> TestResult {
        use crate::core::doctor_fixers::{FixMode, fix_mode_for_check, unresolved_core_checks};

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee = temp.path().join(".ee");
        std::fs::create_dir_all(&ee).map_err(|error| error.to_string())?;
        let config_path = ee.join("config.toml");
        // A syntactically valid comment exceeds the reader's 4 MiB cap. Its
        // contents have never reached the parser, so it cannot be quarantined.
        let oversized_comment = format!("#{}\n", "x".repeat(4 * 1024 * 1024));
        for bytes in [vec![0xff, 0xfe], oversized_comment.into_bytes()] {
            std::fs::write(&config_path, &bytes).map_err(|error| error.to_string())?;
            ensure(
                crate::config::read_workspace_config_contents(temp.path()).is_err(),
                true,
                "fixture must fail during the bounded file read",
            )?;
            let result = check_workspace(Some(temp.path()));
            ensure(
                result.severity,
                CheckSeverity::Error,
                "read failure severity",
            )?;
            ensure(
                result.error_code,
                Some(error_codes::CONFIG_UNAVAILABLE),
                "read failure must not be a TOML syntax diagnosis",
            )?;
            ensure(
                result.is_topline_healthy(),
                false,
                "inaccessible configuration must remain a core health failure",
            )?;
            ensure(
                fix_mode_for_check(result.error_code.map(|code| code.id), result.name, false),
                (FixMode::Manual, None),
                "read failure must not authorize a writing fixer",
            )?;
            let pending = unresolved_core_checks(std::slice::from_ref(&result));
            ensure(pending.len(), 1, "unreadable config must remain unresolved")?;
            ensure(pending[0].name, "workspace", "unresolved check identity")?;
            ensure(
                pending[0].repair,
                error_codes::CONFIG_UNAVAILABLE.default_repair,
                "unreadable config keeps its manual recovery guidance",
            )?;
            ensure(
                std::fs::read(&config_path).map_err(|error| error.to_string())?,
                bytes,
                "inspection must preserve the exact unreadable config bytes",
            )?;
        }
        Ok(())
    }

    #[test]
    fn rejected_policy_config_requires_review_without_disclosing_values() -> TestResult {
        use crate::core::doctor_fixers::{FixMode, fix_mode_for_check, unresolved_core_checks};

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee = temp.path().join(".ee");
        std::fs::create_dir(&ee).map_err(|error| error.to_string())?;
        let path = ee.join("config.toml");
        for (section, contents) in [
            (
                "privacy",
                "[privacy]\nprimer_keyword_gate = 'private-literal'",
            ),
            (
                "policy",
                "[policy.secret_detector]\nallow_regex = ['private-literal[']",
            ),
            ("redaction", "[redaction]\nprivate-literal = true"),
            ("memory", "memory = 'private-literal'"),
        ] {
            std::fs::write(&path, contents).map_err(|error| error.to_string())?;
            let check = check_workspace(Some(temp.path()));
            ensure(
                check.error_code,
                Some(error_codes::CONFIG_INVALID_VALUE),
                "rejected policy diagnosis",
            )?;
            ensure(check.severity, CheckSeverity::Error, "policy severity")?;
            ensure(
                check.message.contains(&format!("[{section}]"))
                    && !check.message.contains("private-literal"),
                true,
                "diagnostic identifies only the public section",
            )?;
            ensure(
                fix_mode_for_check(check.error_code.map(|code| code.id), check.name, false),
                (FixMode::AutoGuidance, Some("policy_safety_inconsistent")),
                "a schema mismatch may only record guidance",
            )?;
            ensure(
                unresolved_core_checks(&[check]).len(),
                1,
                "rejected policy remains unresolved",
            )?;
        }
        Ok(())
    }

    /// NEGATIVE CONTROL for the detector above: it must be keyed on the PARSE
    /// outcome, not on the file's presence. A valid config has to stay
    /// silent, or the check would red every workspace that has one.
    #[test]
    fn valid_workspace_config_stays_ok_bd_bigu7() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee = temp.path().join(".ee");
        std::fs::create_dir_all(&ee).map_err(|error| error.to_string())?;
        std::fs::write(ee.join("config.toml"), "[runtime]\n").map_err(|error| error.to_string())?;

        let result = check_workspace(Some(temp.path()));
        if !matches!(result.severity, CheckSeverity::Ok) {
            return Err(format!("a valid config must stay silent, got {result:?}"));
        }
        Ok(())
    }

    /// THIRD CONTROL, and the one that pins the narrowing: an unknown
    /// non-policy key must not be reported as a TOML syntax failure.
    ///
    /// `ConfigFile::parse` rejects unknown keys as well as bad syntax. If this
    /// check matched every Err, an unrecognized key would dispatch
    /// `fix_workspace_config_malformed_toml`, whose op renames the file aside
    /// -- destroying a readable config over a typo. It would also fire on
    /// fixtures that legitimately carry profile keys, turning a narrow
    /// detector into a tree-wide snapshot change. Only
    /// `ConfigParseError::Toml` may authorize quarantine.
    #[test]
    fn unknown_config_key_is_not_a_malformed_toml_finding_bd_bigu7() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee = temp.path().join(".ee");
        std::fs::create_dir_all(&ee).map_err(|error| error.to_string())?;
        // Syntactically valid TOML; the key is not in the schema.
        std::fs::write(
            ee.join("config.toml"),
            "[storage]\nnot_a_real_storage_key = 1\n",
        )
        .map_err(|error| error.to_string())?;

        // Guard the premise: if this ever starts parsing cleanly, the test
        // stops exercising the distinction it exists to pin.
        match crate::config::ConfigFile::parse("[storage]\nnot_a_real_storage_key = 1\n") {
            Err(crate::config::ConfigParseError::Toml { message }) => {
                return Err(format!(
                    "premise broken: fixture is a SYNTAX error, not a schema error: {message}"
                ));
            }
            Err(_) => {}
            Ok(_) => {
                return Err(
                    "premise broken: fixture parses cleanly, so it cannot test the narrowing"
                        .to_owned(),
                );
            }
        }

        let result = check_workspace(Some(temp.path()));
        if !matches!(result.severity, CheckSeverity::Ok) {
            return Err(format!(
                "a schema error must not be reported as malformed TOML, got {result:?}"
            ));
        }
        Ok(())
    }

    /// FOURTH CONTROL: an ABSENT config.toml must stay silent. `ee init`
    /// never writes one, so treating absence as a fault would fire on every
    /// correctly initialized workspace -- and it is why CONFIG_FILE_NOT_FOUND
    /// deliberately gets no emitter in this check.
    #[test]
    fn absent_workspace_config_stays_ok_bd_bigu7() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(temp.path().join(".ee")).map_err(|error| error.to_string())?;

        let result = check_workspace(Some(temp.path()));
        if !matches!(result.severity, CheckSeverity::Ok) {
            return Err(format!("an absent config must stay silent, got {result:?}"));
        }
        Ok(())
    }

    fn cargo_lock_package_version(package_name: &str) -> Result<String, String> {
        let mut current_name: Option<&str> = None;
        let mut current_version: Option<&str> = None;

        for line in include_str!("../../Cargo.lock")
            .lines()
            .chain(std::iter::once("[[package]]"))
        {
            if line == "[[package]]" {
                if current_name == Some(package_name) {
                    return current_version.map(ToOwned::to_owned).ok_or_else(|| {
                        format!("Cargo.lock package `{package_name}` has no version")
                    });
                }
                current_name = None;
                current_version = None;
                continue;
            }

            if let Some(value) = line
                .strip_prefix("name = \"")
                .and_then(|value| value.strip_suffix('"'))
            {
                current_name = Some(value);
            } else if let Some(value) = line
                .strip_prefix("version = \"")
                .and_then(|value| value.strip_suffix('"'))
            {
                current_version = Some(value);
            }
        }

        Err(format!(
            "Cargo.lock does not contain package `{package_name}`"
        ))
    }

    fn install_report_with_shadowed_path() -> InstallCheckReport {
        InstallCheckReport {
            command: "install check".to_owned(),
            schema: crate::models::INSTALL_CHECK_SCHEMA_V1.to_owned(),
            version: "0.12.0".to_owned(),
            current_binary: CurrentBinary {
                path: Some("/Users/alice/.local/bin/ee".to_owned()),
                version: "0.12.0".to_owned(),
                source: "running_process".to_owned(),
            },
            target: InstallTarget {
                target_triple: "x86_64-pc-windows-msvc".to_owned(),
                supported: true,
                binary_name: "ee".to_owned(),
                executable_name: "ee.exe".to_owned(),
                install_dir: "/Users/alice/.local/bin".to_owned(),
                install_path: "/Users/alice/.local/bin/ee".to_owned(),
            },
            path: InstallPathAnalysis {
                status: InstallPathStatus::Duplicate,
                path_entries: vec![
                    "/opt/old-ee".to_owned(),
                    "/Users/alice/.local/bin".to_owned(),
                ],
                binaries: vec![
                    PathBinary {
                        path: "/opt/old-ee/ee".to_owned(),
                        ordinal: 0,
                        is_current_binary: false,
                        version: Some("0.5.0".to_owned()),
                        version_status: Some("reported".to_owned()),
                    },
                    PathBinary {
                        path: "/Users/alice/.local/bin/ee".to_owned(),
                        ordinal: 1,
                        is_current_binary: true,
                        version: Some("0.12.0".to_owned()),
                        version_status: Some("reported".to_owned()),
                    },
                ],
                first_binary: Some("/opt/old-ee/ee".to_owned()),
                current_binary_on_path: true,
                duplicate_count: 2,
            },
            permissions: InstallPermissionCheck {
                status: InstallPermissionStatus::Writable,
                install_dir: "/Users/alice/.local/bin".to_owned(),
                target_path: "/Users/alice/.local/bin/ee".to_owned(),
                exists: true,
                writable: true,
            },
            update_source: UpdateSourcePosture {
                configured: false,
                offline: true,
                source: None,
                status: "offline_no_manifest".to_owned(),
            },
            freshness: InstallFreshnessReport {
                schema: INSTALL_FRESHNESS_SCHEMA_V1.to_owned(),
                verdict: InstallFreshnessVerdict::ShadowedBinary,
                authoritative: false,
                comparison: "equal".to_owned(),
                source_version: InstallVersionEvidence {
                    version: Some("0.12.0".to_owned()),
                    source: "cargo_toml".to_owned(),
                    status: "ok".to_owned(),
                    path: Some("/repo/Cargo.toml".to_owned()),
                    path_class: Some("host_local_path".to_owned()),
                },
                installed_version: InstallVersionEvidence {
                    version: Some("0.12.0".to_owned()),
                    source: "current_binary".to_owned(),
                    status: "ok".to_owned(),
                    path: Some("/Users/alice/.local/bin/ee".to_owned()),
                    path_class: Some("host_local_path".to_owned()),
                },
                path_status: InstallPathStatus::Duplicate,
                required_surfaces: vec!["install_check".to_owned()],
                missing_required_surfaces: Vec::new(),
                blocking_findings: vec![InstallFindingCode::CurrentBinaryShadowed],
                repair: "Run the first ee binary from the intended install target.".to_owned(),
            },
            findings: vec![
                InstallFinding::warning(
                    InstallFindingCode::DuplicatePathBinary,
                    "2 'ee' binaries were found in PATH",
                    "remove stale PATH entries or move the intended ee earlier",
                ),
                InstallFinding::warning(
                    InstallFindingCode::PathBinaryVersionMismatch,
                    "1 PATH ee binary reports a different version than the running binary (0.12.0): /opt/old-ee/ee=0.5.0",
                    "remove or replace stale PATH binaries",
                ),
                InstallFinding::error(
                    InstallFindingCode::CurrentBinaryShadowed,
                    "the running ee binary (/Users/alice/.local/bin/ee) is shadowed by the first PATH binary (/opt/old-ee/ee)",
                    "fix PATH ordering before trusting shell-invoked ee",
                ),
            ],
        }
    }

    fn clean_install_report() -> InstallCheckReport {
        let mut report = install_report_with_shadowed_path();
        report.path.status = InstallPathStatus::Ok;
        report.path.binaries = vec![PathBinary {
            path: "/Users/alice/.local/bin/ee".to_owned(),
            ordinal: 0,
            is_current_binary: true,
            version: Some("0.12.0".to_owned()),
            version_status: Some("reported".to_owned()),
        }];
        report.path.first_binary = Some("/Users/alice/.local/bin/ee".to_owned());
        report.path.duplicate_count = 1;
        report.freshness.verdict = InstallFreshnessVerdict::Fresh;
        report.freshness.authoritative = true;
        report.freshness.path_status = InstallPathStatus::Ok;
        report.freshness.blocking_findings.clear();
        report.freshness.repair = "Installed ee matches the local source version.".to_owned();
        report.findings = vec![InstallFinding::info(
            InstallFindingCode::NoUpdateSourceConfigured,
            "No update source is configured; install check remains local-only.",
            "Configure an update manifest when release automation is available.",
        )];
        report
    }

    fn mesh_auto_enrollment_problem_probe() -> DoctorMeshAutoEnrollmentProbe {
        DoctorMeshAutoEnrollmentProbe {
            workspace_path: "/tmp/ee-doctor-mesh".to_owned(),
            mesh_enabled: true,
            mesh_enabled_source: "test",
            tailscale: Some(TailscaleLocalReport {
                schema: "ee.tailscale.local.v1",
                installed: false,
                daemon_reachable: false,
                authenticated: false,
                binary_authentic: false,
                binary_version_raw: None,
                binary_absolute_path: None,
                shields_up: Some(true),
                tailnet_id: None,
                tailnet_display_name: None,
                self_node_key: None,
                self_tailscale_ip: None,
                self_magic_dns_name: None,
                self_advertised_tags: Vec::new(),
                self_owner: None,
                peers: Vec::new(),
                version: None,
                probe_method: crate::core::tailscale_probe::TailscaleProbeMethod::Cli,
                probe_elapsed_ms: 10,
                platform: TailscalePlatform::MacosOpen,
                degradations: Vec::new(),
            }),
            hello_responder: Some(HelloResponderStatusReport {
                schema: "ee.mesh.hello_responder.status.v1",
                running: false,
                listen_address: None,
                accepted_requests_1h: 0,
                denied_requests_1h: 0,
                rate_limited_requests_1h: 0,
                last_request_at: None,
                last_restart_at: None,
                crash_count_24h: 3,
                degraded: Vec::new(),
            }),
            audit_chain_intact: Some(false),
            steward_consecutive_failures_24h: Some(2),
            steward_state_file_readable: Some(false),
            discovery_cache_status: "not_loaded",
            discovery_cache_stale_beyond_workspace: Some(true),
            discovery_cache_hit: None,
            discovery_cache_refreshed_at: None,
            discovery_cache_tailnet_changed: None,
            discovery_cache_degraded: None,
            cached_body_hash_degraded: None,
            materialized_peer_group_count: 0,
            materialized_peer_count: 0,
            materialized_peer_group_consistent: Some(false),
            mcp_parity_present: Some(false),
        }
    }

    fn mesh_auto_enrollment_disabled_probe() -> DoctorMeshAutoEnrollmentProbe {
        DoctorMeshAutoEnrollmentProbe {
            workspace_path: "/tmp/ee-doctor-mesh".to_owned(),
            mesh_enabled: false,
            mesh_enabled_source: "default",
            tailscale: None,
            hello_responder: None,
            audit_chain_intact: None,
            steward_consecutive_failures_24h: None,
            steward_state_file_readable: None,
            discovery_cache_status: "skipped",
            discovery_cache_stale_beyond_workspace: None,
            discovery_cache_hit: None,
            discovery_cache_refreshed_at: None,
            discovery_cache_tailnet_changed: None,
            discovery_cache_degraded: None,
            cached_body_hash_degraded: None,
            materialized_peer_group_count: 0,
            materialized_peer_count: 0,
            materialized_peer_group_consistent: None,
            mcp_parity_present: None,
        }
    }

    #[test]
    fn doctor_mesh_auto_enrollment_returns_skipped_when_mesh_disabled() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_disabled_probe());

        ensure(report.enabled, false, "mesh disabled")?;
        ensure(report.checks.len(), 15, "all readiness checks emitted")?;
        ensure(
            report
                .checks
                .iter()
                .all(|check| check.status == DoctorMeshAutoEnrollmentCheckStatus::Skipped),
            true,
            "all readiness checks are skipped",
        )?;
        ensure(
            report.action_graph.actions.is_empty(),
            true,
            "disabled mesh emits no repair actions",
        )?;
        ensure(report.categorized_summary.skipped, 15, "skipped count")
    }

    #[test]
    fn doctor_mesh_action_graph_schema_reuses_shared_repair_action_graph_v1() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());

        ensure(
            report.action_graph.schema.as_str(),
            REPAIR_ACTION_GRAPH_SCHEMA_V1,
            "action graph schema",
        )
    }

    #[test]
    fn doctor_mesh_action_graph_orders_dependencies_topologically() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());
        let order = &report.action_graph.topologically_ordered_execution;
        let position = |id: &str| {
            order
                .iter()
                .position(|candidate| candidate == id)
                .ok_or_else(|| format!("missing action {id}"))
        };

        ensure(
            position("tailscale_install")? < position("tailscale_up")?,
            true,
            "tailscale install precedes tailscale up",
        )?;
        ensure(
            position("tailscale_up")? < position("ee_daemon_start")?,
            true,
            "tailscale up precedes daemon start",
        )?;
        ensure(
            position("ee_daemon_start")? < position("ee_mesh_auto_enroll")?,
            true,
            "daemon start precedes auto-enroll",
        )
    }

    #[test]
    fn doctor_mesh_action_graph_groups_independent_actions_for_parallel_execution() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());
        let first_group = report
            .action_graph
            .parallelizable_groups
            .first()
            .ok_or_else(|| "expected at least one parallel group".to_owned())?;

        ensure(
            first_group.contains(&"inspect_auto_enrollment_audit".to_owned())
                && first_group.contains(&"inspect_steward_state".to_owned()),
            true,
            "independent inspection actions share first group",
        )?;
        ensure(
            first_group.len() > 1,
            true,
            "first group has parallel actions",
        )
    }

    #[test]
    fn doctor_mesh_action_graph_estimates_action_and_total_duration() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());
        let sum = report
            .action_graph
            .actions
            .iter()
            .map(|action| u64::from(action.estimated_duration_seconds))
            .sum::<u64>();

        ensure(
            report.action_graph.estimated_total_duration_seconds,
            sum,
            "total duration sums actions",
        )?;
        ensure(sum > 0, true, "duration is non-zero")
    }

    #[test]
    fn doctor_mesh_action_graph_distinguishes_action_kinds() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());
        let kinds = report
            .action_graph
            .actions
            .iter()
            .map(|action| action.kind.as_str())
            .collect::<std::collections::BTreeSet<_>>();

        ensure(
            kinds.contains("shell_command"),
            true,
            "shell command action",
        )?;
        ensure(
            kinds.contains("ee_subcommand"),
            true,
            "ee subcommand action",
        )?;
        ensure(
            kinds.contains("external_tool"),
            true,
            "external tool action",
        )?;
        ensure(kinds.contains("manual_step"), true, "manual step action")
    }

    #[test]
    fn doctor_mesh_action_graph_escapes_shell_sensitive_workspace_path() -> TestResult {
        let mut probe = mesh_auto_enrollment_problem_probe();
        probe.workspace_path = "/tmp/ee \"quoted\" $HOME".to_owned();
        let report = DoctorMeshAutoEnrollmentReport::from_probe(&probe);
        let expected = "--workspace \"/tmp/ee \\\"quoted\\\" \\$HOME\"";

        for action in &report.action_graph.actions {
            if action.command.contains("--workspace") {
                ensure(
                    action.command.contains(expected),
                    true,
                    &format!("{} command quotes workspace", action.id),
                )?;
            }
            if let Some(reversal) = &action.reversal_command {
                if reversal.contains("--workspace") {
                    ensure(
                        reversal.contains(expected),
                        true,
                        &format!("{} reversal quotes workspace", action.id),
                    )?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn doctor_mesh_action_graph_marks_reversible_and_destructive_actions() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());
        let disable = report
            .action_graph
            .actions
            .iter()
            .find(|action| action.id == "ee_mesh_disable")
            .ok_or_else(|| "ee_mesh_disable action missing".to_owned())?;
        let daemon = report
            .action_graph
            .actions
            .iter()
            .find(|action| action.id == "ee_daemon_start")
            .ok_or_else(|| "ee_daemon_start action missing".to_owned())?;

        ensure(disable.reversible, false, "mesh disable is not reversible")?;
        ensure(
            disable.requires_user_confirmation,
            true,
            "mesh disable requires confirmation",
        )?;
        ensure(daemon.reversible, true, "daemon start is reversible")
    }

    #[test]
    fn doctor_mesh_categorized_summary_matches_individual_checks() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());
        let recomputed = DoctorMeshAutoEnrollmentSummary::from_checks(&report.checks);

        ensure(
            &report.categorized_summary,
            &recomputed,
            "summary matches checks",
        )?;
        ensure(report.categorized_summary.total, 15, "summary total")
    }

    #[test]
    fn doctor_report_gather_returns_checks() -> TestResult {
        let report = DoctorReport::gather_with_workspace(None);

        ensure(
            report.checks.len() >= 5,
            true,
            "should have at least 5 checks",
        )?;

        let runtime = report.checks.iter().find(|c| c.name == "runtime");
        ensure(runtime.is_some(), true, "runtime check exists")?;
        ensure(
            runtime.map(|c| c.severity),
            Some(CheckSeverity::Ok),
            "runtime is ok",
        )?;

        let install_path = report.checks.iter().find(|c| c.name == "ee_install_path");
        ensure(
            install_path.map(|c| c.tier),
            Some(CheckTier::Advisory),
            "ee install PATH check is advisory",
        )?;

        Ok(())
    }

    #[test]
    fn reranker_posture_reports_unavailable_automatic_repair_honestly() -> TestResult {
        let check = reranker_posture_check_result(Some(false), None);

        ensure(check.name, "reranker_posture", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Warning,
            "missing reranker severity",
        )?;
        ensure(check.tier, CheckTier::Advisory, "check tier")?;
        ensure(
            check.repair.is_none(),
            true,
            "automatic repair is unavailable",
        )?;
        ensure(
            check.message.contains("Permanent capability gap"),
            true,
            "message classifies permanent gap",
        )?;
        ensure(
            check.message.contains("Network download"),
            true,
            "message is honest about unavailable network download",
        )?;
        ensure(
            check.message.contains("verified offline artifact"),
            true,
            "message explains the verified offline repair posture",
        )
    }

    #[test]
    fn reranker_posture_available_and_uninspectable_are_non_blocking() -> TestResult {
        let available = reranker_posture_check_result(Some(true), None);
        let unknown = reranker_posture_check_result(None, Some("no workspace path"));
        let transient = reranker_transient_failure_check(
            "registered local reranker artifacts could not be loaded.",
        );

        ensure(available.severity, CheckSeverity::Ok, "available severity")?;
        ensure(available.tier, CheckTier::Advisory, "available tier")?;
        ensure(unknown.severity, CheckSeverity::Ok, "unknown severity")?;
        ensure(unknown.tier, CheckTier::Advisory, "unknown tier")?;
        ensure(
            transient.severity,
            CheckSeverity::Warning,
            "transient severity",
        )?;
        ensure(
            transient.is_permanent_capability_gap(),
            false,
            "transient failure is not a permanent gap",
        )?;
        ensure(
            unknown.message.contains("could not be inspected"),
            true,
            "unknown posture remains explicit",
        )
    }

    #[test]
    fn doctor_report_overall_healthy_reflects_all_checks() -> TestResult {
        let report = DoctorReport::gather_with_workspace(None);

        let has_topline_issues = report.checks.iter().any(|c| !c.is_topline_healthy());

        ensure(
            report.overall_healthy,
            !has_topline_issues,
            "overall_healthy matches core check status",
        )
    }

    #[test]
    fn check_result_ok_has_no_error_code() -> TestResult {
        let check = CheckResult::ok("test", "All good");
        ensure(check.error_code.is_none(), true, "ok has no error code")?;
        ensure(check.repair.is_none(), true, "ok has no repair")?;
        ensure(check.tier, CheckTier::Core, "ok defaults to core")
    }

    #[test]
    fn check_result_warning_has_error_code_and_repair() -> TestResult {
        let check = CheckResult::warning("test", "Issue found", error_codes::DATABASE_NOT_FOUND);
        ensure(check.error_code.is_some(), true, "warning has error code")?;
        ensure(check.repair.is_some(), true, "warning has repair from code")
    }

    #[test]
    fn ee_install_path_advisory_names_shadowing_paths_versions_and_repair() -> TestResult {
        let report = install_report_with_shadowed_path();
        let check = ee_install_path_check_from_report(&report);

        ensure(check.name, "ee_install_path", "check name")?;
        ensure(check.tier, CheckTier::Advisory, "check is advisory")?;
        ensure(check.severity, CheckSeverity::Warning, "check severity")?;
        ensure(
            check.is_topline_healthy(),
            true,
            "install PATH warnings do not affect top-line memory health",
        )?;
        ensure(
            check.error_code,
            None,
            "advisory does not invent error code",
        )?;
        ensure(check.repair.is_some(), true, "repair hint is present")?;

        for needle in [
            "duplicate_path_binary",
            "current_binary_shadowed",
            "path_binary_version_mismatch",
            "/opt/old-ee/ee",
            "0.5.0",
            "/Users/alice/.local/bin/ee",
            "0.12.0",
            "local source version 0.12.0",
            "freshness shadowed_binary",
            "no network lookup",
        ] {
            ensure(
                check.message.contains(needle),
                true,
                &format!("message includes {needle}"),
            )?;
        }

        Ok(())
    }

    #[test]
    fn ee_install_path_clean_report_is_advisory_ok() -> TestResult {
        let report = clean_install_report();
        let check = ee_install_path_check_from_report(&report);

        ensure(check.name, "ee_install_path", "check name")?;
        ensure(check.tier, CheckTier::Advisory, "check is advisory")?;
        ensure(check.severity, CheckSeverity::Ok, "clean severity")?;
        ensure(
            check
                .message
                .contains("no shadowed or stale ee binary detected"),
            true,
            "clean message",
        )
    }

    #[test]
    fn ee_install_path_missing_path_binary_reports_empty_path_without_core_degradation()
    -> TestResult {
        let mut report = clean_install_report();
        report.path.status = InstallPathStatus::Missing;
        report.path.path_entries = Vec::new();
        report.path.binaries = Vec::new();
        report.path.first_binary = None;
        report.path.current_binary_on_path = false;
        report.path.duplicate_count = 0;
        report.freshness.verdict = InstallFreshnessVerdict::PathBinaryMissing;
        report.freshness.authoritative = false;
        report.freshness.path_status = InstallPathStatus::Missing;
        report.freshness.blocking_findings = vec![InstallFindingCode::BinaryNotOnPath];
        report.findings = vec![InstallFinding::warning(
            InstallFindingCode::BinaryNotOnPath,
            "no 'ee' binary was found in PATH",
            "Install into a PATH directory or update PATH explicitly after install.",
        )];

        let check = ee_install_path_check_from_report(&report);

        ensure(check.tier, CheckTier::Advisory, "check is advisory")?;
        ensure(check.severity, CheckSeverity::Warning, "check severity")?;
        ensure(
            check.is_topline_healthy(),
            true,
            "missing PATH binary remains advisory-only",
        )?;
        ensure(
            check.message.contains("binary_not_on_path"),
            true,
            "finding code included",
        )?;
        ensure(
            check.message.contains("No ee binary was found on PATH"),
            true,
            "empty PATH summary included",
        )?;
        ensure(
            check.message.contains("freshness path_binary_missing"),
            true,
            "freshness verdict included",
        )
    }

    #[test]
    fn ee_install_path_omits_extra_path_binaries_deterministically() -> TestResult {
        let mut report = install_report_with_shadowed_path();
        report.path.binaries.extend([
            PathBinary {
                path: "/opt/backup-ee/ee".to_owned(),
                ordinal: 2,
                is_current_binary: false,
                version: None,
                version_status: Some("unparseable".to_owned()),
            },
            PathBinary {
                path: "/nix/store/ee/bin/ee".to_owned(),
                ordinal: 3,
                is_current_binary: false,
                version: Some("0.10.0".to_owned()),
                version_status: Some("reported".to_owned()),
            },
            PathBinary {
                path: "/tmp/extra-ee/ee".to_owned(),
                ordinal: 4,
                is_current_binary: false,
                version: Some("0.11.0".to_owned()),
                version_status: Some("reported".to_owned()),
            },
        ]);
        report.path.duplicate_count = report.path.binaries.len();

        let check = ee_install_path_check_from_report(&report);

        ensure(
            check.message.contains("#0 /opt/old-ee/ee"),
            true,
            "first binary shown",
        )?;
        ensure(
            check.message.contains("#3 /nix/store/ee/bin/ee"),
            true,
            "fourth binary shown",
        )?;
        ensure(
            check.message.contains("/tmp/extra-ee/ee"),
            false,
            "fifth binary omitted from bounded summary",
        )?;
        ensure(
            check
                .message
                .contains("1 additional PATH ee binary/binaries omitted"),
            true,
            "omitted count included",
        )
    }

    #[test]
    fn ee_install_path_omits_extra_advisory_findings_deterministically() -> TestResult {
        let mut report = install_report_with_shadowed_path();
        report.findings.extend([
            InstallFinding::warning(
                InstallFindingCode::InstalledBinaryStale,
                "UNIQUE_OMITTED_STALE_SENTINEL installed binary is stale",
                "adopt a verified artifact",
            ),
            InstallFinding::warning(
                InstallFindingCode::InstalledVersionUnknown,
                "UNIQUE_OMITTED_UNKNOWN_SENTINEL installed version is unknown",
                "run the intended PATH binary directly",
            ),
        ]);

        let check = ee_install_path_check_from_report(&report);

        ensure(
            check
                .message
                .contains("2 additional install advisory finding(s) omitted"),
            true,
            "omitted advisory finding count included",
        )?;
        ensure(
            check.message.contains("UNIQUE_OMITTED_STALE_SENTINEL"),
            false,
            "fourth advisory finding detail omitted",
        )?;
        ensure(
            check.message.contains("UNIQUE_OMITTED_UNKNOWN_SENTINEL"),
            false,
            "fifth advisory finding detail omitted",
        )
    }

    #[test]
    fn ee_install_path_non_path_install_errors_do_not_become_doctor_degradations() -> TestResult {
        let mut report = clean_install_report();
        report.findings = vec![InstallFinding::error(
            InstallFindingCode::InstallDirNotWritable,
            "install target is not writable",
            "Choose a writable --install-dir.",
        )];

        let check = ee_install_path_check_from_report(&report);

        ensure(check.name, "ee_install_path", "check name")?;
        ensure(check.tier, CheckTier::Advisory, "check is advisory")?;
        ensure(
            check.severity,
            CheckSeverity::Ok,
            "non-PATH finding ignored",
        )?;
        ensure(
            check.message.contains("install_dir_not_writable"),
            false,
            "non-PATH install error not surfaced through PATH advisory",
        )?;
        ensure(check.is_topline_healthy(), true, "top-line remains healthy")
    }

    #[test]
    fn posture_ignores_advisory_install_path_warning() -> TestResult {
        let checks = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::ok("database", "ok"),
            ee_install_path_check_from_report(&install_report_with_shadowed_path()),
        ];

        ensure(
            Posture::from_checks(&checks, None),
            Posture::Ok,
            "advisory warning ignored by posture",
        )?;
        ensure(
            checks.iter().all(CheckResult::is_topline_healthy),
            true,
            "advisory warning ignored by legacy healthy bool",
        )
    }

    #[test]
    fn cass_limited_capability_is_info_not_warning() -> TestResult {
        let check = cass_check_from_capability(crate::models::CapabilityStatus::Degraded);

        ensure(check.name, "cass", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Ok,
            "limited CASS is optional evidence, not memory-health degradation",
        )?;
        ensure(
            check.message.contains(CASS_LIMITED_ADVISORY_CODE),
            true,
            "message keeps a stable advisory code for fixture visibility",
        )?;
        ensure(
            check
                .message
                .contains("explicit ee remember/search/pack remain available"),
            true,
            "message names unaffected memory path",
        )?;
        ensure(
            check.error_code,
            Some(error_codes::CASS_DEGRADED),
            "full report still exposes CASS diagnostic code",
        )?;
        ensure(check.repair, Some("cass health"), "repair command")?;
        ensure(
            check.advisory().is_topline_healthy(),
            true,
            "limited CASS cannot flip the doctor top-line",
        )
    }

    #[test]
    fn rch_worker_pressure_blocked_is_info_and_repairable() -> TestResult {
        let report = RchWorkerPressureReport {
            schema: super::super::swarm_brief::RCH_WORKER_PRESSURE_SCHEMA_V1,
            status: "healthy_but_pressure_blocked".to_string(),
            worker_count: 2,
            usable_worker_count: 0,
            blocked_worker_count: 2,
            stale_worker_count: 0,
            unknown_worker_count: 0,
            workers: Vec::new(),
        };

        let check = check_rch_worker_pressure(&report);

        ensure(check.name, "rch_worker_pressure", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Ok,
            "build-offload pressure is informational for memory health",
        )?;
        ensure(
            check.message.contains(RCH_WORKER_PRESSURE_ADVISORY_CODE),
            true,
            "message preserves advisory code for full report observability",
        )?;
        ensure(
            check.error_code,
            None,
            "check does not invent ee error code",
        )?;
        ensure(
            check.repair,
            Some("rch status --workers --jobs --json"),
            "repair command",
        )
    }

    #[test]
    fn doctor_report_includes_memory_tier_posture_checks() -> TestResult {
        let report = DoctorReport::gather_with_workspace(None);

        ensure(
            report
                .checks
                .iter()
                .any(|check| check.name == "lexical_ram_tier"),
            true,
            "lexical RAM-tier doctor check exists",
        )?;
        ensure(
            report
                .checks
                .iter()
                .any(|check| check.name == "graph_numa_pin"),
            true,
            "graph NUMA pin doctor check exists",
        )?;
        ensure(
            report
                .checks
                .iter()
                .any(|check| check.name == "graph_snapshot" && check.tier == CheckTier::Advisory),
            true,
            "graph freshness doctor check is advisory",
        )?;
        ensure(
            report
                .checks
                .iter()
                .any(|check| check.name == "daemon_socket_reachable"),
            true,
            "daemon socket doctor check exists",
        )
    }

    #[test]
    fn daemon_socket_check_is_ok_when_socket_is_absent() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let socket_path = temp.path().join("missing-daemon.sock");

        let check = check_daemon_socket_reachable_at(&socket_path);

        ensure(check.name, "daemon_socket_reachable", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Ok,
            "absent optional daemon is ok",
        )?;
        ensure(
            check.message.contains("not present"),
            true,
            "message explains absent optional daemon",
        )
    }

    #[cfg(unix)]
    #[test]
    fn daemon_socket_check_warns_when_path_is_not_socket() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let socket_path = temp.path().join("daemon.sock");
        std::fs::write(&socket_path, b"not a socket").map_err(|error| error.to_string())?;

        let check = check_daemon_socket_reachable_at(&socket_path);

        ensure(check.name, "daemon_socket_reachable", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Warning,
            "non-socket daemon path warns",
        )?;
        ensure(
            check.message.contains("not a Unix-domain socket"),
            true,
            "message explains non-socket path",
        )?;
        ensure(check.repair.is_some(), true, "warning has repair guidance")
    }

    #[cfg(unix)]
    #[test]
    fn daemon_socket_check_is_ok_when_socket_accepts_connection() -> TestResult {
        let temp = crate::testing::short_socket_tempdir().map_err(|error| error.to_string())?;
        let socket_path = temp.path().join("daemon.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket_path).map_err(|error| {
            format!(
                "bind daemon socket fixture {}: {error}",
                socket_path.display()
            )
        })?;

        let check = check_daemon_socket_reachable_at(&socket_path);

        ensure(check.name, "daemon_socket_reachable", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Ok,
            "connectable daemon socket is ok",
        )?;
        ensure(
            check.message.contains("accepts local connections"),
            true,
            "message explains reachable daemon socket",
        )
    }

    #[test]
    fn lexical_ram_tier_check_is_ok_when_disabled() -> TestResult {
        let check = check_lexical_ram_tier_with_config(None, LexicalRamTierConfig::disabled());

        ensure(check.name, "lexical_ram_tier", "check name")?;
        ensure(check.severity, CheckSeverity::Ok, "disabled is ok")?;
        ensure(
            check.message.contains("disabled"),
            true,
            "message explains disabled posture",
        )
    }

    #[test]
    fn lexical_ram_tier_check_warns_when_enabled_but_degraded() -> TestResult {
        let check = check_lexical_ram_tier_with_config(
            None,
            LexicalRamTierConfig {
                enabled: true,
                request_hugepages: false,
                populate_on_open: true,
            },
        );

        ensure(check.name, "lexical_ram_tier", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Warning,
            "enabled scaffold degrades",
        )?;
        ensure(
            check.message.contains("degraded codes:"),
            true,
            "message includes degraded codes",
        )?;
        ensure(
            check.repair.is_some(),
            true,
            "degraded posture has repair guidance",
        )
    }

    #[test]
    fn graph_numa_pin_check_is_ok_when_disabled() -> TestResult {
        let check = check_graph_numa_pin_with_config(None, NumaPinConfig::disabled());

        ensure(check.name, "graph_numa_pin", "check name")?;
        ensure(check.severity, CheckSeverity::Ok, "disabled is ok")?;
        ensure(
            check.message.contains("disabled"),
            true,
            "message explains disabled posture",
        )
    }

    fn graph_numa_pin_result_with_codes(codes: Vec<&'static str>) -> NumaPinResult {
        NumaPinResult {
            schema: crate::graph::numa_pin::STATUS_GRAPH_NUMA_PIN_SCHEMA_V1,
            platform: crate::graph::numa_pin::NumaPinPlatform::Linux,
            supported: true,
            enabled: true,
            attempted: true,
            succeeded: false,
            preferred_node: std::borrow::Cow::Borrowed(
                crate::graph::numa_pin::NUMA_PIN_PREFERRED_NODE_AUTO,
            ),
            populate_requested: true,
            bytes_resident: 0,
            populated: false,
            fallback_path: crate::graph::numa_pin::NumaPinFallbackPath::SoftwareNotImplemented,
            snapshot_path: Some(PathBuf::from(".ee/graph")),
            degraded_codes: codes,
        }
    }

    #[test]
    fn graph_numa_pin_linux_not_implemented_is_ok_not_applicable() -> TestResult {
        let result = graph_numa_pin_result_with_codes(vec![NUMA_PIN_LINUX_NOT_IMPLEMENTED_CODE]);
        let check = graph_numa_pin_check_from_result(&result);

        ensure(check.name, "graph_numa_pin", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Ok,
            "linux scaffold is not applicable, not warning",
        )?;
        ensure(
            check
                .message
                .contains("not implemented on this Linux platform"),
            true,
            "message explains platform not-applicable status",
        )?;
        ensure(
            check
                .message
                .contains("no effect on ee memory storage or retrieval"),
            true,
            "message separates graph optimization from memory health",
        )?;
        ensure(
            check.message.contains(NUMA_PIN_LINUX_NOT_IMPLEMENTED_CODE),
            true,
            "message preserves degraded code for observability",
        )?;
        ensure(
            check.is_topline_healthy(),
            true,
            "not-applicable scaffold cannot degrade top-line",
        )?;
        ensure(
            check
                .repair
                .is_some_and(|repair| repair.contains("bd-1prrl.3")),
            true,
            "repair points at syscall follow-up",
        )
    }

    #[test]
    fn graph_numa_pin_check_warns_when_enabled_real_failure_degrades() -> TestResult {
        let result = graph_numa_pin_result_with_codes(vec!["numa_pin_syscall_failed"]);
        let check = graph_numa_pin_check_from_result(&result);

        ensure(check.name, "graph_numa_pin", "check name")?;
        ensure(
            check.severity,
            CheckSeverity::Warning,
            "enabled real failure warns",
        )?;
        ensure(
            check.message.contains("degraded codes:"),
            true,
            "message includes degraded codes",
        )?;
        ensure(
            check.repair.is_some(),
            true,
            "degraded posture has repair guidance",
        )
    }

    #[test]
    fn check_severity_strings_are_stable() -> TestResult {
        ensure(CheckSeverity::Ok.as_str(), "ok", "ok")?;
        ensure(CheckSeverity::Warning.as_str(), "warning", "warning")?;
        ensure(CheckSeverity::Error.as_str(), "error", "error")
    }

    #[test]
    fn fix_plan_contains_only_fixable_issues() -> TestResult {
        let report = DoctorReport::gather_with_workspace(None);
        let plan = report.to_fix_plan();

        for step in &plan.steps {
            ensure(!step.command.is_empty(), true, "step has a command")?;
            ensure(
                step.severity != CheckSeverity::Ok,
                true,
                "step is not an ok check",
            )?;
        }

        Ok(())
    }

    #[test]
    fn fix_plan_steps_are_ordered() -> TestResult {
        let report = DoctorReport::gather_with_workspace(None);
        let plan = report.to_fix_plan();

        for (idx, step) in plan.steps.iter().enumerate() {
            ensure(step.order, idx + 1, "step order is sequential")?;
        }

        Ok(())
    }

    #[test]
    fn fix_plan_counts_match() -> TestResult {
        let report = DoctorReport::gather_with_workspace(None);
        let plan = report.to_fix_plan();

        let unhealthy_count = report
            .checks
            .iter()
            .filter(|c| !c.severity.is_healthy())
            .count();
        ensure(plan.total_issues, unhealthy_count, "total_issues matches")?;

        let step_count = report
            .checks
            .iter()
            .filter(|c| !c.severity.is_healthy() && c.repair.is_some())
            .count();
        ensure(plan.steps.len(), step_count, "steps count matches")?;
        let auto_repair_count = plan
            .steps
            .iter()
            .filter(|step| step.fix_mode == crate::core::doctor_fixers::FixMode::AutoRepair)
            .count();
        ensure(
            plan.fixable_issues,
            auto_repair_count,
            "fixable_issues matches",
        )?;

        Ok(())
    }

    #[test]
    fn fix_plan_counts_only_what_fix_repairs_as_fixable() -> TestResult {
        use crate::core::doctor_fixers::FixMode;

        fn plan_for(checks: Vec<CheckResult>) -> FixPlan {
            let mut report = DoctorReport::gather_with_workspace(None);
            report.checks = checks;
            report.to_fix_plan()
        }
        fn modes(plan: &FixPlan) -> Vec<(&'static str, FixMode, Option<&'static str>)> {
            plan.steps
                .iter()
                .map(|step| (step.subsystem, step.fix_mode, step.fix_finding))
                .collect()
        }

        // Readable store: a repair, a guidance-only dispatch, and a step with
        // only a hint.
        let plan = plan_for(vec![
            CheckResult::warning(
                "search_index",
                "Search index is missing.",
                error_codes::INDEX_NOT_FOUND,
            ),
            CheckResult::warning(
                "cass",
                "CASS capabilities limited.",
                error_codes::CASS_DEGRADED,
            ),
            CheckResult::warning(
                "shard_fanout",
                "Shard fan-out configuration is unsafe.",
                error_codes::CONFIG_INVALID_VALUE,
            ),
            CheckResult::ok("runtime", "ok"),
        ]);
        ensure(
            modes(&plan),
            vec![
                (
                    "search_index",
                    FixMode::AutoRepair,
                    Some("search_index_missing"),
                ),
                (
                    "cass",
                    FixMode::AutoGuidance,
                    Some("cass_integration_drift"),
                ),
                ("shard_fanout", FixMode::Manual, None),
            ],
            "readable store: per-step fix modes",
        )?;
        ensure(plan.total_issues, 3, "readable store: total issues")?;
        // Only the index repair is fixable. Before bd-223vl M3 this counted 3.
        ensure(plan.fixable_issues, 1, "readable store: fixable issues")?;

        // Unopenable store (bd-xa6ud): the database gets guidance and the
        // index rebuild that would read it is not dispatched, so nothing here
        // is fixable even though the index step has a repair hint.
        let plan = plan_for(vec![
            CheckResult::error(
                "database",
                "Database readiness check failed.",
                error_codes::DATABASE_CORRUPTED,
            ),
            CheckResult::warning(
                "search_index",
                "Search index is missing.",
                error_codes::INDEX_NOT_FOUND,
            ),
        ]);
        ensure(
            modes(&plan),
            vec![
                (
                    "database",
                    FixMode::AutoGuidance,
                    Some("database_corrupted"),
                ),
                ("search_index", FixMode::Manual, None),
            ],
            "unreadable store: per-step fix modes",
        )?;
        ensure(plan.fixable_issues, 0, "unreadable store: fixable issues")
    }

    #[test]
    fn doctor_report_uses_explicit_workspace_path() -> TestResult {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir(dir.path().join(".ee"))
            .map_err(|error| format!("failed to create .ee dir: {error}"))?;

        let report = DoctorReport::gather_for_workspace(dir.path());
        let workspace = report
            .checks
            .iter()
            .find(|check| check.name == "workspace")
            .ok_or_else(|| "workspace check missing".to_string())?;

        ensure(
            workspace.severity,
            CheckSeverity::Ok,
            "workspace check should inspect selected path",
        )?;
        ensure(
            workspace
                .message
                .contains(&dir.path().display().to_string()),
            true,
            "workspace message includes selected path",
        )
    }

    #[cfg(unix)]
    #[test]
    fn doctor_database_checks_do_not_wait_for_or_modify_a_held_writer() -> TestResult {
        use std::os::unix::fs::PermissionsExt;

        use rustix::fs::{FlockOperation, flock};

        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        std::fs::create_dir(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let database = workspace.join(".ee/ee.db");
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &stable_workspace_id(workspace),
                &crate::db::CreateWorkspaceInput {
                    path: workspace.display().to_string(),
                    name: Some("nonblocking doctor".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        drop(connection);

        let lock_path = workspace.join(".ee/ee.write.lock");
        let lock_before = std::fs::read(&lock_path).map_err(|error| error.to_string())?;
        let database_before = std::fs::read(&database).map_err(|error| error.to_string())?;
        // A read-only store and lock remain inspectable. The diagnostic must
        // neither upgrade their permissions nor require a writable lock open.
        for path in [&database, &lock_path] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400))
                .map_err(|error| error.to_string())?;
        }
        let holder = std::fs::File::open(&lock_path).map_err(|error| error.to_string())?;
        flock(&holder, FlockOperation::NonBlockingLockExclusive)
            .map_err(|error| error.to_string())?;

        let _embedder_guard = crate::core::index::install_test_workspace_embedder(
            &stable_workspace_id(workspace),
            crate::search::EmbedderStack::from_parts(
                std::sync::Arc::new(crate::search::HashEmbedder::default_256()),
                None,
            ),
        );
        let started = std::time::Instant::now();
        let _ = check_embedding_posture(Some(workspace));
        let locked = check_database(Some(workspace));
        let _ = check_search_index(Some(workspace));
        let elapsed = started.elapsed();
        if elapsed >= std::time::Duration::from_secs(10) {
            return Err(format!(
                "doctor database checks waited behind the writer for {elapsed:?}"
            ));
        }
        ensure(
            locked.error_code,
            Some(error_codes::DATABASE_LOCKED),
            "active writer retains the lock-specific diagnosis",
        )?;
        ensure(locked.severity, CheckSeverity::Error, "writes are blocked")?;
        ensure(
            locked
                .repair
                .is_some_and(|repair| repair.contains("leave the database")),
            true,
            "lock repair preserves the live store",
        )?;
        ensure(
            std::fs::read(&lock_path).map_err(|error| error.to_string())?,
            lock_before.clone(),
            "held writer epoch was not changed",
        )?;
        drop(holder);

        ensure(
            check_database(Some(workspace)).severity,
            CheckSeverity::Ok,
            "database is readable after the writer releases",
        )?;
        let _ = check_embedding_posture(Some(workspace));
        let _ = check_search_index(Some(workspace));
        ensure(
            std::fs::read(&lock_path).map_err(|error| error.to_string())?,
            lock_before,
            "uncontended inspection did not advance the writer epoch",
        )?;
        ensure(
            std::fs::read(&database).map_err(|error| error.to_string())?,
            database_before,
            "read-only database bytes were preserved",
        )?;
        for path in [&database, &lock_path] {
            ensure(
                std::fs::metadata(path)
                    .map_err(|error| error.to_string())?
                    .permissions()
                    .mode()
                    & 0o777,
                0o400,
                "inspection preserved read-only permissions",
            )?;
        }
        Ok(())
    }

    #[test]
    fn doctor_missing_store_recovery_agrees_with_integrity_and_canary() -> TestResult {
        // pop-ee_db-missing and pop-wal_shm-stale_sidecar. Include an empty
        // directory and a failed inspection as separate controls.
        for (entry, reason) in [
            ("", None),
            ("backups/", None),
            ("backups", Some("cannot be inspected")),
            ("backups/item", Some("backup directory")),
            ("index.previous/item", Some("retained search index")),
            ("index.previous.001/item", Some("numbered retained")),
            ("index.previous.1000/item", Some("numbered retained")),
            ("index.previous.notes/item", None),
            ("other.previous.001/item", None),
            ("ee.db-wal", Some("WAL sidecar")),
            ("ee.db-shm", Some("shared-memory")),
            ("ee.db-journal", Some("rollback journal")),
            ("ee.db-wal-cert", Some("WAL certificate")),
            ("ee.db-wal-cert-head", Some("WAL certificate head")),
            ("ee.db-fsqlite-ns-gate", Some("namespace gate")),
            ("ee.db-fsqlite-ns-use", Some("namespace record")),
            ("ee.db.fsqlite-migration-state", Some("migration record")),
        ] {
            let root = tempfile::tempdir().map_err(|error| error.to_string())?;
            let workspace = root.path();
            let store = workspace.join(".ee");
            std::fs::create_dir(&store).map_err(|error| error.to_string())?;
            if let Some((directory, _)) = entry.split_once('/') {
                std::fs::create_dir(store.join(directory)).map_err(|error| error.to_string())?;
            }
            let file = !entry.is_empty() && !entry.ends_with('/');
            if file {
                std::fs::write(store.join(entry), b"preserve")
                    .map_err(|error| error.to_string())?;
            }
            let check = check_database(Some(workspace));
            let repair = if let Some(reason) = reason {
                assert!(check.message.contains(reason), "{entry}: {}", check.message);
                Some("ee backup list --workspace .")
            } else {
                Some("ee init --workspace .")
            };
            assert_eq!(check.error_code, Some(error_codes::DATABASE_NOT_FOUND));
            assert_eq!(check.severity, CheckSeverity::Warning);
            assert_eq!(check.repair, repair, "{entry}");
            for dry_run in [true, false] {
                let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
                    workspace_path: workspace.to_path_buf(),
                    database_path: None,
                    workspace_id: String::new(),
                    sample_size: 1,
                    create_canary: true,
                    dry_run,
                });
                assert_eq!(report.status, IntegrityDiagnosticsStatus::Degraded);
                assert_eq!(report.checks[0].repair, repair, "{entry}");
                assert_eq!(report.degraded[0].repair, repair, "{entry}");
                assert_eq!(report.canary.repair, repair, "{entry}");
                assert_eq!(
                    report.canary.status,
                    if dry_run {
                        IntegrityCanaryStatus::DryRun
                    } else {
                        IntegrityCanaryStatus::Skipped
                    }
                );
            }
            assert!(!store.join("ee.db").exists());
            assert!(!store.join("ee.write.lock").exists());
            if file {
                let bytes = std::fs::read(store.join(entry)).map_err(|error| error.to_string())?;
                assert_eq!(bytes, b"preserve", "{entry}");
            }
        }
        Ok(())
    }

    #[test]
    fn doctor_orphan_wal_is_preserved_at_the_selected_store() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        let seed = DbConnection::open_file(workspace.join("seed.db"))
            .map_err(|error| error.to_string())?;
        seed.migrate().map_err(|error| error.to_string())?;
        let wal =
            std::fs::read(workspace.join("seed.db-wal")).map_err(|error| error.to_string())?;
        assert!(wal.len() >= 32, "expected a real WAL header");
        let database = workspace.join("selected.db");
        let sidecar = workspace.join("selected.db-wal");
        std::fs::write(&sidecar, &wal).map_err(|error| error.to_string())?;
        let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: workspace.to_path_buf(),
            database_path: Some(database.clone()),
            workspace_id: String::new(),
            sample_size: 1,
            create_canary: true,
            dry_run: false,
        });
        assert!(report.checks[0].message.contains("WAL sidecar"));
        assert_eq!(report.canary.repair, Some("ee backup list --workspace ."));
        assert!(!database.exists());
        assert!(!workspace.join("selected.db-shm").exists());
        assert_eq!(
            std::fs::read(sidecar).map_err(|error| error.to_string())?,
            wal
        );

        let store = workspace.join(".ee");
        std::fs::create_dir(&store).map_err(|error| error.to_string())?;
        let orphan = store.join("ee.db-wal");
        std::fs::write(&orphan, &wal).map_err(|error| error.to_string())?;
        let doctor = DoctorReport::gather_for_workspace(workspace);
        assert!(doctor.checks.iter().any(|check| {
            check.name == "wal_pressure"
                && check.message.contains("not inspected")
                && check.repair.is_none()
        }));
        assert!(doctor.checks.iter().any(|check| {
            check.name == "search_index"
                && check.error_code == Some(error_codes::DATABASE_NOT_FOUND)
                && check.repair.is_none()
        }));
        let plan = doctor.to_fix_plan();
        assert!(plan.steps.iter().any(|step| {
            step.subsystem == "database"
                && step.command == "ee backup list --workspace ."
                && step.fix_finding == Some("database_missing")
        }));
        assert!(!plan.steps.iter().any(|step| {
            step.command.contains("ee init") || step.command.contains("ee index rebuild")
        }));
        assert!(!store.join("ee.db").exists());
        assert!(!store.join("ee.db-shm").exists());
        assert_eq!(
            std::fs::read(orphan).map_err(|error| error.to_string())?,
            wal
        );
        Ok(())
    }

    #[test]
    fn doctor_preserves_wals_with_damaged_headers_or_torn_frames() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let seed_path = root.path().join("seed.db");
        let seed = DbConnection::open_file(&seed_path).map_err(|error| error.to_string())?;
        seed.migrate().map_err(|error| error.to_string())?;
        seed.insert_workspace(
            TEST_WORKSPACE_ID,
            &crate::db::CreateWorkspaceInput {
                path: root.path().display().to_string(),
                name: Some("WAL test".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;
        let wal = std::fs::read(root.path().join("seed.db-wal")).map_err(|e| e.to_string())?;
        assert!(wal.len() > 32, "workspace insert must produce real frames");
        seed.wal_checkpoint(crate::db::WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        let original = std::fs::read(seed_path).map_err(|error| error.to_string())?;
        let mut magic = wal[..32].to_vec();
        magic[0] ^= 1;
        let mut checksum = wal.clone();
        checksum[28] ^= 1;
        for (name, bytes, reason) in [
            ("magic", magic, "invalid WAL header"),
            ("checksum", checksum, "checksum"),
            ("tail", wal[..33].to_vec(), "incomplete WAL frame"),
        ] {
            let workspace = root.path().join(name);
            let store = workspace.join(".ee");
            std::fs::create_dir_all(&store).map_err(|e| e.to_string())?;
            let database = store.join("ee.db");
            let sidecar = store.join("ee.db-wal");
            std::fs::write(&database, &original).map_err(|e| e.to_string())?;
            std::fs::write(&sidecar, &bytes).map_err(|e| e.to_string())?;
            let check = check_database(Some(&workspace));
            assert_eq!(check.error_code, Some(error_codes::DATABASE_UNAVAILABLE));
            assert!(check.message.contains(reason), "{check:?}");
            let pressure = check_wal_pressure(Some(&workspace));
            assert!(pressure.message.contains("not inspected"));
            let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
                workspace_path: workspace,
                database_path: Some(database.clone()),
                workspace_id: TEST_WORKSPACE_ID.to_owned(),
                sample_size: 1,
                create_canary: true,
                dry_run: false,
            });
            assert_eq!(report.canary.status, IntegrityCanaryStatus::Skipped);
            assert!(report.checks.iter().any(|c| c.message.contains(reason)));
            assert_eq!(std::fs::read(sidecar).map_err(|e| e.to_string())?, bytes);
            assert_eq!(
                std::fs::read(database).map_err(|e| e.to_string())?,
                original
            );
            assert!(!store.join("ee.db-shm").exists());
            assert!(!store.join("ee.write.lock").exists());
        }
        Ok(())
    }

    #[test]
    fn doctor_leaves_a_partial_wal_and_its_main_database_untouched() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        let seed_path = workspace.join("seed.db");
        let seed = DbConnection::open_file(&seed_path).map_err(|error| error.to_string())?;
        seed.migrate().map_err(|error| error.to_string())?;
        seed.wal_checkpoint(crate::db::WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        let store = workspace.join(".ee");
        std::fs::create_dir(&store).map_err(|error| error.to_string())?;
        let database = store.join("ee.db");
        let original = std::fs::read(seed_path).map_err(|error| error.to_string())?;
        std::fs::write(&database, &original).map_err(|error| error.to_string())?;
        assert_eq!(unreadable_database_file(&database), None);
        let wal = store.join("ee.db-wal");
        let fragment = [0x37_u8; 31];
        std::fs::write(&wal, fragment).map_err(|error| error.to_string())?;
        let check = check_database(Some(workspace));
        assert_eq!(check.error_code, Some(error_codes::DATABASE_UNAVAILABLE));
        assert!(check.message.contains("incomplete header"));
        let pressure = check_wal_pressure(Some(workspace));
        assert!(pressure.message.contains("not inspected"));
        let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: workspace.to_owned(),
            database_path: Some(database.clone()),
            workspace_id: TEST_WORKSPACE_ID.to_owned(),
            sample_size: 1,
            create_canary: true,
            dry_run: false,
        });
        assert_eq!(report.canary.status, IntegrityCanaryStatus::Skipped);
        assert_eq!(std::fs::read(wal).map_err(|e| e.to_string())?, fragment);
        assert_eq!(
            std::fs::read(database).map_err(|e| e.to_string())?,
            original
        );
        assert!(!store.join("ee.db-shm").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn doctor_dangling_store_links_require_review() -> TestResult {
        for entry in [".ee", ".ee/ee.db", ".ee/ee.db-wal", ".ee/backups"] {
            let root = tempfile::tempdir().map_err(|error| error.to_string())?;
            let link = root.path().join(entry);
            if entry != ".ee" {
                std::fs::create_dir(root.path().join(".ee")).map_err(|error| error.to_string())?;
            }
            let target = root.path().join("absent");
            std::os::unix::fs::symlink(&target, &link).map_err(|error| error.to_string())?;
            let check = check_database(Some(root.path()));
            assert_eq!(check.error_code, Some(error_codes::DATABASE_NOT_FOUND));
            assert_eq!(
                check.repair,
                Some("ee backup list --workspace ."),
                "{entry}"
            );
            assert_eq!(
                std::fs::read_link(&link).map_err(|error| error.to_string())?,
                target
            );
            assert!(!target.exists());
            assert!(!root.path().join(".ee/ee.db").exists());
        }
        Ok(())
    }

    #[test]
    fn doctor_bad_config_never_classifies_the_default_database_as_missing() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        let store = workspace.join(".ee");
        std::fs::create_dir(&store).map_err(|error| error.to_string())?;
        std::fs::write(store.join("config.toml"), "[storage\n")
            .map_err(|error| error.to_string())?;
        let check = check_database(Some(workspace));
        assert_eq!(check.error_code, Some(error_codes::DATABASE_UNAVAILABLE));
        assert!(check.message.contains("resolution failed"));
        assert_eq!(
            crate::core::doctor_fixers::fix_database_missing(workspace).finding_code,
            "database_unavailable"
        );
        assert!(!store.join("ee.db").exists());
        Ok(())
    }

    #[test]
    fn doctor_and_integrity_respect_tracked_store_refusals() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let store = workspace.join(".ee");
        std::fs::create_dir(&store).map_err(|error| error.to_string())?;
        let database = store.join("ee.db");
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                TEST_WORKSPACE_ID,
                &crate::db::CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("diagnostic-path".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        for args in [&["init", "-q"][..], &["add", "-f", "--", ".ee/ee.db"]] {
            let status = std::process::Command::new("git")
                .current_dir(&workspace)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .args(["-c", "core.fsmonitor=false"])
                .args(args)
                .status()
                .map_err(|error| error.to_string())?;
            assert!(status.success());
        }
        let snapshot = || -> Result<_, String> {
            let mut files = std::collections::BTreeMap::new();
            for entry in std::fs::read_dir(&store).map_err(|error| error.to_string())? {
                let entry = entry.map_err(|error| error.to_string())?;
                if entry.path().is_file() {
                    let bytes = std::fs::read(entry.path()).map_err(|error| error.to_string())?;
                    files.insert(entry.file_name(), blake3::hash(&bytes));
                }
            }
            Ok(files)
        };
        let before = snapshot()?;
        let check = check_database(Some(&workspace));
        assert_eq!(check.error_code, Some(error_codes::DATABASE_UNAVAILABLE));
        assert!(check.message.contains("git-tracked"));
        let index = check_search_index(Some(&workspace));
        assert_eq!(index.error_code, check.error_code);
        assert!(index.repair.is_none());
        assert!(lexical_ram_tier_index_path(Some(&workspace)).is_none());
        let manual = crate::core::doctor_fixers::fix_database_missing(&workspace);
        assert_eq!(manual.finding_code, "database_unavailable");
        assert_eq!(manual.path, workspace);
        let mut options = IntegrityDiagnosticsOptions {
            workspace_path: workspace,
            database_path: None,
            workspace_id: TEST_WORKSPACE_ID.to_owned(),
            sample_size: 1,
            create_canary: true,
            dry_run: false,
        };
        let denied = IntegrityDiagnosticsReport::gather(&options);
        assert_eq!(denied.status, IntegrityDiagnosticsStatus::Failed);
        assert_eq!(denied.canary.status, IntegrityCanaryStatus::Skipped);
        assert_eq!(denied.database_path, database);
        assert_eq!(
            denied.degraded[0].code,
            "integrity_database_resolution_failed"
        );
        assert_eq!(snapshot()?, before);

        options.database_path = Some(database);
        options.dry_run = true;
        let explicit = IntegrityDiagnosticsReport::gather(&options);
        assert_eq!(explicit.canary.status, IntegrityCanaryStatus::DryRun);
        Ok(())
    }

    #[test]
    fn doctor_non_regular_store_blocks_dependent_probes() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        let store = workspace.join(".ee");
        let database = store.join("ee.db");
        std::fs::create_dir_all(&database).map_err(|error| error.to_string())?;
        let report = DoctorReport::gather_for_workspace(workspace);
        for name in ["database", "search_index", "wal_pressure"] {
            let check = report
                .checks
                .iter()
                .find(|check| check.name == name)
                .ok_or_else(|| format!("missing {name} check"))?;
            assert!(check.message.contains("not a regular file"), "{check:?}");
            if name == "database" {
                assert_eq!(check.error_code, Some(error_codes::DATABASE_UNAVAILABLE));
                assert_eq!(check.severity, CheckSeverity::Error);
                assert_eq!(
                    check.repair,
                    error_codes::DATABASE_UNAVAILABLE.default_repair
                );
            } else {
                assert!(check.message.contains("not inspected"), "{check:?}");
                assert_eq!(check.repair, None);
            }
        }
        let plan = report.to_fix_plan();
        assert!(plan.steps.iter().any(|step| {
            step.subsystem == "database" && step.fix_finding == Some("database_unavailable")
        }));
        assert!(!plan.steps.iter().any(|step| {
            step.command.contains("ee init") || step.command.contains("ee index rebuild")
        }));
        assert!(database.is_dir());
        assert!(!store.join("ee.db-wal").exists());
        assert!(!store.join("ee.write.lock").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn doctor_redirected_store_does_not_diagnose_the_target_header() -> TestResult {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let target = root.path().join("external");
        std::fs::create_dir(&target).map_err(|error| error.to_string())?;
        let file = target.join("ee.db");
        std::fs::write(&file, b"short").map_err(|error| error.to_string())?;
        for link in [".ee", ".ee/ee.db"] {
            let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
            let path = workspace.path().join(link);
            if link == ".ee" {
                symlink(&target, &path).map_err(|error| error.to_string())?;
            } else {
                std::fs::create_dir(workspace.path().join(".ee"))
                    .map_err(|error| error.to_string())?;
                symlink(&file, &path).map_err(|error| error.to_string())?;
            }
            let check = check_database(Some(workspace.path()));
            assert_eq!(check.error_code, Some(error_codes::DATABASE_UNAVAILABLE));
            assert!(check.message.contains("symbolic link"), "{check:?}");
            assert!(path.is_symlink());
        }
        assert_eq!(
            std::fs::read(file).map_err(|error| error.to_string())?,
            b"short"
        );
        Ok(())
    }

    #[test]
    fn doctor_bad_header_is_distinct_from_missing_store() -> TestResult {
        // pop-ee_db-corrupt_header. A full page isolates the signature check.
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let store = root.path().join(".ee");
        std::fs::create_dir(&store).map_err(|error| error.to_string())?;
        let bytes = [0x5a_u8; 4096];
        std::fs::write(store.join("ee.db"), bytes).map_err(|error| error.to_string())?;
        let check = check_database(Some(root.path()));
        assert_eq!(check.error_code, Some(error_codes::DATABASE_CORRUPTED));
        assert_eq!(check.severity, CheckSeverity::Error);
        assert!(check.message.contains("SQLite file header"));
        assert_eq!(check.repair, Some("ee backup list --workspace ."));
        assert!(!store.join("ee.db-wal").exists());
        assert!(!store.join("ee.db-shm").exists());
        assert_eq!(
            std::fs::read(store.join("ee.db")).map_err(|error| error.to_string())?,
            bytes
        );
        Ok(())
    }

    #[test]
    fn doctor_validates_page_size_before_trusting_the_header_page_count() -> TestResult {
        for encoded in [0_u16, 2, 256, 512, 1000, 4096, 32768, u16::MAX, 1] {
            let root = tempfile::tempdir().map_err(|error| error.to_string())?;
            let path = root.path().join("fixture.db");
            let mut image = vec![0_u8; 65_536];
            image[..16].copy_from_slice(b"SQLite format 3\0");
            image[16..18].copy_from_slice(&encoded.to_be_bytes());
            image[28..32].copy_from_slice(&1_u32.to_be_bytes());
            std::fs::write(&path, &image).map_err(|error| error.to_string())?;
            let issue = unreadable_database_file(&path);
            if matches!(encoded, 1 | 512 | 4096 | 32768) {
                assert_eq!(issue, None, "encoded page size {encoded}");
            } else {
                let (code, reason) = issue.ok_or("expected invalid page size")?;
                assert_eq!(code, error_codes::DATABASE_CORRUPTED);
                assert!(reason.contains("invalid page size"), "{reason}");
            }
        }
        Ok(())
    }

    #[test]
    fn doctor_local_store_bound_to_another_workspace_reports_identity_mismatch() -> TestResult {
        // pop-workspace-identity_mismatch. The store is readable and migrated,
        // but its only workspace row belongs to a different local root.
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let other = tempfile::tempdir().map_err(|error| error.to_string())?;
        let store = root.path().join(".ee");
        std::fs::create_dir(&store).map_err(|error| error.to_string())?;
        let database = store.join("ee.db");
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &stable_workspace_id(other.path()),
                &crate::db::CreateWorkspaceInput {
                    path: other.path().display().to_string(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        drop(connection);
        let check = check_database(Some(root.path()));
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(
            check.error_code,
            Some(error_codes::WORKSPACE_IDENTITY_MISMATCH)
        );
        let report = DoctorReport::gather_for_workspace(root.path());
        for name in ["search_index", "graph_snapshot", "wal_pressure"] {
            assert!(report.checks.iter().any(|probe| {
                probe.name == name && probe.error_code == check.error_code && probe.repair.is_none()
            }));
        }
        let plan = report.to_fix_plan();
        assert!(plan.steps.iter().any(|step| {
            step.subsystem == "database"
                && step.command == "ee workspace resolve --workspace . --json"
                && step.fix_finding.is_none()
        }));
        assert!(!plan.steps.iter().any(|step| {
            matches!(
                step.subsystem,
                "search_index" | "graph_snapshot" | "wal_pressure"
            )
        }));
        assert!(!store.join("index").exists());
        let connection =
            DbConnection::open_file_read_only(&database).map_err(|error| error.to_string())?;
        let rows = connection
            .list_workspaces()
            .map_err(|error| error.to_string())?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, other.path().display().to_string());
        Ok(())
    }

    #[test]
    fn doctor_runtime_failure_reports_core_error() {
        // pop-runtime-unavailable. Exercise the error boundary without
        // exhausting host resources or adding a production failure switch.
        assert_eq!(check_runtime().severity, CheckSeverity::Ok);
        let error = asupersync::Error::new(asupersync::error::ErrorKind::ConfigError)
            .with_message("invalid runtime configuration");
        let check = runtime_check_result(Err(Box::new(error)));
        assert_eq!(check.name, "runtime");
        assert_eq!(check.tier, CheckTier::Core);
        assert_eq!(check.severity, CheckSeverity::Error);
        assert_eq!(check.error_code, Some(error_codes::RUNTIME_UNAVAILABLE));
        assert!(check.message.contains("invalid runtime configuration"));
    }

    #[cfg(unix)]
    #[test]
    fn doctor_missing_store_probes_create_no_database_or_writer_lock() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        std::fs::create_dir(workspace.join(".ee")).map_err(|error| error.to_string())?;
        ensure(
            check_database(Some(workspace)).error_code,
            Some(error_codes::DATABASE_NOT_FOUND),
            "missing store diagnosis",
        )?;
        let _ = check_embedding_posture(Some(workspace));
        let _ = check_search_index(Some(workspace));
        ensure(
            doctor_index_status(&IndexStatusOptions {
                workspace_path: workspace.to_path_buf(),
                database_path: None,
                index_dir: None,
            })
            .is_err(),
            true,
            "index inspection never falls back to creating a missing store",
        )?;
        ensure(
            database_write_lock_held(workspace, &workspace.join(".ee/ee.db"))
                .map_err(|error| error.to_string())?,
            false,
            "absent writer lock is not contention",
        )?;
        ensure(
            workspace.join(".ee/ee.db").exists(),
            false,
            "no database created",
        )?;
        ensure(
            workspace.join(".ee/ee.write.lock").exists(),
            false,
            "no writer lock created",
        )
    }

    #[cfg(unix)]
    #[test]
    fn doctor_writer_probe_rejects_redirected_lock_without_touching_target() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        std::fs::create_dir(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let target = workspace.join("outside-lock");
        std::fs::write(&target, b"keep this lock unchanged").map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(&target, workspace.join(".ee/ee.write.lock"))
            .map_err(|error| error.to_string())?;
        let check = check_database_write_lock(workspace, &workspace.join(".ee/ee.db"))
            .ok_or_else(|| "redirected lock was accepted".to_owned())?;
        ensure(
            check_database_write_lock(workspace, &workspace.join("custom.db")).is_none(),
            true,
            "a separately selected store must not use the default writer lock",
        )?;
        ensure(
            check.error_code,
            Some(error_codes::DATABASE_UNAVAILABLE),
            "uninspectable lock is neither healthy nor corrupt",
        )?;
        ensure(
            std::fs::read(&target).map_err(|error| error.to_string())?,
            b"keep this lock unchanged".to_vec(),
            "redirected target was untouched",
        )
    }

    #[cfg(feature = "graph")]
    #[test]
    fn doctor_graph_snapshot_measures_source_drift_without_writing() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        std::fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let database_path = workspace.join(".ee/ee.db");
        let workspace_id = crate::core::workspace::stable_workspace_id(workspace);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("graph doctor".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(
            check_graph_snapshot(Some(workspace)).severity,
            CheckSeverity::Ok
        );
        let source = "mem_00000000000000000000000181";
        let target = "mem_00000000000000000000000182";
        for memory_id in [source, target] {
            connection
                .insert_memory(
                    memory_id,
                    &CreateMemoryInput {
                        workspace_id: workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "fact".to_owned(),
                        content: format!("Graph doctor source {memory_id}"),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.0,
                        importance: 0.0,
                        provenance_uri: None,
                        trust_class: TrustClass::AgentAssertion.as_str().to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
        }
        connection
            .insert_memory_link(
                "link_00000000000000000000000181",
                &crate::db::CreateMemoryLinkInput {
                    src_memory_id: source.to_owned(),
                    dst_memory_id: target.to_owned(),
                    relation: crate::db::MemoryLinkRelation::Supports,
                    weight: 0.8,
                    confidence: 0.9,
                    directed: true,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: crate::db::MemoryLinkSource::Agent,
                    created_by: None,
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())?;
        let missing = check_graph_snapshot(Some(workspace));
        assert_eq!(
            missing.error_code,
            Some(error_codes::GRAPH_SNAPSHOT_REFRESH_REQUIRED)
        );
        assert!(missing.message.contains("not_found"));
        let refreshed = crate::graph::refresh_graph_snapshot(
            &connection,
            &workspace_id,
            &crate::graph::CentralityRefreshOptions::default(),
        )
        .map_err(|error| error.to_string())?;
        let expected_id = refreshed
            .snapshot
            .ok_or_else(|| "refresh must publish snapshot".to_owned())?
            .id;
        let audits_before = connection
            .list_audit_entries(Some(&workspace_id), None)
            .map_err(|error| error.to_string())?
            .len();
        let healthy = check_graph_snapshot(Some(workspace));
        assert_eq!(healthy.severity, CheckSeverity::Ok);
        assert!(
            healthy
                .message
                .contains("matches all 1 selected source links")
        );
        assert_eq!(
            connection
                .list_audit_entries(Some(&workspace_id), None)
                .map_err(|error| error.to_string())?
                .len(),
            audits_before
        );
        assert_eq!(
            connection
                .get_latest_graph_snapshot(&workspace_id, crate::db::GraphSnapshotType::MemoryLinks)
                .map_err(|error| error.to_string())?
                .map(|snapshot| snapshot.id),
            Some(expected_id)
        );
        connection
            .with_transaction(|| connection.execute_raw("UPDATE memory_links SET weight = 0.4"))
            .map_err(|error| error.to_string())?;
        let stale = check_graph_snapshot(Some(workspace));
        assert_eq!(
            stale.error_code,
            Some(error_codes::GRAPH_SNAPSHOT_REFRESH_REQUIRED)
        );
        assert!(stale.message.contains("stale"));
        assert_eq!(
            super::super::doctor_fixers::fix_mode_for_check(
                stale.error_code.map(|code| code.id),
                stale.name,
                false
            ),
            (
                super::super::doctor_fixers::FixMode::AutoGuidance,
                Some("graph_snapshot_stale")
            )
        );
        assert!(stale.advisory().is_topline_healthy());

        // A failed source read cannot be passed off as either a current graph
        // or an absent snapshot that refreshing would automatically repair.
        connection
            .with_transaction(|| {
                connection
                    .execute_raw("ALTER TABLE memory_links RENAME TO unavailable_memory_links")
            })
            .map_err(|error| error.to_string())?;
        let unavailable = check_graph_snapshot(Some(workspace));
        assert_eq!(
            unavailable.error_code,
            Some(error_codes::DATABASE_UNAVAILABLE)
        );
        assert!(unavailable.message.contains("could not be measured"));
        assert_eq!(
            super::super::doctor_fixers::fix_finding_for_check(
                unavailable.error_code.map(|code| code.id),
                unavailable.name,
                false
            ),
            None
        );
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn doctor_graph_snapshot_does_not_claim_legacy_source_freshness() {
        let mut validation = crate::graph::SnapshotValidationReport::not_found(
            &crate::graph::SnapshotValidationOptions::default(),
        );
        validation.result = crate::graph::SnapshotValidationResult::Valid;
        let check =
            graph_snapshot_check_from_inspection(&crate::graph::MemoryLinkSnapshotInspection {
                validation,
                source_selection_known: false,
            });
        assert_eq!(
            check.error_code,
            Some(error_codes::GRAPH_SNAPSHOT_REFRESH_REQUIRED)
        );
        assert!(check.message.contains("freshness is unverified"));
    }

    #[cfg(unix)]
    #[test]
    fn doctor_search_index_keeps_publication_contention_unmeasured() -> TestResult {
        use crate::core::doctor_fixers::{FixMode, fix_finding_for_check, fix_mode_for_check};
        use crate::core::index::install_test_workspace_embedder;
        use crate::search::{EmbedderStack, HashEmbedder};
        use rustix::fs::{FlockOperation, flock};
        use std::sync::Arc;

        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let ee_dir = workspace.join(".ee");
        std::fs::create_dir(&ee_dir).map_err(|error| error.to_string())?;
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace);
        let connection =
            DbConnection::open_file(ee_dir.join("ee.db")).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        ensure(
            insert_canary_memory(&connection, &workspace_id).status,
            IntegrityCanaryStatus::Created,
            "the source store must be readable",
        )?;
        connection.close().map_err(|error| error.to_string())?;
        let _selection = install_test_workspace_embedder(
            &workspace_id,
            EmbedderStack::from_parts(Arc::new(HashEmbedder::jl_384(11)), None),
        );

        let publisher = std::fs::File::open(&ee_dir).map_err(|error| error.to_string())?;
        flock(&publisher, FlockOperation::NonBlockingLockExclusive)
            .map_err(|error| error.to_string())?;
        let check = check_search_index(Some(&workspace));
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert!(check.message.contains("not measured"));
        assert!(check.message.contains("busy"));
        assert_eq!(check.error_code, None);
        assert_eq!(check.repair, Some("ee index status --workspace . --json"));
        assert_eq!(fix_finding_for_check(None, check.name, false), None);
        assert_eq!(
            fix_mode_for_check(None, check.name, false),
            (FixMode::Manual, None)
        );
        assert!(!ee_dir.join("index").exists());

        drop(publisher);
        let after = check_search_index(Some(&workspace));
        assert_eq!(after.error_code, Some(error_codes::INDEX_NOT_FOUND));
        assert_eq!(
            fix_finding_for_check(after.error_code.map(|code| code.id), after.name, false),
            Some("search_index_missing"),
            "a completed inspection must retain the actual missing-index repair"
        );
        Ok(())
    }

    #[test]
    fn doctor_search_index_reports_same_dimension_producer_drift() -> TestResult {
        use crate::core::index::{
            IndexRebuildOptions, install_test_workspace_embedder, rebuild_index,
        };
        use crate::search::{Embedder, EmbedderStack, HashEmbedder};
        use std::sync::Arc;

        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root.path();
        let ee_dir = workspace.join(".ee");
        std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let database_path = ee_dir.join("ee.db");
        let workspace_id = crate::core::workspace::stable_workspace_id(workspace);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("doctor producer identity".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        ensure(
            insert_canary_memory(&connection, &workspace_id).status,
            IntegrityCanaryStatus::Created,
            "the real index must contain a memory",
        )?;
        connection.close().map_err(|error| error.to_string())?;

        // Native JL producers can share their display id and width while
        // their immutable seed changes the vector space. This must not be
        // hidden by hash metadata's deliberate omission of a semantic tuple.
        let producer = HashEmbedder::jl_384(11);
        let replacement = HashEmbedder::jl_384(29);
        ensure(
            (producer.id(), producer.dimension()),
            (replacement.id(), replacement.dimension()),
            "the regression must bypass model-label and dimension checks",
        )?;
        let original_guard = install_test_workspace_embedder(
            &workspace_id,
            EmbedderStack::from_parts(Arc::new(producer), None),
        );
        let built = rebuild_index(&IndexRebuildOptions {
            workspace_path: workspace.to_path_buf(),
            database_path: None,
            index_dir: None,
            dry_run: false,
        })
        .map_err(|error| error.to_string())?;
        ensure(built.documents_total, 1, "one memory was indexed")?;
        ensure(
            check_search_index(Some(workspace)).severity,
            CheckSeverity::Ok,
            "doctor must accept the actual producer before selection changes",
        )?;

        let replacement_guard = install_test_workspace_embedder(
            &workspace_id,
            EmbedderStack::from_parts(Arc::new(replacement), None),
        );
        let status = crate::core::index::get_index_status(&IndexStatusOptions {
            workspace_path: workspace.to_path_buf(),
            database_path: None,
            index_dir: None,
        })
        .map_err(|error| error.to_string())?;
        let reason = status.last_check_error.as_deref().ok_or_else(|| {
            "a different native producer must expose its incompatibility".to_owned()
        })?;
        ensure(
            reason.contains("producer identity"),
            true,
            "the stale cause must identify producer incompatibility",
        )?;
        let check = check_search_index(Some(workspace));
        ensure(check.severity, CheckSeverity::Warning, "doctor severity")?;
        ensure(
            check.error_code.map(|code| code.id),
            Some(error_codes::INDEX_STALE.id),
            "producer drift must retain the existing INDEX_STALE contract",
        )?;
        ensure(
            check.message.contains(reason),
            true,
            "doctor must preserve the actionable index status cause",
        )?;
        ensure(
            check.repair,
            error_codes::INDEX_STALE.default_repair,
            "producer drift must retain the rebuild repair",
        )?;

        drop(replacement_guard);
        ensure(
            check_search_index(Some(workspace)).severity,
            CheckSeverity::Ok,
            "restoring the original producer must restore readiness without a rebuild",
        )?;
        drop(original_guard);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn doctor_canonicalizes_symlinked_workspace_before_database_checks() -> TestResult {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let target = root.path().join("real-workspace");
        let alias = root.path().join("alias-workspace");
        let ee_dir = target.join(".ee");
        std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        symlink(&target, &alias).map_err(|error| error.to_string())?;

        let database_path = ee_dir.join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_id = crate::core::workspace::stable_workspace_id(&target);
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: target.to_string_lossy().into_owned(),
                    name: Some("doctor canonical workspace".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let report = DoctorReport::gather_for_workspace(&alias);
        let database = report
            .checks
            .iter()
            .find(|check| check.name == "database")
            .ok_or_else(|| "database check missing".to_string())?;
        ensure(
            database.severity,
            CheckSeverity::Ok,
            "database check should use canonical path",
        )?;
        ensure(
            database
                .message
                .contains(&database_path.display().to_string()),
            true,
            "database message includes canonical database path",
        )
    }

    #[test]
    fn doctor_only_selects_names_and_codes_without_changing_health() -> TestResult {
        let report = DoctorReport {
            semantic_readiness: None,
            version: "0.18.0",
            overall_healthy: false,
            posture: Posture::Blocked,
            singleflight_posture: singleflight_posture_report(),
            qos_posture: super::gather_qos_posture(None),
            rch_worker_pressure: RchWorkerPressureReport::pressure_unknown(),
            verification_posture: VerificationPostureReport::not_inspected(),
            verification_ledger: RchVerifyLedgerStatusReport::not_inspected(),
            host_calibration: None,
            flight_recorder: FlightRecorderStatusReport::disabled(PathBuf::from(
                "obs/flight_recorder",
            )),
            checks: vec![
                CheckResult::ok("runtime", "Ready"),
                CheckResult::error(
                    "workspace",
                    "Invalid configuration",
                    error_codes::CONFIG_INVALID_VALUE,
                ),
                CheckResult::warning(
                    "shard_fanout",
                    "Invalid shard configuration",
                    error_codes::CONFIG_INVALID_VALUE,
                )
                .advisory(),
            ],
        };
        let names = |selectors: &[&str]| -> Result<Vec<&str>, String> {
            let selectors = selectors
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>();
            report
                .select_checks(&selectors)
                .map(|checks| checks.iter().map(|check| check.name).collect())
                .map_err(|error| error.to_string())
        };
        assert_eq!(names(&["runtime"])?, vec!["runtime"]);
        assert_eq!(names(&["shard_fanout"])?, vec!["shard_fanout"]);
        assert_eq!(
            names(&["shard_fanout", "runtime", "runtime"])?,
            vec!["runtime", "shard_fanout"]
        );
        assert_eq!(
            names(&[error_codes::CONFIG_INVALID_VALUE.id, "workspace"])?,
            vec!["workspace", "shard_fanout"]
        );
        assert_eq!(names(&[])?, vec!["runtime", "workspace", "shard_fanout"]);
        for selectors in [vec!["missing"], vec!["runtime", "missing"], vec![""]] {
            let selectors = selectors.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let error = report
                .select_checks(&selectors)
                .expect_err("unknown selector must fail atomically");
            assert_eq!(error.exit_code(), crate::models::ProcessExitCode::Usage);
            assert!(
                error
                    .repair()
                    .is_some_and(|repair| repair.contains("ee doctor --full --json"))
            );
        }
        assert_eq!(report.posture, Posture::Blocked);
        assert!(!report.overall_healthy);
        assert_eq!(report.checks.len(), 3);
        let mut empty = report.clone();
        empty.checks.clear();
        assert!(
            empty
                .select_checks(&[])
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        assert!(empty.select_checks(&["runtime".to_owned()]).is_err());
        Ok(())
    }

    #[test]
    fn fix_plan_is_empty_when_all_healthy() -> TestResult {
        let report = DoctorReport {
            semantic_readiness: None,
            version: "0.1.0",
            overall_healthy: true,
            posture: Posture::Ok,
            singleflight_posture: singleflight_posture_report(),
            qos_posture: super::gather_qos_posture(None),
            rch_worker_pressure: RchWorkerPressureReport::pressure_unknown(),
            verification_posture: VerificationPostureReport::not_inspected(),
            verification_ledger: RchVerifyLedgerStatusReport::not_inspected(),
            host_calibration: None,
            flight_recorder: FlightRecorderStatusReport::disabled(PathBuf::from(
                "obs/flight_recorder",
            )),
            checks: vec![
                CheckResult::ok("test1", "All good"),
                CheckResult::ok("test2", "Also good"),
            ],
        };
        let plan = report.to_fix_plan();

        ensure(plan.is_empty(), true, "plan is empty when all healthy")?;
        ensure(plan.total_issues, 0, "no total issues")?;
        ensure(plan.fixable_issues, 0, "no fixable issues")
    }

    #[test]
    fn fix_plan_default_guidance_defers_agent_root_inspection() -> TestResult {
        let report = DoctorReport {
            semantic_readiness: None,
            version: "0.1.0",
            overall_healthy: true,
            posture: Posture::Ok,
            singleflight_posture: singleflight_posture_report(),
            qos_posture: super::gather_qos_posture(None),
            rch_worker_pressure: RchWorkerPressureReport::pressure_unknown(),
            verification_posture: VerificationPostureReport::not_inspected(),
            verification_ledger: RchVerifyLedgerStatusReport::not_inspected(),
            host_calibration: None,
            flight_recorder: FlightRecorderStatusReport::disabled(PathBuf::from(
                "obs/flight_recorder",
            )),
            checks: vec![],
        };
        let plan = report.to_fix_plan();

        ensure(
            plan.cass_import_guidance.status,
            CassImportGuidanceStatus::NotInspected,
            "default guidance is deferred",
        )?;
        ensure(
            plan.cass_import_guidance.detected_root_count,
            0,
            "deferred guidance has no roots",
        )?;
        ensure(
            plan.cass_import_guidance
                .suggested_commands
                .iter()
                .any(|item| item == "ee agent status --json"),
            true,
            "deferred guidance suggests agent status",
        )
    }

    #[test]
    fn fix_plan_agent_inventory_guidance_uses_detected_roots() -> TestResult {
        let inventory = AgentInventoryReport::from_detection(
            crate::core::agent_detect::detect_fixture_agents()
                .map_err(|error| error.to_string())?,
        );
        let report = DoctorReport {
            version: "0.1.0",
            overall_healthy: false,
            posture: Posture::DegradedRecoverable,
            semantic_readiness: None,
            singleflight_posture: singleflight_posture_report(),
            qos_posture: super::gather_qos_posture(None),
            rch_worker_pressure: RchWorkerPressureReport::pressure_unknown(),
            verification_posture: VerificationPostureReport::not_inspected(),
            verification_ledger: RchVerifyLedgerStatusReport::not_inspected(),
            host_calibration: None,
            flight_recorder: FlightRecorderStatusReport::disabled(PathBuf::from(
                "obs/flight_recorder",
            )),
            checks: vec![CheckResult::warning(
                "cass",
                "CASS import dry-run recommended.",
                error_codes::AGENT_SOURCE_NOT_IMPORTED,
            )],
        };
        let plan = report.to_fix_plan_with_agent_inventory(&inventory);

        ensure(
            plan.cass_import_guidance.status,
            CassImportGuidanceStatus::AgentRootsDetected,
            "fixture roots detected",
        )?;
        ensure(
            plan.cass_import_guidance.detected_root_count >= 4,
            true,
            "fixture detected roots counted",
        )?;
        ensure(
            plan.cass_import_guidance
                .roots
                .iter()
                .any(|root| root.connector == "codex"),
            true,
            "codex fixture root present",
        )?;
        ensure(
            plan.cass_import_guidance
                .suggested_commands
                .iter()
                .any(|item| item == "ee import cass --dry-run --json"),
            true,
            "CASS dry-run command suggested",
        )
    }

    #[test]
    fn integrity_diagnostics_missing_database_degrades_without_creating_file() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("missing-ee.db");

        let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: temp.path().to_path_buf(),
            database_path: Some(database_path.clone()),
            workspace_id: "default".to_string(),
            sample_size: 8,
            create_canary: false,
            dry_run: false,
        });

        ensure(
            report.status,
            IntegrityDiagnosticsStatus::Degraded,
            "missing db degrades",
        )?;
        ensure(database_path.exists(), false, "missing db was not created")?;
        ensure(
            report.canary.status,
            IntegrityCanaryStatus::NotRequested,
            "canary not requested",
        )?;
        ensure(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == "integrity_database_missing"),
            true,
            "missing database degradation present",
        )
    }

    #[test]
    fn integrity_diagnostics_canary_dry_run_does_not_write_memory() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                TEST_WORKSPACE_ID,
                &crate::db::CreateWorkspaceInput {
                    path: temp.path().to_string_lossy().into_owned(),
                    name: Some("integrity-test".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: temp.path().to_path_buf(),
            database_path: Some(database_path.clone()),
            workspace_id: TEST_WORKSPACE_ID.to_string(),
            sample_size: 8,
            create_canary: true,
            dry_run: true,
        });

        ensure(
            report.canary.status,
            IntegrityCanaryStatus::DryRun,
            "dry-run canary status",
        )?;
        ensure(
            report.checks.iter().any(|check| {
                check.name == "sqlite_master_row_order"
                    && check.severity == IntegrityDiagnosticSeverity::Ok
            }),
            true,
            "sqlite_master_row_order check ok on migrated db",
        )?;

        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        ensure(
            connection
                .get_memory(INTEGRITY_CANARY_MEMORY_ID)
                .map_err(|error| error.to_string())?
                .is_none(),
            true,
            "dry run did not write canary",
        )
    }

    #[test]
    fn sqlite_master_row_order_diagnostic_warns_with_actionable_repair() -> TestResult {
        let issues = vec![crate::db::SqliteMasterRowOrderIssue {
            kind: crate::db::SqliteMasterRowOrderIssueKind::IndexPrecedesTable,
            name: "idx_curation_candidates_workspace".to_string(),
            table_name: "curation_candidates_v029".to_string(),
            index_rowid: 29,
            table_rowid: Some(216),
        }];
        let check = check_sqlite_master_row_order_from_result(Ok(
            crate::db::SqliteMasterRowOrderCheckResult {
                passed: false,
                issues,
            },
        ));
        ensure(
            check.severity,
            IntegrityDiagnosticSeverity::Warning,
            "out-of-order sqlite_master must warn",
        )?;
        ensure(
            check.message.contains("idx_curation_candidates_workspace")
                && check.message.contains("curation_candidates_v029"),
            true,
            "warning message identifies offending index and table",
        )?;
        ensure(
            check.repair,
            Some("ee backup create --workspace ."),
            "warning provides runnable backup repair command",
        )
    }

    #[test]
    fn integrity_diagnostics_create_canary_is_idempotent() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                TEST_WORKSPACE_ID,
                &crate::db::CreateWorkspaceInput {
                    path: temp.path().to_string_lossy().into_owned(),
                    name: Some("integrity-test".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        let alternate_path = temp.path().join("other");
        connection
            .insert_workspace(
                "wsp_98765432109876543210987654",
                &crate::db::CreateWorkspaceInput {
                    path: alternate_path.to_string_lossy().into_owned(),
                    name: Some("other".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let options = IntegrityDiagnosticsOptions {
            workspace_path: temp.path().to_path_buf(),
            database_path: Some(database_path.clone()),
            workspace_id: String::new(),
            sample_size: 8,
            create_canary: true,
            dry_run: false,
        };

        let first = IntegrityDiagnosticsReport::gather(&options);
        ensure(
            first.canary.status,
            IntegrityCanaryStatus::Created,
            "first run creates canary",
        )?;

        let second = IntegrityDiagnosticsReport::gather(&options);
        ensure(
            first.workspace_id.as_str(),
            TEST_WORKSPACE_ID,
            "resolved canary owner",
        )?;
        ensure(
            second
                .provenance_sample
                .as_ref()
                .map(|sample| sample.checked_count),
            Some(1),
            "second run samples the canary in the addressed workspace",
        )?;
        ensure(
            second.canary.status,
            IntegrityCanaryStatus::AlreadyExists,
            "second run is idempotent",
        )?;

        for dry_run in [true, false] {
            let other = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
                workspace_path: alternate_path.clone(),
                dry_run,
                ..options.clone()
            });
            ensure(
                other.canary.status,
                IntegrityCanaryStatus::Failed,
                "a foreign canary cannot verify this workspace",
            )?;
        }
        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        let memory = connection
            .get_memory(INTEGRITY_CANARY_MEMORY_ID)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "canary memory should exist".to_string())?;
        ensure(
            memory.trust_class,
            TrustClass::AgentAssertion.as_str().to_string(),
            "canary trust class",
        )
    }

    #[test]
    fn integrity_diagnostics_preserve_damaged_custom_databases_before_open() -> TestResult {
        let mut invalid_page = [0_u8; 512];
        invalid_page[..16].copy_from_slice(b"SQLite format 3\0");
        for bytes in [
            &b""[..],
            &b"SQLite format 3"[..],
            &[0xa5; 100][..],
            &invalid_page[..],
        ] {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let path = temp.path().join("recovery.db");
            std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
            for (create_canary, dry_run) in [(false, false), (true, true), (true, false)] {
                let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
                    workspace_path: temp.path().to_path_buf(),
                    database_path: Some(path.clone()),
                    workspace_id: TEST_WORKSPACE_ID.to_owned(),
                    sample_size: 8,
                    create_canary,
                    dry_run,
                });
                ensure(
                    report.status,
                    IntegrityDiagnosticsStatus::Failed,
                    "damaged store",
                )?;
                ensure(
                    report.provenance_sample.is_none(),
                    true,
                    "damaged database is never sampled",
                )?;
                ensure(
                    std::fs::read(&path).map_err(|error| error.to_string())?,
                    bytes.to_vec(),
                    "original database bytes",
                )?;
                ensure(
                    std::fs::read_dir(temp.path())
                        .map_err(|error| error.to_string())?
                        .count(),
                    1,
                    "no sidecar created",
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn integrity_diagnostics_unmigrated_database_skips_canary() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw("CREATE TABLE unmigrated_fixture (id INTEGER PRIMARY KEY)")
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: temp.path().to_path_buf(),
            database_path: Some(database_path),
            workspace_id: "default".to_string(),
            sample_size: 8,
            create_canary: true,
            dry_run: false,
        });

        ensure(
            report.status,
            IntegrityDiagnosticsStatus::Degraded,
            "unmigrated db degrades",
        )?;
        ensure(
            report.canary.status,
            IntegrityCanaryStatus::Skipped,
            "unmigrated db skips canary",
        )?;
        ensure(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == "integrity_schema_migration_required"),
            true,
            "schema migration degradation present",
        )
    }

    #[test]
    fn integrity_diagnostics_reports_reference_integrity_issues() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                TEST_WORKSPACE_ID,
                &crate::db::CreateWorkspaceInput {
                    path: temp.path().to_string_lossy().into_owned(),
                    name: Some("integrity-main".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                "wsp_98765432109876543210987654",
                &crate::db::CreateWorkspaceInput {
                    path: temp.path().join("alt").to_string_lossy().into_owned(),
                    name: Some("integrity-alt".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;

        let memory_input = |workspace_id: &str, content: &str| CreateMemoryInput {
            workspace_id: workspace_id.to_string(),
            level: "semantic".to_string(),
            kind: "fact".to_string(),
            content: content.to_string(),
            workflow_id: None,
            confidence: TrustClass::AgentAssertion.initial_confidence(),
            utility: 0.2,
            importance: 0.2,
            provenance_uri: None,
            trust_class: TrustClass::AgentAssertion.as_str().to_string(),
            trust_subclass: None,
            tags: vec![],
            valid_from: None,
            valid_to: None,
        };

        connection
            .insert_memory(
                "mem_00000000000000000000000121",
                &memory_input(TEST_WORKSPACE_ID, "main workspace memory"),
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                "mem_00000000000000000000000122",
                &memory_input(
                    "wsp_98765432109876543210987654",
                    "alternate workspace memory",
                ),
            )
            .map_err(|error| error.to_string())?;

        connection
            .insert_memory_link(
                "link_00000000000000000000000121",
                &crate::db::CreateMemoryLinkInput {
                    src_memory_id: "mem_00000000000000000000000121".to_string(),
                    dst_memory_id: "mem_00000000000000000000000122".to_string(),
                    relation: crate::db::MemoryLinkRelation::Supports,
                    weight: 0.9,
                    confidence: 0.9,
                    directed: true,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: crate::db::MemoryLinkSource::Agent,
                    created_by: Some("agent:test".to_string()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())?;

        let pack_id = "pack_00000000000000000000000121";
        connection
            .inject_pack_reference_issue_fixture(
                pack_id,
                &crate::db::CreatePackRecordInput {
                    task_paths: Vec::new(),
                    workspace_id: TEST_WORKSPACE_ID.to_string(),
                    query: "reference integrity test".to_string(),
                    profile: "compact".to_string(),
                    max_tokens: 512,
                    used_tokens: 0,
                    item_count: 1,
                    omitted_count: 0,
                    pack_hash: format!(
                        "blake3:{}",
                        blake3::hash(b"doctor reference integrity fixture").to_hex()
                    ),
                    degraded_json: None,
                    created_by: Some("agent:test".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let report = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: temp.path().to_path_buf(),
            database_path: Some(database_path),
            workspace_id: String::new(),
            sample_size: 8,
            create_canary: false,
            dry_run: false,
        });

        ensure(
            report.status != IntegrityDiagnosticsStatus::Ok,
            true,
            "reference issues must not report an ok integrity status",
        )?;
        ensure(
            report
                .provenance_sample
                .as_ref()
                .map(|sample| sample.checked_count),
            Some(1),
            "the shared store samples only the addressed workspace",
        )?;
        let unmatched = IntegrityDiagnosticsReport::gather(&IntegrityDiagnosticsOptions {
            workspace_path: temp.path().join("unregistered"),
            database_path: Some(temp.path().join("ee.db")),
            workspace_id: String::new(),
            sample_size: 8,
            create_canary: true,
            dry_run: false,
        });
        ensure(
            unmatched.provenance_sample.is_none(),
            true,
            "no unscoped sample",
        )?;
        ensure(
            unmatched.canary.status,
            IntegrityCanaryStatus::Skipped,
            "no unscoped write",
        )?;
        let reference_check = report
            .checks
            .iter()
            .find(|check| check.name == "reference_integrity")
            .ok_or_else(|| "missing reference_integrity check".to_string())?;
        ensure(
            reference_check.severity,
            IntegrityDiagnosticSeverity::Warning,
            "reference integrity check warns when findings exist",
        )?;
        ensure(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == "integrity_reference_issues"),
            true,
            "reference integrity degradation code present",
        )
    }

    #[test]
    fn dependency_diagnostics_report_summarizes_matrix() -> TestResult {
        let report = DependencyDiagnosticsReport::gather();

        ensure(
            report.schema,
            DEPENDENCY_DIAGNOSTICS_SCHEMA_V1,
            "dependency schema",
        )?;
        ensure(
            report.source_bead,
            DEPENDENCY_MATRIX_SOURCE_BEAD,
            "source bead",
        )?;
        ensure(report.entries.len(), 10, "matrix row count")?;
        ensure(
            report.summary.total_dependencies,
            10,
            "summary total dependencies",
        )?;
        ensure(
            report.summary.accepted_default_count,
            7,
            "accepted default count",
        )?;
        ensure(
            report.summary.forbidden_default_hit_count,
            0,
            "default forbidden hit count",
        )?;
        ensure(
            report.summary.blocked_feature_count,
            7,
            "blocked feature count",
        )?;

        Ok(())
    }

    #[test]
    fn dependency_diagnostics_rows_keep_required_entries() -> TestResult {
        let report = DependencyDiagnosticsReport::gather();

        for expected in [
            "asupersync",
            "frankensqlite",
            "sqlmodel_rust",
            "frankensearch",
            "franken_networkx",
            "coding_agent_session_search",
            "toon_rust",
            "franken_mermaid",
            "franken_agent_detection",
            "fastmcp-rust",
        ] {
            ensure(
                report.entries.iter().any(|entry| entry.name == expected),
                true,
                &format!("dependency row {expected} exists"),
            )?;
        }

        Ok(())
    }

    #[test]
    fn linked_dependency_diagnostic_versions_match_cargo_lock() -> TestResult {
        let report = DependencyDiagnosticsReport::gather();

        // FrankenSQLite reports the facade version. Its helper packages can
        // receive independent patch releases; the lockfile records each one.
        for (entry_name, package_name) in [
            ("asupersync", "asupersync"),
            ("frankensqlite", "fsqlite"),
            ("sqlmodel_rust", "sqlmodel-core"),
            ("sqlmodel_rust", "sqlmodel-frankensqlite"),
            ("frankensearch", "frankensearch"),
            ("franken_networkx", "fnx-runtime"),
            ("franken_networkx", "fnx-classes"),
            ("franken_networkx", "fnx-algorithms"),
            ("toon_rust", "tru"),
            ("franken_agent_detection", "franken-agent-detection"),
        ] {
            let entry = report
                .entries
                .iter()
                .find(|entry| entry.name == entry_name)
                .ok_or_else(|| format!("dependency row `{entry_name}` missing"))?;
            let locked_version = cargo_lock_package_version(package_name)?;
            ensure(
                entry.source.version,
                locked_version.as_str(),
                &format!("{entry_name} diagnostic version matches locked `{package_name}`"),
            )?;
        }

        Ok(())
    }

    #[test]
    fn default_dependency_rows_have_no_forbidden_hits() -> TestResult {
        let report = DependencyDiagnosticsReport::gather();

        for entry in report
            .entries
            .iter()
            .filter(|entry| entry.enabled_by_default)
        {
            ensure(
                entry.has_default_forbidden_transitives(),
                false,
                &format!("{} has no forbidden default transitives", entry.name),
            )?;
        }

        Ok(())
    }

    #[test]
    fn frankensearch_default_contract_allows_asupersync_download_path() -> TestResult {
        let report = DependencyDiagnosticsReport::gather();
        let frankensearch = report
            .entries
            .iter()
            .find(|entry| entry.name == "frankensearch")
            .ok_or_else(|| "frankensearch dependency row missing".to_string())?;
        let default_features = frankensearch.default_feature_profile.features;

        for expected_feature in [
            "hash",
            "storage",
            "model2vec",
            "download",
            "lexical-tantivy",
            "fts5",
            "rerank",
            "native",
        ] {
            ensure(
                default_features.contains(&expected_feature),
                true,
                &format!("frankensearch default feature `{expected_feature}` present"),
            )?;
        }

        ensure(
            default_features.contains(&"fastembed"),
            false,
            "frankensearch default profile does not enable fastembed",
        )?;
        ensure(
            frankensearch
                .blocked_features
                .iter()
                .any(|feature| feature.name == "download_api"),
            false,
            "asupersync-backed frankensearch/download is not reported as blocked",
        )?;
        ensure(
            frankensearch
                .blocked_features
                .iter()
                .any(|feature| feature.name == "fastembed"),
            true,
            "fastembed remains blocked until its forbidden tree is clean",
        )
    }

    #[test]
    fn franken_health_report_tracks_default_stack() -> TestResult {
        let report = FrankenHealthReport::gather();

        ensure(report.schema, FRANKEN_HEALTH_SCHEMA_V1, "franken schema")?;
        ensure(report.healthy, true, "franken health")?;
        ensure(
            report.summary.total_dependencies,
            6,
            "franken dependency count",
        )?;
        ensure(report.summary.ready_count, 6, "ready count")?;
        ensure(report.summary.feature_gated_count, 0, "feature gated count")?;
        ensure(report.summary.not_linked_count, 0, "not linked count")?;
        ensure(
            report.summary.forbidden_default_hit_count,
            0,
            "forbidden default hits",
        )?;

        let graph = report
            .dependencies
            .iter()
            .find(|dependency| dependency.name == "franken_networkx")
            .ok_or_else(|| "franken_networkx health row missing".to_string())?;
        ensure(graph.readiness, "ready", "graph readiness")
    }

    // ========================================================================
    // Bead bd-17c65.5.1 (E1) — Posture aggregation
    // ========================================================================

    #[test]
    fn posture_as_str_is_stable() {
        // These string forms are the JSON wire enum. Do not rename.
        assert_eq!(Posture::Ok.as_str(), "ok");
        assert_eq!(
            Posture::DegradedRecoverable.as_str(),
            "degraded_recoverable"
        );
        assert_eq!(Posture::Blocked.as_str(), "blocked");
    }

    #[test]
    fn posture_ok_when_all_checks_pass() {
        let checks = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::ok("workspace", "ok"),
        ];
        assert_eq!(Posture::from_checks(&checks, None), Posture::Ok);
    }

    #[test]
    fn posture_blocked_on_any_error() {
        let checks = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::error(
                "database",
                "corrupted",
                crate::models::error_codes::DATABASE_CORRUPTED,
            ),
        ];
        assert_eq!(Posture::from_checks(&checks, None), Posture::Blocked);
    }

    #[test]
    fn posture_degraded_when_warning_present_and_no_errors() {
        let checks = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::warning(
                "search_index",
                "stale",
                crate::models::error_codes::INDEX_STALE,
            ),
        ];
        assert_eq!(
            Posture::from_checks(&checks, None),
            Posture::DegradedRecoverable
        );
    }

    #[test]
    fn posture_warning_does_not_downgrade_when_transient_predicate_marks_it() {
        let checks = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::warning(
                "search_index",
                "stale",
                crate::models::error_codes::INDEX_STALE,
            ),
        ];
        let transient = |c: &CheckResult| c.name == "search_index";
        assert_eq!(Posture::from_checks(&checks, Some(&transient)), Posture::Ok);
    }

    #[test]
    fn posture_blocked_overrides_warning_aggregation() {
        // Even when the only warning is "transient", an Error elsewhere
        // promotes to Blocked.
        let checks = vec![
            CheckResult::warning(
                "search_index",
                "stale",
                crate::models::error_codes::INDEX_STALE,
            ),
            CheckResult::error(
                "database",
                "corrupted",
                crate::models::error_codes::DATABASE_CORRUPTED,
            ),
        ];
        let transient = |c: &CheckResult| c.name == "search_index";
        assert_eq!(
            Posture::from_checks(&checks, Some(&transient)),
            Posture::Blocked
        );
    }

    #[test]
    fn posture_empty_check_set_is_ok() {
        let checks: Vec<CheckResult> = Vec::new();
        assert_eq!(Posture::from_checks(&checks, None), Posture::Ok);
    }

    #[test]
    fn posture_ignores_advisory_warnings_but_not_core() {
        // ADR 0081 / bd-1et0v.12: advisory subsystem warnings (cass, numa,
        // rch worker pressure, …) must never flip the top-line; a CORE warning
        // still degrades. This is the analyst-finding-#4 regression.
        use crate::models::error_codes::INDEX_STALE;
        let advisory_only = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::ok("workspace", "ok"),
            CheckResult::ok("database", "ok"),
            CheckResult::ok("search_index", "ok"),
            CheckResult::warning("cass", "missing binary", INDEX_STALE).advisory(),
            CheckResult::warning("graph_numa_pin", "unsupported platform", INDEX_STALE).advisory(),
            CheckResult::warning("rch_worker_pressure", "fleet pressure", INDEX_STALE).advisory(),
        ];
        assert_eq!(
            Posture::from_checks(&advisory_only, None),
            Posture::Ok,
            "advisory warnings must not degrade the top-line"
        );
        assert!(
            advisory_only.iter().all(CheckResult::is_topline_healthy),
            "advisory warnings must not flip overall_healthy"
        );

        let core_warning = vec![
            CheckResult::ok("runtime", "ok"),
            CheckResult::warning("search_index", "stale", INDEX_STALE),
            CheckResult::warning("cass", "missing binary", INDEX_STALE).advisory(),
        ];
        assert_eq!(
            Posture::from_checks(&core_warning, None),
            Posture::DegradedRecoverable,
            "a CORE warning still degrades even when advisory warnings are present"
        );
    }

    #[test]
    fn gathered_checks_only_core_loop_drives_topline() {
        // The store/retrieve memory loop and private state permissions are
        // CORE. Optional subsystems stay ADVISORY and cannot flip the
        // top-line. Partition test — robust to optional checks in this host.
        const CORE: &[&str] = &[
            "runtime",
            "workspace",
            "database",
            "search_index",
            "state_directory_permissions",
            "state_file_permissions",
        ];
        let report = DoctorReport::gather_with_workspace(None);
        for check in &report.checks {
            let expected = if CORE.contains(&check.name) {
                CheckTier::Core
            } else {
                CheckTier::Advisory
            };
            assert_eq!(
                check.tier, expected,
                "check `{}` has the wrong tier (CORE = the memory loop only)",
                check.name
            );
        }
        for core in CORE {
            assert!(
                report.checks.iter().any(|check| &check.name == core),
                "core check `{core}` must always be present"
            );
        }
    }

    #[test]
    fn doctor_report_struct_carries_posture_alongside_overall_healthy() {
        // Regression: the new `posture` field is wired into the report.
        let report = DoctorReport {
            semantic_readiness: None,
            version: "0.1.0",
            overall_healthy: true,
            posture: Posture::Ok,
            singleflight_posture: singleflight_posture_report(),
            qos_posture: super::gather_qos_posture(None),
            rch_worker_pressure: RchWorkerPressureReport::pressure_unknown(),
            verification_posture: VerificationPostureReport::not_inspected(),
            verification_ledger: RchVerifyLedgerStatusReport::not_inspected(),
            host_calibration: None,
            flight_recorder: FlightRecorderStatusReport::disabled(PathBuf::from(
                "obs/flight_recorder",
            )),
            checks: vec![CheckResult::ok("runtime", "ok")],
        };
        assert_eq!(report.posture, Posture::Ok);
        assert!(report.overall_healthy);
    }

    #[test]
    fn embedding_posture_semantic_is_info_advisory_and_topline_healthy() {
        let check = embedding_posture_check_result(
            SemanticReadiness::Available,
            "neural_local",
            "potion-multilingual-128M",
            256,
            true,
            &[],
        );
        assert_eq!(check.severity, CheckSeverity::Ok);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
        assert!(check.message.contains("ready"));
        assert!(check.message.contains("neural_local"));
        assert!(check.message.contains("potion-multilingual-128M"));
        assert!(check.message.contains("256d"));
        assert!(check.message.contains("ee model status"));
    }

    #[test]
    fn stale_model_receipt_is_an_advisory_warning_with_the_fetch_repair() {
        let ready = || {
            embedding_posture_check_result(
                SemanticReadiness::Available,
                "neural_local",
                "potion-multilingual-128M",
                256,
                true,
                &[],
            )
        };
        let untouched = with_model_receipt_stale_advisory(ready(), false);
        assert_eq!(untouched.severity, CheckSeverity::Ok);
        assert_eq!(untouched.message, ready().message);
        assert_eq!(untouched.repair, None);

        let check = with_model_receipt_stale_advisory(ready(), true);
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
        assert!(check.message.contains("ready"));
        assert!(
            check
                .message
                .contains("Advisory code: embed_model_receipt_stale.")
        );
        assert_eq!(
            check.repair,
            Some(
                "Run `ee model fetch embedding-default` to re-verify the model and re-mint its receipt."
            )
        );
    }

    #[test]
    fn embedding_posture_hash_fallback_is_advisory_warning_but_never_flips_health() {
        let check = embedding_posture_check_result(
            SemanticReadiness::ModelUnavailable,
            "deterministic_hash",
            "fnv1a-256",
            256,
            true,
            &[],
        );
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.tier, CheckTier::Advisory);
        // Advisory tier => never participates in the top-line memory verdict.
        assert!(check.is_topline_healthy());
        assert!(check.message.contains("deterministic-hash fallback"));
        assert!(check.message.contains("embed_model_unavailable"));
        assert!(check.repair.is_some());
    }

    #[test]
    fn embedding_posture_pending_download_is_advisory_warning_not_hash_fallback() {
        let check = embedding_posture_check_result(
            SemanticReadiness::Pending,
            EMBEDDING_POSTURE_MODE_NEURAL_LOCAL_PENDING,
            "potion-multilingual-128M",
            256,
            true,
            &[],
        );
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
        assert!(check.message.contains("pending first-use download"));
        assert!(check.message.contains("degraded-but-improving"));
        assert!(
            !check
                .message
                .contains("Degraded code: embed_model_unavailable")
        );
        assert!(check.repair.is_some());
    }

    #[test]
    fn embedding_posture_with_zero_vectors_discloses_lexical_only_retrieval() {
        let check = embedding_posture_check_result(
            SemanticReadiness::LexicalOnly,
            "neural_local",
            "potion-multilingual-128M",
            256,
            true,
            &[],
        );
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
        assert!(check.message.contains("search_lexical_only"));
        assert!(check.message.contains("no embedded vectors"));
        assert!(!check.message.contains("Semantic retrieval: ready"));
        assert!(!check.message.contains("embed_model_unavailable"));
        assert_eq!(check.repair, Some("Run `ee index rebuild --workspace .`."));
    }

    #[test]
    fn embedding_posture_unknown_activation_never_claims_ready_or_unavailable() {
        for (readiness, mode, expected_message) in [
            (
                SemanticReadiness::Pending,
                crate::models::schema::EMBEDDING_POSTURE_MODE_NEURAL_REMOTE_BLOCKED,
                "remote model dimensions have not been probed",
            ),
            (
                SemanticReadiness::Unconfirmed,
                crate::models::schema::EMBEDDING_POSTURE_MODE_NEURAL_LOCAL_UNCONFIRMED,
                "local model activation is unconfirmed",
            ),
        ] {
            let check =
                embedding_posture_check_result(readiness, mode, "test-model", 256, true, &[]);
            assert_eq!(check.tier, CheckTier::Advisory);
            assert!(check.is_topline_healthy());
            assert!(check.message.contains(expected_message));
            assert!(!check.message.contains("Semantic retrieval: ready"));
            assert!(!check.message.contains("embed_model_unavailable"));
            assert!(!check.message.contains("search_lexical_only"));
        }
        let (check, readiness) = check_embedding_posture(None);
        assert!(check.is_topline_healthy());
        assert!(readiness.is_none());
    }

    #[test]
    fn embedding_posture_discloses_the_env_trap() {
        let check = embedding_posture_check_result(
            SemanticReadiness::Available,
            "neural_local",
            "potion-multilingual-128M",
            256,
            true,
            &["EMBEDDING_MODEL"],
        );
        assert!(check.message.contains("EMBEDDING_MODEL"));
        assert!(check.message.contains("does not consume"));
        assert!(check.message.contains("bundled local embedder"));
        // Disclosure must not change the advisory/healthy posture.
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
    }

    #[test]
    fn embedding_env_trap_note_pluralizes_and_is_empty_when_absent() {
        assert!(embedding_env_trap_note(&[], "neural_local").is_none());
        let one = embedding_env_trap_note(&["EMBEDDING_MODEL"], "hash")
            .expect("one present var yields a note");
        assert!(one.contains("consume it"));
        let two = embedding_env_trap_note(&["EMBEDDING_MODEL", "OPENAI_API_KEY"], "hash")
            .expect("two present vars yield a note");
        assert!(two.contains("consume them"));
        assert!(two.contains("OPENAI_API_KEY"));
    }

    #[test]
    fn embedding_posture_unavailable_is_advisory_ok() {
        let check = embedding_posture_unavailable_check(&[], "no workspace path");
        assert_eq!(check.severity, CheckSeverity::Ok);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
        assert!(check.message.contains("could not be determined"));
    }

    /// bd-pack-doctor-posture-disagreement-nts29, sub-item 2.
    ///
    /// A subsystem the operator deliberately turned off is not a health
    /// problem. `Skipped` already has its own tally bucket, but nothing
    /// pinned that it stays out of the degraded list and out of the posture
    /// word. Without that pin, `--full` can drift back to presenting
    /// opt-outs as degradation, which trains agents to ignore the health
    /// banner — and an ignored banner is how a real degradation gets missed.
    #[test]
    fn disabled_mesh_skips_never_count_toward_degraded_posture() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_disabled_probe());

        ensure(report.enabled, false, "probe reports mesh disabled")?;
        ensure(
            report.categorized_summary.skipped,
            report.categorized_summary.total,
            "every readiness row lands in the skipped bucket",
        )?;
        ensure(
            report.categorized_summary.warning,
            0,
            "a disabled subsystem emits no warning rows",
        )?;
        ensure(
            report.categorized_summary.fail,
            0,
            "a disabled subsystem emits no fail rows",
        )?;
        ensure(
            report.degraded.is_empty(),
            true,
            "skipped rows must never enter the degraded list",
        )?;
        ensure(
            report.posture,
            "skipped",
            "an all-skipped readiness set reports 'skipped', never 'warning' or 'fail'",
        )
    }

    /// bd-pack-doctor-posture-disagreement-nts29, sub-item 2 (contrast arm).
    ///
    /// The partition only means something if the *other* side still fires.
    /// An enabled-but-broken mesh must still surface degraded rows and a
    /// non-ok posture, so the test above cannot be satisfied by a blanket
    /// "never report degradation" regression.
    #[test]
    fn enabled_mesh_with_real_failures_still_reports_degraded_posture() -> TestResult {
        let report =
            DoctorMeshAutoEnrollmentReport::from_probe(&mesh_auto_enrollment_problem_probe());

        ensure(report.enabled, true, "probe reports mesh enabled")?;
        ensure(
            report.categorized_summary.skipped,
            0,
            "an enabled subsystem skips nothing",
        )?;
        ensure(
            report.degraded.is_empty(),
            false,
            "real failures must still populate the degraded list",
        )?;
        ensure(
            report.posture == "warning" || report.posture == "fail",
            true,
            "an enabled subsystem with real failures reports a non-ok posture",
        )?;
        ensure(
            report
                .degraded
                .iter()
                .all(|entry| entry.severity != "skipped"),
            true,
            "no degraded entry may carry the skipped severity",
        )
    }
}

#[cfg(test)]
mod remote_embedding_endpoint_tests {
    use super::*;

    #[test]
    fn an_unconfigured_backend_is_ok_and_advisory() {
        let check = remote_embedding_endpoint_check_result(&RemoteEndpointProbe::NotConfigured);
        assert_eq!(check.name, "remote_embedding_endpoint");
        assert_eq!(check.severity, CheckSeverity::Ok);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(check.is_topline_healthy());
        assert!(
            check.message.contains("not configured"),
            "{}",
            check.message
        );
    }

    #[test]
    fn a_ready_endpoint_reports_the_model_and_dimension() {
        let check = remote_embedding_endpoint_check_result(&RemoteEndpointProbe::Ready {
            endpoint: "http://127.0.0.1:11434/v1/embeddings".to_owned(),
            model: "all-minilm".to_owned(),
            dimension: 384,
        });
        assert_eq!(check.severity, CheckSeverity::Ok);
        assert!(check.message.contains("all-minilm"), "{}", check.message);
        assert!(check.message.contains("384d"), "{}", check.message);
    }

    #[test]
    fn a_misconfigured_backend_warns_with_repair_text() {
        let check = remote_embedding_endpoint_check_result(&RemoteEndpointProbe::Misconfigured {
            reason: "EE_EMBED_REMOTE_URL is not set".to_owned(),
            repair: "Set EE_EMBED_REMOTE_URL",
        });
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert_eq!(check.repair, Some("Set EE_EMBED_REMOTE_URL"));
        assert!(
            check.message.contains("deterministic-hash"),
            "the degraded tier must be named: {}",
            check.message
        );
    }

    #[test]
    fn an_unreachable_endpoint_warns_without_flipping_topline_health() {
        let check = remote_embedding_endpoint_check_result(&RemoteEndpointProbe::Unreachable {
            endpoint: "http://127.0.0.1:11434/v1/embeddings".to_owned(),
            reason: "connection refused".to_owned(),
        });
        assert_eq!(check.severity, CheckSeverity::Warning);
        assert_eq!(check.tier, CheckTier::Advisory);
        assert!(
            check.is_topline_healthy(),
            "an advisory check must never flip the top-line verdict"
        );
        assert!(check.repair.is_some());
    }

    #[test]
    fn model_staging_dirs_check_reports_clean_and_abandoned_inventories() {
        let clean = crate::core::index_download_backoff::StagingDirInventory::default();
        let ok_check = model_staging_dirs_check_from_inventory(&clean).advisory();
        assert_eq!(ok_check.name, "model_staging_dirs");
        assert_eq!(ok_check.severity, CheckSeverity::Ok);
        assert_eq!(ok_check.tier, CheckTier::Advisory);
        assert!(ok_check.error_code.is_none());

        let dirty = crate::core::index_download_backoff::StagingDirInventory {
            active_or_fresh_count: 1,
            abandoned_empty_count: 2,
            abandoned_non_empty_dead_pid_count: 1,
            reclaimable_count: 3,
            reclaimable_bytes: 4096,
            entries: Vec::new(),
        };
        let warn_check = model_staging_dirs_check_from_inventory(&dirty).advisory();
        assert_eq!(warn_check.severity, CheckSeverity::Warning);
        assert_eq!(warn_check.tier, CheckTier::Advisory);
        assert!(warn_check.is_topline_healthy());
        assert_eq!(warn_check.error_code.map(|code| code.id), Some("EE-E305"));
        assert_eq!(
            warn_check.repair,
            Some("ee doctor --fix --workspace . --json")
        );
        assert!(
            warn_check.message.contains("3 abandoned"),
            "{}",
            warn_check.message
        );
        assert!(
            warn_check.message.contains("4096 bytes"),
            "{}",
            warn_check.message
        );
    }
}

#[cfg(test)]
mod mesh_auto_enrollment_tests {
    use super::*;
    use std::fs;

    #[test]
    fn doctor_mesh_auto_enrollment_reads_workspace_discovery_cache_mismatch() -> Result<(), String>
    {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = dir.path();
        let ee_dir = workspace.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        fs::write(ee_dir.join("config.toml"), "[mesh]\nenabled = true\n")
            .map_err(|error| error.to_string())?;
        let now_epoch = u64::try_from(Utc::now().timestamp()).unwrap_or(1_700_000_000);
        let stale = crate::mesh::discovery_cache::MeshDiscoveryCacheEntry::fresh(
            "wsp_foreign_doctor_cache",
            "tailnet-alpha",
            now_epoch,
            300,
            Vec::new(),
            Vec::new(),
        );
        crate::mesh::discovery_cache::save_discovery_cache(workspace, &stale)
            .map_err(|error| error.to_string())?;

        let probe = DoctorMeshAutoEnrollmentProbe::gather(Some(workspace));
        assert!(probe.mesh_enabled, "mesh enabled via config.toml");
        assert_eq!(
            probe.discovery_cache_status, "refresh_required",
            "doctor discovery cache status",
        );
        assert_eq!(
            probe.discovery_cache_stale_beyond_workspace,
            Some(true),
            "doctor flags stale beyond workspace",
        );
        assert_eq!(
            probe.discovery_cache_hit,
            Some(false),
            "doctor discovery cache miss",
        );

        let report = DoctorMeshAutoEnrollmentReport::from_probe(&probe);
        assert_eq!(
            report.discovery_cache.status, "refresh_required",
            "report discovery cache status",
        );
        assert_eq!(
            report.discovery_cache.stale_beyond_workspace,
            Some(true),
            "report stale beyond workspace",
        );
        if !report
            .degraded
            .iter()
            .any(|item| item.code == "discovery_cache_stale_due_to_workspace_mismatch")
        {
            return Err(format!(
                "expected discovery_cache_stale_due_to_workspace_mismatch in doctor degraded: {:?}",
                report.degraded
            ));
        }

        // Now save a cache entry keyed by the canonical bound workspace_id and
        // verify doctor does NOT falsely report workspace mismatch.
        let canonical_workspace_id =
            crate::core::workspace::bound_workspace_id_from_path(workspace);
        let matching = crate::mesh::discovery_cache::MeshDiscoveryCacheEntry::fresh(
            canonical_workspace_id,
            "tailnet-alpha",
            now_epoch,
            300,
            Vec::new(),
            Vec::new(),
        );
        crate::mesh::discovery_cache::save_discovery_cache(workspace, &matching)
            .map_err(|error| error.to_string())?;
        let ok_probe = DoctorMeshAutoEnrollmentProbe::gather(Some(workspace));
        assert_eq!(
            ok_probe.discovery_cache_stale_beyond_workspace,
            Some(false),
            "canonical bound workspace_id never triggers workspace mismatch",
        );
        let ok_report = DoctorMeshAutoEnrollmentReport::from_probe(&ok_probe);
        if ok_report
            .degraded
            .iter()
            .any(|item| item.code == "discovery_cache_stale_due_to_workspace_mismatch")
        {
            return Err(format!(
                "unexpected workspace mismatch in doctor degraded: {:?}",
                ok_report.degraded
            ));
        }
        Ok(())
    }

    #[test]
    fn doctor_mesh_auto_enrollment_emits_cached_body_hash_mismatch() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = dir.path();
        let ee_dir = workspace.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        fs::write(ee_dir.join("config.toml"), "[mesh]\nenabled = true\n")
            .map_err(|error| error.to_string())?;
        let db_path = ee_dir.join("ee.db");
        let db = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
        db.migrate().map_err(|error| error.to_string())?;
        let workspace_id = crate::core::workspace::bound_workspace_id_from_path(workspace);
        db.insert_workspace(
            &workspace_id,
            &crate::db::CreateWorkspaceInput {
                path: workspace.display().to_string(),
                name: Some("doctor-body-hash-test".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;
        db.upsert_mesh_body_cache_metadata(&crate::db::UpsertMeshBodyCacheMetadataInput {
            workspace_id,
            body_cache_key: "body_corrupt_doctor_01".to_owned(),
            origin_node_id: "node_peer_01".to_owned(),
            origin_workspace_id: "wsp_peer_01".to_owned(),
            logical_memory_id: "mem_peer_01".to_owned(),
            content_hash: crate::mesh::cache::blake3_content_hash(b"expected remote body"),
            body_ref_json: None,
            preview_hash: None,
            size_bytes: Some(20),
            cache_status: "quarantined".to_owned(),
            local_body_hash: Some(crate::mesh::cache::blake3_content_hash(b"tampered body")),
            cached_at: Some("2026-12-10T00:00:00Z".to_owned()),
            expires_at: None,
        })
        .map_err(|error| error.to_string())?;
        drop(db);

        let report = DoctorMeshAutoEnrollmentReport::gather(Some(workspace));
        if !report.degraded.iter().any(|item| {
            item.code == "mesh_cached_body_hash_mismatch"
                && item.severity == "high"
                && item.repair.as_deref()
                    == Some(crate::mesh::cache::MESH_CACHED_BODY_HASH_MISMATCH_REPAIR)
        }) {
            return Err(format!(
                "expected mesh_cached_body_hash_mismatch in doctor degraded: {:?}",
                report.degraded
            ));
        }
        Ok(())
    }
}
