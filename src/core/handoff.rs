//! Session handoff and resume capsule operations (EE-HANDOFF-001).
//!
//! Create compact, provenance-rich state transfer capsules for agent continuity.
//! Capsules capture workspace state, evidence, objectives, and next actions
//! without being backups, raw exports, or diagnostic bundles.
//!
//! # Operations
//!
//! - **preview**: Plan capsule contents without writing
//! - **create**: Write a redacted continuity capsule
//! - **inspect**: Validate an existing capsule
//! - **resume**: Render next-agent payload from a capsule

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::core::evidence_scope::{
    ContinuityState, EvidenceLedger, EvidenceScope, ScopeEnforcementSummary,
};
use crate::core::focus::{focus_state_hash, read_active_focus_state};
use crate::core::singleflight::singleflight_posture_report;
use crate::core::support_bundle::{
    collect_contention_summary, collect_pack_replay_summary, collect_proof_broker_summary,
    collect_regression_causality_summary, collect_shadow_policy_summary,
    contention_summary_evidence_id, environment_attestation_summary_evidence_id,
    environment_attestation_summary_from_report, pack_replay_summary_evidence_id,
    proof_broker_summary_evidence_id, redact_support_bundle_swarm_brief_summary,
    regression_causality_summary_evidence_id, render_contention_summary_for_handoff,
    render_environment_attestation_summary_for_handoff, render_pack_replay_summary_for_handoff,
    render_proof_broker_summary_for_handoff, render_regression_causality_summary_for_handoff,
    render_shadow_policy_summary_for_handoff, shadow_policy_summary_evidence_id,
};
use crate::core::swarm_brief::{
    AgentMailSnapshotFileAdapter, DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
    SwarmBriefCollectOptions, SwarmBriefSourceKind, SwarmBriefSourceStatus,
    SystemSwarmBriefCommandRunner, agent_mail_snapshot_project_key_for_workspace,
    all_swarm_brief_sources, collect_swarm_brief_with_agent_mail_binding,
    collect_swarm_incident_summary, collect_swarm_replay_summary,
    render_swarm_brief_summary_for_handoff, render_swarm_incident_summary_for_handoff,
    render_swarm_replay_summary_for_handoff, summarize_swarm_brief_report,
    swarm_brief_summary_evidence_id, swarm_incident_summary_evidence_id,
    swarm_replay_summary_evidence_id,
};
use crate::core::task_frame::{
    NON_EXECUTING_CONTRACT, TaskFrameRecord, TaskFrameShowOptions, show_task_frame,
};
use crate::db::{CreateAuditInput, DbConnection, audit_actions, generate_audit_id};
use crate::models::{DomainError, RedactionLevel, SingleFlightPostureReport};
#[cfg(test)]
use crate::models::{
    SingleFlightLastKeyPosture, SingleFlightSurface, SingleFlightSurfaceCounters,
    SingleFlightSurfacePosture,
};
use crate::policy::{redact_secret_like_content, redaction_placeholder};

#[path = "handoff_scoped.rs"]
mod scoped;

pub use scoped::{
    HandoffScopeBinding, create_handoff_scoped, preview_handoff_scoped, resume_handoff_scoped,
};

/// Schema for handoff capsule format.
pub const HANDOFF_CAPSULE_SCHEMA_V1: &str = "ee.handoff.capsule.v1";

/// Schema for handoff preview report.
pub const HANDOFF_PREVIEW_SCHEMA_V1: &str = "ee.handoff.preview.v1";

/// Schema for handoff create report.
pub const HANDOFF_CREATE_SCHEMA_V1: &str = "ee.handoff.create.v1";

/// Schema for handoff inspect report.
pub const HANDOFF_INSPECT_SCHEMA_V1: &str = "ee.handoff.inspect.v1";

/// Schema for handoff resume report.
pub const HANDOFF_RESUME_SCHEMA_V1: &str = "ee.handoff.resume.v1";

/// Schema for handoff HMAC key rotation report.
pub const HANDOFF_ROTATE_KEY_SCHEMA_V1: &str = "ee.handoff.rotate_key.v1";

/// Degraded code fired when a handoff capsule's captured memory set is stale.
pub const HANDOFF_SNAPSHOT_STALE_CODE: &str = "handoff_snapshot_stale";

/// Error code emitted when a capsule has no integrity block.
pub const HANDOFF_HMAC_MISSING_CODE: &str = "handoff_hmac_missing";

/// Error code emitted when signed capsule data does not verify.
pub const HANDOFF_CAPSULE_TAMPERED_CODE: &str = "handoff_capsule_tampered";

/// Error code emitted when a machine-bound capsule cannot verify here.
pub const HANDOFF_CAPSULE_MACHINE_MISMATCH_CODE: &str = "handoff_capsule_machine_mismatch";

/// Degraded code emitted when a caller explicitly bypasses HMAC checks.
pub const HANDOFF_HMAC_SKIPPED_CODE: &str = "handoff_hmac_skipped";

/// Error code emitted when strict mode cannot find the machine-local salt.
pub const STRICT_MODE_NO_SALT_FILE_CODE: &str = "strict_mode_no_salt_file";

const HANDOFF_INTEGRITY_SCHEMA_V1: &str = "ee.handoff.integrity.v1";
const HANDOFF_HMAC_ALGORITHM: &str = "hmac-sha256";
const HANDOFF_HMAC_KEY_MODE_WORKSPACE_SECRET: &str = "workspace_secret";
const HANDOFF_HMAC_KEY_MODE_MACHINE_BOUND: &str = "workspace_secret_machine_bound";
const HANDOFF_WORKSPACE_SECRET_FILE: &str = "handoff_hmac_key";
const HANDOFF_MACHINE_SALT_FILE: &str = "handoff_machine_salt";

fn collect_handoff_coordination_summaries(
    workspace: &Path,
    command_timeout_ms: u64,
    agent_mail: &HandoffAgentMailOptions,
    runner: &impl super::swarm_brief::SwarmBriefCommandRunner,
) -> (serde_json::Value, serde_json::Value, CapsuleSection) {
    let mut options = SwarmBriefCollectOptions::for_workspace(workspace);
    options.agent_mail_snapshot_path = Some(agent_mail.snapshot_path(workspace));
    options.include_rch = true;
    options.enabled_sources = all_swarm_brief_sources();
    options.command_timeout_ms = command_timeout_ms.max(1);
    let report = collect_swarm_brief_with_agent_mail_binding(
        &options,
        runner,
        agent_mail.project_key.as_deref(),
    );
    let mut summary = summarize_swarm_brief_report(&report);
    redact_support_bundle_swarm_brief_summary(&mut summary);
    // All capsule sections describe one observation. Recollecting the same
    // optional tools for attestation and causality used to multiply their waits.
    let process_scan = super::support_bundle::local_cargo_tripwire_process_scan_json(workspace);
    let attestation = super::environment_attestation::environment_attestation_from_swarm_brief_with_inputs(
        &report,
        super::environment_attestation::EnvironmentAttestationInputs {
            generated_at: Utc::now(),
            local_cargo_process_scan: Some(&process_scan),
            local_cargo_process_scan_origin: super::environment_attestation::EnvironmentAttestationLocalCargoScanOrigin::LiveProbe,
            ci_proof_lane_snapshot: None,
        },
    );
    (
        summary,
        environment_attestation_summary_from_report(&attestation),
        agent_mail_reservation_section(workspace, agent_mail, &report, false),
    )
}

/// Snapshot input and an independently supplied expected Agent Mail identity.
#[derive(Clone, Debug, Default)]
pub struct HandoffAgentMailOptions {
    /// Explicit snapshot path; otherwise use the workspace's default snapshot.
    pub snapshot: Option<PathBuf>,
    /// Redacted `sha256:` identity emitted by the snapshot producer. This is
    /// an explicit assertion of the workspace-to-mail-project mapping.
    pub project_key: Option<String>,
}

impl HandoffAgentMailOptions {
    fn snapshot_path(&self, workspace: &Path) -> PathBuf {
        self.snapshot
            .clone()
            .unwrap_or_else(|| workspace.join(".ee/agent-mail-snapshot.json"))
    }
}

fn agent_mail_reservation_section(
    workspace: &Path,
    input: &HandoffAgentMailOptions,
    report: &super::swarm_brief::SwarmBriefReport,
    resuming: bool,
) -> CapsuleSection {
    let source = report
        .sources
        .iter()
        .find(|source| source.source == SwarmBriefSourceKind::AgentMail);
    let verified = source.is_some_and(|source| {
        source.status == SwarmBriefSourceStatus::Ready && source.freshness.state == "current"
    });
    let project_key = match input.project_key.as_deref() {
        Some(key) if super::swarm_brief::agent_mail_snapshot_project_key_is_valid(key) => {
            Some(key.to_owned())
        }
        Some(_) => None,
        None => agent_mail_snapshot_project_key_for_workspace(workspace).ok(),
    };
    let evidence_id = swarm_brief_summary_evidence_id(&summarize_swarm_brief_report(report));
    // Counts are observations, not proof that unobserved files are unreserved.
    // Unknown/stale/degraded input must never turn into a verified empty set.
    let content = serde_json::json!({
        "status": if verified { "verified_at_observation" } else { "unverified" },
        "authoritativeAtObservation": verified,
        "currentReservationCount": if verified { Some(report.file_reservations.len()) } else { None },
        "observedReservationCount": report.file_reservations.len(),
        "sourceStatus": source.map(|source| source.status.as_str()).unwrap_or("unavailable"),
        "freshness": source.map(|source| &source.freshness),
        "expectedProjectKey": project_key,
        "binding": if input.project_key.is_some() { "explicit_project_key" } else { "canonical_workspace" },
        "snapshotInput": if input.snapshot.is_some() { "explicit" } else { "workspace_default" },
        "historical": !resuming,
        "reservationDetailsTruncated": report.file_reservations.len() > 256,
        "reservations": report.file_reservations.iter().take(256).map(|reservation| serde_json::json!({
            "pathHash": sha256_hex(reservation.path_pattern.as_bytes()),
            "holderHash": sha256_hex(reservation.holder.as_bytes()),
            "exclusive": reservation.exclusive,
            "expiresAt": reservation.expires_at.as_deref().and_then(parse_rfc3339_timestamp).map(|time| time.to_rfc3339()),
        })).collect::<Vec<_>>(),
        "degradedCodes": source.map(|source| source.degraded.iter().map(|entry| &entry.code).collect::<Vec<_>>()).unwrap_or_default(),
        "guidance": "Snapshot evidence only; regenerate and validate current Agent Mail reservations before editing or claiming work. Unverified evidence does not establish an empty reservation set.",
    });
    CapsuleSection::new("agent_mail_reservations", "Agent Mail Reservation Evidence")
        .with_content(crate::core::serialize_pretty_or_error(&content))
        .with_confidence(if verified {
            EvidenceConfidence::Verified
        } else {
            EvidenceConfidence::Unknown
        })
        .with_evidence(vec![evidence_id])
}

/// Hard upper bound on the byte length of a handoff capsule file or key
/// material read from a user-supplied path. Realistic capsules are on the
/// order of 10-100 KB; 16 MiB is an extremely generous ceiling that still
/// bounds memory if a user (accidentally or otherwise) passes a non-capsule
/// path to `ee handoff resume`. Without this cap, `fs::read_to_string`
/// would attempt to slurp the entire file into a single allocation.
const HANDOFF_FILE_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Hard upper bound on the byte length of handoff HMAC key material (the
/// workspace secret and the machine-bound salt). The HMAC key is exactly
/// 32 raw bytes — `bytes_to_32_byte_secret` enforces that downstream via
/// `try_into::<[u8; 32]>`. That post-read check is correct for *what*
/// the bytes hold but it does not protect the read itself: `fs::read`
/// pre-sizes its `Vec<u8>` from the file's metadata length, so a peer
/// agent (or stray pipeline) that planted a multi-GiB file at the key
/// path would force a multi-GiB allocation on every `ee handoff create`
/// / `ee handoff resume` invocation before the length mismatch was
/// surfaced. 1 KiB is two orders of magnitude above any realistic
/// secret/salt file and bounds the worst-case allocation while keeping
/// the 32-byte length-check as the load-bearing rejection. Parallel to
/// the round-1 size caps at `PREFLIGHT_RULES_MAX_BYTES`,
/// `PREFLIGHT_RUN_STORE_MAX_BYTES`, and `GITDIR_POINTER_INSPECT_LIMIT`.
const HANDOFF_KEY_MATERIAL_MAX_BYTES: u64 = 1024;
static HANDOFF_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// ID prefix for handoff capsules.
pub const HANDOFF_CAPSULE_ID_PREFIX: &str = "hcap_";

// ============================================================================
// Capsule Profile
// ============================================================================

/// Profile controlling capsule contents and size.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleProfile {
    /// Optimized for small next prompt (minimal content).
    Compact,
    /// Optimized for immediate continuation by same agent.
    #[default]
    Resume,
    /// Optimized for complete transfer to different agent.
    Handoff,
}

impl CapsuleProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Resume => "resume",
            Self::Handoff => "handoff",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(Self::Compact),
            "resume" => Some(Self::Resume),
            "handoff" => Some(Self::Handoff),
            _ => None,
        }
    }

    #[must_use]
    pub const fn max_sections(self) -> usize {
        match self {
            Self::Compact => 4,
            Self::Resume => 8,
            Self::Handoff => 12,
        }
    }

    #[must_use]
    pub const fn include_full_evidence(self) -> bool {
        matches!(self, Self::Handoff)
    }
}

// ============================================================================
// Evidence Confidence
// ============================================================================

/// Confidence level for included evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceConfidence {
    /// Backed by explicit durable evidence.
    Verified,
    /// Inferred from context but not explicitly stored.
    Inferred,
    /// Based on stale or low-confidence sources.
    Stale,
    /// Explicitly marked as unknown.
    Unknown,
}

impl EvidenceConfidence {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Inferred => "inferred",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
        }
    }
}

// ============================================================================
// Capsule Section
// ============================================================================

/// A section included in the handoff capsule.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapsuleSection {
    /// Section identifier.
    pub id: String,
    /// Section title.
    pub title: String,
    /// Evidence confidence level.
    pub confidence: EvidenceConfidence,
    /// Content of the section.
    pub content: String,
    /// Source evidence IDs.
    pub evidence_ids: Vec<String>,
    /// Estimated token count.
    pub token_estimate: usize,
}

impl CapsuleSection {
    #[must_use]
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            confidence: EvidenceConfidence::Unknown,
            content: String::new(),
            evidence_ids: Vec::new(),
            token_estimate: 0,
        }
    }

    #[must_use]
    pub fn with_content(mut self, content: impl Into<String>) -> Self {
        let content_str = content.into();
        self.token_estimate = estimate_tokens(&content_str);
        self.content = content_str;
        self
    }

    #[must_use]
    pub fn with_confidence(mut self, confidence: EvidenceConfidence) -> Self {
        self.confidence = confidence;
        self
    }

    #[must_use]
    pub fn with_evidence(mut self, evidence_ids: Vec<String>) -> Self {
        self.evidence_ids = evidence_ids;
        self
    }
}

// ============================================================================
// Next Action
// ============================================================================

/// A recommended next action for the resuming agent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NextAction {
    /// Action priority (lower is higher priority).
    pub priority: u8,
    /// Action description.
    pub description: String,
    /// Suggested command if applicable.
    pub suggested_command: Option<String>,
    /// Reason for this action.
    pub reason: String,
    /// Evidence supporting this action.
    pub evidence_ids: Vec<String>,
}

impl NextAction {
    #[must_use]
    pub fn new(priority: u8, description: impl Into<String>) -> Self {
        Self {
            priority,
            description: description.into(),
            suggested_command: None,
            reason: String::new(),
            evidence_ids: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.suggested_command = Some(command.into());
        self
    }

    #[must_use]
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = reason.into();
        self
    }
}

// ============================================================================
// Blocker
// ============================================================================

/// A blocker preventing progress.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blocker {
    /// Blocker identifier.
    pub id: String,
    /// Blocker description.
    pub description: String,
    /// Suggested resolution.
    pub resolution: Option<String>,
    /// Whether this is a hard blocker.
    pub hard: bool,
}

impl Blocker {
    #[must_use]
    pub fn new(id: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
            resolution: None,
            hard: false,
        }
    }

    #[must_use]
    pub fn with_resolution(mut self, resolution: impl Into<String>) -> Self {
        self.resolution = Some(resolution.into());
        self
    }

    #[must_use]
    pub fn hard(mut self) -> Self {
        self.hard = true;
        self
    }
}

// ============================================================================
// Do Not Repeat
// ============================================================================

/// Guidance on what not to repeat.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DoNotRepeat {
    /// Pattern or action to avoid.
    pub pattern: String,
    /// Reason to avoid it.
    pub reason: String,
    /// Evidence from prior failure.
    pub evidence_id: Option<String>,
}

impl DoNotRepeat {
    #[must_use]
    pub fn new(pattern: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            reason: reason.into(),
            evidence_id: None,
        }
    }
}

// ============================================================================
// Redaction Summary
// ============================================================================

/// Summary of redactions applied to the capsule.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RedactionSummary {
    /// Number of secrets redacted.
    pub secrets_redacted: usize,
    /// Number of paths redacted.
    pub paths_redacted: usize,
    /// Number of IDs redacted.
    pub ids_redacted: usize,
    /// Categories of redacted content.
    pub categories: Vec<String>,
}

// ============================================================================
// Degradation Info
// ============================================================================

/// Information about degraded or unavailable sources.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DegradationInfo {
    /// Degradation code.
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// Degraded severity, when the surface classifies one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    /// Suggested next action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
}

impl DegradationInfo {
    #[must_use]
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            severity: None,
            next_action: None,
        }
    }

    #[must_use]
    pub fn with_severity(mut self, severity: impl Into<String>) -> Self {
        self.severity = Some(severity.into());
        self
    }

    #[must_use]
    pub fn with_next_action(mut self, action: impl Into<String>) -> Self {
        self.next_action = Some(action.into());
        self
    }
}

// ============================================================================
// Preview Options and Report
// ============================================================================

/// Options for previewing a handoff capsule.
#[derive(Clone, Debug)]
pub struct PreviewOptions {
    /// Workspace path.
    pub workspace: PathBuf,
    /// Capsule profile.
    pub profile: CapsuleProfile,
    /// Filter evidence since this time or run ID.
    pub since: Option<String>,
    /// Include token estimates.
    pub include_estimates: bool,
    /// Optional task-frame scope to include.
    pub task_frame_id: Option<String>,
    /// Deadline for each optional source command; bounded pipe cleanup follows.
    pub command_timeout_ms: u64,
    /// Agent Mail snapshot selection and independently asserted project binding.
    pub agent_mail: HandoffAgentMailOptions,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            workspace: PathBuf::from("."),
            profile: CapsuleProfile::Resume,
            since: None,
            include_estimates: true,
            task_frame_id: None,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        }
    }
}

/// Report from previewing a handoff capsule.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewReport {
    pub schema: String,
    pub workspace: PathBuf,
    pub profile: String,
    pub planned_sections: Vec<PlannedSection>,
    pub omitted_sections: Vec<OmittedSection>,
    pub evidence_ids: Vec<String>,
    pub active_focus: Option<serde_json::Value>,
    pub task_frame: Option<serde_json::Value>,
    pub swarm_brief_summary: Option<serde_json::Value>,
    pub swarm_incident_summary: Option<serde_json::Value>,
    pub swarm_replay_summary: Option<serde_json::Value>,
    pub pack_replay_summary: Option<serde_json::Value>,
    pub environment_attestation_summary: Option<serde_json::Value>,
    pub proof_broker_summary: Option<serde_json::Value>,
    pub regression_causality_summary: Option<serde_json::Value>,
    pub shadow_policy_summary: Option<serde_json::Value>,
    pub contention_summary: Option<serde_json::Value>,
    pub token_estimate: usize,
    pub byte_estimate: usize,
    pub redaction_posture: String,
    pub degradations: Vec<DegradationInfo>,
    pub sufficient_for_resume: bool,
    pub generated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_scope: Option<EvidenceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuity_state: Option<ContinuityState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ledger: Option<EvidenceLedger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_enforcement: Option<ScopeEnforcementSummary>,
}

/// A section planned for inclusion.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlannedSection {
    pub id: String,
    pub title: String,
    pub confidence: String,
    pub evidence_count: usize,
    pub token_estimate: usize,
}

/// A section omitted from the capsule.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OmittedSection {
    pub id: String,
    pub reason: String,
}

impl PreviewReport {
    #[must_use]
    pub fn new(workspace: PathBuf, profile: CapsuleProfile) -> Self {
        Self {
            schema: HANDOFF_PREVIEW_SCHEMA_V1.to_owned(),
            workspace,
            profile: profile.as_str().to_owned(),
            planned_sections: Vec::new(),
            omitted_sections: Vec::new(),
            evidence_ids: Vec::new(),
            active_focus: None,
            task_frame: None,
            swarm_brief_summary: None,
            swarm_incident_summary: None,
            swarm_replay_summary: None,
            pack_replay_summary: None,
            environment_attestation_summary: None,
            proof_broker_summary: None,
            regression_causality_summary: None,
            shadow_policy_summary: None,
            contention_summary: None,
            token_estimate: 0,
            byte_estimate: 0,
            redaction_posture: "standard".to_owned(),
            degradations: Vec::new(),
            sufficient_for_resume: false,
            generated_at: Utc::now().to_rfc3339(),
            evidence_scope: None,
            continuity_state: None,
            evidence_ledger: None,
            scope_enforcement: None,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }

    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        crate::core::serialize_pretty_or_error(self)
    }
}

fn render_singleflight_posture_for_handoff(report: &SingleFlightPostureReport) -> String {
    let mut lines = vec![
        format!("Schema: {}", report.schema),
        format!("Status: {}", report.status),
        format!("Configured surfaces: {}", report.configured_surface_count),
        format!("Active leaders: {}", report.active_leader_count),
        format!("Follower waits: {}", report.follower_wait_count),
        format!("Follower timeouts: {}", report.follower_timeout_count),
        format!("Leader failures: {}", report.leader_failure_count),
        format!("Reused results: {}", report.reused_result_count),
    ];

    for surface in &report.surfaces {
        lines.push(format!(
            "- {}: status={}, configured={}, active_leaders={}, follower_waits={}, timeouts={}, failures={}, generation_counts=leaders:{} completed:{} reused:{}",
            surface.surface.as_str(),
            surface.status,
            surface.configured,
            surface.active_leader_count,
            surface.follower_join_count,
            surface.follower_timeout_count,
            surface.leader_failure_count,
            surface.leader_start_count,
            surface.completed_leader_count,
            surface.reused_result_count
        ));
        match &surface.last_key {
            Some(last_key) => lines.push(format!(
                "  last_key: key_hash={} workspace_generation={} index_generation={} graph_generation={}",
                last_key.key_hash,
                last_key.workspace_generation,
                generation_label(last_key.index_generation),
                generation_label(last_key.graph_generation)
            )),
            None => lines.push("  last_key: none".to_owned()),
        }
        lines.push(format!("  suggested_action: {}", surface.suggested_action));
    }

    lines.join("\n")
}

fn generation_label(generation: Option<u64>) -> String {
    generation.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

// ============================================================================
// Create Options and Report
// ============================================================================

/// Options for creating a handoff capsule.
#[derive(Clone, Debug)]
pub struct CreateOptions {
    /// Workspace path.
    pub workspace: PathBuf,
    /// Output path for the capsule.
    pub output: PathBuf,
    /// Capsule profile.
    pub profile: CapsuleProfile,
    /// Filter evidence since this time or run ID.
    pub since: Option<String>,
    /// Whether to run in dry-run mode.
    pub dry_run: bool,
    /// Optional task-frame scope to include.
    pub task_frame_id: Option<String>,
    /// Bind the capsule HMAC to this machine's local salt.
    pub bind_to_machine: bool,
    /// Test/embedding override for the machine salt path. CLI callers
    /// leave this unset and use the platform default.
    pub machine_salt_path: Option<PathBuf>,
    /// Redaction level requested for capsule content.
    pub redaction_level: RedactionLevel,
    /// Deadline for each optional source command; bounded pipe cleanup follows.
    pub command_timeout_ms: u64,
    /// Agent Mail snapshot selection and independently asserted project binding.
    pub agent_mail: HandoffAgentMailOptions,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            workspace: PathBuf::from("."),
            output: PathBuf::from("handoff.json"),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: None,
            bind_to_machine: false,
            machine_salt_path: None,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        }
    }
}

/// Options for rotating a handoff capsule HMAC key.
#[derive(Clone, Debug)]
pub struct RotateKeyOptions {
    /// Workspace root selected by the CLI.
    pub workspace: PathBuf,
    /// Path to the capsule file to update in place.
    pub capsule: PathBuf,
    /// Override machine salt path for deterministic tests.
    pub machine_salt_path: Option<PathBuf>,
}

impl Default for RotateKeyOptions {
    fn default() -> Self {
        Self {
            workspace: PathBuf::from("."),
            capsule: PathBuf::new(),
            machine_salt_path: None,
        }
    }
}

/// Report from rotating a handoff capsule HMAC key.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RotateKeyReport {
    pub schema: String,
    pub capsule_id: String,
    pub capsule_path: PathBuf,
    pub key_mode: String,
    pub body_sha256: String,
    pub old_hmac_prefix: Option<String>,
    pub new_hmac_prefix: String,
    pub canonical_content_hash_before: String,
    pub canonical_content_hash_after: String,
    pub body_preserved: bool,
    pub audit_id: Option<String>,
    pub rotated_at: String,
}

impl RotateKeyReport {
    #[must_use]
    pub fn new(capsule_id: String, capsule_path: PathBuf) -> Self {
        Self {
            schema: HANDOFF_ROTATE_KEY_SCHEMA_V1.to_owned(),
            capsule_id,
            capsule_path,
            key_mode: String::new(),
            body_sha256: String::new(),
            old_hmac_prefix: None,
            new_hmac_prefix: String::new(),
            canonical_content_hash_before: String::new(),
            canonical_content_hash_after: String::new(),
            body_preserved: false,
            audit_id: None,
            rotated_at: Utc::now().to_rfc3339(),
        }
    }
}

/// Report from creating a handoff capsule.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateReport {
    pub schema: String,
    pub capsule_id: String,
    pub workspace: PathBuf,
    pub output_path: PathBuf,
    pub profile: String,
    pub sections_included: usize,
    pub evidence_count: usize,
    pub active_focus: Option<serde_json::Value>,
    pub task_frame: Option<serde_json::Value>,
    pub swarm_brief_summary: Option<serde_json::Value>,
    pub swarm_incident_summary: Option<serde_json::Value>,
    pub swarm_replay_summary: Option<serde_json::Value>,
    pub pack_replay_summary: Option<serde_json::Value>,
    pub environment_attestation_summary: Option<serde_json::Value>,
    pub proof_broker_summary: Option<serde_json::Value>,
    pub regression_causality_summary: Option<serde_json::Value>,
    pub shadow_policy_summary: Option<serde_json::Value>,
    pub contention_summary: Option<serde_json::Value>,
    pub token_count: usize,
    pub byte_count: usize,
    pub content_hash: String,
    /// Round-trip-stable BLAKE3 hash over the capsule body with
    /// volatile fields stripped (capsule_id, created_at, audit_ids,
    /// captured_at, last_accessed_at, diagnostic swarm summaries).
    /// Two creates of the same workspace state produce the same value
    /// regardless of when/who/where they ran.
    /// Bead bd-17c65.13.4 (M3).
    pub canonical_content_hash: String,
    pub redaction_summary: RedactionSummary,
    pub dry_run: bool,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_scope: Option<EvidenceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuity_state: Option<ContinuityState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ledger: Option<EvidenceLedger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_enforcement: Option<ScopeEnforcementSummary>,
}

impl CreateReport {
    #[must_use]
    pub fn new(capsule_id: String, workspace: PathBuf, output: PathBuf) -> Self {
        Self {
            schema: HANDOFF_CREATE_SCHEMA_V1.to_owned(),
            capsule_id,
            workspace,
            output_path: output,
            profile: CapsuleProfile::Resume.as_str().to_owned(),
            sections_included: 0,
            evidence_count: 0,
            active_focus: None,
            task_frame: None,
            swarm_brief_summary: None,
            swarm_incident_summary: None,
            swarm_replay_summary: None,
            pack_replay_summary: None,
            environment_attestation_summary: None,
            proof_broker_summary: None,
            regression_causality_summary: None,
            shadow_policy_summary: None,
            contention_summary: None,
            token_count: 0,
            byte_count: 0,
            content_hash: String::new(),
            canonical_content_hash: String::new(),
            redaction_summary: RedactionSummary::default(),
            dry_run: false,
            created_at: Utc::now().to_rfc3339(),
            evidence_scope: None,
            continuity_state: None,
            evidence_ledger: None,
            scope_enforcement: None,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }

    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        crate::core::serialize_pretty_or_error(self)
    }
}

// ============================================================================
// Inspect Options and Report
// ============================================================================

/// Options for inspecting a handoff capsule.
#[derive(Clone, Debug)]
pub struct InspectOptions {
    /// Path to the capsule file.
    pub path: PathBuf,
    /// Verify content hash.
    pub verify_hash: bool,
    /// Check evidence references.
    pub check_evidence: bool,
}

impl Default for InspectOptions {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            verify_hash: true,
            check_evidence: true,
        }
    }
}

/// Validation status for capsule inspection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    Valid,
    Invalid,
    Stale,
    Partial,
}

impl ValidationStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Invalid => "invalid",
            Self::Stale => "stale",
            Self::Partial => "partial",
        }
    }
}

/// Report from inspecting a handoff capsule.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InspectReport {
    pub schema: String,
    pub path: PathBuf,
    pub capsule_id: String,
    pub capsule_schema: String,
    pub validation_status: String,
    pub workspace_id: Option<String>,
    pub repository_fingerprint: Option<String>,
    pub profile: String,
    pub section_count: usize,
    pub evidence_count: usize,
    pub hash_valid: bool,
    pub hash_expected: Option<String>,
    pub hash_actual: Option<String>,
    pub stale_evidence: Vec<String>,
    pub missing_evidence: Vec<String>,
    pub redaction_status: String,
    pub compatible_versions: Vec<String>,
    pub warnings: Vec<String>,
    pub inspected_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_scope: Option<EvidenceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuity_state: Option<ContinuityState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ledger: Option<EvidenceLedger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_enforcement: Option<ScopeEnforcementSummary>,
}

impl InspectReport {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            schema: HANDOFF_INSPECT_SCHEMA_V1.to_owned(),
            path,
            capsule_id: String::new(),
            capsule_schema: HANDOFF_CAPSULE_SCHEMA_V1.to_owned(),
            validation_status: ValidationStatus::Valid.as_str().to_owned(),
            workspace_id: None,
            repository_fingerprint: None,
            profile: CapsuleProfile::Resume.as_str().to_owned(),
            section_count: 0,
            evidence_count: 0,
            hash_valid: true,
            hash_expected: None,
            hash_actual: None,
            stale_evidence: Vec::new(),
            missing_evidence: Vec::new(),
            redaction_status: "complete".to_owned(),
            compatible_versions: vec!["1.0".to_owned()],
            warnings: Vec::new(),
            inspected_at: Utc::now().to_rfc3339(),
            evidence_scope: None,
            continuity_state: None,
            evidence_ledger: None,
            scope_enforcement: None,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }

    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        crate::core::serialize_pretty_or_error(self)
    }
}

// ============================================================================
// Resume Options and Report
// ============================================================================

/// Options for resuming from a handoff capsule.
#[derive(Clone, Debug)]
pub struct ResumeOptions {
    /// Path to the capsule file (or "latest").
    pub path: PathBuf,
    /// Use latest capsule in workspace.
    pub use_latest: bool,
    /// Workspace path for latest lookup.
    pub workspace: PathBuf,
    /// Maximum sections to include.
    pub max_sections: Option<usize>,
    /// Optional task-frame scope to merge into the resume payload.
    pub task_frame_id: Option<String>,
    /// When set, the resume binds to the workspace identified by
    /// this ID and compares against the capsule's `workspace` field
    /// to surface workspace_mismatch_soft / _hard degradations.
    /// `None` skips the comparison (legacy / unbounded resume).
    /// Bead bd-17c65.13.2 (M1).
    pub bound_workspace_id: Option<String>,
    /// When set, the resume runs the four-level
    /// `WorkspaceMatch` reconciliation against the capsule's embedded
    /// `workspace_identity` block (M2 / bd-17c65.13.3). This takes
    /// precedence over `bound_workspace_id` when both are set — the
    /// structured identity carries more signal. `None` falls back to
    /// the M1 string-ID comparison.
    pub bound_workspace_identity: Option<WorkspaceIdentity>,
    /// When false, callers can suppress rendering the
    /// `prompt_fragment` markdown body to save bytes when they only
    /// want the structured data. Defaults to `true`.
    /// Bead bd-17c65.13.2 (M1).
    pub include_prompt_fragment: bool,
    /// When true, any non-zero drift between the capsule's captured
    /// workspace state and the current workspace state turns the
    /// resume into an error (`handoff_snapshot_stale`, exit code 6 —
    /// degraded). When false (default), drift surfaces as a
    /// `degraded[]` entry but the resume still completes.
    /// Bead bd-17c65.13.5 (M4).
    pub require_fresh: bool,
    /// Explicitly bypass HMAC verification for emergency recovery.
    /// Resume still emits `handoff_hmac_skipped` and records a
    /// best-effort audit row.
    pub insecure_skip_hmac: bool,
    /// Test/embedding override for the machine salt path. CLI callers
    /// leave this unset and use the platform default.
    pub machine_salt_path: Option<PathBuf>,
    /// Fresh reservation evidence to check separately from capsule history.
    pub agent_mail: HandoffAgentMailOptions,
}

impl Default for ResumeOptions {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            use_latest: false,
            workspace: PathBuf::from("."),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: true,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        }
    }
}

/// Ready-to-prepend prompt fragment that the next agent can paste into
/// its system prompt without re-rendering. Mirrors `pack.text` from A4
/// for the handoff surface (M1 / bd-17c65.13.2).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResumePromptFragment {
    /// Markdown body. Stable structure: H1 capsule title, summary line,
    /// then per-section H2 blocks for objective / next actions /
    /// decisions when present. Invisible to standard markdown renderers
    /// past the body (no trailing comments) so it composes cleanly when
    /// prepended into a larger prompt.
    pub text: String,
    /// Approximate token count for the body (chars / 4, conservative).
    /// Used by the next agent to budget its prompt; not authoritative
    /// for billing-grade token math.
    pub estimated_tokens: u32,
    /// BLAKE3 prefix of the body so callers can correlate logged prompt
    /// fragments back to the resume that produced them.
    pub hash: String,
}

/// Workspace mismatch severity reported when a capsule produced in one
/// workspace is resumed in another. The producer side (M0 / capsule
/// fixtures) records the source workspace ID; the resume side compares
/// against the bound workspace's ID to surface the mismatch as either
/// soft (different root, recoverable) or hard (different workspace ID,
/// memory IDs may not exist in the destination DB).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMismatchSeverity {
    None,
    Soft,
    Hard,
}

impl WorkspaceMismatchSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Soft => "soft",
            Self::Hard => "hard",
        }
    }
}

/// Identity fingerprint that the producer side embeds into the
/// handoff capsule's `workspace_identity` block (bead bd-17c65.13.3 / M2).
/// Carries the BLAKE3 fingerprint of the canonical root, plus the
/// canonical root path itself and the optional repository
/// fingerprint when a git repository scope was detected. The resume
/// side compares this against its own bound workspace to decide
/// whether the match is exact, soft (same path or same repository),
/// or hard (no shared identity).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceIdentity {
    /// 24-hex-char BLAKE3 prefix over canonical_root.
    pub fingerprint: String,
    /// Canonical root path string (already canonicalize'd by the
    /// producer side via WorkspaceResolution).
    pub canonical_root: String,
    /// `WorkspaceScopeKind` as a stable string ("standalone" |
    /// "repository" | "repository_subdir"). Stored as String so the
    /// capsule shape doesn't drift with future enum additions.
    pub scope_kind: String,
    /// Optional repository fingerprint when the workspace lives
    /// inside a git repository. Used by the resume side to detect
    /// "same repo, different workspace" soft matches.
    pub repository_fingerprint: Option<String>,
}

/// Granular four-level reconciliation result returned by
/// [`compare_workspace_identity`] (M2 / bd-17c65.13.3). Maps to
/// `WorkspaceMismatchSeverity` for the M1 boolean flag:
///   - `Exact` → `None`
///   - `SoftSamePath` / `SoftSameRepo` → `Soft`
///   - `Hard` → `Hard`
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMatch {
    /// Fingerprints match — same canonical root.
    Exact,
    /// Fingerprints differ but canonical roots are equal (e.g. the
    /// path is the same but the producer hashed it under a different
    /// canonicalization). Treated as recoverable.
    SoftSamePath,
    /// Different canonical roots but the same containing repository
    /// fingerprint. Common monorepo case: two workspaces in different
    /// subdirectories of the same repo.
    SoftSameRepo,
    /// No shared identity — different workspace, different repo (or
    /// no repo on at least one side). Memory IDs from the capsule
    /// almost certainly don't exist in the bound workspace.
    Hard,
}

impl WorkspaceMatch {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::SoftSamePath => "soft_same_path",
            Self::SoftSameRepo => "soft_same_repo",
            Self::Hard => "hard",
        }
    }

    /// Project the four-level match to the M1 boolean severity used
    /// throughout the resume report.
    #[must_use]
    pub const fn to_mismatch_severity(self) -> WorkspaceMismatchSeverity {
        match self {
            Self::Exact => WorkspaceMismatchSeverity::None,
            Self::SoftSamePath | Self::SoftSameRepo => WorkspaceMismatchSeverity::Soft,
            Self::Hard => WorkspaceMismatchSeverity::Hard,
        }
    }
}

/// Compare a capsule's recorded `WorkspaceIdentity` against the resume
/// side's bound identity and return the four-level reconciliation
/// result. Bead bd-17c65.13.3 (M2).
#[must_use]
pub fn compare_workspace_identity(
    capsule: &WorkspaceIdentity,
    bound: &WorkspaceIdentity,
) -> WorkspaceMatch {
    if capsule.fingerprint.eq_ignore_ascii_case(&bound.fingerprint) {
        return WorkspaceMatch::Exact;
    }
    if capsule.canonical_root == bound.canonical_root {
        return WorkspaceMatch::SoftSamePath;
    }
    if let (Some(cap_repo), Some(bound_repo)) = (
        capsule.repository_fingerprint.as_deref(),
        bound.repository_fingerprint.as_deref(),
    ) {
        if cap_repo.eq_ignore_ascii_case(bound_repo) {
            return WorkspaceMatch::SoftSameRepo;
        }
    }
    WorkspaceMatch::Hard
}

/// Report from resuming a handoff capsule.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResumeReport {
    pub schema: String,
    pub capsule_id: String,
    pub capsule_path: PathBuf,
    pub workspace: Option<String>,
    pub current_objective: Option<String>,
    pub status_summary: Option<String>,
    pub next_actions: Vec<NextAction>,
    pub blockers: Vec<Blocker>,
    pub do_not_repeat: Vec<DoNotRepeat>,
    pub recent_decisions: Vec<String>,
    pub recent_outcomes: Vec<String>,
    pub selected_memories: Vec<SelectedMemory>,
    pub active_focus: Option<serde_json::Value>,
    pub task_frame: Option<serde_json::Value>,
    pub swarm_brief_summary: Option<serde_json::Value>,
    pub swarm_incident_summary: Option<serde_json::Value>,
    pub swarm_replay_summary: Option<serde_json::Value>,
    pub pack_replay_summary: Option<serde_json::Value>,
    pub environment_attestation_summary: Option<serde_json::Value>,
    pub proof_broker_summary: Option<serde_json::Value>,
    pub regression_causality_summary: Option<serde_json::Value>,
    pub shadow_policy_summary: Option<serde_json::Value>,
    pub contention_summary: Option<serde_json::Value>,
    pub artifact_pointers: Vec<ArtifactPointer>,
    pub degradations: Vec<DegradationInfo>,
    pub resumed_at: String,
    /// Ready-to-prepend prompt body (M1 / bd-17c65.13.2). Always present
    /// — `None` only when the capsule has zero usable content (no
    /// sections, no objective, no actions).
    pub prompt_fragment: Option<ResumePromptFragment>,
    /// Workspace mismatch severity computed against
    /// `ResumeOptions::bound_workspace_id`. `None` when no binding was
    /// requested; `Soft`/`Hard` when a binding was requested and the
    /// IDs differ.
    pub workspace_mismatch: WorkspaceMismatchSeverity,
    /// Four-level workspace match result (M2 / bd-17c65.13.3) computed
    /// against `ResumeOptions::bound_workspace_identity`. Always
    /// `None` when no structured identity was bound; otherwise one of
    /// {Exact, SoftSamePath, SoftSameRepo, Hard}. When this is set,
    /// `workspace_mismatch` is derived from it via
    /// `to_mismatch_severity()` so both fields stay in sync.
    pub workspace_match: Option<WorkspaceMatch>,
    /// Memory-set drift between capsule capture and resume time
    /// (M4 / bd-17c65.13.5). Always present in the resume output even
    /// when no drift is detected — agents inspect `drift_detected` to
    /// decide whether to refresh. `None` only when neither the capsule
    /// nor the current workspace carries a measurable memory state.
    pub stale_snapshot: Option<StaleSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_scope: Option<EvidenceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuity_state: Option<ContinuityState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ledger: Option<EvidenceLedger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_enforcement: Option<ScopeEnforcementSummary>,
}

/// Memory-set drift report comparing the workspace state at capsule
/// capture against the workspace state at resume time
/// (M4 / bd-17c65.13.5).
///
/// Capsules created by M4 embed a compact memory snapshot containing
/// IDs, timestamps, validity windows, and content projection hashes.
/// Resume compares that captured snapshot with the current workspace
/// DB so agents can distinguish added, expired, revised, and
/// set-level drift. Legacy capsules without the snapshot still get
/// hash-only drift detection, with per-signal fields left as `None`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StaleSnapshot {
    /// Wall-clock time the resume side computed this comparison. This
    /// is intentionally volatile and should be stripped by deterministic
    /// comparisons before hashing machine output.
    pub computed_at: String,
    /// Workspace state hash captured when the capsule was created.
    /// 16-char hex BLAKE3 prefix. `None` only for legacy capsules
    /// captured before M3.
    pub captured_state_hash: Option<String>,
    /// Workspace state hash recomputed at resume time. `None` when
    /// the addressed workspace database or its workspace row is absent.
    pub current_state_hash: Option<String>,
    /// True when hashes differ, only one side has a hash, or a measured
    /// drift signal is nonzero. Losing a previously measured source
    /// cannot satisfy `require_fresh: true`.
    pub drift_detected: bool,
    /// Count of new memories created in the workspace after the
    /// capsule's capture timestamp. `None` for legacy capsules or
    /// unreadable workspaces where the signal cannot be measured.
    pub memories_added_since: Option<u64>,
    /// Count of capsule-included memories whose `valid_to` has
    /// elapsed since capture. `None` for legacy capsules or unreadable
    /// workspaces where the signal cannot be measured.
    pub memories_expired_since: Option<u64>,
    /// Count of capsule-included memories whose level/kind/content/tag
    /// projection changed since capture. This remains distinct from
    /// `memories_expired_since`; validity-window changes are measured
    /// separately.
    pub memories_revised_since: Option<u64>,
    /// Jaccard drift between the memory ID set captured in the
    /// capsule and the active memory ID set at resume time. `0.0`
    /// means the active set is unchanged; `1.0` means no active IDs
    /// overlap. `None` for legacy capsules that did not embed the
    /// memory snapshot.
    pub content_drift_score: Option<f64>,
    /// Concrete repair hints tied to the drift signals. Empty when no
    /// drift was detected.
    pub repair_hints: Vec<String>,
}

/// Configurable thresholds deciding when measured stale-snapshot drift
/// should emit a degraded condition. The drift metrics themselves are
/// always reported; these thresholds only gate `degradations[]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandoffStaleThresholds {
    pub memories_added: u64,
    pub any_expired_in_pack: bool,
    pub content_drift_score: f64,
    pub memories_revised: u64,
}

impl Default for HandoffStaleThresholds {
    fn default() -> Self {
        Self {
            memories_added: 20,
            any_expired_in_pack: true,
            content_drift_score: 0.15,
            memories_revised: 0,
        }
    }
}

impl HandoffStaleThresholds {
    #[must_use]
    pub fn from_config(config: &crate::config::HandoffStaleThresholdConfig) -> Self {
        let defaults = Self::default();
        Self {
            memories_added: config.memories_added.unwrap_or(defaults.memories_added),
            any_expired_in_pack: config
                .any_expired_in_pack
                .unwrap_or(defaults.any_expired_in_pack),
            content_drift_score: config
                .content_drift_score
                .unwrap_or(defaults.content_drift_score),
            memories_revised: config.memories_revised.unwrap_or(defaults.memories_revised),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CapsuleMemorySnapshot {
    captured_at: String,
    memory_count: u64,
    level_counts: BTreeMap<String, u64>,
    content_hash_tree_root: String,
    valid_window: CapsuleMemoryValidWindow,
    memories: Vec<CapsuleMemorySnapshotItem>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct CapsuleMemoryValidWindow {
    min_valid_from: Option<String>,
    max_valid_to: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CapsuleMemorySnapshotItem {
    workspace_id: String,
    id: String,
    level: String,
    created_at: String,
    updated_at: String,
    content_hash: String,
    valid_from: Option<String>,
    valid_to: Option<String>,
}

/// A memory selected for the resume payload.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectedMemory {
    pub id: String,
    pub reason: String,
    pub confidence: String,
}

/// A pointer to a relevant artifact.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactPointer {
    pub id: String,
    pub path: Option<String>,
    pub description: String,
}

impl ResumeReport {
    #[must_use]
    pub fn new(capsule_id: String, path: PathBuf) -> Self {
        Self {
            schema: HANDOFF_RESUME_SCHEMA_V1.to_owned(),
            capsule_id,
            capsule_path: path,
            workspace: None,
            current_objective: None,
            status_summary: None,
            next_actions: Vec::new(),
            blockers: Vec::new(),
            do_not_repeat: Vec::new(),
            recent_decisions: Vec::new(),
            recent_outcomes: Vec::new(),
            selected_memories: Vec::new(),
            active_focus: None,
            task_frame: None,
            swarm_brief_summary: None,
            swarm_incident_summary: None,
            swarm_replay_summary: None,
            pack_replay_summary: None,
            environment_attestation_summary: None,
            proof_broker_summary: None,
            regression_causality_summary: None,
            shadow_policy_summary: None,
            contention_summary: None,
            artifact_pointers: Vec::new(),
            degradations: Vec::new(),
            prompt_fragment: None,
            workspace_mismatch: WorkspaceMismatchSeverity::None,
            workspace_match: None,
            stale_snapshot: None,
            evidence_scope: None,
            continuity_state: None,
            evidence_ledger: None,
            scope_enforcement: None,
            resumed_at: Utc::now().to_rfc3339(),
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }

    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        crate::core::serialize_pretty_or_error(self)
    }
}

// ============================================================================
// Core Functions
// ============================================================================

fn estimate_tokens(text: &str) -> usize {
    text.split_whitespace().count().saturating_mul(4) / 3
}

fn generate_capsule_id() -> String {
    format!(
        "{}{}",
        HANDOFF_CAPSULE_ID_PREFIX,
        uuid::Uuid::now_v7().simple()
    )
}

/// Compute the handoff capsule `content_hash` (bd-xmhzk).
///
/// Contract decision (`bd-xmhzk`): `ee.handoff.create.v1` and `HandoffCapsule`
/// intentionally emit `content_hash` as a bare 16-character lowercase hex
/// BLAKE3 prefix (`^[0-9a-f]{16}$`, without a `blake3:` tag) to preserve on-disk
/// capsule verification (`compute_canonical_capsule_hash`) and the five pinned
/// round-trip determinism contracts (`canonical_hash_is_stable_short_hex_prefix`).
/// Sibling snapshot/diff/fragment digests (`memory_snapshot_tree_root`,
/// `snapshot_memory_content_hash`, `render_resume_prompt_fragment`,
/// `compute_workspace_state_hash`) use the tagged `blake3:<16-hex>` form.
fn compute_content_hash(content: &str) -> String {
    use blake3::Hasher;
    let mut hasher = Hasher::new();
    hasher.update(content.as_bytes());
    hasher.finalize().to_hex()[..16].to_owned()
}

/// Compute the round-trip-stable canonical content hash for a capsule
/// (M3 / bd-17c65.13.4). Delegates to the single source of truth
/// [`crate::obs::volatile_fields::strip_volatile_fields`] (augmented with
/// capsule-specific names per bd-1um33) for all common volatile timestamps,
/// paths, ids, run indices, and diagnostic swarm-summary keys. Then applies
/// the value-dependent special case that cannot be expressed as a pure
/// field-name list: when an object carries a diagnostic swarm-summary section
/// id, its rendered diagnostic content subtree is redacted for determinism and
/// because it is not durable workspace memory.
///
/// Two creates of the same workspace state always produce the same
/// canonical hash regardless of when/where they ran. This is the
/// equivalence anchor for the handoff round-trip determinism contract.
fn compute_canonical_capsule_hash(content: &serde_json::Value) -> String {
    let mut clone = content.clone();
    strip_volatile_capsule_fields(&mut clone);
    let canonical = canonical_json_string(&clone);
    compute_content_hash(&canonical)
}

/// Strip volatile fields for handoff capsule determinism.
///
/// Reuses the canonical `obs::volatile_fields` implementation (the single
/// source of truth for VOLATILE_FIELD_NAMES and the recursive stripper)
/// so that any future timestamp/path/elapsed/runIndex/etc. field added for
/// J7 determinism automatically applies to capsules without drift.
///
/// Only the value-dependent diagnostic swarm-summary section redaction
/// remains local; everything else is delegated.
fn strip_volatile_capsule_fields(value: &mut serde_json::Value) {
    // Delegate name-based volatile stripping (timestamps, paths, runIndex,
    // capsule_id, integrity, swarm-summary keys themselves, etc.) to the
    // single source of truth. This recurses into every object/array.
    crate::obs::volatile_fields::strip_volatile_fields(value);

    // Apply the value-dependent rule that the pure name-based registry cannot
    // express: diagnostic swarm-summary section objects are identified by
    // their "id" value, not by a volatile key name.
    // We must recurse ourselves for this rule because it is not a simple
    // key-name match.
    strip_swarm_diagnostic_section_content_by_id(value);
}

/// Recursively find diagnostic swarm-summary sections and remove their volatile
/// rendered payload fields. Kept separate so the main name-based stripping can
/// stay in the canonical obs implementation.
fn strip_swarm_diagnostic_section_content_by_id(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            let section_id = object.get("id").and_then(serde_json::Value::as_str);
            if matches!(
                section_id,
                Some(
                    "swarm_brief_summary"
                        | "agent_mail_reservations"
                        | "swarm_incident_summary"
                        | "swarm_replay_summary"
                        | "pack_replay_summary"
                        | "environment_attestation_summary"
                        | "proof_broker_summary"
                        | "regression_causality_summary"
                        | "shadow_policy_summary"
                        | "contention_summary"
                )
            ) {
                object.remove("content");
                object.remove("evidence_ids");
                object.remove("token_estimate");
            }
            for (_, child) in object.iter_mut() {
                strip_swarm_diagnostic_section_content_by_id(child);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items.iter_mut() {
                strip_swarm_diagnostic_section_content_by_id(child);
            }
        }
        _ => {}
    }
}

/// Serialize a JSON value with keys sorted alphabetically at every
/// nesting level so the same logical content always produces the same
/// byte sequence. serde_json's default Object iteration order depends
/// on whether the `preserve_order` feature is on; this helper sorts
/// keys explicitly so we don't depend on global feature flags.
fn canonical_json_string(value: &serde_json::Value) -> String {
    let canonical = canonicalize_json_value(value);
    serde_json::to_string(&canonical).unwrap_or_else(|_| "null".to_owned())
}

fn canonicalize_json_value(value: &serde_json::Value) -> serde_json::Value {
    use std::collections::BTreeMap;
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json_value(v)))
                .collect();
            // Convert BTreeMap back into a Map; serde_json::to_string
            // over a Map without the preserve_order feature already
            // sorts alphabetically, but going through BTreeMap → Map
            // makes the sorting explicit and resilient to feature flag
            // changes.
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json_value).collect())
        }
        other => other.clone(),
    }
}

fn signed_capsule_body(capsule: &serde_json::Value) -> serde_json::Value {
    let mut body = capsule.clone();
    if let Some(object) = body.as_object_mut() {
        object.remove("integrity");
    }
    body
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_lower_hex(digest.as_slice())
}

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hmac_workspace_secret_path(workspace: &Path) -> PathBuf {
    workspace
        .join(".ee")
        .join("keys")
        .join(HANDOFF_WORKSPACE_SECRET_FILE)
}

fn default_machine_salt_path() -> PathBuf {
    std::env::var_os("HOME").map_or_else(
        || {
            PathBuf::from(".ee")
                .join("keys")
                .join(HANDOFF_MACHINE_SALT_FILE)
        },
        |home| {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("ee")
                .join("keys")
                .join(HANDOFF_MACHINE_SALT_FILE)
        },
    )
}

fn machine_salt_path(override_path: Option<&Path>) -> PathBuf {
    override_path.map_or_else(default_machine_salt_path, Path::to_path_buf)
}

fn read_or_create_secret(path: &Path) -> Result<[u8; 32], DomainError> {
    if handoff_read_path_is_regular_file(path, "handoff HMAC key")? {
        ensure_handoff_key_material_within_cap(path)?;
        let bytes = fs::read(path).map_err(|error| DomainError::Storage {
            message: format!("Failed to read handoff HMAC key: {error}"),
            repair: Some(format!("Check permissions for {}", path.display())),
        })?;
        bytes_to_32_byte_secret(&bytes, path)
    } else {
        let secret = random_secret()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| DomainError::Storage {
                message: format!("Failed to create handoff key directory: {error}"),
                repair: Some(format!("Check permissions for {}", parent.display())),
            })?;
        }
        write_private_secret(path, &secret)?;
        Ok(secret)
    }
}

fn read_existing_secret(path: &Path, missing_code: &'static str) -> Result<[u8; 32], DomainError> {
    if !handoff_read_path_is_regular_file(path, "handoff HMAC key")? {
        return Err(handoff_hmac_error(
            missing_code,
            "Required handoff HMAC key material is missing.",
            "Resume on the machine/workspace that created the capsule, or recreate the capsule.",
        ));
    }
    ensure_handoff_key_material_within_cap(path)?;
    let bytes = fs::read(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            handoff_hmac_error(
                missing_code,
                "Required handoff HMAC key material is missing.",
                "Resume on the machine/workspace that created the capsule, or recreate the capsule.",
            )
        } else {
            DomainError::Storage {
                message: format!("Failed to read handoff HMAC key: {error}"),
                repair: Some(format!("Check permissions for {}", path.display())),
            }
        }
    })?;
    bytes_to_32_byte_secret(&bytes, path)
}

fn bytes_to_32_byte_secret(bytes: &[u8], path: &Path) -> Result<[u8; 32], DomainError> {
    let array: [u8; 32] = bytes.try_into().map_err(|_| DomainError::Storage {
        message: format!(
            "Invalid handoff key length at {}; expected 32 bytes.",
            path.display()
        ),
        repair: Some("Regenerate handoff keys after backing up existing key files.".to_owned()),
    })?;
    Ok(array)
}

/// Reject HMAC key material whose on-disk size exceeds the ceiling.
///
/// Callers are about to `fs::read(path)` for HMAC key bytes, which
/// pre-sizes its destination `Vec<u8>` from the file's metadata length
/// on every supported platform. The downstream `bytes_to_32_byte_secret`
/// post-check correctly rejects a non-32-byte payload, but it only
/// fires AFTER the read has already allocated `metadata.len()` bytes.
/// A peer-planted multi-GiB file at the key path would force a matching
/// allocation on every `ee handoff create` / `ee handoff resume` before
/// the length mismatch was surfaced. The metadata stat is cheap and
/// fails closed; see `HANDOFF_KEY_MATERIAL_MAX_BYTES` for the rationale
/// behind the 1 KiB ceiling. Parallel defensive pattern to the round-1
/// reads guarded by `PREFLIGHT_RULES_MAX_BYTES`,
/// `PREFLIGHT_RUN_STORE_MAX_BYTES`, and `GITDIR_POINTER_INSPECT_LIMIT`.
fn ensure_handoff_key_material_within_cap(path: &Path) -> Result<(), DomainError> {
    let metadata = fs::metadata(path).map_err(|error| DomainError::Storage {
        message: format!(
            "Failed to inspect handoff HMAC key size at {}: {error}",
            path.display()
        ),
        repair: Some(format!("Check permissions for {}", path.display())),
    })?;
    if metadata.len() > HANDOFF_KEY_MATERIAL_MAX_BYTES {
        return Err(DomainError::Storage {
            message: format!(
                "Refusing to read handoff HMAC key at {}: file is {} bytes, exceeding the {} byte ceiling.",
                path.display(),
                metadata.len(),
                HANDOFF_KEY_MATERIAL_MAX_BYTES
            ),
            repair: Some(format!(
                "Real handoff key material is exactly 32 bytes; remove or replace {} after backing it up.",
                path.display()
            )),
        });
    }
    Ok(())
}

fn random_secret() -> Result<[u8; 32], DomainError> {
    let rng = SystemRandom::new();
    let mut secret = [0_u8; 32];
    rng.fill(&mut secret).map_err(|_| DomainError::Storage {
        message: "Failed to generate handoff HMAC key material.".to_owned(),
        repair: Some("Verify the operating system random source is available.".to_owned()),
    })?;
    Ok(secret)
}

#[cfg(unix)]
fn write_private_secret(path: &Path, secret: &[u8; 32]) -> Result<(), DomainError> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    reject_existing_symlink_component(path, "handoff HMAC key")?;
    ensure_handoff_write_path_is_regular_or_missing(path, "handoff HMAC key")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to write handoff HMAC key: {error}"),
            repair: Some(format!("Check permissions for {}", path.display())),
        })?;
    file.write_all(secret)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to write handoff HMAC key: {error}"),
            repair: Some(format!("Check permissions for {}", path.display())),
        })?;
    file.sync_all().map_err(|error| DomainError::Storage {
        message: format!("Failed to sync handoff HMAC key: {error}"),
        repair: Some(format!("Check disk health for {}", path.display())),
    })?;
    reject_existing_symlink_component(path, "handoff HMAC key")?;
    ensure_handoff_write_path_is_regular_file(path, "handoff HMAC key")?;
    set_private_file_mode(path)
}

#[cfg(not(unix))]
fn write_private_secret(path: &Path, secret: &[u8; 32]) -> Result<(), DomainError> {
    reject_existing_symlink_component(path, "handoff HMAC key")?;
    ensure_handoff_write_path_is_regular_or_missing(path, "handoff HMAC key")?;
    fs::write(path, secret).map_err(|error| DomainError::Storage {
        message: format!("Failed to write handoff HMAC key: {error}"),
        repair: Some(format!("Check permissions for {}", path.display())),
    })?;
    reject_existing_symlink_component(path, "handoff HMAC key")?;
    ensure_handoff_write_path_is_regular_file(path, "handoff HMAC key")?;
    set_private_file_mode(path)
}

fn rotate_workspace_secret(workspace: &Path) -> Result<[u8; 32], DomainError> {
    let path = hmac_workspace_secret_path(workspace);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| DomainError::Storage {
            message: format!("Failed to create handoff key directory: {error}"),
            repair: Some(format!("Check permissions for {}", parent.display())),
        })?;
    }
    let secret = random_secret()?;
    write_private_secret(&path, &secret)?;
    Ok(secret)
}

#[cfg(unix)]
fn set_private_file_mode(path: &Path) -> Result<(), DomainError> {
    use std::os::unix::fs::PermissionsExt;
    reject_existing_symlink_component(path, "handoff HMAC key")?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
        DomainError::Storage {
            message: format!("Failed to set handoff key permissions: {error}"),
            repair: Some(format!("Set mode 0600 on {}", path.display())),
        }
    })
}

#[cfg(not(unix))]
fn set_private_file_mode(_path: &Path) -> Result<(), DomainError> {
    Ok(())
}

fn append_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

fn key_input(
    workspace_identity: &WorkspaceIdentity,
    capsule_schema_version: &str,
    workspace_secret: &[u8; 32],
) -> Vec<u8> {
    let mut input = Vec::new();
    append_len_prefixed(&mut input, capsule_schema_version.as_bytes());
    append_len_prefixed(
        &mut input,
        workspace_identity.fingerprint.to_lowercase().as_bytes(),
    );
    append_len_prefixed(&mut input, workspace_identity.canonical_root.as_bytes());
    append_len_prefixed(&mut input, workspace_identity.scope_kind.as_bytes());
    match &workspace_identity.repository_fingerprint {
        Some(repo) => {
            input.push(1);
            append_len_prefixed(&mut input, repo.to_lowercase().as_bytes());
        }
        None => input.push(0),
    }
    append_len_prefixed(&mut input, workspace_secret);
    input
}

fn derive_handoff_hmac_key(
    workspace_identity: &WorkspaceIdentity,
    capsule_schema_version: &str,
    workspace_secret: &[u8; 32],
    machine_salt: Option<&[u8; 32]>,
) -> ([u8; 32], String) {
    let mut input = key_input(workspace_identity, capsule_schema_version, workspace_secret);
    let context = if let Some(salt) = machine_salt {
        append_len_prefixed(&mut input, salt);
        "ee.handoff.capsule.hmac.strict.v1"
    } else {
        "ee.handoff.capsule.hmac.workspace.v1"
    };
    let key = blake3::derive_key(context, &input);
    let input_hash = blake3::hash(&input).to_hex()[..16].to_owned();
    (key, format!("blake3:{input_hash}"))
}

fn sign_capsule_content(
    capsule: serde_json::Value,
    workspace: &Path,
    bind_to_machine: bool,
    machine_salt_path_override: Option<&Path>,
) -> Result<serde_json::Value, DomainError> {
    let workspace_secret = read_or_create_secret(&hmac_workspace_secret_path(workspace))?;
    let machine_salt = if bind_to_machine {
        let path = machine_salt_path(machine_salt_path_override);
        Some(read_or_create_secret(&path)?)
    } else {
        None
    };
    sign_capsule_content_with_key_material(
        capsule,
        &workspace_secret,
        machine_salt.as_ref(),
        bind_to_machine,
    )
}

fn sign_capsule_content_with_key_material(
    mut capsule: serde_json::Value,
    workspace_secret: &[u8; 32],
    machine_salt: Option<&[u8; 32]>,
    bind_to_machine: bool,
) -> Result<serde_json::Value, DomainError> {
    let workspace_identity = capsule
        .get("workspace_identity")
        .cloned()
        .and_then(|value| serde_json::from_value::<WorkspaceIdentity>(value).ok())
        .ok_or_else(|| DomainError::Storage {
            message: "Cannot sign handoff capsule without workspace_identity.".to_owned(),
            repair: Some("Regenerate the capsule with a workspace-aware ee version.".to_owned()),
        })?;
    let capsule_schema = capsule
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(HANDOFF_CAPSULE_SCHEMA_V1);
    let (key_bytes, key_derivation_input_hash) = derive_handoff_hmac_key(
        &workspace_identity,
        capsule_schema,
        workspace_secret,
        machine_salt,
    );
    let signed_body = signed_capsule_body(&capsule);
    let signed_body_bytes = canonical_json_string(&signed_body);
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key_bytes);
    let tag = hmac::sign(&key, signed_body_bytes.as_bytes());
    let encoded_hmac = URL_SAFE_NO_PAD.encode(tag.as_ref());
    let hmac_prefix = encoded_hmac.chars().take(8).collect::<String>();
    let key_mode = if bind_to_machine {
        HANDOFF_HMAC_KEY_MODE_MACHINE_BOUND
    } else {
        HANDOFF_HMAC_KEY_MODE_WORKSPACE_SECRET
    };
    let integrity = serde_json::json!({
        "schema": HANDOFF_INTEGRITY_SCHEMA_V1,
        "algorithm": HANDOFF_HMAC_ALGORITHM,
        "keyMode": key_mode,
        "bodySha256": format!("sha256:{}", sha256_hex(signed_body_bytes.as_bytes())),
        "keyDerivationInputHash": key_derivation_input_hash,
        "hmac": format!("base64url:{encoded_hmac}"),
        "hmacPrefix": hmac_prefix,
    });
    if let Some(object) = capsule.as_object_mut() {
        object.insert("integrity".to_owned(), integrity);
    }
    tracing::info!(
        event = "handoff_hmac_computed",
        capsule_id = capsule
            .get("capsule_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown"),
        hmac_prefix = %hmac_prefix,
        key_mode = key_mode,
        "handoff capsule HMAC computed"
    );
    Ok(capsule)
}

fn verify_capsule_integrity(
    capsule: &serde_json::Value,
    workspace: &Path,
    machine_salt_path_override: Option<&Path>,
) -> Result<(), DomainError> {
    let integrity = capsule
        .get("integrity")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            handoff_hmac_error(
                HANDOFF_HMAC_MISSING_CODE,
                "Handoff capsule is unsigned and cannot be trusted.",
                "Recreate the capsule with this ee version, or pass --insecure-skip-hmac for audited emergency recovery.",
            )
        })?;
    let algorithm = integrity
        .get("algorithm")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let key_mode = integrity
        .get("keyMode")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if algorithm != HANDOFF_HMAC_ALGORITHM {
        return Err(handoff_hmac_error(
            HANDOFF_CAPSULE_TAMPERED_CODE,
            "Handoff capsule uses an unsupported integrity algorithm.",
            "Recreate the capsule with this ee version.",
        ));
    }

    let signed_body = signed_capsule_body(capsule);
    let signed_body_bytes = canonical_json_string(&signed_body);
    let expected_body_sha = integrity
        .get("bodySha256")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let actual_body_sha = format!("sha256:{}", sha256_hex(signed_body_bytes.as_bytes()));
    if expected_body_sha != actual_body_sha {
        return Err(handoff_hmac_error(
            HANDOFF_CAPSULE_TAMPERED_CODE,
            "Handoff capsule body hash does not match its integrity record.",
            "Discard the capsule and recreate it from the source workspace.",
        ));
    }

    let workspace_identity = capsule
        .get("workspace_identity")
        .cloned()
        .and_then(|value| serde_json::from_value::<WorkspaceIdentity>(value).ok())
        .ok_or_else(|| {
            handoff_hmac_error(
                HANDOFF_CAPSULE_TAMPERED_CODE,
                "Handoff capsule is missing signed workspace identity.",
                "Discard the capsule and recreate it from the source workspace.",
            )
        })?;
    let capsule_schema = capsule
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(HANDOFF_CAPSULE_SCHEMA_V1);
    let workspace_secret = read_existing_secret(
        &hmac_workspace_secret_path(workspace),
        HANDOFF_CAPSULE_MACHINE_MISMATCH_CODE,
    )?;
    let machine_salt = match key_mode {
        HANDOFF_HMAC_KEY_MODE_WORKSPACE_SECRET => None,
        HANDOFF_HMAC_KEY_MODE_MACHINE_BOUND => {
            let path = machine_salt_path(machine_salt_path_override);
            Some(read_existing_secret(&path, STRICT_MODE_NO_SALT_FILE_CODE)?)
        }
        _ => {
            return Err(handoff_hmac_error(
                HANDOFF_CAPSULE_TAMPERED_CODE,
                "Handoff capsule declares an unknown HMAC key mode.",
                "Recreate the capsule with this ee version.",
            ));
        }
    };
    let (key_bytes, key_derivation_input_hash) = derive_handoff_hmac_key(
        &workspace_identity,
        capsule_schema,
        &workspace_secret,
        machine_salt.as_ref(),
    );
    if integrity
        .get("keyDerivationInputHash")
        .and_then(serde_json::Value::as_str)
        != Some(key_derivation_input_hash.as_str())
    {
        return Err(handoff_hmac_error(
            HANDOFF_CAPSULE_MACHINE_MISMATCH_CODE,
            "Handoff capsule key context does not match this workspace or machine.",
            "Resume on the original workspace/machine, or recreate the capsule here.",
        ));
    }
    let encoded_hmac = integrity
        .get("hmac")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.strip_prefix("base64url:"))
        .ok_or_else(|| {
            handoff_hmac_error(
                HANDOFF_CAPSULE_TAMPERED_CODE,
                "Handoff capsule integrity record is malformed.",
                "Discard the capsule and recreate it from the source workspace.",
            )
        })?;
    let expected_tag = URL_SAFE_NO_PAD.decode(encoded_hmac).map_err(|_| {
        handoff_hmac_error(
            HANDOFF_CAPSULE_TAMPERED_CODE,
            "Handoff capsule HMAC is not valid base64url.",
            "Discard the capsule and recreate it from the source workspace.",
        )
    })?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key_bytes);
    hmac::verify(&key, signed_body_bytes.as_bytes(), &expected_tag).map_err(|_| {
        let code = if key_mode == HANDOFF_HMAC_KEY_MODE_MACHINE_BOUND {
            HANDOFF_CAPSULE_MACHINE_MISMATCH_CODE
        } else {
            HANDOFF_CAPSULE_TAMPERED_CODE
        };
        handoff_hmac_error(
            code,
            "Handoff capsule HMAC verification failed.",
            "Discard the capsule and recreate it from the source workspace.",
        )
    })?;
    tracing::info!(
        event = "handoff_hmac_verify_result",
        capsule_id = capsule
            .get("capsule_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown"),
        status = "ok",
        key_mode = key_mode,
        "handoff capsule HMAC verified"
    );
    Ok(())
}

fn verify_capsule_integrity_with_audit(
    capsule: &serde_json::Value,
    workspace: &Path,
    capsule_path: &Path,
    capsule_bytes: &str,
    capsule_id: &str,
    machine_salt_path_override: Option<&Path>,
) -> Result<(), DomainError> {
    match verify_capsule_integrity(capsule, workspace, machine_salt_path_override) {
        Ok(()) => Ok(()),
        Err(error) => {
            let audit_id_result = record_handoff_hmac_verify_failure_audit(
                workspace,
                capsule_path,
                capsule_bytes,
                capsule_id,
                &error,
            );
            match audit_id_result {
                Ok(audit_id) => {
                    tracing::error!(
                        event = "handoff_hmac_verify_failed",
                        capsule_id = %capsule_id,
                        audit_entry_id = %audit_id,
                        error_code = error.code(),
                        "handoff capsule HMAC verification failed"
                    );
                }
                Err(audit_error) => {
                    tracing::error!(
                        event = "handoff_hmac_verify_failed",
                        capsule_id = %capsule_id,
                        audit_error_code = audit_error.code(),
                        audit_error = %audit_error.message(),
                        error_code = error.code(),
                        "handoff capsule HMAC verification failed before audit recording completed"
                    );
                }
            }
            Err(error)
        }
    }
}

fn handoff_hmac_error(
    code: &'static str,
    message: impl Into<String>,
    repair: impl Into<String>,
) -> DomainError {
    DomainError::UnsatisfiedDegradedModeCode {
        code,
        message: message.into(),
        repair: Some(repair.into()),
    }
}

fn record_handoff_insecure_load_audit(
    workspace: &Path,
    capsule_path: &Path,
    capsule_bytes: &str,
    capsule_id: &str,
) -> Result<String, DomainError> {
    let database_path = resolve_handoff_database(workspace)?;
    let conn = open_handoff_audit_connection(&database_path, "insecure HMAC bypass")?;
    let audit_id = generate_audit_id();
    let details = serde_json::json!({
        "schema": "ee.audit.handoff_insecure_load.v1",
        "severity": "critical",
        "capsulePath": capsule_path.display().to_string(),
        "capsuleSha256": format!("sha256:{}", sha256_hex(capsule_bytes.as_bytes())),
        "capsuleId": capsule_id,
        "reason": "caller passed --insecure-skip-hmac",
        "secretMaterialLogged": false,
    });
    let input = CreateAuditInput {
        workspace_id: None,
        actor: Some("ee handoff resume".to_owned()),
        action: audit_actions::HANDOFF_INSECURE_LOAD.to_owned(),
        target_type: Some("handoff_capsule".to_owned()),
        target_id: Some(capsule_id.to_owned()),
        details: Some(details.to_string()),
    };
    conn.insert_audit(&audit_id, &input).map_err(|error| {
        handoff_audit_storage_error(
            "record insecure HMAC bypass audit",
            &database_path,
            error.to_string(),
        )
    })?;
    Ok(audit_id)
}

fn record_handoff_hmac_verify_failure_audit(
    workspace: &Path,
    capsule_path: &Path,
    capsule_bytes: &str,
    capsule_id: &str,
    error: &DomainError,
) -> Result<String, DomainError> {
    let database_path = resolve_handoff_database(workspace)?;
    let conn = open_handoff_audit_connection(&database_path, "HMAC verification failure")?;
    let audit_id = generate_audit_id();
    let details = serde_json::json!({
        "schema": "ee.audit.handoff_hmac_verify_failure.v1",
        "severity": "critical",
        "capsulePath": capsule_path.display().to_string(),
        "capsuleSha256": format!("sha256:{}", sha256_hex(capsule_bytes.as_bytes())),
        "capsuleId": capsule_id,
        "errorCode": error.code(),
        "errorMessage": error.message(),
        "secretMaterialLogged": false,
    });
    let input = CreateAuditInput {
        workspace_id: None,
        actor: Some("ee handoff verify".to_owned()),
        action: audit_actions::HANDOFF_HMAC_VERIFY_FAILURE.to_owned(),
        target_type: Some("handoff_capsule".to_owned()),
        target_id: Some(capsule_id.to_owned()),
        details: Some(details.to_string()),
    };
    conn.insert_audit(&audit_id, &input).map_err(|error| {
        handoff_audit_storage_error(
            "record HMAC verification failure audit",
            &database_path,
            error.to_string(),
        )
    })?;
    Ok(audit_id)
}

fn record_handoff_hmac_rotate_audit(
    workspace: &Path,
    capsule_path: &Path,
    capsule_id: &str,
    key_mode: &str,
    old_hmac_prefix: Option<&str>,
    new_hmac_prefix: &str,
    body_sha256: &str,
) -> Result<String, DomainError> {
    let database_path = resolve_handoff_database(workspace)?;
    let conn = open_handoff_audit_connection(&database_path, "HMAC key rotation")?;
    let audit_id = generate_audit_id();
    let details = serde_json::json!({
        "schema": "ee.audit.handoff_hmac_rotate.v1",
        "severity": "info",
        "capsulePath": capsule_path.display().to_string(),
        "capsuleId": capsule_id,
        "keyMode": key_mode,
        "oldHmacPrefix": old_hmac_prefix,
        "newHmacPrefix": new_hmac_prefix,
        "bodySha256": body_sha256,
        "secretMaterialLogged": false,
    });
    let input = CreateAuditInput {
        workspace_id: None,
        actor: Some("ee handoff rotate-key".to_owned()),
        action: audit_actions::HANDOFF_HMAC_ROTATE.to_owned(),
        target_type: Some("handoff_capsule".to_owned()),
        target_id: Some(capsule_id.to_owned()),
        details: Some(details.to_string()),
    };
    conn.insert_audit(&audit_id, &input).map_err(|error| {
        handoff_audit_storage_error(
            "record HMAC key rotation audit",
            &database_path,
            error.to_string(),
        )
    })?;
    Ok(audit_id)
}

fn open_handoff_audit_connection(
    database_path: &Path,
    operation: &str,
) -> Result<DbConnection, DomainError> {
    super::ensure_addressed_database_exists(database_path)?;
    DbConnection::open_file(database_path)
        .map_err(|error| handoff_audit_storage_error(operation, database_path, error.to_string()))
}

fn resolve_handoff_database(workspace: &Path) -> Result<PathBuf, DomainError> {
    super::config_surface::resolve_workspace_database_path(workspace, None).map_err(|error| {
        DomainError::Configuration {
            message: format!("Could not resolve the handoff database: {error}"),
            repair: Some(format!(
                "ee config explain storage.database_path --workspace {} --json",
                super::shell_quote_repair_arg(&workspace.to_string_lossy()),
            )),
        }
    })
}

fn handoff_audit_storage_error(
    operation: &str,
    database_path: &Path,
    source: String,
) -> DomainError {
    DomainError::Storage {
        message: format!(
            "Failed to {operation} in {}: {source}",
            database_path.display()
        ),
        repair: Some(
            "Run `ee init --workspace .` or verify the workspace audit database is writable before retrying handoff recovery.".to_owned(),
        ),
    }
}

fn focus_memory_ids(focus_state: &crate::models::FocusState) -> Vec<String> {
    focus_state
        .items
        .iter()
        .map(|item| item.memory_id.to_string())
        .collect()
}

fn render_focus_section(focus_state: &crate::models::FocusState) -> String {
    let mut lines = vec![format!(
        "Passive focus state: {} memories / capacity {} (hash {})",
        focus_state.item_count(),
        focus_state.capacity,
        focus_state_hash(focus_state)
    )];
    if let Some(focal) = focus_state.focal_memory_id {
        lines.push(format!("Focal memory: {focal}"));
    }
    for item in &focus_state.items {
        lines.push(format!(
            "- {}{}: {}",
            item.memory_id,
            if item.pinned { " [pinned]" } else { "" },
            item.reason
        ));
    }
    lines.join("\n")
}

fn task_frame_evidence_ids(frame: &TaskFrameRecord) -> Vec<String> {
    let mut ids = vec![frame.id.clone()];
    ids.extend(
        frame
            .evidence_links
            .iter()
            .map(|link| format!("{}:{}", link.kind, link.id)),
    );
    ids.sort();
    ids.dedup();
    ids
}

fn render_task_frame_section(frame: &TaskFrameRecord) -> String {
    let mut lines = vec![
        format!("Task frame: {}", frame.id),
        format!("Goal: {}", redact_handoff_text(&frame.root_goal)),
        format!("Status: {}", frame.status.as_str()),
        format!("Redaction: {}", frame.redaction_status),
        format!("Contract: {NON_EXECUTING_CONTRACT}"),
    ];
    if let Some(focus) = &frame.current_focus {
        lines.push(format!("Current focus: {}", redact_handoff_text(focus)));
    }
    if !frame.blockers.is_empty() {
        lines.push("Blockers:".to_owned());
        for blocker in &frame.blockers {
            lines.push(format!("- {}", redact_handoff_text(blocker)));
        }
    }
    if !frame.subgoals.is_empty() {
        lines.push("Subgoals:".to_owned());
        for subgoal in &frame.subgoals {
            let parent = subgoal
                .parent_id
                .as_deref()
                .map_or(String::new(), |parent| format!(" parent={parent}"));
            lines.push(format!(
                "- {} [{}{}] {}",
                subgoal.id,
                subgoal.status.as_str(),
                parent,
                subgoal.title
            ));
        }
    }
    lines.join("\n")
}

fn read_handoff_task_frame(
    workspace: &Path,
    task_frame_id: Option<&str>,
) -> Result<Option<TaskFrameRecord>, DomainError> {
    match show_task_frame(&TaskFrameShowOptions {
        workspace_path: workspace.to_path_buf(),
        frame_id: task_frame_id.map(ToOwned::to_owned),
        active: task_frame_id.is_none(),
    }) {
        Ok(report) => Ok(report.frame),
        Err(error) if task_frame_id.is_none() && error.code() == "not_found" => Ok(None),
        Err(error) => Err(error),
    }
}

fn task_frame_json(frame: &TaskFrameRecord) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(frame).ok()?;
    redact_handoff_value(&mut value);
    Some(value)
}

fn redact_handoff_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => {
            *text = redact_handoff_text(text);
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_handoff_value(item);
            }
        }
        serde_json::Value::Object(object) => {
            for value in object.values_mut() {
                redact_handoff_value(value);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

fn redact_handoff_text(text: &str) -> String {
    let secret_redacted = redact_secret_like_content(text).content;
    redact_handoff_path_segments(&secret_redacted)
}

fn redact_handoff_path_segments(input: &str) -> String {
    let placeholder = redaction_placeholder("path");
    crate::util::redact_path_like_segments_with_placeholder(
        input,
        crate::util::structured_prose_path_boundary,
        &placeholder,
    )
}

fn reject_existing_symlink_component(path: &Path, label: &str) -> Result<(), DomainError> {
    let mut ancestors: Vec<&Path> = path.ancestors().collect();
    ancestors.reverse();

    for candidate in ancestors {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                // A symlink component is rejected to stop an attacker from planting a
                // symlink that redirects the capsule (or 0o600 HMAC key) write to an
                // unexpected location. A ROOT-OWNED symlink (e.g. macOS `/tmp ->
                // /private/tmp`) cannot be repointed by an unprivileged attacker, so
                // following it is safe; only user-writable symlinks are a real threat.
                // This lets the documented `--out /tmp/...` workflow succeed on macOS
                // while still rejecting attacker-plantable symlinks (and the final
                // capsule/key target is still checked separately).
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    if metadata.uid() == 0 {
                        continue;
                    }
                }
                return Err(DomainError::Storage {
                    message: format!(
                        "{label} path contains a user-owned symlink component: {} (refusing to follow it)",
                        candidate.display()
                    ),
                    repair: Some(
                        "Use a path without a user-owned symlink (resolve it to the real location, e.g. /private/tmp instead of a symlink you created) for handoff capsules and key material."
                            .to_owned(),
                    ),
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(DomainError::Storage {
                    message: format!(
                        "Failed to inspect {label} path component {}: {error}",
                        candidate.display()
                    ),
                    repair: Some(format!("Check permissions for {}", candidate.display())),
                });
            }
        }
    }

    Ok(())
}

fn read_regular_file_no_symlinks(path: &Path, label: &str) -> Result<String, DomainError> {
    if !handoff_read_path_is_regular_file(path, label)? {
        return Err(DomainError::Storage {
            message: format!("Failed to read {label}: No such file or directory"),
            repair: Some(format!("Verify {} exists and is readable", path.display())),
        });
    }
    // Early-bail before the bounded read so a user-supplied path to a huge
    // file (passed via `ee handoff resume --capsule <path>`,
    // `ee handoff inspect`, or `ee handoff preview`) is rejected with a
    // friendly repair hint instead of an opaque InvalidData below. The
    // metadata stat is cheap and surfaces the size in the error message.
    let metadata = fs::metadata(path).map_err(|error| DomainError::Storage {
        message: format!("Failed to inspect {label} size: {error}"),
        repair: Some(format!("Verify {} exists and is readable", path.display())),
    })?;
    if metadata.len() > HANDOFF_FILE_MAX_BYTES {
        return Err(DomainError::Storage {
            message: format!(
                "Refusing to read {label}: file is {} bytes, exceeding the {HANDOFF_FILE_MAX_BYTES}-byte ceiling.",
                metadata.len()
            ),
            repair: Some(format!(
                "Confirm {} is a real handoff capsule (typically <100KB) and not a stray large file.",
                path.display()
            )),
        });
    }
    // Bounded read with `take(CAP + 1)`. The metadata pre-check above is
    // TOCTOU-racy: a peer process can grow the file between the stat and
    // the open so the underlying `read_to_string` would still allocate
    // past CAP. The bounded read closes the window — if the file has
    // grown to CAP + 1 bytes by the time we hit it, bail with a Storage
    // error instead of allocating without limit. Parallel defense to the
    // `take(CAP + 1)` shape used by `read_preflight_run_store_file_no_follow`
    // (`src/core/preflight.rs`) and `read_preflight_rules_file_no_follow`
    // (`src/core/preflight_guard.rs`).
    let file = fs::File::open(path).map_err(|error| DomainError::Storage {
        message: format!("Failed to read {label}: {error}"),
        repair: Some(format!("Verify {} exists and is readable", path.display())),
    })?;
    let limit = HANDOFF_FILE_MAX_BYTES.saturating_add(1);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to read {label}: {error}"),
            repair: Some(format!("Verify {} exists and is readable", path.display())),
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > HANDOFF_FILE_MAX_BYTES {
        return Err(DomainError::Storage {
            message: format!(
                "Refusing to read {label}: file grew past the {HANDOFF_FILE_MAX_BYTES}-byte cap after the metadata check (TOCTOU)."
            ),
            repair: Some(format!(
                "Confirm {} is a real handoff capsule (typically <100KB) and not a stray large file.",
                path.display()
            )),
        });
    }
    let content = String::from_utf8(bytes).map_err(|error| DomainError::Storage {
        message: format!("Failed to read {label}: {error}"),
        repair: Some(format!(
            "Confirm {} is a UTF-8 text capsule.",
            path.display()
        )),
    })?;
    reject_existing_symlink_component(path, label)?;
    Ok(content)
}

fn handoff_read_path_is_regular_file(path: &Path, label: &str) -> Result<bool, DomainError> {
    reject_existing_symlink_component(path, label)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to read {label} from non-regular path: {}",
                path.display()
            ),
            repair: Some(
                "Use a regular file path for handoff capsules and key material.".to_owned(),
            ),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(DomainError::Storage {
            message: format!("Failed to inspect {label} path {}: {error}", path.display()),
            repair: Some(format!("Check permissions for {}", path.display())),
        }),
    }
}

fn ensure_handoff_write_path_is_regular_or_missing(
    path: &Path,
    label: &str,
) -> Result<(), DomainError> {
    reject_existing_symlink_component(path, label)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to write {label} to non-regular path: {}",
                path.display()
            ),
            repair: Some(
                "Use a regular file path for handoff capsules and key material.".to_owned(),
            ),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DomainError::Storage {
            message: format!("Failed to inspect {label} path {}: {error}", path.display()),
            repair: Some(format!("Check permissions for {}", path.display())),
        }),
    }
}

fn ensure_handoff_write_path_is_regular_file(path: &Path, label: &str) -> Result<(), DomainError> {
    reject_existing_symlink_component(path, label)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to finish writing {label} to non-regular path: {}",
                path.display()
            ),
            repair: Some(
                "Use a regular file path for handoff capsules and key material.".to_owned(),
            ),
        }),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect {label} path {} after write: {error}",
                path.display()
            ),
            repair: Some(format!("Check permissions for {}", path.display())),
        }),
    }
}

fn write_regular_file_no_symlinks(
    path: &Path,
    content: &str,
    label: &str,
) -> Result<(), DomainError> {
    reject_existing_symlink_component(path, label)?;
    ensure_handoff_write_path_is_regular_or_missing(path, label)?;
    let temp_path = unique_handoff_temp_publish_path(path, label)?;
    reject_existing_symlink_component(&temp_path, label)?;
    ensure_handoff_temp_path_is_missing(&temp_path, label)?;
    write_handoff_temp_file(&temp_path, content, label)?;
    publish_handoff_temp_file(&temp_path, path, label)?;
    reject_existing_symlink_component(path, label)?;
    ensure_handoff_write_path_is_regular_file(path, label)
}

fn publish_handoff_temp_file(
    temp_path: &Path,
    path: &Path,
    label: &str,
) -> Result<(), DomainError> {
    reject_existing_symlink_component(path, label)?;
    ensure_handoff_write_path_is_regular_or_missing(path, label)?;
    reject_existing_symlink_component(temp_path, label)?;
    ensure_handoff_created_temp_path_is_regular_file(temp_path, label)?;
    fs::rename(temp_path, path).map_err(|error| DomainError::Storage {
        message: format!("Failed to publish {label}: {error}"),
        repair: Some(format!("Check write permissions for {}", path.display())),
    })?;
    reject_existing_symlink_component(path, label)?;
    ensure_handoff_write_path_is_regular_file(path, label)
}

#[cfg(test)]
fn handoff_temp_publish_path(path: &Path) -> PathBuf {
    let mut temp = path.as_os_str().to_os_string();
    temp.push(".tmp");
    PathBuf::from(temp)
}

fn unique_handoff_temp_publish_path(path: &Path, label: &str) -> Result<PathBuf, DomainError> {
    let file_name = path.file_name().ok_or_else(|| DomainError::Storage {
        message: format!(
            "Failed to build {label} temp path for {}: missing file name.",
            path.display()
        ),
        repair: Some(format!("Use a {label} path that names a file.")),
    })?;
    let counter = HANDOFF_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut temp_name = OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(OsString::from(format!(
        ".{}.{}.{}.tmp",
        std::process::id(),
        now,
        counter
    )));
    Ok(match path.parent() {
        Some(parent) => parent.join(&temp_name),
        None => PathBuf::from(temp_name),
    })
}

fn ensure_handoff_temp_path_is_missing(path: &Path, label: &str) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to write {label} temp file because it already exists: {}",
                path.display()
            ),
            repair: Some(format!(
                "Retry writing {label} so a fresh temp file name is chosen."
            )),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect {label} temp file {} before write: {error}",
                path.display()
            ),
            repair: Some(format!("Check permissions for {}", path.display())),
        }),
    }
}

fn ensure_handoff_created_temp_path_is_regular_file(
    path: &Path,
    label: &str,
) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to publish {label} from non-regular temp path: {}",
                path.display()
            ),
            repair: Some(format!(
                "Retry writing {label} so the temp file is recreated."
            )),
        }),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect {label} temp file {} before publish: {error}",
                path.display()
            ),
            repair: Some(format!("Check permissions for {}", path.display())),
        }),
    }
}

fn write_handoff_temp_file(path: &Path, content: &str, label: &str) -> Result<(), DomainError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to create {label} temp file: {error}"),
            repair: Some(format!("Check write permissions for {}", path.display())),
        })?;
    file.write_all(content.as_bytes())
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to write {label} temp file: {error}"),
            repair: Some(format!("Check write permissions for {}", path.display())),
        })?;
    file.sync_all().map_err(|error| DomainError::Storage {
        message: format!("Failed to sync {label} temp file: {error}"),
        repair: Some(format!("Check disk health for {}", path.display())),
    })
}

fn add_task_frame_to_resume(report: &mut ResumeReport, task_frame: serde_json::Value) {
    let frame_id = task_frame
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let status = task_frame
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let redaction_status = task_frame
        .get("redactionStatus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");

    if let Some(goal) = task_frame
        .get("rootGoal")
        .and_then(serde_json::Value::as_str)
    {
        report.current_objective = Some(goal.to_owned());
    }
    report.status_summary = Some(format!(
        "Passive task frame {frame_id} is {status}; redaction={redaction_status}; non_executing=true."
    ));
    report.next_actions.push(
        NextAction::new(1, "Review passive task-frame state.")
            .with_command(format!("ee task-frame show {frame_id} --json"))
            .with_reason(
                "Task frame was included as durable resume context, not as an execution plan.",
            ),
    );

    if let Some(blockers) = task_frame
        .get("blockers")
        .and_then(serde_json::Value::as_array)
    {
        for (index, blocker) in blockers.iter().enumerate() {
            if let Some(description) = blocker.as_str() {
                report.blockers.push(
                    Blocker::new(format!("task_frame_blocker_{}", index + 1), description)
                        .with_resolution(format!("Resolve or update {frame_id} before closing."))
                        .hard(),
                );
            }
        }
    }

    if let Some(subgoals) = task_frame
        .get("subgoals")
        .and_then(serde_json::Value::as_array)
    {
        for subgoal in subgoals {
            let subgoal_status = subgoal
                .get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let title = subgoal
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("untitled subgoal");
            if subgoal_status == "blocked" {
                let subgoal_id = subgoal
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown_subgoal");
                report.blockers.push(
                    Blocker::new(subgoal_id, format!("Blocked subgoal: {title}"))
                        .with_resolution(format!("Update {frame_id} subgoal status when resolved."))
                        .hard(),
                );
            }
        }
    }

    if let Some(links) = task_frame
        .get("evidenceLinks")
        .and_then(serde_json::Value::as_array)
    {
        for link in links {
            let kind = link
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let id = link
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if kind.is_empty() || id.is_empty() {
                continue;
            }
            if kind == "memory" {
                report.selected_memories.push(SelectedMemory {
                    id: id.to_owned(),
                    reason: format!("Linked by passive task frame {frame_id}."),
                    confidence: "verified".to_owned(),
                });
            } else {
                report.artifact_pointers.push(ArtifactPointer {
                    id: id.to_owned(),
                    path: None,
                    description: format!("{kind} linked by passive task frame {frame_id}."),
                });
            }
        }
    }

    report.task_frame = Some(task_frame);
}

fn add_swarm_brief_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let counts = summary.get("counts").unwrap_or(&serde_json::Value::Null);
    let ready = counts
        .get("readyWorkCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let blocked = counts
        .get("blockedWorkCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let conflicts = counts
        .get("activeConflictCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let degraded = counts
        .get("degradedCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let pressure = summary
        .get("resourcePressurePosture")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let memory_drift = summary
        .get("memoryDrift")
        .unwrap_or(&serde_json::Value::Null);
    let memory_drift_status = memory_drift
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let memory_drift_affected = memory_drift
        .get("affectedCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let memory_drift_changed = memory_drift
        .get("changedCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let memory_drift_missing = memory_drift
        .get("missingSourceCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let memory_drift_unverifiable = memory_drift
        .get("unverifiableCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let symbol_risk = summary
        .get("symbolRiskSummary")
        .unwrap_or(&serde_json::Value::Null);
    let symbol_risk_status = symbol_risk
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let symbol_risk_dirty_paths = symbol_risk
        .get("dirtyPathCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let symbol_risk_high_risk = symbol_risk
        .get("highRiskSymbolCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let symbol_risk_linked_evidence = symbol_risk
        .get("linkedEvidenceCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let symbol_risk_agent_activity = symbol_risk
        .get("recentAgentActivityCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let evidence_id = swarm_brief_summary_evidence_id(summary);
    let mut posture = format!(
        "Embedded swarm brief summary: ready={ready}, blocked={blocked}, active_conflicts={conflicts}, resource_pressure={pressure}, degraded_sources={degraded}; diagnostic_not_live=true."
    );
    if memory_drift_status != "unknown" && memory_drift_affected > 0 {
        posture.push('\n');
        posture.push_str(&format!(
            "Embedded memory drift posture: status={memory_drift_status}, affected={memory_drift_affected}, changed={memory_drift_changed}, missing_source={memory_drift_missing}, unverifiable={memory_drift_unverifiable}; source=swarm_brief_summary; raw_sources_included=false."
        ));
    }
    if symbol_risk_status != "unknown"
        && symbol_risk_status != "not_collected"
        && (symbol_risk_dirty_paths > 0
            || symbol_risk_high_risk > 0
            || symbol_risk_linked_evidence > 0)
    {
        posture.push('\n');
        posture.push_str(&format!(
            "Embedded symbol-risk posture: status={symbol_risk_status}, dirty_paths={symbol_risk_dirty_paths}, high_risk_symbols={symbol_risk_high_risk}, linked_evidence={symbol_risk_linked_evidence}, recent_agent_activity={symbol_risk_agent_activity}; source=swarm_brief_summary; raw_symbol_names_included=false."
        ));
    }
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    report.artifact_pointers.push(ArtifactPointer {
        id: evidence_id.clone(),
        path: None,
        description: "Redacted read-only swarm brief summary embedded in the handoff capsule."
            .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(2, "Refresh live coordination posture before claiming work.")
            .with_reason("Embedded swarm brief summaries are diagnostic handoff context only.")
            .with_command("ee swarm brief --json"),
    );
    if memory_drift_status != "unknown" && memory_drift_affected > 0 {
        report.next_actions.push(
            NextAction::new(
                2,
                "Revalidate memory drift before trusting stale source-grounded memories.",
            )
            .with_reason(
                "Embedded drift posture is redacted handoff context, not a live source check.",
            )
            .with_command("ee memory drift --mode recent-pack-items --json"),
        );
    }
    if symbol_risk_status != "unknown"
        && symbol_risk_status != "not_collected"
        && symbol_risk_high_risk > 0
    {
        report.next_actions.push(
            NextAction::new(2, "Review high-risk symbols before resuming code edits.")
                .with_reason(
                    "Embedded symbol-risk posture is redacted handoff context, not a live source check.",
                )
                .with_command("ee swarm brief --json"),
        );
    }

    if let Some(codes) = summary
        .get("degradedCodes")
        .and_then(serde_json::Value::as_array)
    {
        for code in codes.iter().filter_map(serde_json::Value::as_str).take(8) {
            report.degradations.push(
                DegradationInfo::new(
                    format!("swarm_brief_{code}"),
                    "Embedded swarm brief summary reported a degraded coordination source.",
                )
                .with_next_action("ee swarm brief --json"),
            );
        }
    }
}

fn add_swarm_incident_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let counts = summary.get("counts").unwrap_or(&serde_json::Value::Null);
    let incidents = counts
        .get("summarizedIncidentCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let omitted = counts
        .get("omittedIncidentCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let malformed = counts
        .get("malformedIncidentCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let status = summary
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let hash = summary
        .get("summaryHash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let redaction_status = summary
        .get("redactionStatus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let posture = format!(
        "Embedded swarm incident summary: status={status}, incidents={incidents}, omitted={omitted}, malformed={malformed}, summary_hash={hash}, redaction_status={redaction_status}; raw_logs_included=false; raw_commands_included=false; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    let evidence_id = swarm_incident_summary_evidence_id(summary);
    report.artifact_pointers.push(ArtifactPointer {
        id: evidence_id,
        path: None,
        description:
            "Redacted swarm incident replay summary embedded in the handoff capsule; fixture paths and support-bundle artifacts are referenced by hashed provenance."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            2,
            "Replay the relevant committed incident fixture before acting on incident context.",
        )
        .with_reason("Embedded incident summaries are compact evidence, not live repair execution.")
        .with_command("ee diag incident --help"),
    );

    if let Some(codes) = summary
        .get("degradedCodes")
        .and_then(serde_json::Value::as_array)
    {
        for code in codes.iter().filter_map(serde_json::Value::as_str).take(8) {
            report.degradations.push(
                DegradationInfo::new(
                    format!("swarm_incident_{code}"),
                    "Embedded swarm incident summary reported a degraded incident condition.",
                )
                .with_next_action("ee diag incident --help"),
            );
        }
    }
}

fn add_swarm_replay_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let counts = summary.get("counts").unwrap_or(&serde_json::Value::Null);
    let replays = counts
        .get("summarizedReplayCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let omitted = counts
        .get("omittedReplayCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let malformed = counts
        .get("malformedReplayCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let status = summary
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let hash = summary
        .get("summaryHash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let latest = summary
        .get("latestReplay")
        .unwrap_or(&serde_json::Value::Null);
    let latest_run = latest
        .get("runId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("none");
    let latest_status = latest
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("none");
    let proof_level = latest
        .pointer("/proofCapsule/proofLevel")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("none");
    let rch_status = latest
        .pointer("/proofCapsule/rchStatus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("none");
    let posture = format!(
        "Embedded swarm replay summary: status={status}, replays={replays}, omitted={omitted}, malformed={malformed}, latest_run={latest_run}, latest_status={latest_status}, proof_level={proof_level}, rch_status={rch_status}, summary_hash={hash}; raw_logs_included=false; raw_command_args_included=false; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    let evidence_id = swarm_replay_summary_evidence_id(summary);
    report.artifact_pointers.push(ArtifactPointer {
        id: evidence_id,
        path: None,
        description:
            "Redacted swarm replay summary embedded in the handoff capsule; raw replay artifacts stay local and are referenced by hashes."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            2,
            "Refresh or inspect replay evidence before acting on scale-lab status.",
        )
        .with_reason(
            "Embedded replay summaries are compact support-bundle context, not fresh proof.",
        )
        .with_command("ee support bundle --workspace . --out <dir> --json"),
    );

    if let Some(codes) = summary
        .get("degradedCodes")
        .and_then(serde_json::Value::as_array)
    {
        for code in codes.iter().filter_map(serde_json::Value::as_str).take(8) {
            report.degradations.push(
                DegradationInfo::new(
                    format!("swarm_replay_{code}"),
                    "Embedded swarm replay summary reported degraded replay evidence.",
                )
                .with_next_action("ee support bundle --workspace . --out <dir> --json"),
            );
        }
    }
}

fn add_pack_replay_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let status = summary
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let pack_count = summary
        .pointer("/database/summarizedPackCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let ledger_available = summary
        .pointer("/database/ledgerAvailableCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let ledger_missing = summary
        .pointer("/database/ledgerMissingCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let summary_hash = summary
        .get("summaryHash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let attestation_hashes = summary
        .get("packs")
        .and_then(serde_json::Value::as_array)
        .map(|packs| {
            packs
                .iter()
                .filter_map(|pack| pack.pointer("/attestationBundle/bundleHash"))
                .filter_map(serde_json::Value::as_str)
                .take(4)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let attestation_preview = if attestation_hashes.is_empty() {
        "none".to_owned()
    } else {
        attestation_hashes.join(",")
    };
    let posture = format!(
        "Embedded pack replay summary: status={status}, packs={pack_count}, ledger_available={ledger_available}, ledger_missing={ledger_missing}, summary_hash={summary_hash}, attestation_bundle_hashes={attestation_preview}; raw_query_text_included=false; raw_memory_content_included=false; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    report.artifact_pointers.push(ArtifactPointer {
        id: pack_replay_summary_evidence_id(summary),
        path: None,
        description:
            "Redaction-safe pack replay summary embedded in the handoff capsule; pack evidence is represented by AttestationBundle manifest projections."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            2,
            "Replay the referenced pack before relying on historical pack selection evidence.",
        )
        .with_reason("Embedded pack replay summaries are diagnostic context, not fresh proof.")
        .with_command("ee pack replay <pack-id> --workspace . --json"),
    );
}

fn add_environment_attestation_summary_to_resume(
    report: &mut ResumeReport,
    summary: &serde_json::Value,
) {
    let proof = summary
        .get("proofAdmission")
        .unwrap_or(&serde_json::Value::Null);
    let verdict = summary
        .get("verdict")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let safe_to_claim = summary
        .pointer("/summary/safeToClaim")
        .and_then(serde_json::Value::as_bool)
        .map_or("unknown".to_owned(), |value| value.to_string());
    let remote_admitted = proof
        .get("remoteVerificationAdmitted")
        .and_then(serde_json::Value::as_bool)
        .map_or("unknown".to_owned(), |value| value.to_string());
    let source_test = proof
        .get("sourceTestVerdict")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let environment = proof
        .get("environmentVerdict")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let local_fallback = proof
        .get("localCargoFallbackObserved")
        .and_then(serde_json::Value::as_bool)
        .map_or("unknown".to_owned(), |value| value.to_string());
    let source_total = summary
        .pointer("/sourceAuthorityCounts/total")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let first_failure = summary
        .pointer("/firstFailure/code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("none");
    let hash = summary
        .get("summaryHash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let posture = format!(
        "Embedded environment attestation summary: verdict={verdict}, safe_to_claim={safe_to_claim}, environment_verdict={environment}, source_test_verdict={source_test}, remote_verification_admitted={remote_admitted}, local_cargo_fallback_observed={local_fallback}, source_authority_sources={source_total}, first_failure={first_failure}, summary_hash={hash}; raw_mail_bodies_included=false; raw_paths_included=false; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    let evidence_id = environment_attestation_summary_evidence_id(summary);
    report.artifact_pointers.push(ArtifactPointer {
        id: evidence_id,
        path: None,
        description:
            "Redaction-safe environment attestation summary embedded in the handoff capsule; raw coordination and proof artifacts are referenced only by hashes."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            1,
            "Refresh live environment attestation before claiming, closing, or relying on proof posture.",
        )
        .with_reason(
            "Embedded attestation summaries are support-bundle context, not current source authority.",
        )
        .with_command("ee diag environment-attestation --workspace . --include-rch --json"),
    );

    if let Some(codes) = summary
        .get("degradedCodes")
        .and_then(serde_json::Value::as_array)
    {
        for code in codes.iter().filter_map(serde_json::Value::as_str).take(8) {
            report.degradations.push(
                DegradationInfo::new(
                    format!("environment_attestation_{code}"),
                    "Embedded environment attestation summary reported degraded source authority.",
                )
                .with_next_action(
                    "ee diag environment-attestation --workspace . --include-rch --json",
                ),
            );
        }
    }
}

fn add_proof_broker_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let status = summary
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let record_count = summary
        .pointer("/ledger/recordCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let stale_count = summary
        .pointer("/ledger/staleRecordCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let redaction_problem_count = summary
        .pointer("/ledger/redactionProblemCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let admission_counts = summary
        .get("admissionCounts")
        .map(crate::core::serialize_or_error)
        .unwrap_or_else(|| "{}".to_owned());
    let summary_hash = summary
        .get("summaryHash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let topology_posture = summary
        .get("rchTopologyRecurrence")
        .and_then(proof_broker_topology_resume_posture)
        .map(|posture| format!(" {posture}"))
        .unwrap_or_default();
    let posture = format!(
        "Embedded proof broker summary: status={status}, records={record_count}, stale_records={stale_count}, redaction_problems={redaction_problem_count}, admission_counts={admission_counts}, summary_hash={summary_hash}; raw_commands_included=false; raw_logs_included=false; raw_mail_bodies_included=false; raw_memory_bodies_included=false; private_paths_included=false; diagnostic_not_live=true.{topology_posture}"
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    report.artifact_pointers.push(ArtifactPointer {
        id: proof_broker_summary_evidence_id(summary),
        path: None,
        description:
            "Redaction-safe proof broker summary embedded in the handoff capsule; proof rows are summarized as ids, hashes, owner refs, verdict counts, and degraded codes only."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            1,
            "Refresh proof broker admission against the current ledger before reusing, waiting on, or dispatching a proof.",
        )
        .with_reason(
            "Embedded proof broker summaries are support-bundle context, not live admission.",
        )
        .with_command(
            "ee proof admit --json --ledger-json .ee/derived/rch/proof_broker_ledger.json -- cargo test <filter>",
        ),
    );
    report.next_actions.push(
        NextAction::new(
            1,
            "Inspect proof broker owner status before waiting on an in-flight proof.",
        )
        .with_reason(
            "Owner metadata in a capsule may be stale and must not be treated as a live lease.",
        )
        .with_command(
            "ee proof status --json --ledger-json .ee/derived/rch/proof_broker_ledger.json --fingerprint <id>",
        ),
    );
    if summary
        .get("rchTopologyRecurrence")
        .is_some_and(proof_broker_topology_summary_needs_runbook)
    {
        report.next_actions.push(
            NextAction::new(
                0,
                "Run the read-only RCH topology audit before retrying verifier proof.",
            )
            .with_reason("The embedded proof-broker summary reports RCH topology recurrence.")
            .with_command(
                "ee verify rch topology-audit --from-json <proof.json> --manifest Cargo.toml --json",
            ),
        );
        report.next_actions.push(
            NextAction::new(
                0,
                "Probe worker root topology without running Cargo or mutating workers.",
            )
            .with_reason(
                "The support-bundle canary posture is diagnostic context, not fresh proof.",
            )
            .with_command("scripts/rch_lane_doctor.sh --worker-canary"),
        );
        report.degradations.push(
            DegradationInfo::new(
                "rch_topology_recurrence",
                "Embedded proof broker summary reported RCH topology recurrence before source verification.",
            )
            .with_next_action(
                "ee verify rch topology-audit --from-json <proof.json> --manifest Cargo.toml --json",
            ),
        );
    }

    if let Some(codes) = summary
        .get("degradedCodes")
        .and_then(serde_json::Value::as_array)
    {
        for code in codes.iter().filter_map(serde_json::Value::as_str).take(8) {
            let code = if code.starts_with("proof_broker_") {
                code.to_owned()
            } else {
                format!("proof_broker_{code}")
            };
            report.degradations.push(
                DegradationInfo::new(
                    code,
                    "Embedded proof broker summary reported degraded proof reuse evidence.",
                )
                .with_next_action(
                    "ee proof admit --json --ledger-json .ee/derived/rch/proof_broker_ledger.json -- cargo test <filter>",
                ),
            );
        }
    }
}

fn proof_broker_topology_resume_posture(topology: &serde_json::Value) -> Option<String> {
    let status = topology.get("status").and_then(serde_json::Value::as_str)?;
    let classification = topology
        .get("classification")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let path_closure_hash = topology
        .pointer("/pathClosure/hash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let retry_after = topology
        .get("newestRetryAfter")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            topology
                .get("oldestRetryAfter")
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or("none");
    let canary_status = topology
        .pointer("/canaryPosture/status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let owner_route = topology
        .pointer("/ownerRouting/primaryOwner")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let known_blockers = topology
        .get("knownBlockers")
        .and_then(serde_json::Value::as_array)
        .map(|blockers| {
            blockers
                .iter()
                .filter_map(|blocker| {
                    blocker
                        .get("knownBlockerFingerprint")
                        .and_then(serde_json::Value::as_str)
                })
                .take(4)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let known_blockers = if known_blockers.is_empty() {
        "none".to_owned()
    } else {
        known_blockers.join(",")
    };

    Some(format!(
        "rch_topology_recurrence_status={status}; rch_topology_classification={classification}; known_blocker_fingerprints={known_blockers}; path_closure_hash={path_closure_hash}; retry_after={retry_after}; canary_posture={canary_status}; owner_route={owner_route}; no_local_cargo=true; no_worker_global_edits=true; no_destructive_cleanup=true; no_worktrees_stashes_resets_checkouts=true."
    ))
}

fn proof_broker_topology_summary_needs_runbook(topology: &serde_json::Value) -> bool {
    topology
        .get("status")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| status.contains("topology"))
        || topology
            .get("classification")
            .and_then(serde_json::Value::as_str)
            == Some("environment_blocked_before_source")
}

fn add_regression_causality_summary_to_resume(
    report: &mut ResumeReport,
    summary: &serde_json::Value,
) {
    let status = summary
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let redaction_status = summary
        .get("redactionStatus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let input_count = summary
        .get("inputSectionCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let row_count = summary
        .get("normalizedRowCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let suppressed = summary
        .get("suppressedFieldCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let top_codes = summary
        .get("topHypotheses")
        .and_then(serde_json::Value::as_array)
        .map(|hypotheses| {
            hypotheses
                .iter()
                .filter_map(|hypothesis| hypothesis.get("code").and_then(serde_json::Value::as_str))
                .take(5)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let top_codes = if top_codes.is_empty() {
        "none".to_owned()
    } else {
        top_codes.join(",")
    };
    let evidence_id = regression_causality_summary_evidence_id(summary);
    let posture = format!(
        "Embedded regression causality summary: status={status}, input_sections={input_count}, normalized_rows={row_count}, suppressed_fields={suppressed}, top_hypothesis_codes={top_codes}, redaction_status={redaction_status}; input_artifacts_copied=false; raw_logs_present=false; raw_mail_bodies_present=false; raw_memory_bodies_present=false; private_paths_present=false; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    report.artifact_pointers.push(ArtifactPointer {
        id: evidence_id,
        path: None,
        description:
            "Redaction-safe regression causality summary embedded in the handoff capsule; normalized rows and ranked hypotheses are hash/provenance based and non-authoritative."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            2,
            "Refresh regression causality evidence before acting on embedded hypotheses.",
        )
        .with_reason(
            "Embedded causality summaries are compact handoff context, not live diagnosis.",
        )
        .with_command("ee support bundle --workspace . --out <dir> --json"),
    );
    report.next_actions.push(
        NextAction::new(
            2,
            "Inspect the current artifact set with the regression explanation surface.",
        )
        .with_reason("Support-bundle causality hypotheses are non-authoritative.")
        .with_command("ee regress explain --help"),
    );
}

fn add_contention_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let overall = summary
        .get("overallPosture")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let finding_count = summary
        .get("topContention")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    let posture = format!(
        "Embedded contention summary: overall_posture={overall}, findings={finding_count}; counts_and_postures_only=true; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    report.artifact_pointers.push(ArtifactPointer {
        id: contention_summary_evidence_id(summary),
        path: None,
        description:
            "Redaction-safe contention summary embedded in the handoff capsule; postures, counters, and reason codes only — no finding detail text."
                .to_owned(),
    });
    if overall != "ok" {
        report.next_actions.push(
            NextAction::new(
                2,
                "Re-measure live contention before acting on the embedded posture.",
            )
            .with_reason("Embedded contention summaries are point-in-time diagnostic context.")
            .with_command("ee diag contention --robot-triage --json"),
        );
    }
}

fn add_shadow_policy_summary_to_resume(report: &mut ResumeReport, summary: &serde_json::Value) {
    let status = summary
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let artifact_count = summary
        .get("artifactCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let valid_count = summary
        .get("validArtifactCount")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let latest = summary
        .get("latestVerdict")
        .unwrap_or(&serde_json::Value::Null);
    let policy_domain = latest
        .get("policyDomain")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let incumbent = latest
        .get("incumbentPolicyId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let candidate = latest
        .get("candidatePolicyId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let score_verdict = latest
        .get("scoreVerdict")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let promotion_verdict = latest
        .get("verdict")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let metrics = latest.get("metrics").unwrap_or(&serde_json::Value::Null);
    let usable_evidence = metrics
        .get("usableEvidence")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let utility_delta = metrics
        .get("utilityDelta")
        .and_then(serde_json::Value::as_f64)
        .map(|value| format!("{value:.4}"))
        .unwrap_or_else(|| "unknown".to_owned());
    let p99_latency = metrics
        .get("p99LatencyMs")
        .and_then(serde_json::Value::as_u64)
        .map_or_else(|| "unknown".to_owned(), |value| value.to_string());
    let hash = summary
        .get("summaryHash")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let posture = format!(
        "Embedded shadow policy summary: status={status}, artifacts={artifact_count}, valid_artifacts={valid_count}, policy_domain={policy_domain}, incumbent={incumbent}, candidate={candidate}, score_verdict={score_verdict}, promotion_verdict={promotion_verdict}, usable_evidence={usable_evidence}, utility_delta={utility_delta}, p99_latency_ms={p99_latency}, summary_hash={hash}; raw_memory_bodies_included=false; raw_mail_bodies_included=false; raw_policy_payloads_included=false; raw_artifact_paths_included=false; secrets_included=false; diagnostic_not_live=true."
    );
    report.status_summary = Some(match report.status_summary.take() {
        Some(existing) => format!("{existing}\n{posture}"),
        None => posture,
    });
    report.artifact_pointers.push(ArtifactPointer {
        id: shadow_policy_summary_evidence_id(summary),
        path: None,
        description:
            "Redaction-safe shadow policy summary embedded in the handoff capsule; raw policy evidence artifacts stay local and provenance references are hashes."
                .to_owned(),
    });
    report.next_actions.push(
        NextAction::new(
            2,
            "Refresh shadow policy support-bundle evidence before acting on an embedded verdict.",
        )
        .with_reason("Embedded shadow policy summaries are advisory diagnostic context.")
        .with_command("ee support bundle --workspace . --out <dir> --json"),
    );
    report.next_actions.push(
        NextAction::new(
            2,
            "Rerun the focused shadow policy contract proof before promoting or rejecting a policy.",
        )
        .with_reason("Shadow policy verdicts are advisory and never mutate active policy.")
        .with_command("scripts/rch_verify.sh -- cargo test --test contracts shadow_run -- --nocapture"),
    );

    if let Some(codes) = summary
        .get("degradedCodes")
        .and_then(serde_json::Value::as_array)
    {
        for code in codes.iter().filter_map(serde_json::Value::as_str).take(8) {
            let code = if code.starts_with("shadow_policy_") {
                code.to_owned()
            } else {
                format!("shadow_policy_{code}")
            };
            report.degradations.push(
                DegradationInfo::new(
                    code,
                    "Embedded shadow policy summary reported degraded policy evidence.",
                )
                .with_next_action("ee support bundle --workspace . --out <dir> --json"),
            );
        }
    }
}

/// Preview a handoff capsule without writing it.
pub fn preview_handoff(options: &PreviewOptions) -> Result<PreviewReport, DomainError> {
    let mut report = PreviewReport::new(options.workspace.clone(), options.profile);

    let workspace_section = CapsuleSection::new("workspace", "Workspace Identity")
        .with_content(format!("Workspace: {}", options.workspace.display()))
        .with_confidence(EvidenceConfidence::Verified);

    report.planned_sections.push(PlannedSection {
        id: workspace_section.id.clone(),
        title: workspace_section.title.clone(),
        confidence: workspace_section.confidence.as_str().to_owned(),
        evidence_count: 0,
        token_estimate: workspace_section.token_estimate,
    });

    let objective_section = CapsuleSection::new("objective", "Current Objective")
        .with_content("Continue work on current task.")
        .with_confidence(EvidenceConfidence::Inferred);

    report.planned_sections.push(PlannedSection {
        id: objective_section.id.clone(),
        title: objective_section.title.clone(),
        confidence: objective_section.confidence.as_str().to_owned(),
        evidence_count: 0,
        token_estimate: objective_section.token_estimate,
    });

    let actions_section = CapsuleSection::new("next_actions", "Next Actions")
        .with_content("Review current state and continue.")
        .with_confidence(EvidenceConfidence::Inferred);

    report.planned_sections.push(PlannedSection {
        id: actions_section.id.clone(),
        title: actions_section.title.clone(),
        confidence: actions_section.confidence.as_str().to_owned(),
        evidence_count: 0,
        token_estimate: actions_section.token_estimate,
    });

    let (swarm_brief_summary, environment_attestation_summary, reservations) =
        collect_handoff_coordination_summaries(
            &options.workspace,
            options.command_timeout_ms,
            &options.agent_mail,
            &SystemSwarmBriefCommandRunner,
        );
    if reservations.confidence == EvidenceConfidence::Unknown {
        report.degradations.push(
            DegradationInfo::new("agent_mail_unavailable", "Agent Mail reservation evidence is unavailable or unverified; zero observed rows does not establish that no reservations exist.")
                .with_next_action("Generate a fresh snapshot with scripts/agent_mail_snapshot.sh and pass --agent-mail-snapshot; use --agent-mail-project-key only for an explicitly bound shared project."),
        );
    }
    report
        .evidence_ids
        .extend(reservations.evidence_ids.clone());
    report.planned_sections.push(PlannedSection {
        id: reservations.id,
        title: reservations.title,
        confidence: reservations.confidence.as_str().to_owned(),
        evidence_count: reservations.evidence_ids.len(),
        token_estimate: reservations.token_estimate,
    });
    let swarm_brief_evidence = vec![swarm_brief_summary_evidence_id(&swarm_brief_summary)];
    let swarm_brief_section = CapsuleSection::new("swarm_brief_summary", "Swarm Brief Summary")
        .with_content(render_swarm_brief_summary_for_handoff(&swarm_brief_summary))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(swarm_brief_evidence.clone());
    report.evidence_ids.extend(swarm_brief_evidence);
    report.swarm_brief_summary = Some(swarm_brief_summary.clone());
    report.planned_sections.push(PlannedSection {
        id: swarm_brief_section.id.clone(),
        title: swarm_brief_section.title.clone(),
        confidence: swarm_brief_section.confidence.as_str().to_owned(),
        evidence_count: swarm_brief_section.evidence_ids.len(),
        token_estimate: swarm_brief_section.token_estimate,
    });

    let swarm_incident_summary = collect_swarm_incident_summary(&options.workspace);
    let swarm_incident_evidence = vec![swarm_incident_summary_evidence_id(&swarm_incident_summary)];
    let swarm_incident_section =
        CapsuleSection::new("swarm_incident_summary", "Swarm Incident Summary")
            .with_content(render_swarm_incident_summary_for_handoff(
                &swarm_incident_summary,
            ))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(swarm_incident_evidence.clone());
    report.evidence_ids.extend(swarm_incident_evidence);
    report.swarm_incident_summary = Some(swarm_incident_summary);
    report.planned_sections.push(PlannedSection {
        id: swarm_incident_section.id.clone(),
        title: swarm_incident_section.title.clone(),
        confidence: swarm_incident_section.confidence.as_str().to_owned(),
        evidence_count: swarm_incident_section.evidence_ids.len(),
        token_estimate: swarm_incident_section.token_estimate,
    });

    let swarm_replay_summary = collect_swarm_replay_summary(&options.workspace);
    let swarm_replay_evidence = vec![swarm_replay_summary_evidence_id(&swarm_replay_summary)];
    let swarm_replay_section = CapsuleSection::new("swarm_replay_summary", "Swarm Replay Summary")
        .with_content(render_swarm_replay_summary_for_handoff(
            &swarm_replay_summary,
        ))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(swarm_replay_evidence.clone());
    report.evidence_ids.extend(swarm_replay_evidence);
    report.swarm_replay_summary = Some(swarm_replay_summary);
    report.planned_sections.push(PlannedSection {
        id: swarm_replay_section.id.clone(),
        title: swarm_replay_section.title.clone(),
        confidence: swarm_replay_section.confidence.as_str().to_owned(),
        evidence_count: swarm_replay_section.evidence_ids.len(),
        token_estimate: swarm_replay_section.token_estimate,
    });

    let pack_replay_summary = collect_pack_replay_summary(&options.workspace);
    let pack_replay_evidence = vec![pack_replay_summary_evidence_id(&pack_replay_summary)];
    let pack_replay_section = CapsuleSection::new("pack_replay_summary", "Pack Replay Summary")
        .with_content(render_pack_replay_summary_for_handoff(&pack_replay_summary))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(pack_replay_evidence.clone());
    report.evidence_ids.extend(pack_replay_evidence);
    report.planned_sections.push(PlannedSection {
        id: pack_replay_section.id.clone(),
        title: pack_replay_section.title.clone(),
        confidence: pack_replay_section.confidence.as_str().to_owned(),
        evidence_count: pack_replay_section.evidence_ids.len(),
        token_estimate: pack_replay_section.token_estimate,
    });
    report.pack_replay_summary = Some(pack_replay_summary);

    let environment_attestation_evidence = vec![environment_attestation_summary_evidence_id(
        &environment_attestation_summary,
    )];
    let environment_attestation_section = CapsuleSection::new(
        "environment_attestation_summary",
        "Environment Attestation Summary",
    )
    .with_content(render_environment_attestation_summary_for_handoff(
        &environment_attestation_summary,
    ))
    .with_confidence(EvidenceConfidence::Verified)
    .with_evidence(environment_attestation_evidence.clone());
    report.evidence_ids.extend(environment_attestation_evidence);
    report.environment_attestation_summary = Some(environment_attestation_summary.clone());
    report.planned_sections.push(PlannedSection {
        id: environment_attestation_section.id.clone(),
        title: environment_attestation_section.title.clone(),
        confidence: environment_attestation_section
            .confidence
            .as_str()
            .to_owned(),
        evidence_count: environment_attestation_section.evidence_ids.len(),
        token_estimate: environment_attestation_section.token_estimate,
    });

    let proof_broker_summary = collect_proof_broker_summary(&options.workspace);
    let proof_broker_evidence = vec![proof_broker_summary_evidence_id(&proof_broker_summary)];
    let proof_broker_section = CapsuleSection::new("proof_broker_summary", "Proof Broker Summary")
        .with_content(render_proof_broker_summary_for_handoff(
            &proof_broker_summary,
        ))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(proof_broker_evidence.clone());
    report.evidence_ids.extend(proof_broker_evidence);
    report.proof_broker_summary = Some(proof_broker_summary);
    report.planned_sections.push(PlannedSection {
        id: proof_broker_section.id.clone(),
        title: proof_broker_section.title.clone(),
        confidence: proof_broker_section.confidence.as_str().to_owned(),
        evidence_count: proof_broker_section.evidence_ids.len(),
        token_estimate: proof_broker_section.token_estimate,
    });

    let regression_causality_summary = collect_regression_causality_summary(
        &options.workspace,
        &swarm_brief_summary,
        &environment_attestation_summary,
    );
    let regression_causality_evidence = vec![regression_causality_summary_evidence_id(
        &regression_causality_summary,
    )];
    let regression_causality_section = CapsuleSection::new(
        "regression_causality_summary",
        "Regression Causality Summary",
    )
    .with_content(render_regression_causality_summary_for_handoff(
        &regression_causality_summary,
    ))
    .with_confidence(EvidenceConfidence::Verified)
    .with_evidence(regression_causality_evidence.clone());
    report.evidence_ids.extend(regression_causality_evidence);
    report.regression_causality_summary = Some(regression_causality_summary);
    report.planned_sections.push(PlannedSection {
        id: regression_causality_section.id.clone(),
        title: regression_causality_section.title.clone(),
        confidence: regression_causality_section.confidence.as_str().to_owned(),
        evidence_count: regression_causality_section.evidence_ids.len(),
        token_estimate: regression_causality_section.token_estimate,
    });

    let shadow_policy_summary = collect_shadow_policy_summary(&options.workspace);
    let shadow_policy_evidence = vec![shadow_policy_summary_evidence_id(&shadow_policy_summary)];
    let shadow_policy_section =
        CapsuleSection::new("shadow_policy_summary", "Shadow Policy Summary")
            .with_content(render_shadow_policy_summary_for_handoff(
                &shadow_policy_summary,
            ))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(shadow_policy_evidence.clone());
    report.evidence_ids.extend(shadow_policy_evidence);
    report.shadow_policy_summary = Some(shadow_policy_summary);
    report.planned_sections.push(PlannedSection {
        id: shadow_policy_section.id.clone(),
        title: shadow_policy_section.title.clone(),
        confidence: shadow_policy_section.confidence.as_str().to_owned(),
        evidence_count: shadow_policy_section.evidence_ids.len(),
        token_estimate: shadow_policy_section.token_estimate,
    });

    let contention_summary = collect_contention_summary();
    let contention_evidence = vec![contention_summary_evidence_id(&contention_summary)];
    let contention_section = CapsuleSection::new("contention_summary", "Contention Summary")
        .with_content(render_contention_summary_for_handoff(&contention_summary))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(contention_evidence.clone());
    report.evidence_ids.extend(contention_evidence);
    report.contention_summary = Some(contention_summary);
    report.planned_sections.push(PlannedSection {
        id: contention_section.id.clone(),
        title: contention_section.title.clone(),
        confidence: contention_section.confidence.as_str().to_owned(),
        evidence_count: contention_section.evidence_ids.len(),
        token_estimate: contention_section.token_estimate,
    });

    let singleflight_posture = singleflight_posture_report();
    let singleflight_section = CapsuleSection::new("singleflight_posture", "Single-flight Posture")
        .with_content(render_singleflight_posture_for_handoff(
            &singleflight_posture,
        ))
        .with_confidence(EvidenceConfidence::Verified);
    report.planned_sections.push(PlannedSection {
        id: singleflight_section.id.clone(),
        title: singleflight_section.title.clone(),
        confidence: singleflight_section.confidence.as_str().to_owned(),
        evidence_count: 0,
        token_estimate: singleflight_section.token_estimate,
    });

    match read_active_focus_state(&options.workspace) {
        Ok(Some(focus_state)) => {
            let focus_section = CapsuleSection::new("active_focus", "Active Memory Focus")
                .with_content(render_focus_section(&focus_state))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(focus_memory_ids(&focus_state));
            report.evidence_ids.extend(focus_memory_ids(&focus_state));
            report.active_focus = Some(focus_state.data_json());
            report.planned_sections.push(PlannedSection {
                id: focus_section.id.clone(),
                title: focus_section.title.clone(),
                confidence: focus_section.confidence.as_str().to_owned(),
                evidence_count: focus_section.evidence_ids.len(),
                token_estimate: focus_section.token_estimate,
            });
        }
        Ok(None) => {}
        Err(error) => report.degradations.push(
            DegradationInfo::new(
                "handoff_focus_state_unavailable",
                format!("Active focus state could not be read: {}", error.message()),
            )
            .with_next_action("ee focus show --json"),
        ),
    }

    match read_handoff_task_frame(&options.workspace, options.task_frame_id.as_deref()) {
        Ok(Some(frame)) => {
            let evidence_ids = task_frame_evidence_ids(&frame);
            let task_frame_section = CapsuleSection::new("task_frame", "Passive Task Frame")
                .with_content(render_task_frame_section(&frame))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(evidence_ids.clone());
            report.evidence_ids.extend(evidence_ids);
            report.task_frame = task_frame_json(&frame);
            report.planned_sections.push(PlannedSection {
                id: task_frame_section.id.clone(),
                title: task_frame_section.title.clone(),
                confidence: task_frame_section.confidence.as_str().to_owned(),
                evidence_count: task_frame_section.evidence_ids.len(),
                token_estimate: task_frame_section.token_estimate,
            });
        }
        Ok(None) => {}
        Err(error) => report.degradations.push(
            DegradationInfo::new(
                "handoff_task_frame_unavailable",
                format!("Task-frame state could not be read: {}", error.message()),
            )
            .with_next_action("ee task-frame show --active --json"),
        ),
    }

    if options.profile == CapsuleProfile::Compact {
        report.omitted_sections.push(OmittedSection {
            id: "decisions".to_owned(),
            reason: "Compact profile omits historical decisions.".to_owned(),
        });
        report.omitted_sections.push(OmittedSection {
            id: "outcomes".to_owned(),
            reason: "Compact profile omits outcome history.".to_owned(),
        });
    }

    report.token_estimate = report
        .planned_sections
        .iter()
        .map(|s| s.token_estimate)
        .sum();
    report.byte_estimate = report.token_estimate * 4;
    report.sufficient_for_resume = !report.planned_sections.is_empty();

    if !options.workspace.exists() {
        report.degradations.push(
            DegradationInfo::new("workspace_not_found", "Workspace path does not exist.")
                .with_next_action("Verify workspace path or run ee init."),
        );
        report.sufficient_for_resume = false;
    }

    Ok(report)
}

/// Create a handoff capsule.
pub fn create_handoff(options: &CreateOptions) -> Result<CreateReport, DomainError> {
    let capsule_id = generate_capsule_id();
    let mut report = CreateReport::new(
        capsule_id.clone(),
        options.workspace.clone(),
        options.output.clone(),
    );
    report.profile = options.profile.as_str().to_owned();
    report.dry_run = options.dry_run;

    let mut sections = Vec::new();

    sections.push(
        CapsuleSection::new("workspace", "Workspace Identity")
            .with_content(format!(
                "Workspace: {}\nProfile: {}",
                options.workspace.display(),
                options.profile.as_str()
            ))
            .with_confidence(EvidenceConfidence::Verified),
    );

    sections.push(
        CapsuleSection::new("objective", "Current Objective")
            .with_content("Continue work on current task.")
            .with_confidence(EvidenceConfidence::Inferred),
    );

    sections.push(CapsuleSection::new("next_actions", "Next Actions")
        .with_content("1. Review current state\n2. Check for uncommitted changes\n3. Continue implementation")
        .with_confidence(EvidenceConfidence::Inferred));

    let active_focus = match read_active_focus_state(&options.workspace) {
        Ok(Some(focus_state)) => {
            let focus_memory_ids = focus_memory_ids(&focus_state);
            sections.push(
                CapsuleSection::new("active_focus", "Active Memory Focus")
                    .with_content(render_focus_section(&focus_state))
                    .with_confidence(EvidenceConfidence::Verified)
                    .with_evidence(focus_memory_ids.clone()),
            );
            report.evidence_count = report.evidence_count.saturating_add(focus_memory_ids.len());
            Some(focus_state.data_json())
        }
        Ok(None) => None,
        Err(_) => None,
    };
    report.active_focus = active_focus.clone();

    let task_frame = read_handoff_task_frame(&options.workspace, options.task_frame_id.as_deref())?;
    let task_frame_json = task_frame.as_ref().and_then(task_frame_json);
    if let Some(frame) = &task_frame {
        let task_frame_evidence_ids = task_frame_evidence_ids(frame);
        sections.push(
            CapsuleSection::new("task_frame", "Passive Task Frame")
                .with_content(render_task_frame_section(frame))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(task_frame_evidence_ids.clone()),
        );
        report.evidence_count = report
            .evidence_count
            .saturating_add(task_frame_evidence_ids.len());
    }
    report.task_frame = task_frame_json.clone();

    let (swarm_brief_summary, environment_attestation_summary, reservations) =
        collect_handoff_coordination_summaries(
            &options.workspace,
            options.command_timeout_ms,
            &options.agent_mail,
            &SystemSwarmBriefCommandRunner,
        );
    report.evidence_count = report
        .evidence_count
        .saturating_add(reservations.evidence_ids.len());
    sections.push(reservations);
    let swarm_brief_evidence = vec![swarm_brief_summary_evidence_id(&swarm_brief_summary)];
    sections.push(
        CapsuleSection::new("swarm_brief_summary", "Swarm Brief Summary")
            .with_content(render_swarm_brief_summary_for_handoff(&swarm_brief_summary))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(swarm_brief_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(swarm_brief_evidence.len());
    report.swarm_brief_summary = Some(swarm_brief_summary.clone());

    let swarm_incident_summary = collect_swarm_incident_summary(&options.workspace);
    let swarm_incident_evidence = vec![swarm_incident_summary_evidence_id(&swarm_incident_summary)];
    sections.push(
        CapsuleSection::new("swarm_incident_summary", "Swarm Incident Summary")
            .with_content(render_swarm_incident_summary_for_handoff(
                &swarm_incident_summary,
            ))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(swarm_incident_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(swarm_incident_evidence.len());
    report.swarm_incident_summary = Some(swarm_incident_summary.clone());

    let swarm_replay_summary = collect_swarm_replay_summary(&options.workspace);
    let swarm_replay_evidence = vec![swarm_replay_summary_evidence_id(&swarm_replay_summary)];
    sections.push(
        CapsuleSection::new("swarm_replay_summary", "Swarm Replay Summary")
            .with_content(render_swarm_replay_summary_for_handoff(
                &swarm_replay_summary,
            ))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(swarm_replay_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(swarm_replay_evidence.len());
    report.swarm_replay_summary = Some(swarm_replay_summary.clone());

    let pack_replay_summary = collect_pack_replay_summary(&options.workspace);
    let pack_replay_evidence = vec![pack_replay_summary_evidence_id(&pack_replay_summary)];
    sections.push(
        CapsuleSection::new("pack_replay_summary", "Pack Replay Summary")
            .with_content(render_pack_replay_summary_for_handoff(&pack_replay_summary))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(pack_replay_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(pack_replay_evidence.len());
    report.pack_replay_summary = Some(pack_replay_summary.clone());

    let environment_attestation_evidence = vec![environment_attestation_summary_evidence_id(
        &environment_attestation_summary,
    )];
    sections.push(
        CapsuleSection::new(
            "environment_attestation_summary",
            "Environment Attestation Summary",
        )
        .with_content(render_environment_attestation_summary_for_handoff(
            &environment_attestation_summary,
        ))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(environment_attestation_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(environment_attestation_evidence.len());
    report.environment_attestation_summary = Some(environment_attestation_summary.clone());

    let proof_broker_summary = collect_proof_broker_summary(&options.workspace);
    let proof_broker_evidence = vec![proof_broker_summary_evidence_id(&proof_broker_summary)];
    sections.push(
        CapsuleSection::new("proof_broker_summary", "Proof Broker Summary")
            .with_content(render_proof_broker_summary_for_handoff(
                &proof_broker_summary,
            ))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(proof_broker_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(proof_broker_evidence.len());
    report.proof_broker_summary = Some(proof_broker_summary.clone());

    let regression_causality_summary = collect_regression_causality_summary(
        &options.workspace,
        &swarm_brief_summary,
        &environment_attestation_summary,
    );
    let regression_causality_evidence = vec![regression_causality_summary_evidence_id(
        &regression_causality_summary,
    )];
    sections.push(
        CapsuleSection::new(
            "regression_causality_summary",
            "Regression Causality Summary",
        )
        .with_content(render_regression_causality_summary_for_handoff(
            &regression_causality_summary,
        ))
        .with_confidence(EvidenceConfidence::Verified)
        .with_evidence(regression_causality_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(regression_causality_evidence.len());
    report.regression_causality_summary = Some(regression_causality_summary.clone());

    let shadow_policy_summary = collect_shadow_policy_summary(&options.workspace);
    let shadow_policy_evidence = vec![shadow_policy_summary_evidence_id(&shadow_policy_summary)];
    sections.push(
        CapsuleSection::new("shadow_policy_summary", "Shadow Policy Summary")
            .with_content(render_shadow_policy_summary_for_handoff(
                &shadow_policy_summary,
            ))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(shadow_policy_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(shadow_policy_evidence.len());
    report.shadow_policy_summary = Some(shadow_policy_summary.clone());

    let contention_summary = collect_contention_summary();
    let contention_evidence = vec![contention_summary_evidence_id(&contention_summary)];
    sections.push(
        CapsuleSection::new("contention_summary", "Contention Summary")
            .with_content(render_contention_summary_for_handoff(&contention_summary))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(contention_evidence.clone()),
    );
    report.evidence_count = report
        .evidence_count
        .saturating_add(contention_evidence.len());
    report.contention_summary = Some(contention_summary.clone());

    let singleflight_posture = singleflight_posture_report();
    sections.push(
        CapsuleSection::new("singleflight_posture", "Single-flight Posture")
            .with_content(render_singleflight_posture_for_handoff(
                &singleflight_posture,
            ))
            .with_confidence(EvidenceConfidence::Verified),
    );

    if options.profile.include_full_evidence() {
        sections.push(
            CapsuleSection::new("decisions", "Recent Decisions")
                .with_content("No recent decisions recorded.")
                .with_confidence(EvidenceConfidence::Unknown),
        );
    }

    report.sections_included = sections.len();
    report.token_count = sections.iter().map(|s| s.token_estimate).sum();
    report.byte_count = report.token_count * 4;

    // Bead bd-17c65.13.3 (M2): embed structured workspace_identity so
    // the resume side can run a four-level reconciliation (Exact /
    // SoftSamePath / SoftSameRepo / Hard) against its bound workspace.
    let workspace_identity = compute_workspace_identity_for_capsule(&options.workspace);

    let created_at = Utc::now().to_rfc3339();

    // Bind both fingerprints to one source snapshot. Configured stores can
    // serve several workspaces, so unrelated rows must not enter a capsule.
    let (workspace_state_hash, memory_snapshot) =
        capture_handoff_memory_state(&options.workspace, &created_at)?;
    if let Some(snapshot) = &memory_snapshot {
        tracing::info!(
            event = "handoff_capsule_fingerprint_computed",
            capsule_id = %capsule_id,
            level_counts = ?snapshot.level_counts,
            content_hash_tree_root = %snapshot.content_hash_tree_root,
            valid_window = ?snapshot.valid_window,
            "handoff capsule memory fingerprint computed"
        );
    }

    let capsule_content = serde_json::json!({
        "schema": HANDOFF_CAPSULE_SCHEMA_V1,
        "capsule_id": capsule_id,
        "workspace": options.workspace,
        "workspace_identity": workspace_identity,
        "workspace_state_hash": workspace_state_hash,
        "memory_snapshot": memory_snapshot,
        "profile": options.profile.as_str(),
        "sections": sections,
        "active_focus": active_focus,
        "task_frame": task_frame_json,
        "swarm_brief_summary": swarm_brief_summary,
        "swarm_incident_summary": swarm_incident_summary,
        "swarm_replay_summary": swarm_replay_summary,
        "pack_replay_summary": pack_replay_summary,
        "environment_attestation_summary": environment_attestation_summary,
        "proof_broker_summary": proof_broker_summary,
        "regression_causality_summary": regression_causality_summary,
        "shadow_policy_summary": shadow_policy_summary,
        "contention_summary": contention_summary,
        "created_at": created_at,
    });
    let capsule_content = if options.dry_run {
        capsule_content
    } else {
        sign_capsule_content(
            capsule_content,
            &options.workspace,
            options.bind_to_machine,
            options.machine_salt_path.as_deref(),
        )?
    };

    let content_str = crate::core::serialize_pretty_or_error(&capsule_content);
    report.content_hash = compute_content_hash(&content_str);
    // Bead bd-17c65.13.4 (M3): canonical content hash for round-trip
    // determinism. Strips volatile fields (capsule_id, created_at,
    // captured_at, audit_id, last_accessed_at, diagnostic swarm-summary
    // subtrees) so two creates of the same workspace state always produce
    // the same value.
    report.canonical_content_hash = compute_canonical_capsule_hash(&capsule_content);

    if !options.dry_run {
        write_regular_file_no_symlinks(&options.output, &content_str, "handoff capsule")?;
    }

    Ok(report)
}

/// Rotate the workspace HMAC key and update one handoff capsule in place.
pub fn rotate_handoff_key(options: &RotateKeyOptions) -> Result<RotateKeyReport, DomainError> {
    reject_existing_symlink_component(&options.capsule, "handoff capsule")?;
    if !options.capsule.exists() {
        return Err(DomainError::Storage {
            message: format!("Capsule not found: {}", options.capsule.display()),
            repair: Some("Check the --capsule path and recreate the capsule if needed.".to_owned()),
        });
    }

    let content = read_regular_file_no_symlinks(&options.capsule, "handoff capsule")?;
    let capsule: serde_json::Value =
        serde_json::from_str(&content).map_err(|error| DomainError::Storage {
            message: format!("Failed to parse capsule: {error}"),
            repair: Some("Verify the capsule file contains valid JSON".to_owned()),
        })?;

    verify_capsule_integrity_with_audit(
        &capsule,
        &options.workspace,
        &options.capsule,
        &content,
        capsule
            .get("capsule_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown"),
        options.machine_salt_path.as_deref(),
    )?;

    let capsule_id = capsule
        .get("capsule_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let old_integrity = capsule
        .get("integrity")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            handoff_hmac_error(
                HANDOFF_HMAC_MISSING_CODE,
                "Handoff capsule is unsigned and cannot be rotated safely.",
                "Recreate the capsule with this ee version.",
            )
        })?;
    let key_mode = old_integrity
        .get("keyMode")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let bind_to_machine = match key_mode.as_str() {
        HANDOFF_HMAC_KEY_MODE_WORKSPACE_SECRET => false,
        HANDOFF_HMAC_KEY_MODE_MACHINE_BOUND => true,
        _ => {
            return Err(handoff_hmac_error(
                HANDOFF_CAPSULE_TAMPERED_CODE,
                "Handoff capsule declares an unknown HMAC key mode.",
                "Recreate the capsule with this ee version.",
            ));
        }
    };
    let old_hmac_prefix = old_integrity
        .get("hmacPrefix")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let signed_body_before = signed_capsule_body(&capsule);
    let signed_body_before_bytes = canonical_json_string(&signed_body_before);
    let body_sha256 = format!("sha256:{}", sha256_hex(signed_body_before_bytes.as_bytes()));
    let canonical_before = compute_canonical_capsule_hash(&capsule);

    let new_workspace_secret = rotate_workspace_secret(&options.workspace)?;
    let machine_salt = if bind_to_machine {
        let path = machine_salt_path(options.machine_salt_path.as_deref());
        Some(read_existing_secret(&path, STRICT_MODE_NO_SALT_FILE_CODE)?)
    } else {
        None
    };
    let rotated_capsule = sign_capsule_content_with_key_material(
        signed_body_before.clone(),
        &new_workspace_secret,
        machine_salt.as_ref(),
        bind_to_machine,
    )?;
    let rotated_body_bytes = canonical_json_string(&signed_capsule_body(&rotated_capsule));
    let new_hmac_prefix = rotated_capsule
        .get("integrity")
        .and_then(|value| value.get("hmacPrefix"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let canonical_after = compute_canonical_capsule_hash(&rotated_capsule);
    let body_preserved = signed_body_before_bytes == rotated_body_bytes;

    let rotated_content = crate::core::serialize_pretty_or_error(&rotated_capsule);
    write_regular_file_no_symlinks(
        &options.capsule,
        &rotated_content,
        "rotated handoff capsule",
    )?;

    let audit_id = record_handoff_hmac_rotate_audit(
        &options.workspace,
        &options.capsule,
        &capsule_id,
        &key_mode,
        old_hmac_prefix.as_deref(),
        &new_hmac_prefix,
        &body_sha256,
    )?;
    tracing::info!(
        event = "handoff_hmac_rotated",
        capsule_id = %capsule_id,
        old_hmac_prefix = old_hmac_prefix.as_deref().unwrap_or(""),
        new_hmac_prefix = %new_hmac_prefix,
        audit_entry_id = %audit_id,
        "handoff capsule HMAC rotated"
    );

    let mut report = RotateKeyReport::new(capsule_id, options.capsule.clone());
    report.key_mode = key_mode;
    report.body_sha256 = body_sha256;
    report.old_hmac_prefix = old_hmac_prefix;
    report.new_hmac_prefix = new_hmac_prefix;
    report.canonical_content_hash_before = canonical_before;
    report.canonical_content_hash_after = canonical_after;
    report.body_preserved = body_preserved;
    report.audit_id = Some(audit_id);
    Ok(report)
}

/// Inspect a handoff capsule.
pub fn inspect_handoff(options: &InspectOptions) -> Result<InspectReport, DomainError> {
    let mut report = InspectReport::new(options.path.clone());

    reject_existing_symlink_component(&options.path, "handoff capsule")?;
    if !options.path.exists() {
        report.validation_status = ValidationStatus::Invalid.as_str().to_owned();
        report
            .warnings
            .push("Capsule file does not exist.".to_owned());
        return Ok(report);
    }

    let content = read_regular_file_no_symlinks(&options.path, "handoff capsule")?;

    let capsule: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| DomainError::Storage {
            message: format!("Failed to parse capsule: {e}"),
            repair: Some("Verify the capsule file contains valid JSON".to_owned()),
        })?;

    report.capsule_id = capsule
        .get("capsule_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();

    report.capsule_schema = capsule
        .get("schema")
        .and_then(|v| v.as_str())
        .unwrap_or(HANDOFF_CAPSULE_SCHEMA_V1)
        .to_owned();

    report.profile = capsule
        .get("profile")
        .and_then(|v| v.as_str())
        .unwrap_or("resume")
        .to_owned();

    report.workspace_id = capsule
        .get("workspace")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned());
    report.evidence_scope = capsule
        .get("evidence_scope")
        .and_then(|v| serde_json::from_value::<EvidenceScope>(v.clone()).ok());
    report.continuity_state = capsule
        .get("continuity_state")
        .and_then(|v| serde_json::from_value::<ContinuityState>(v.clone()).ok());
    report.evidence_ledger = capsule
        .get("evidence_ledger")
        .and_then(|v| serde_json::from_value::<EvidenceLedger>(v.clone()).ok());
    report.scope_enforcement = capsule
        .get("scope_enforcement")
        .and_then(|v| serde_json::from_value::<ScopeEnforcementSummary>(v.clone()).ok());

    if let Some(sections) = capsule.get("sections").and_then(|v| v.as_array()) {
        report.section_count = sections.len();
        for section in sections {
            if let Some(evidence) = section.get("evidence_ids").and_then(|v| v.as_array()) {
                report.evidence_count += evidence.len();
            }
        }
    }

    if options.verify_hash {
        let actual_hash = compute_content_hash(&content);
        report.hash_actual = Some(actual_hash.clone());
        if let Some(expected) = capsule.get("content_hash").and_then(|v| v.as_str()) {
            report.hash_expected = Some(expected.to_owned());
            report.hash_valid = actual_hash == expected;
            if !report.hash_valid {
                report.warnings.push("Content hash mismatch.".to_owned());
                report.validation_status = ValidationStatus::Invalid.as_str().to_owned();
            }
        }
    }

    Ok(report)
}

/// Resume from a handoff capsule.
pub fn resume_handoff(options: &ResumeOptions) -> Result<ResumeReport, DomainError> {
    let path = if options.use_latest {
        find_latest_capsule(&options.workspace)?
    } else {
        options.path.clone()
    };

    reject_existing_symlink_component(&path, "handoff capsule")?;
    if !path.exists() {
        return Err(DomainError::Storage {
            message: format!("Capsule not found: {}", path.display()),
            repair: Some("Check the path or use 'latest' to find recent capsules".to_owned()),
        });
    }

    let content = read_regular_file_no_symlinks(&path, "handoff capsule")?;

    let capsule: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| DomainError::Storage {
            message: format!("Failed to parse capsule: {e}"),
            repair: Some("Verify the capsule file contains valid JSON".to_owned()),
        })?;

    let capsule_id = capsule
        .get("capsule_id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_owned();

    let mut report = ResumeReport::new(capsule_id, path);
    if options.insecure_skip_hmac {
        let audit_id = record_handoff_insecure_load_audit(
            &options.workspace,
            &report.capsule_path,
            &content,
            &report.capsule_id,
        )?;
        report.degradations.push(
            DegradationInfo::new(
                HANDOFF_HMAC_SKIPPED_CODE,
                "Handoff capsule HMAC verification was explicitly skipped; resumed content may be tampered.",
            )
            .with_severity("high")
            .with_next_action("Recreate the capsule without --insecure-skip-hmac before trusting it."),
        );
        tracing::warn!(
            event = "handoff_hmac_insecure_load",
            capsule_id = %report.capsule_id,
            capsule_sha256 = %format!("sha256:{}", sha256_hex(content.as_bytes())),
            audit_entry_id = %audit_id,
            "handoff capsule loaded with HMAC verification disabled"
        );
    } else {
        verify_capsule_integrity_with_audit(
            &capsule,
            &options.workspace,
            &report.capsule_path,
            &content,
            &report.capsule_id,
            options.machine_salt_path.as_deref(),
        )?;
    }

    report.workspace = capsule
        .get("workspace")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned());

    report.active_focus = capsule
        .get("active_focus")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(active_focus) = &report.active_focus {
        if let Some(items) = active_focus.get("items").and_then(|value| value.as_array()) {
            for item in items {
                if let Some(memory_id) = item.get("memoryId").and_then(|value| value.as_str()) {
                    let reason = item
                        .get("reason")
                        .and_then(|value| value.as_str())
                        .unwrap_or("Included by passive focus state.");
                    report.selected_memories.push(SelectedMemory {
                        id: memory_id.to_owned(),
                        reason: format!("From active focus state: {reason}"),
                        confidence: "verified".to_owned(),
                    });
                }
            }
        }
    }

    let task_frame = match options.task_frame_id.as_deref() {
        Some(_) => {
            match read_handoff_task_frame(&options.workspace, options.task_frame_id.as_deref()) {
                Ok(Some(frame)) => task_frame_json(&frame),
                Ok(None) => None,
                Err(error) => {
                    report.degradations.push(
                        DegradationInfo::new(
                            "handoff_task_frame_unavailable",
                            format!("Task-frame state could not be read: {}", error.message()),
                        )
                        .with_next_action("ee task-frame show --active --json"),
                    );
                    None
                }
            }
        }
        None => capsule
            .get("task_frame")
            .cloned()
            .filter(|value| !value.is_null()),
    };
    if let Some(task_frame) = task_frame {
        add_task_frame_to_resume(&mut report, task_frame);
    }

    report.swarm_brief_summary = capsule
        .get("swarm_brief_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.swarm_brief_summary.clone() {
        add_swarm_brief_summary_to_resume(&mut report, &summary);
    }

    // HMAC-authenticated capsule evidence is historical. Never use its project
    // identity as implicit authority for a new workspace's live reservation read.
    let mut live_options = SwarmBriefCollectOptions::for_workspace(&options.workspace);
    live_options.agent_mail_snapshot_path =
        Some(options.agent_mail.snapshot_path(&options.workspace));
    let output = AgentMailSnapshotFileAdapter
        .collect_with_project_key(&live_options, options.agent_mail.project_key.as_deref());
    let mut live_report = super::swarm_brief::SwarmBriefReport::empty(&options.workspace);
    super::swarm_brief::apply_source_output(&mut live_report, output);
    let reservations =
        agent_mail_reservation_section(&options.workspace, &options.agent_mail, &live_report, true);
    if reservations.confidence == EvidenceConfidence::Unknown {
        report.degradations.push(
            DegradationInfo::new("agent_mail_unavailable", "Current Agent Mail reservations are unverified; the capsule's reservation evidence is historical, not an authoritative empty set.")
                .with_next_action("Regenerate the Agent Mail snapshot and resume with --agent-mail-snapshot and the expected project binding."),
        );
    }
    report.next_actions.push(
        NextAction::new(
            0,
            "Check current Agent Mail reservation evidence before editing or claiming work.",
        )
        .with_reason(reservations.content),
    );

    report.swarm_incident_summary = capsule
        .get("swarm_incident_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.swarm_incident_summary.clone() {
        add_swarm_incident_summary_to_resume(&mut report, &summary);
    }

    report.swarm_replay_summary = capsule
        .get("swarm_replay_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.swarm_replay_summary.clone() {
        add_swarm_replay_summary_to_resume(&mut report, &summary);
    }

    report.pack_replay_summary = capsule
        .get("pack_replay_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.pack_replay_summary.clone() {
        add_pack_replay_summary_to_resume(&mut report, &summary);
    }

    report.environment_attestation_summary = capsule
        .get("environment_attestation_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.environment_attestation_summary.clone() {
        add_environment_attestation_summary_to_resume(&mut report, &summary);
    }

    report.proof_broker_summary = capsule
        .get("proof_broker_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.proof_broker_summary.clone() {
        add_proof_broker_summary_to_resume(&mut report, &summary);
    }

    report.regression_causality_summary = capsule
        .get("regression_causality_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.regression_causality_summary.clone() {
        add_regression_causality_summary_to_resume(&mut report, &summary);
    }

    report.shadow_policy_summary = capsule
        .get("shadow_policy_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.shadow_policy_summary.clone() {
        add_shadow_policy_summary_to_resume(&mut report, &summary);
    }
    report.contention_summary = capsule
        .get("contention_summary")
        .cloned()
        .filter(|value| !value.is_null());
    if let Some(summary) = report.contention_summary.clone() {
        add_contention_summary_to_resume(&mut report, &summary);
    }

    if let Some(sections) = capsule.get("sections").and_then(|v| v.as_array()) {
        for section in sections {
            let section_id = section.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let section_content = section
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            match section_id {
                "agent_mail_reservations" => {
                    report.next_actions.push(
                        NextAction::new(2, "Review historical reservation evidence captured in the capsule.")
                            .with_reason(format!("Historical only; not revalidated by capsule integrity: {section_content}")),
                    );
                }
                "objective" if report.current_objective.is_none() => {
                    report.current_objective = Some(section_content.to_owned());
                }
                "next_actions" => {
                    report.next_actions.push(
                        NextAction::new(1, section_content).with_reason("From handoff capsule."),
                    );
                }
                "decisions"
                    if !section_content.is_empty()
                        && section_content != "No recent decisions recorded." =>
                {
                    report.recent_decisions.push(section_content.to_owned());
                }
                _ => {}
            }
        }
    }

    if report.next_actions.is_empty() {
        report.next_actions.push(
            NextAction::new(1, "Review capsule contents and current state.")
                .with_reason("No explicit next actions in capsule."),
        );
    }

    // Bead bd-17c65.13.3 (M2): structured workspace identity
    // reconciliation. When the caller supplies a bound
    // WorkspaceIdentity AND the capsule carries a workspace_identity
    // block, run the four-level compare_workspace_identity. The
    // result populates both `workspace_match` (Exact/SoftSamePath/
    // SoftSameRepo/Hard) and `workspace_mismatch` (None/Soft/Hard via
    // to_mismatch_severity for M1 callers). Takes precedence over the
    // M1 string-ID path below.
    let capsule_identity = capsule
        .get("workspace_identity")
        .and_then(|v| serde_json::from_value::<WorkspaceIdentity>(v.clone()).ok());
    let mut m2_reconciled = false;
    if let (Some(bound_identity), Some(capsule_identity)) = (
        options.bound_workspace_identity.as_ref(),
        capsule_identity.as_ref(),
    ) {
        let match_level = compare_workspace_identity(capsule_identity, bound_identity);
        report.workspace_match = Some(match_level);
        report.workspace_mismatch = match_level.to_mismatch_severity();
        m2_reconciled = true;
        if !matches!(match_level, WorkspaceMatch::Exact) {
            let code = if matches!(match_level, WorkspaceMatch::Hard) {
                "workspace_mismatch_hard"
            } else {
                "workspace_mismatch_soft"
            };
            report.degradations.push(
                DegradationInfo::new(
                    code,
                    format!(
                        "Workspace identity match: {} (capsule fingerprint=`{}`, bound fingerprint=`{}`). Memory IDs and audit references may not resolve in the bound workspace.",
                        match_level.as_str(),
                        capsule_identity.fingerprint,
                        bound_identity.fingerprint
                    ),
                )
                .with_next_action(match match_level {
                    WorkspaceMatch::Hard => "re-import or rebuild the workspace before resuming",
                    _ => "verify the capsule was produced from the same workspace branch",
                }),
            );
        }
    }

    // Bead bd-17c65.13.2 (M1): legacy string-ID workspace mismatch
    // detection. Skipped when the M2 structured path already
    // reconciled.
    if !m2_reconciled {
        if let Some(bound) = options.bound_workspace_id.as_deref() {
            let capsule_workspace = report.workspace.as_deref();
            if let Some(cap) = capsule_workspace {
                if !workspace_ids_match(cap, bound) {
                    report.workspace_mismatch = WorkspaceMismatchSeverity::Hard;
                    report.degradations.push(
                        DegradationInfo::new(
                            "workspace_mismatch_hard",
                            format!(
                                "Capsule was created from workspace `{cap}` but this resume is bound to `{bound}`; memory IDs and audit references may not resolve in the bound workspace."
                            ),
                        )
                        .with_next_action("re-import or rebuild the workspace before resuming"),
                    );
                }
            } else {
                report.workspace_mismatch = WorkspaceMismatchSeverity::Soft;
                report.degradations.push(
                    DegradationInfo::new(
                        "workspace_mismatch_soft",
                        "Capsule did not record a workspace ID; cannot verify it matches the bound workspace.".to_owned(),
                    )
                    .with_next_action("regenerate the capsule with a workspace-aware version of ee handoff create"),
                );
            }
        }
    }

    // Bead bd-17c65.13.5 (M4): stale-snapshot detection. Compare the
    // workspace_state_hash captured in the capsule body against the
    // current workspace_state_hash recomputed from the live database.
    // When both hashes are available and differ, fire
    // `handoff_snapshot_stale` so the agent knows the resumed pack
    // may have drifted from current ground truth. When
    // `require_fresh` is set, drift converts to a hard error.
    let stale = compute_stale_snapshot_state(&capsule, &options.workspace)?;
    let stale_thresholds = handoff_stale_thresholds_for_workspace(&options.workspace);
    if let Some(s) = &stale {
        tracing::info!(
            event = "handoff_resume_drift_computed",
            capsule_id = %report.capsule_id,
            memories_added = ?s.memories_added_since,
            memories_expired = ?s.memories_expired_since,
            memories_revised = ?s.memories_revised_since,
            content_drift_score = ?s.content_drift_score,
            drift_detected = s.drift_detected,
            "handoff resume memory drift computed"
        );
        if let Some(breach) = stale_threshold_breach(s, &stale_thresholds) {
            tracing::info!(
                event = "handoff_stale_threshold_breached",
                code = HANDOFF_SNAPSHOT_STALE_CODE,
                severity = breach.severity,
                threshold_field = breach.threshold_field,
                threshold_value = %breach.threshold_value,
                observed_value = %breach.observed_value,
                "handoff stale snapshot threshold breached"
            );
            report.degradations.push(
                DegradationInfo::new(
                    HANDOFF_SNAPSHOT_STALE_CODE,
                    "Workspace memory set has drifted since this capsule was captured; the resumed pack may not reflect current ground truth.".to_owned(),
                )
                .with_severity(breach.severity)
                .with_next_action(breach.repair_hint),
            );
        }
    }
    report.stale_snapshot = stale;
    if options.require_fresh {
        if let Some(s) = &report.stale_snapshot {
            if s.drift_detected {
                return Err(DomainError::UnsatisfiedDegradedMode {
                    message: "Capsule snapshot is stale and --require-fresh was set; refresh the capsule before resuming.".to_owned(),
                    repair: Some(
                        "ee handoff create --workspace . --out handoff-refresh.json --json"
                            .to_owned(),
                    ),
                });
            }
        }
    }

    // Bead bd-17c65.13.2 (M1): prompt fragment. Render a markdown body
    // the next agent can prepend to its prompt. Stable structure for
    // greppability; pack.text in A4 follows the same pattern.
    if options.include_prompt_fragment {
        report.prompt_fragment = Some(render_resume_prompt_fragment(&report));
    }

    Ok(report)
}

/// Compute the stale-snapshot drift report by comparing the capsule's
/// embedded `workspace_state_hash` against the current workspace
/// state. Returns `None` only when neither side carries a hash —
/// otherwise emits a `StaleSnapshot` with explicit `Some`/`None`
/// fields so downstream callers know exactly what's measurable.
/// Bead bd-17c65.13.5 (M4).
fn compute_stale_snapshot_state(
    capsule: &serde_json::Value,
    workspace_path: &Path,
) -> Result<Option<StaleSnapshot>, DomainError> {
    let captured = capsule
        .get("workspace_state_hash")
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    let captured_at = capsule
        .get("memory_snapshot")
        .and_then(|v| v.get("captured_at"))
        .and_then(|v| v.as_str())
        .or_else(|| capsule.get("created_at").and_then(|v| v.as_str()))
        .map(str::to_owned);

    let captured_snapshot = capsule
        .get("memory_snapshot")
        .and_then(|v| serde_json::from_value::<CapsuleMemorySnapshot>(v.clone()).ok());

    let computed_at = Utc::now().to_rfc3339();
    let (current, current_snapshot) = capture_handoff_memory_state(workspace_path, &computed_at)?;

    if captured.is_none()
        && current.is_none()
        && captured_snapshot.is_none()
        && current_snapshot.is_none()
    {
        return Ok(None);
    }

    // A previously measured source becoming unavailable cannot prove a
    // capsule fresh, including when --require-fresh is requested.
    let hash_drift_detected = captured != current;
    let source_became_unavailable = (captured.is_some() || captured_snapshot.is_some())
        && current.is_none()
        && current_snapshot.is_none();
    let captured_at_time = captured_at.as_deref().and_then(parse_rfc3339_timestamp);
    let computed_at_time = parse_rfc3339_timestamp(&computed_at);

    let memories_added_since = match (
        captured_snapshot.as_ref(),
        current_snapshot.as_ref(),
        captured_at_time.as_ref(),
    ) {
        (Some(_), Some(snapshot), Some(captured_at)) => Some(
            snapshot
                .memories
                .iter()
                .filter(|memory| {
                    parse_rfc3339_timestamp(&memory.created_at)
                        .is_some_and(|created_at| &created_at > captured_at)
                })
                .count()
                .try_into()
                .unwrap_or(u64::MAX),
        ),
        _ => None,
    };

    let memories_expired_since = match (
        captured_snapshot.as_ref(),
        current_snapshot.as_ref(),
        captured_at_time.as_ref(),
        computed_at_time.as_ref(),
    ) {
        (Some(captured_snapshot), Some(current_snapshot), Some(captured_at), Some(computed_at)) => {
            let captured_by_key = snapshot_by_key(captured_snapshot);
            Some(
                current_snapshot
                    .memories
                    .iter()
                    .filter(|memory| captured_by_key.contains_key(&snapshot_key(memory)))
                    .filter(|memory| {
                        memory.valid_to.as_deref().is_some_and(|valid_to| {
                            parse_rfc3339_timestamp(valid_to).is_some_and(|valid_to| {
                                &valid_to > captured_at && &valid_to <= computed_at
                            })
                        })
                    })
                    .count()
                    .try_into()
                    .unwrap_or(u64::MAX),
            )
        }
        _ => None,
    };

    let memories_revised_since = match (captured_snapshot.as_ref(), current_snapshot.as_ref()) {
        (Some(captured_snapshot), Some(current_snapshot)) => {
            let current_by_key = snapshot_by_key(current_snapshot);
            Some(
                captured_snapshot
                    .memories
                    .iter()
                    .filter(|captured_memory| {
                        current_by_key
                            .get(&snapshot_key(captured_memory))
                            .is_some_and(|current_memory| {
                                current_memory.content_hash != captured_memory.content_hash
                            })
                    })
                    .count()
                    .try_into()
                    .unwrap_or(u64::MAX),
            )
        }
        _ => None,
    };

    let content_drift_score = match (
        captured_snapshot.as_ref(),
        current_snapshot.as_ref(),
        captured_at_time.as_ref(),
        computed_at_time.as_ref(),
    ) {
        (Some(captured_snapshot), Some(current_snapshot), Some(captured_at), Some(computed_at)) => {
            Some(snapshot_content_drift_score(
                captured_snapshot,
                captured_at,
                current_snapshot,
                computed_at,
            ))
        }
        _ => None,
    };

    let measured_drift_detected = memories_added_since.is_some_and(|count| count > 0)
        || memories_expired_since.is_some_and(|count| count > 0)
        || memories_revised_since.is_some_and(|count| count > 0)
        || content_drift_score.is_some_and(|score| score > 0.0);
    let drift_detected =
        hash_drift_detected || measured_drift_detected || source_became_unavailable;
    let mut repair_hints = Vec::new();
    if source_became_unavailable {
        repair_hints.push(
            "Restore the configured workspace database, then refresh: ee handoff create --workspace . --out handoff-refresh.json --json"
                .to_owned(),
        );
    } else if hash_drift_detected {
        repair_hints.push(
            "Refresh: ee handoff create --workspace . --out handoff-refresh.json --json".to_owned(),
        );
    }
    if memories_added_since.is_some_and(|count| count > 0) {
        repair_hints.push(
            "Refresh: ee handoff create --workspace . --out handoff-refresh.json --json".to_owned(),
        );
        repair_hints.push(
            "Add new evidence: ee context \"refresh handoff evidence\" --workspace . --json"
                .to_owned(),
        );
    }
    if memories_expired_since.is_some_and(|count| count > 0) {
        repair_hints.push(
            "Expired memories likely misleading; rebuild: ee handoff create --workspace . --out handoff-refresh.json --json"
                .to_owned(),
        );
    }
    if content_drift_score.is_some_and(|score| score > 0.0) {
        repair_hints.push(
            "Significant drift; consider rebuilding: ee handoff create --workspace . --out handoff-refresh.json --json"
                .to_owned(),
        );
    }
    if memories_revised_since.is_some_and(|count| count > 0) {
        repair_hints.push(
            "Refresh: ee handoff create --workspace . --out handoff-refresh.json --json".to_owned(),
        );
    }
    repair_hints.sort();
    repair_hints.dedup();

    Ok(Some(StaleSnapshot {
        computed_at,
        captured_state_hash: captured,
        current_state_hash: current,
        drift_detected,
        memories_added_since,
        memories_expired_since,
        memories_revised_since,
        content_drift_score,
        repair_hints,
    }))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct StaleThresholdBreach {
    severity: &'static str,
    threshold_field: &'static str,
    threshold_value: String,
    observed_value: String,
    repair_hint: &'static str,
}

fn handoff_stale_thresholds_for_workspace(workspace_path: &Path) -> HandoffStaleThresholds {
    let Ok(Some(contents)) = crate::config::read_workspace_config_contents(workspace_path) else {
        return HandoffStaleThresholds::default();
    };
    let Ok(config) = crate::config::ConfigFile::parse(&contents) else {
        return HandoffStaleThresholds::default();
    };
    HandoffStaleThresholds::from_config(&config.handoff.stale_threshold)
}

fn stale_threshold_breach(
    snapshot: &StaleSnapshot,
    thresholds: &HandoffStaleThresholds,
) -> Option<StaleThresholdBreach> {
    let mut breaches = Vec::new();
    if snapshot.drift_detected && snapshot.current_state_hash.is_none() {
        breaches.push(StaleThresholdBreach {
            severity: "high",
            threshold_field: "source_available",
            threshold_value: "true".to_owned(),
            observed_value: "false".to_owned(),
            repair_hint: "Restore the configured workspace database, then refresh: ee handoff create --workspace . --out handoff-refresh.json --json",
        });
    }
    if let Some(observed) = snapshot.memories_added_since
        && observed > thresholds.memories_added
    {
        breaches.push(StaleThresholdBreach {
            severity: "medium",
            threshold_field: "memories_added",
            threshold_value: thresholds.memories_added.to_string(),
            observed_value: observed.to_string(),
            repair_hint: "Refresh: ee handoff create --workspace . --out handoff-refresh.json --json",
        });
    }
    if thresholds.any_expired_in_pack
        && let Some(observed) = snapshot.memories_expired_since
        && observed > 0
    {
        breaches.push(StaleThresholdBreach {
            severity: "high",
            threshold_field: "any_expired_in_pack",
            threshold_value: thresholds.any_expired_in_pack.to_string(),
            observed_value: observed.to_string(),
            repair_hint: "Expired memories likely misleading; rebuild: ee handoff create --workspace . --out handoff-refresh.json --json",
        });
    }
    if let Some(observed) = snapshot.content_drift_score
        && observed > thresholds.content_drift_score
    {
        breaches.push(StaleThresholdBreach {
            severity: "medium",
            threshold_field: "content_drift_score",
            threshold_value: thresholds.content_drift_score.to_string(),
            observed_value: format!("{observed:.6}"),
            repair_hint: "Significant drift; consider rebuilding: ee handoff create --workspace . --out handoff-refresh.json --json",
        });
    }
    if let Some(observed) = snapshot.memories_revised_since
        && observed > thresholds.memories_revised
    {
        breaches.push(StaleThresholdBreach {
            severity: "low",
            threshold_field: "memories_revised",
            threshold_value: thresholds.memories_revised.to_string(),
            observed_value: observed.to_string(),
            repair_hint: "Refresh: ee handoff create --workspace . --out handoff-refresh.json --json",
        });
    }
    breaches.into_iter().fold(None, |best, breach| match best {
        Some(current) if severity_rank(current.severity) >= severity_rank(breach.severity) => {
            Some(current)
        }
        _ => Some(breach),
    })
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

fn parse_rfc3339_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

fn capture_handoff_memory_state(
    workspace: &Path,
    captured_at: &str,
) -> Result<(Option<String>, Option<CapsuleMemorySnapshot>), DomainError> {
    let database_path = resolve_handoff_database(workspace)?;
    match fs::symlink_metadata(&database_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((None, None)),
        Err(error) => {
            return Err(handoff_audit_storage_error(
                "inspect handoff source",
                &database_path,
                error.to_string(),
            ));
        }
        Ok(_) => {}
    }
    let storage_error = |error: crate::db::DbError| {
        handoff_audit_storage_error(
            "read handoff source snapshot",
            &database_path,
            error.to_string(),
        )
    };
    let connection = DbConnection::open_file_read_only(&database_path).map_err(storage_error)?;
    connection.begin_read_snapshot().map_err(storage_error)?;
    let read = || -> Result<_, DomainError> {
        let row =
            super::workspace::addressed_workspace_row(&connection, workspace, &database_path)?;
        let Some(row) = row else {
            return Ok((None, None));
        };
        let hash = workspace_state_hash_in_snapshot(&connection, std::slice::from_ref(&row.id))
            .map_err(storage_error)?;
        let snapshot = compute_capsule_memory_snapshot(&connection, &row.id, captured_at)
            .map_err(storage_error)?;
        Ok((Some(hash), Some(snapshot)))
    };
    let result = read();
    let release = connection.rollback_read_snapshot().map_err(storage_error);
    result.and_then(|state| {
        release?;
        Ok(state)
    })
}

fn compute_capsule_memory_snapshot(
    conn: &DbConnection,
    workspace_id: &str,
    captured_at: &str,
) -> Result<CapsuleMemorySnapshot, crate::db::DbError> {
    let mut memories = Vec::new();
    for memory in conn.list_memories_for_retrieval(workspace_id, None, false)? {
        let tags = conn.get_memory_tags(&memory.id)?;
        memories.push(snapshot_item_from_memory(&memory, &tags));
    }
    let mut level_counts = BTreeMap::new();
    for memory in &memories {
        *level_counts.entry(memory.level.clone()).or_insert(0) += 1;
    }
    let valid_window = memory_snapshot_valid_window(&memories);
    memories.sort_by(|left, right| {
        snapshot_key(left)
            .cmp(&snapshot_key(right))
            .then_with(|| left.content_hash.cmp(&right.content_hash))
    });
    let content_hash_tree_root = memory_snapshot_tree_root(&memories);
    let memory_count = u64::try_from(memories.len()).unwrap_or(u64::MAX);
    Ok(CapsuleMemorySnapshot {
        captured_at: captured_at.to_owned(),
        memory_count,
        level_counts,
        content_hash_tree_root,
        valid_window,
        memories,
    })
}

fn snapshot_item_from_memory(
    memory: &crate::db::StoredMemory,
    tags: &[String],
) -> CapsuleMemorySnapshotItem {
    let mut tags_sorted = tags.to_vec();
    tags_sorted.sort();
    CapsuleMemorySnapshotItem {
        workspace_id: memory.workspace_id.clone(),
        id: memory.id.clone(),
        level: memory.level.clone(),
        created_at: memory.created_at.clone(),
        updated_at: memory.updated_at.clone(),
        content_hash: snapshot_memory_content_hash(memory, &tags_sorted),
        valid_from: memory.valid_from.clone(),
        valid_to: memory.valid_to.clone(),
    }
}

fn memory_snapshot_valid_window(
    memories: &[CapsuleMemorySnapshotItem],
) -> CapsuleMemoryValidWindow {
    let min_valid_from = memories
        .iter()
        .filter_map(|memory| memory.valid_from.clone())
        .min();
    let max_valid_to = memories
        .iter()
        .filter_map(|memory| memory.valid_to.clone())
        .max();
    CapsuleMemoryValidWindow {
        min_valid_from,
        max_valid_to,
    }
}

fn memory_snapshot_tree_root(memories: &[CapsuleMemorySnapshotItem]) -> String {
    let mut hasher = blake3::Hasher::new();
    for memory in memories {
        hash_snapshot_field(&mut hasher, "workspace_id", &memory.workspace_id);
        hash_snapshot_field(&mut hasher, "id", &memory.id);
        hash_snapshot_field(&mut hasher, "content_hash", &memory.content_hash);
    }
    let digest = hasher.finalize().to_hex();
    format!("blake3:{}", &digest.as_str()[..16])
}

fn snapshot_memory_content_hash(memory: &crate::db::StoredMemory, tags: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_snapshot_field(&mut hasher, "workspace_id", &memory.workspace_id);
    hash_snapshot_field(&mut hasher, "id", &memory.id);
    hash_snapshot_field(&mut hasher, "level", &memory.level);
    hash_snapshot_field(&mut hasher, "kind", &memory.kind);
    hash_snapshot_field(&mut hasher, "content", &memory.content);
    hash_snapshot_field(&mut hasher, "tags", &tags.join(","));
    let digest = hasher.finalize().to_hex();
    format!("blake3:{}", &digest.as_str()[..16])
}

fn hash_snapshot_field(hasher: &mut blake3::Hasher, field: &str, value: &str) {
    hasher.update(field.as_bytes());
    hasher.update(b"\0");
    hasher.update(value.len().to_string().as_bytes());
    hasher.update(b":");
    hasher.update(value.as_bytes());
    hasher.update(b"\n");
}

fn snapshot_key(memory: &CapsuleMemorySnapshotItem) -> (String, String) {
    (memory.workspace_id.clone(), memory.id.clone())
}

fn snapshot_by_key(
    snapshot: &CapsuleMemorySnapshot,
) -> BTreeMap<(String, String), &CapsuleMemorySnapshotItem> {
    snapshot
        .memories
        .iter()
        .map(|memory| (snapshot_key(memory), memory))
        .collect()
}

fn active_snapshot_keys(
    snapshot: &CapsuleMemorySnapshot,
    as_of: &DateTime<Utc>,
) -> BTreeSet<(String, String)> {
    snapshot
        .memories
        .iter()
        .filter(|memory| {
            memory
                .valid_to
                .as_deref()
                .and_then(parse_rfc3339_timestamp)
                .is_none_or(|valid_to| &valid_to > as_of)
        })
        .map(snapshot_key)
        .collect()
}

fn snapshot_content_drift_score(
    captured_snapshot: &CapsuleMemorySnapshot,
    captured_at: &DateTime<Utc>,
    current_snapshot: &CapsuleMemorySnapshot,
    computed_at: &DateTime<Utc>,
) -> f64 {
    let captured_keys = active_snapshot_keys(captured_snapshot, captured_at);
    let current_keys = active_snapshot_keys(current_snapshot, computed_at);
    let union_count = captured_keys.union(&current_keys).count();
    if union_count == 0 {
        return 0.0;
    }
    let intersection_count = captured_keys.intersection(&current_keys).count();
    let score = 1.0 - (intersection_count as f64 / union_count as f64);
    (score * 1_000_000.0).round() / 1_000_000.0
}

/// Render the ready-to-prepend markdown body for `ee handoff resume`.
/// Same project-wide layout as the A4 pack.text contract: H1 title,
/// optional summary paragraph, then ## sections in a stable order:
/// objective, next actions, recent decisions, selected memories,
/// blockers. Empty sections are skipped (no "No X recorded" stubs in
/// the prompt — that would waste the next agent's tokens).
fn render_resume_prompt_fragment(report: &ResumeReport) -> ResumePromptFragment {
    let mut body = String::new();
    body.push_str(&format!("# Resumed Session: {}\n\n", report.capsule_id));

    if let Some(workspace) = &report.workspace {
        body.push_str(&format!("**Workspace:** `{}`\n\n", workspace));
    }
    if !matches!(report.workspace_mismatch, WorkspaceMismatchSeverity::None) {
        body.push_str(&format!(
            "**Workspace mismatch:** `{}` — see degradations below before relying on memory IDs.\n\n",
            report.workspace_mismatch.as_str()
        ));
    }

    if let Some(objective) = &report.current_objective {
        if !objective.is_empty() {
            body.push_str("## Current Objective\n\n");
            body.push_str(objective);
            body.push_str("\n\n");
        }
    }

    if !report.next_actions.is_empty() {
        body.push_str("## Next Actions\n\n");
        for (idx, action) in report.next_actions.iter().enumerate() {
            body.push_str(&format!("{}. {}\n", idx + 1, action.description));
            if !action.reason.is_empty() {
                body.push_str(&format!("   - *{}*\n", action.reason));
            }
        }
        body.push('\n');
    }

    if !report.recent_decisions.is_empty() {
        body.push_str("## Recent Decisions\n\n");
        for decision in &report.recent_decisions {
            body.push_str(&format!("- {decision}\n"));
        }
        body.push('\n');
    }

    if !report.selected_memories.is_empty() {
        body.push_str("## Selected Memories\n\n");
        for memory in &report.selected_memories {
            body.push_str(&format!("- `{}` — {}\n", memory.id, memory.reason));
        }
        body.push('\n');
    }

    if !report.blockers.is_empty() {
        body.push_str("## Blockers\n\n");
        for blocker in &report.blockers {
            body.push_str(&format!("- {}\n", blocker.description));
        }
        body.push('\n');
    }

    if !report.degradations.is_empty() {
        body.push_str("## Degradations\n\n");
        for degradation in &report.degradations {
            body.push_str(&format!(
                "- **{}** {}\n",
                degradation.code, degradation.message
            ));
        }
        body.push('\n');
    }

    // Token estimate: conservative chars/4 to match A4's convention.
    // Saturating cast guards the upper bound; bodies in the wild are
    // measured in low thousands of chars.
    let estimated_tokens = u32::try_from(body.len() / 4).unwrap_or(u32::MAX);
    let digest = blake3::hash(body.as_bytes()).to_hex();
    let hash = format!("blake3:{}", &digest.as_str()[..16]);

    ResumePromptFragment {
        text: body,
        estimated_tokens,
        hash,
    }
}

/// Compare two workspace IDs ignoring trivial cosmetic differences
/// (leading/trailing whitespace, case). The IDs are deterministic
/// BLAKE3-derived ULIDs in practice; this helper exists so a future
/// change to workspace ID format can centralize the comparison.
fn workspace_ids_match(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Compute the [`WorkspaceIdentity`] that the producer side embeds in
/// a handoff capsule (M2 / bd-17c65.13.3). Best-effort: when the
/// workspace path can't be canonicalized (e.g. it doesn't exist yet
/// for dry-run preview), the lexical path is used instead. The
/// fingerprint is always computable.
#[must_use]
pub fn compute_workspace_identity_for_capsule(workspace: &Path) -> WorkspaceIdentity {
    let canonical_root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let fingerprint = crate::config::workspace_fingerprint(&canonical_root);
    let scope = crate::config::derive_workspace_scope(&canonical_root);
    WorkspaceIdentity {
        fingerprint,
        canonical_root: canonical_root.to_string_lossy().into_owned(),
        scope_kind: scope.kind.as_str().to_owned(),
        repository_fingerprint: scope.repository_fingerprint.clone(),
    }
}

/// Compute a deterministic workspace_state_hash over the memory set in
/// `database_path` (bead bd-1xkxi, M3 follow-up). Hash is BLAKE3 over
/// the sorted canonical projection of every non-tombstoned memory in
/// every workspace — `level;kind;content;sorted_tags` per row. Same
/// projection scheme L2 uses for backup round-trip determinism, so a
/// capsule embedding this hash and an L2 backup of the same workspace
/// will land on the same fingerprint.
///
/// Returns `None` when the DB can't be opened (e.g. the workspace
/// hasn't been initialized yet). The read never creates or migrates a
/// database. Capsule producers bind to one workspace using the shared
/// configured-store snapshot instead of this whole-database helper.
#[must_use]
pub fn compute_workspace_state_hash(database_path: &Path) -> Option<String> {
    let conn = DbConnection::open_file_read_only(database_path).ok()?;
    conn.begin_read_snapshot().ok()?;
    let workspaces = conn
        .list_workspaces()
        .ok()?
        .into_iter()
        .map(|workspace| workspace.id)
        .collect::<Vec<_>>();
    let hash = workspace_state_hash_in_snapshot(&conn, &workspaces).ok()?;
    conn.rollback_read_snapshot().ok()?;
    Some(hash)
}

fn workspace_state_hash_in_snapshot(
    conn: &DbConnection,
    workspace_ids: &[String],
) -> Result<String, crate::db::DbError> {
    let mut projections: Vec<String> = Vec::new();
    for workspace_id in workspace_ids {
        let memories = conn.list_memories(workspace_id, None, false)?;
        for memory in memories {
            let tags = conn.get_memory_tags(&memory.id)?;
            let mut tags_sorted: Vec<String> = tags;
            tags_sorted.sort();
            projections.push(format!(
                "level={};kind={};content={};tags={}",
                memory.level,
                memory.kind,
                memory.content,
                tags_sorted.join(",")
            ));
        }
    }
    projections.sort();
    let joined = projections.join("\n");
    let digest = blake3::hash(joined.as_bytes()).to_hex();
    Ok(format!("blake3:{}", &digest.as_str()[..16]))
}

/// Resolve a [`WorkspaceIdentity`] for a path that the resume-side
/// caller wants to bind to. Mirrors
/// [`compute_workspace_identity_for_capsule`] but lives here so the
/// asymmetry between producer/consumer code paths stays explicit.
#[must_use]
pub fn resolve_bound_workspace_identity(workspace: &Path) -> WorkspaceIdentity {
    compute_workspace_identity_for_capsule(workspace)
}

fn find_latest_capsule(workspace: &Path) -> Result<PathBuf, DomainError> {
    let ee_dir = workspace.join(".ee");
    reject_existing_symlink_component(&ee_dir, "handoff workspace directory")?;
    match fs::symlink_metadata(&ee_dir) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(DomainError::Storage {
                message: format!(
                    "Refusing to scan handoff workspace directory from non-directory path: {}",
                    ee_dir.display()
                ),
                repair: Some(
                    "Run ee init to recreate the workspace metadata directory.".to_owned(),
                ),
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(DomainError::Storage {
                message: "No .ee directory found in workspace.".to_owned(),
                repair: Some("Run ee init to initialize the workspace.".to_owned()),
            });
        }
        Err(error) => {
            return Err(DomainError::Storage {
                message: format!(
                    "Failed to inspect handoff workspace directory {}: {error}",
                    ee_dir.display()
                ),
                repair: Some(format!("Check permissions for {}", ee_dir.display())),
            });
        }
    }

    let handoffs_dir = ee_dir.join("handoffs");
    reject_existing_symlink_component(&handoffs_dir, "handoff discovery directory")?;
    match fs::symlink_metadata(&handoffs_dir) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(DomainError::Storage {
                message: format!(
                    "Refusing to scan handoff discovery directory from non-directory path: {}",
                    handoffs_dir.display()
                ),
                repair: Some(
                    "Use a real .ee/handoffs directory, or pass an explicit capsule path."
                        .to_owned(),
                ),
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(DomainError::Storage {
                message: "No handoffs directory found.".to_owned(),
                repair: Some("Create a handoff capsule first with ee handoff create.".to_owned()),
            });
        }
        Err(error) => {
            return Err(DomainError::Storage {
                message: format!(
                    "Failed to inspect handoff discovery directory {}: {error}",
                    handoffs_dir.display()
                ),
                repair: Some(format!("Check permissions for {}", handoffs_dir.display())),
            });
        }
    }

    let mut latest: Option<(std::time::SystemTime, PathBuf)> = None;

    let entries = fs::read_dir(&handoffs_dir).map_err(|error| DomainError::Storage {
        message: format!(
            "Failed to scan handoff discovery directory {}: {error}",
            handoffs_dir.display()
        ),
        repair: Some(format!("Check permissions for {}", handoffs_dir.display())),
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to read handoff discovery entry in {}: {error}",
                handoffs_dir.display()
            ),
            repair: Some(format!("Check permissions for {}", handoffs_dir.display())),
        })?;
        let path = entry.path();
        if !path.extension().is_some_and(|e| e == "json") {
            continue;
        }
        reject_existing_symlink_component(&path, "handoff capsule")?;
        let metadata = fs::symlink_metadata(&path).map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to inspect handoff capsule candidate {}: {error}",
                path.display()
            ),
            repair: Some(format!("Check permissions for {}", path.display())),
        })?;
        if !metadata.file_type().is_file() {
            return Err(DomainError::Storage {
                message: format!(
                    "Refusing to consider non-regular handoff capsule candidate: {}",
                    path.display()
                ),
                repair: Some(
                    "Keep only regular .json capsule files in .ee/handoffs, or pass an explicit capsule path."
                        .to_owned(),
                ),
            });
        }
        let modified = metadata.modified().map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to inspect handoff capsule timestamp {}: {error}",
                path.display()
            ),
            repair: Some(format!("Check permissions for {}", path.display())),
        })?;
        match &latest {
            None => latest = Some((modified, path)),
            Some((prev_time, _)) if modified > *prev_time => latest = Some((modified, path)),
            Some((prev_time, prev_path)) if modified == *prev_time && path > *prev_path => {
                latest = Some((modified, path));
            }
            _ => {}
        }
    }

    latest
        .map(|(_, path)| path)
        .ok_or_else(|| DomainError::Storage {
            message: "No handoff capsules found.".to_owned(),
            repair: Some("Create a handoff capsule first with ee handoff create.".to_owned()),
        })
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::*;

    type TestResult = Result<(), String>;

    fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }

    fn ensure_equal<T: Debug + PartialEq>(actual: &T, expected: &T, context: &str) -> TestResult {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{context}: expected {expected:?}, got {actual:?}"))
        }
    }

    fn repo_tempdir() -> Result<tempfile::TempDir, String> {
        tempfile::Builder::new()
            .prefix("ee-handoff-test-")
            .tempdir()
            .map_err(|error| error.to_string())
    }

    /// Plants `link -> target` the way an attacker would: owned by an unprivileged user.
    /// `reject_existing_symlink_component` deliberately follows ROOT-owned links (system links
    /// such as macOS `/tmp`), so under root, as on the RCH workers, a plain `symlink` plants a
    /// link production rightly trusts and the rejection these tests pin never runs.
    #[cfg(unix)]
    fn plant_symlink(target: &Path, link: &Path) -> TestResult {
        use std::os::unix::fs::MetadataExt as _;
        const UNPRIVILEGED: u32 = 65_534;
        std::os::unix::fs::symlink(target, link).map_err(|error| error.to_string())?;
        let owner = fs::symlink_metadata(link)
            .map_err(|error| error.to_string())?
            .uid();
        if owner == 0 {
            std::os::unix::fs::lchown(link, Some(UNPRIVILEGED), Some(UNPRIVILEGED)).map_err(
                |error| format!("give {} an unprivileged owner: {error}", link.display()),
            )?;
        }
        Ok(())
    }

    fn init_test_audit_db(workspace: &Path) -> Result<DbConnection, String> {
        let db_path = workspace.join(".ee").join("ee.db");
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let conn = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        Ok(conn)
    }

    fn seed_handoff_workspace(
        connection: &DbConnection,
        workspace: &Path,
        number: u128,
    ) -> Result<String, String> {
        let workspace_id = crate::core::workspace::stable_workspace_id(workspace);
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        let memory_id =
            crate::models::MemoryId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        connection
            .insert_memory(
                &memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id,
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: format!("Workspace handoff evidence {number}"),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.5,
                    importance: 0.5,
                    provenance_uri: Some("manual://handoff-tests".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: vec!["handoff".to_owned()],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(memory_id)
    }

    #[test]
    fn configured_handoff_snapshot_and_audits_exclude_other_workspaces_and_default_store()
    -> TestResult {
        let dir = repo_tempdir()?;
        let workspace = fs::canonicalize(dir.path()).map_err(|error| error.to_string())?;
        init_test_audit_db(&workspace)?
            .close()
            .map_err(|error| error.to_string())?;
        let default_database = workspace.join(".ee/ee.db");
        let default_before = fs::read(&default_database).map_err(|error| error.to_string())?;
        let database = workspace.join("selected.db");
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let local_id = seed_handoff_workspace(&connection, &workspace, 9101)?;
        let foreign_id = seed_handoff_workspace(&connection, &workspace.join("foreign"), 9102)?;
        connection.close().map_err(|error| error.to_string())?;
        let _user_cfg = crate::core::config_surface::install_test_user_config(
            &workspace,
            "[storage]\ndatabase_path = 'selected.db'\n",
        )
        .map_err(|error| error.to_string())?;

        let capsule_path = create_test_capsule(&workspace, false, None)?;
        let capsule_bytes = fs::read_to_string(&capsule_path).map_err(|error| error.to_string())?;
        let capsule: serde_json::Value =
            serde_json::from_str(&capsule_bytes).map_err(|error| error.to_string())?;
        let snapshot: CapsuleMemorySnapshot =
            serde_json::from_value(capsule["memory_snapshot"].clone())
                .map_err(|error| error.to_string())?;
        assert_eq!(snapshot.memory_count, 1);
        assert_eq!(snapshot.memories[0].id, local_id);
        let state = capture_handoff_memory_state(&workspace, &snapshot.captured_at)
            .map_err(|error| error.message())?;
        assert_eq!(state.1, Some(snapshot));
        assert_eq!(capsule["workspace_state_hash"].as_str(), state.0.as_deref());
        let options = ResumeOptions {
            path: capsule_path.clone(),
            workspace: workspace.clone(),
            require_fresh: true,
            ..Default::default()
        };
        resume_handoff(&options).map_err(|error| error.message())?;

        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection
            .add_memory_tags(&foreign_id, &["foreign-change".to_owned()])
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        let after_foreign = resume_handoff(&options).map_err(|error| error.message())?;
        assert!(
            after_foreign
                .stale_snapshot
                .is_some_and(|state| !state.drift_detected)
        );
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection
            .add_memory_tags(&local_id, &["reviewed-change".to_owned()])
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        assert!(matches!(
            resume_handoff(&options),
            Err(DomainError::UnsatisfiedDegradedMode { .. })
        ));

        let audit_id = record_handoff_insecure_load_audit(
            &workspace,
            &capsule_path,
            &capsule_bytes,
            "configured-handoff",
        )
        .map_err(|error| error.message())?;
        let connection =
            DbConnection::open_file_read_only(&database).map_err(|error| error.to_string())?;
        let audits = connection
            .list_audit_by_action(audit_actions::HANDOFF_INSECURE_LOAD, None)
            .map_err(|error| error.to_string())?;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].id, audit_id);
        connection.close().map_err(|error| error.to_string())?;
        assert_eq!(
            default_before,
            fs::read(default_database).map_err(|error| error.to_string())?
        );
        Ok(())
    }

    #[test]
    fn missing_configured_handoff_source_is_stale_and_invalid_configuration_never_falls_back()
    -> TestResult {
        let dir = repo_tempdir()?;
        let workspace = fs::canonicalize(dir.path()).map_err(|error| error.to_string())?;
        let connection = init_test_audit_db(&workspace)?;
        seed_handoff_workspace(&connection, &workspace, 9201)?;
        connection.close().map_err(|error| error.to_string())?;
        let capsule_path = create_test_capsule(&workspace, false, None)?;
        let database = workspace.join(".ee/ee.db");
        let before = fs::read(&database).map_err(|error| error.to_string())?;
        let _missing_cfg = crate::core::config_surface::install_test_user_config(
            &workspace,
            "[storage]\ndatabase_path = 'missing.db'\n",
        )
        .map_err(|error| error.to_string())?;
        let options = ResumeOptions {
            path: capsule_path,
            workspace: workspace.clone(),
            ..Default::default()
        };
        let resumed = resume_handoff(&options).map_err(|error| error.message())?;
        let stale = resumed
            .stale_snapshot
            .ok_or("missing stale source report")?;
        assert!(stale.drift_detected);
        assert!(stale.captured_state_hash.is_some());
        assert!(stale.current_state_hash.is_none());
        assert!(!stale.repair_hints.is_empty());
        assert!(
            resumed
                .degradations
                .iter()
                .any(|item| item.code == HANDOFF_SNAPSHOT_STALE_CODE)
        );
        assert!(matches!(
            resume_handoff(&ResumeOptions {
                require_fresh: true,
                ..options.clone()
            }),
            Err(DomainError::UnsatisfiedDegradedMode { .. })
        ));
        assert!(!workspace.join("missing.db").exists());

        // Older producers could capture a snapshot while the separate hash
        // read failed. That measured source must also remain unavailable.
        let mut snapshot_only: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(&options.path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        snapshot_only["workspace_state_hash"] = serde_json::Value::Null;
        let snapshot_only_state = compute_stale_snapshot_state(&snapshot_only, &workspace)
            .map_err(|error| error.message())?
            .ok_or("missing snapshot-only stale report")?;
        assert!(snapshot_only_state.drift_detected);
        assert!(snapshot_only_state.captured_state_hash.is_none());
        assert!(snapshot_only_state.current_state_hash.is_none());
        assert!(
            stale_threshold_breach(&snapshot_only_state, &HandoffStaleThresholds::default())
                .is_some()
        );

        for configuration in ["[storage]\ndatabase_path = ''\n", "[storage\n"] {
            let _invalid_cfg =
                crate::core::config_surface::install_test_user_config(&workspace, configuration)
                    .map_err(|error| error.to_string())?;
            assert!(matches!(
                resume_handoff(&options),
                Err(DomainError::Configuration { .. })
            ));
        }
        assert_eq!(
            before,
            fs::read(database).map_err(|error| error.to_string())?
        );
        Ok(())
    }

    #[test]
    fn handoff_snapshot_reads_do_not_create_a_store_or_adopt_a_foreign_local_binding() -> TestResult
    {
        let dir = repo_tempdir()?;
        let workspace = fs::canonicalize(dir.path()).map_err(|error| error.to_string())?;
        fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let database = workspace.join(".ee/ee.db");
        assert!(compute_workspace_state_hash(&database).is_none());
        assert_eq!(
            capture_handoff_memory_state(&workspace, "2026-01-01T00:00:00Z")
                .map_err(|error| error.message())?,
            (None, None)
        );
        assert!(!database.exists());

        let connection = init_test_audit_db(&workspace)?;
        seed_handoff_workspace(&connection, &workspace.join("foreign"), 9301)?;
        connection.close().map_err(|error| error.to_string())?;
        let before = fs::read(&database).map_err(|error| error.to_string())?;
        assert!(matches!(
            capture_handoff_memory_state(&workspace, "2026-01-01T00:00:00Z"),
            Err(DomainError::WorkspaceIdentityMismatch { .. })
        ));
        assert_eq!(
            before,
            fs::read(database).map_err(|error| error.to_string())?
        );
        Ok(())
    }

    fn ensure_symlink_error<T: Debug>(result: Result<T, DomainError>, context: &str) -> TestResult {
        match result {
            Ok(value) => Err(format!("{context}: expected symlink error, got {value:?}")),
            Err(error) => ensure(
                // Root-owned ancestors can bypass the ancestor permission
                // walk; the leaf metadata check still rejects the symlink.
                error.message().contains("symlink") || error.message().contains("non-regular path"),
                format!("{context}: expected symlink error, got {}", error.message()),
            ),
        }
    }

    fn expect_domain_error<T: Debug>(
        result: Result<T, DomainError>,
        context: &str,
    ) -> Result<DomainError, String> {
        match result {
            Ok(value) => Err(format!("{context}: expected error, got {value:?}")),
            Err(error) => Ok(error),
        }
    }

    fn init_handoff_discovery_dir(workspace: &Path) -> Result<PathBuf, String> {
        let handoffs_dir = workspace.join(".ee").join("handoffs");
        fs::create_dir_all(&handoffs_dir).map_err(|error| error.to_string())?;
        Ok(handoffs_dir)
    }

    #[test]
    fn capsule_profile_has_stable_string_representation() -> TestResult {
        ensure_equal(&CapsuleProfile::Compact.as_str(), &"compact", "compact")?;
        ensure_equal(&CapsuleProfile::Resume.as_str(), &"resume", "resume")?;
        ensure_equal(&CapsuleProfile::Handoff.as_str(), &"handoff", "handoff")
    }

    #[test]
    fn handoff_stale_thresholds_read_workspace_config() -> TestResult {
        let temp = repo_tempdir()?;
        let config_dir = temp.path().join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        fs::write(
            config_dir.join("config.toml"),
            r#"
[handoff.stale_threshold]
memories_added = 7
any_expired_in_pack = false
content_drift_score = 0.25
memories_revised = 3
"#,
        )
        .map_err(|error| error.to_string())?;

        let thresholds = handoff_stale_thresholds_for_workspace(temp.path());
        ensure_equal(&thresholds.memories_added, &7, "memories added threshold")?;
        ensure_equal(&thresholds.any_expired_in_pack, &false, "expired threshold")?;
        ensure_equal(
            &thresholds.content_drift_score,
            &0.25,
            "content drift threshold",
        )?;
        ensure_equal(
            &thresholds.memories_revised,
            &3,
            "memories revised threshold",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_stale_thresholds_ignore_symlinked_workspace_config() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = repo_tempdir()?;
        let outside = repo_tempdir()?;
        fs::create_dir_all(temp.path().join(".ee")).map_err(|error| error.to_string())?;
        fs::write(
            outside.path().join("config.toml"),
            "[handoff.stale_threshold]\nmemories_added = 1\n",
        )
        .map_err(|error| error.to_string())?;
        symlink(
            outside.path().join("config.toml"),
            temp.path().join(".ee").join("config.toml"),
        )
        .map_err(|error| error.to_string())?;

        ensure_equal(
            &handoff_stale_thresholds_for_workspace(temp.path()),
            &HandoffStaleThresholds::default(),
            "symlinked handoff config falls back to defaults",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_stale_thresholds_ignore_symlinked_workspace_config_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = repo_tempdir()?;
        let outside = repo_tempdir()?;
        fs::write(
            outside.path().join("config.toml"),
            "[handoff.stale_threshold]\nmemories_added = 1\n",
        )
        .map_err(|error| error.to_string())?;
        symlink(outside.path(), temp.path().join(".ee")).map_err(|error| error.to_string())?;

        ensure_equal(
            &handoff_stale_thresholds_for_workspace(temp.path()),
            &HandoffStaleThresholds::default(),
            "symlinked handoff config parent falls back to defaults",
        )
    }

    #[test]
    fn capsule_profile_parses_from_string() -> TestResult {
        ensure_equal(
            &CapsuleProfile::parse("compact"),
            &Some(CapsuleProfile::Compact),
            "compact",
        )?;
        ensure_equal(
            &CapsuleProfile::parse("resume"),
            &Some(CapsuleProfile::Resume),
            "resume",
        )?;
        ensure_equal(
            &CapsuleProfile::parse("handoff"),
            &Some(CapsuleProfile::Handoff),
            "handoff",
        )?;
        ensure_equal(
            &CapsuleProfile::parse(" Resume "),
            &Some(CapsuleProfile::Resume),
            "trimmed mixed case resume",
        )?;
        ensure_equal(
            &CapsuleProfile::parse("HANDOFF"),
            &Some(CapsuleProfile::Handoff),
            "uppercase handoff",
        )?;
        ensure_equal(&CapsuleProfile::parse("invalid"), &None, "invalid")
    }

    #[test]
    fn capsule_profile_controls_section_count() -> TestResult {
        ensure(
            CapsuleProfile::Compact.max_sections() < CapsuleProfile::Resume.max_sections(),
            "compact < resume",
        )?;
        ensure(
            CapsuleProfile::Resume.max_sections() < CapsuleProfile::Handoff.max_sections(),
            "resume < handoff",
        )
    }

    #[test]
    fn canonical_capsule_hash_ignores_registered_and_value_dependent_volatiles() -> TestResult {
        let stable_section = serde_json::json!({
            "id": "objective",
            "title": "Current Objective",
            "content": "Continue deterministic handoff work.",
        });
        let first = serde_json::json!({
            "schema": HANDOFF_CAPSULE_SCHEMA_V1,
            "capsule_id": "cap_first",
            "created_at": "2026-05-16T00:00:00Z",
            "integrity": {"hmac": "secret-one", "hmacPrefix": "aaa"},
            "swarm_brief_summary": {"hostname": "agent-host-a", "generatedAt": "now"},
            "swarm_incident_summary": {"summaryHash": "blake3:first", "status": "clean"},
            "swarm_replay_summary": {"summaryHash": "blake3:replay-first", "status": "available"},
            "environment_attestation_summary": {"summaryHash": "blake3:attestation-first", "verdict": "safe_to_claim"},
            "memory_snapshot": {"captured_at": "2026-05-16T00:00:00Z", "memory_count": 0},
            "sections": [
                stable_section.clone(),
                {
                    "id": "swarm_brief_summary",
                    "title": "Swarm Brief Summary",
                    "content": "host-specific diagnostic body A",
                    "evidence_ids": ["evidence-a"],
                    "token_estimate": 99,
                },
                {
                    "id": "swarm_incident_summary",
                    "title": "Swarm Incident Summary",
                    "content": "path-specific incident body A",
                    "evidence_ids": ["incident-a"],
                    "token_estimate": 7,
                },
                {
                    "id": "swarm_replay_summary",
                    "title": "Swarm Replay Summary",
                    "content": "path-specific replay body A",
                    "evidence_ids": ["replay-a"],
                    "token_estimate": 11,
                },
                {
                    "id": "environment_attestation_summary",
                    "title": "Environment Attestation Summary",
                    "content": "host-specific attestation body A",
                    "evidence_ids": ["attestation-a"],
                    "token_estimate": 13,
                }
            ]
        });
        let second = serde_json::json!({
            "schema": HANDOFF_CAPSULE_SCHEMA_V1,
            "capsule_id": "cap_second",
            "created_at": "2026-05-16T00:01:00Z",
            "integrity": {"hmac": "secret-two", "hmacPrefix": "bbb"},
            "swarm_brief_summary": {"hostname": "agent-host-b", "generatedAt": "later"},
            "swarm_incident_summary": {"summaryHash": "blake3:second", "status": "degraded"},
            "swarm_replay_summary": {"summaryHash": "blake3:replay-second", "status": "degraded"},
            "environment_attestation_summary": {"summaryHash": "blake3:attestation-second", "verdict": "proof_environment_blocked"},
            "memory_snapshot": {"captured_at": "2026-05-16T00:01:00Z", "memory_count": 0},
            "sections": [
                stable_section,
                {
                    "id": "swarm_brief_summary",
                    "title": "Swarm Brief Summary",
                    "content": "host-specific diagnostic body B",
                    "evidence_ids": ["evidence-b"],
                    "token_estimate": 5,
                },
                {
                    "id": "swarm_incident_summary",
                    "title": "Swarm Incident Summary",
                    "content": "path-specific incident body B",
                    "evidence_ids": ["incident-b"],
                    "token_estimate": 17,
                },
                {
                    "id": "swarm_replay_summary",
                    "title": "Swarm Replay Summary",
                    "content": "path-specific replay body B",
                    "evidence_ids": ["replay-b"],
                    "token_estimate": 23,
                },
                {
                    "id": "environment_attestation_summary",
                    "title": "Environment Attestation Summary",
                    "content": "host-specific attestation body B",
                    "evidence_ids": ["attestation-b"],
                    "token_estimate": 29,
                }
            ]
        });

        let first_hash = compute_canonical_capsule_hash(&first);
        let second_hash = compute_canonical_capsule_hash(&second);
        ensure_equal(
            &first_hash,
            &second_hash,
            "volatile capsule fields do not affect canonical hash",
        )?;

        let changed = serde_json::json!({
            "schema": HANDOFF_CAPSULE_SCHEMA_V1,
            "capsule_id": "cap_third",
            "created_at": "2026-05-16T00:02:00Z",
            "integrity": {"hmac": "secret-three", "hmacPrefix": "ccc"},
            "sections": [
                {
                    "id": "objective",
                    "title": "Current Objective",
                    "content": "A durable section changed.",
                }
            ]
        });
        ensure(
            first_hash != compute_canonical_capsule_hash(&changed),
            "durable capsule content still affects canonical hash",
        )
    }

    #[test]
    fn evidence_confidence_has_stable_string_representation() -> TestResult {
        ensure_equal(
            &EvidenceConfidence::Verified.as_str(),
            &"verified",
            "verified",
        )?;
        ensure_equal(
            &EvidenceConfidence::Inferred.as_str(),
            &"inferred",
            "inferred",
        )?;
        ensure_equal(&EvidenceConfidence::Stale.as_str(), &"stale", "stale")?;
        ensure_equal(&EvidenceConfidence::Unknown.as_str(), &"unknown", "unknown")
    }

    #[test]
    fn capsule_section_builder_works() -> TestResult {
        let section = CapsuleSection::new("test", "Test Section")
            .with_content("Some content here")
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(vec!["ev_1".to_owned()]);

        ensure_equal(&section.id, &"test".to_owned(), "id")?;
        ensure_equal(&section.title, &"Test Section".to_owned(), "title")?;
        ensure_equal(
            &section.confidence,
            &EvidenceConfidence::Verified,
            "confidence",
        )?;
        ensure(
            section.token_estimate > 0,
            "token estimate should be positive",
        )?;
        ensure_equal(&section.evidence_ids.len(), &1, "evidence count")
    }

    #[test]
    fn next_action_builder_works() -> TestResult {
        let action = NextAction::new(1, "Do something")
            .with_command("ee status")
            .with_reason("Because.");

        ensure_equal(&action.priority, &1, "priority")?;
        ensure_equal(
            &action.description,
            &"Do something".to_owned(),
            "description",
        )?;
        ensure_equal(
            &action.suggested_command,
            &Some("ee status".to_owned()),
            "command",
        )?;
        ensure_equal(&action.reason, &"Because.".to_owned(), "reason")
    }

    #[test]
    fn blocker_builder_works() -> TestResult {
        let blocker = Blocker::new("block_1", "Something is blocking")
            .with_resolution("Fix it")
            .hard();

        ensure_equal(&blocker.id, &"block_1".to_owned(), "id")?;
        ensure_equal(&blocker.hard, &true, "hard")?;
        ensure_equal(
            &blocker.resolution,
            &Some("Fix it".to_owned()),
            "resolution",
        )
    }

    #[test]
    fn preview_report_uses_correct_schema() -> TestResult {
        let report = PreviewReport::new(PathBuf::from("."), CapsuleProfile::Resume);
        ensure_equal(
            &report.schema,
            &HANDOFF_PREVIEW_SCHEMA_V1.to_owned(),
            "schema",
        )
    }

    #[test]
    fn create_report_uses_correct_schema() -> TestResult {
        let report = CreateReport::new(
            "test".to_owned(),
            PathBuf::from("."),
            PathBuf::from("out.json"),
        );
        ensure_equal(
            &report.schema,
            &HANDOFF_CREATE_SCHEMA_V1.to_owned(),
            "schema",
        )
    }

    #[test]
    fn handoff_reservation_evidence_reads_the_default_snapshot_and_its_binding() -> TestResult {
        // GH#80: capsules reported Agent Mail `not_configured` and zero
        // reservations while a matching snapshot sat at the documented default.
        use super::super::swarm_brief::{
            SwarmBriefCommandError, SwarmBriefCommandOutput, SwarmBriefCommandRunner,
        };
        struct NoTools;
        impl SwarmBriefCommandRunner for NoTools {
            fn run(
                &self,
                program: &str,
                _args: &[&str],
                _cwd: &Path,
                _timeout_ms: u64,
            ) -> Result<SwarmBriefCommandOutput, SwarmBriefCommandError> {
                Err(SwarmBriefCommandError::Unavailable(format!(
                    "{program} is not part of this fixture"
                )))
            }
        }
        fn write_snapshot(path: &Path, project_key: &str) -> Result<(), String> {
            let schema: serde_json::Value = serde_json::from_str(include_str!(
                "../../docs/schemas/swarm/ee.agent_mail.snapshot.v1.json"
            ))
            .map_err(|error| error.to_string())?;
            let mut value = schema
                .pointer("/examples/0")
                .cloned()
                .ok_or("the snapshot schema keeps its v1 example")?;
            let now = chrono::Utc::now();
            value["generated_at"] = serde_json::json!(now.to_rfc3339());
            value["project_key"] = serde_json::json!(project_key);
            value["file_reservations"][0]["expires_ts"] =
                serde_json::json!((now + chrono::Duration::hours(1)).to_rfc3339());
            std::fs::create_dir_all(path.parent().ok_or("snapshot parent")?)
                .map_err(|error| error.to_string())?;
            std::fs::write(
                path,
                serde_json::to_vec(&value).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())
        }

        fn evidence(section: &CapsuleSection) -> Result<serde_json::Value, String> {
            serde_json::from_str(&section.content).map_err(|error| error.to_string())
        }

        let dir = repo_tempdir()?;
        let workspace = dir.path().join("checkout");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        let default_snapshot = workspace.join(".ee").join("agent-mail-snapshot.json");
        let own_key = agent_mail_snapshot_project_key_for_workspace(&workspace)?;

        write_snapshot(&default_snapshot, &own_key)?;
        let (brief, _, section) = collect_handoff_coordination_summaries(
            &workspace,
            500,
            &HandoffAgentMailOptions::default(),
            &NoTools,
        );
        ensure_equal(
            &section.confidence,
            &EvidenceConfidence::Verified,
            "a matching default snapshot is verified evidence",
        )?;
        let content = evidence(&section)?;
        ensure_equal(
            &content["currentReservationCount"],
            &serde_json::json!(1),
            "the active reservation is counted",
        )?;
        ensure_equal(
            &content["snapshotInput"],
            &serde_json::json!("workspace_default"),
            "snapshot input",
        )?;
        ensure_equal(
            &brief.pointer("/counts/activeReservationCount").cloned(),
            &Some(serde_json::json!(1)),
            "swarm summary count",
        )?;

        // A mail project registered at another path is not silently adopted...
        let mail_project = dir.path().join("mail-project");
        fs::create_dir_all(&mail_project).map_err(|error| error.to_string())?;
        let shared_key = agent_mail_snapshot_project_key_for_workspace(&mail_project)?;
        write_snapshot(&default_snapshot, &shared_key)?;
        let (_, _, section) = collect_handoff_coordination_summaries(
            &workspace,
            500,
            &HandoffAgentMailOptions::default(),
            &NoTools,
        );
        ensure_equal(
            &section.confidence,
            &EvidenceConfidence::Unknown,
            "another project's snapshot is unverified",
        )?;
        ensure_equal(
            &evidence(&section)?["currentReservationCount"],
            &serde_json::Value::Null,
            "unverified evidence is unknown, not zero",
        )?;

        // ...but an explicit binding to that project accepts it.
        let bound = HandoffAgentMailOptions {
            snapshot: None,
            project_key: Some(shared_key),
        };
        let (_, _, section) =
            collect_handoff_coordination_summaries(&workspace, 500, &bound, &NoTools);
        ensure_equal(
            &section.confidence,
            &EvidenceConfidence::Verified,
            "an explicitly bound shared project is verified",
        )?;
        let content = evidence(&section)?;
        ensure_equal(
            &content["currentReservationCount"],
            &serde_json::json!(1),
            "bound reservation count",
        )?;
        ensure_equal(
            &content["binding"],
            &serde_json::json!("explicit_project_key"),
            "binding method",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_coordination_collects_once_with_real_git_and_bounded_optional_process() -> TestResult
    {
        use super::super::swarm_brief::{
            SwarmBriefCommandError, SwarmBriefCommandOutput, SwarmBriefCommandRunner,
        };
        use std::cell::RefCell;
        struct ObservedRunner {
            calls: RefCell<Vec<(String, Vec<String>, u64)>>,
        }
        impl SwarmBriefCommandRunner for ObservedRunner {
            fn run(
                &self,
                program: &str,
                args: &[&str],
                cwd: &Path,
                timeout_ms: u64,
            ) -> Result<SwarmBriefCommandOutput, SwarmBriefCommandError> {
                self.calls.borrow_mut().push((
                    program.to_owned(),
                    args.iter().map(|arg| (*arg).to_owned()).collect(),
                    timeout_ms,
                ));
                if program == "am" {
                    // Handoff no longer spawns `am` (see the zero-call assertion below). If a
                    // change brings the spawn back, this hangs it so the watchdog is exercised.
                    SystemSwarmBriefCommandRunner.run(
                        "/bin/sh",
                        &["-c", "sleep 4"],
                        cwd,
                        timeout_ms,
                    )
                } else {
                    SystemSwarmBriefCommandRunner.run(program, args, cwd, timeout_ms)
                }
            }
        }
        let dir = repo_tempdir()?;
        let runner = SystemSwarmBriefCommandRunner;
        runner
            .run("git", &["init", "--initial-branch=main"], dir.path(), 2_000)
            .map_err(|error| format!("git init: {error:?}"))?;
        runner
            .run(
                "git",
                &[
                    "-c",
                    "user.name=EE fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "real handoff probe fixture",
                ],
                dir.path(),
                2_000,
            )
            .map_err(|error| format!("git commit: {error:?}"))?;
        fs::write(dir.path().join("pending.rs"), "// pending fixture change\n")
            .map_err(|error| error.to_string())?;
        let observed = ObservedRunner {
            calls: RefCell::new(Vec::new()),
        };
        let (brief, attestation, _) = collect_handoff_coordination_summaries(
            dir.path(),
            2_000,
            &HandoffAgentMailOptions::default(),
            &observed,
        );
        assert_eq!(
            brief
                .pointer("/counts/recentCommitCount")
                .and_then(serde_json::Value::as_u64),
            Some(1)
        );
        assert_eq!(
            brief
                .pointer("/counts/dirtyFileCount")
                .and_then(serde_json::Value::as_u64),
            Some(1)
        );
        assert!(
            brief["degradedCodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "agent_mail_unavailable")
        );
        assert!(
            attestation["degradedCodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "agent_mail_unavailable")
        );
        let calls_before = observed.calls.borrow().clone();
        // Since a7a572358 (#80) handoff always passes an Agent Mail snapshot path (default
        // `.ee/agent-mail-snapshot.json`), so the toolchain row reads that file instead of running
        // `am`. This fixture writes no snapshot, hence the `agent_mail_unavailable` codes above.
        assert_eq!(
            calls_before
                .iter()
                .filter(|(program, _, _)| program == "am")
                .count(),
            0,
            "handoff reads the Agent Mail snapshot file and must not spawn `am`"
        );
        assert_eq!(
            calls_before
                .iter()
                .filter(|(program, _, _)| program == "git")
                .map(|(_, args, _)| args.iter().map(String::as_str).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            vec![
                vec!["status", "--short", "--branch", "--untracked-files=all"],
                vec!["log", "-n", "8", "--format=%H%x1f%ct%x1f%s"],
                vec!["status", "--porcelain=v2", "--branch"],
                vec!["--version"],
            ],
            "dirty-file, recent-commit, ahead-status and toolchain-version probes must each run exactly once"
        );
        assert!(calls_before.iter().all(|(_, _, timeout)| *timeout == 2_000));
        let causality = collect_regression_causality_summary(dir.path(), &brief, &attestation);
        assert_eq!(*observed.calls.borrow(), calls_before);
        let serialized = serde_json::to_string(&causality).map_err(|error| error.to_string())?;
        assert!(serialized.contains("support_bundle:swarm_brief_summary"));
        assert!(serialized.contains("support_bundle:environment_attestation_summary"));
        assert!(serialized.contains("agent_mail_unavailable"));
        assert!(!serialized.contains(dir.path().to_string_lossy().as_ref()));
        Ok(())
    }

    #[test]
    fn handoff_create_dry_run_does_not_write_capsule_or_hmac_keys() -> TestResult {
        let dir = repo_tempdir()?;
        let output = dir.path().join("handoff.json");
        let machine_salt_path = dir.path().join("machine-salt");

        let report = create_handoff(&CreateOptions {
            workspace: dir.path().to_path_buf(),
            output: output.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: true,
            task_frame_id: None,
            bind_to_machine: true,
            machine_salt_path: Some(machine_salt_path.clone()),
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;

        ensure(report.dry_run, "report marks dry-run")?;
        ensure(!output.exists(), "dry-run must not write capsule output")?;
        ensure(
            !hmac_workspace_secret_path(dir.path()).exists(),
            "dry-run must not create workspace HMAC key",
        )?;
        ensure(
            !machine_salt_path.exists(),
            "dry-run must not create machine-bound HMAC salt",
        )
    }

    #[test]
    fn inspect_report_uses_correct_schema() -> TestResult {
        let report = InspectReport::new(PathBuf::from("test.json"));
        ensure_equal(
            &report.schema,
            &HANDOFF_INSPECT_SCHEMA_V1.to_owned(),
            "schema",
        )
    }

    #[test]
    fn resume_report_uses_correct_schema() -> TestResult {
        let report = ResumeReport::new("test".to_owned(), PathBuf::from("test.json"));
        ensure_equal(
            &report.schema,
            &HANDOFF_RESUME_SCHEMA_V1.to_owned(),
            "schema",
        )
    }

    #[test]
    fn handoff_preview_create_and_resume_include_active_focus() -> TestResult {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let memory_id = crate::models::MemoryId::from_uuid(uuid::Uuid::from_u128(99)).to_string();
        crate::core::focus::set_focus(&crate::core::focus::FocusSetOptions {
            workspace_path: dir.path().to_path_buf(),
            memory_ids: vec![memory_id.clone()],
            focal_memory_id: Some(memory_id.clone()),
            pinned_memory_ids: vec![memory_id.clone()],
            capacity: 3,
            reason: "handoff continuity".to_owned(),
            provenance: vec!["test".to_owned()],
            scope: crate::core::focus::FocusScope::default(),
        })
        .map_err(|error| error.message())?;

        let preview = preview_handoff(&PreviewOptions {
            workspace: dir.path().to_path_buf(),
            profile: CapsuleProfile::Resume,
            since: None,
            include_estimates: true,
            task_frame_id: None,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(preview.active_focus.is_some(), "preview includes focus")?;
        ensure(
            preview
                .planned_sections
                .iter()
                .any(|section| section.id == "active_focus"),
            "preview includes focus section",
        )?;

        let output = dir.path().join("handoff.json");
        let create = create_handoff(&CreateOptions {
            workspace: dir.path().to_path_buf(),
            output: output.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: None,
            bind_to_machine: false,
            machine_salt_path: None,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(create.active_focus.is_some(), "create includes focus")?;

        let resume = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: true,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(resume.active_focus.is_some(), "resume includes focus")?;
        ensure(
            resume
                .selected_memories
                .iter()
                .any(|memory| memory.id == memory_id),
            "resume selected focused memory",
        )
    }

    #[test]
    fn handoff_capsule_and_resume_reuse_the_shared_pack_attestation_bundle_hash() -> TestResult {
        // bd-1n0np.22.3: handoff embeds the same pack replay summary builder as
        // the support bundle. The capsule and its resume rendering must carry the
        // same public bundle hash as a direct attestation of the same pack.
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = dir
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let connection = DbConnection::open_file(workspace.join(".ee").join("ee.db"))
            .map_err(|error| format!("failed to open test db: {error}"))?;
        connection
            .migrate()
            .map_err(|error| format!("failed to migrate test db: {error}"))?;
        let workspace_id = "wsp_01234567890123456789012348";
        connection
            .insert_workspace(
                workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace.display().to_string(),
                    name: Some("handoff-pack-attestation".to_owned()),
                },
            )
            .map_err(|error| format!("failed to insert workspace: {error}"))?;
        let memory_id = "mem_00000000000000000000hpat01";
        connection
            .insert_memory(
                memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: "Replay the handoff pack before relying on it.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: Some("test://handoff/pack-attestation".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: Some("test".to_owned()),
                    tags: vec!["pack".to_owned(), "handoff".to_owned()],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| format!("failed to insert memory: {error}"))?;
        let pack_id = "pack_00000000000000000000hpat01";
        let pack_items = vec![crate::db::CreatePackItemInput {
            pack_id: pack_id.to_owned(),
            memory_id: memory_id.to_owned(),
            rank: 1,
            section: "procedural_rules".to_owned(),
            estimated_tokens: 11,
            relevance: 0.9,
            utility: 0.8,
            combined_score: None,
            attempt_family_multiplicity: None,
            why: "selected for handoff attestation parity".to_owned(),
            diversity_key: Some("procedural:rule:handoff".to_owned()),
            provenance_json: serde_json::json!({
                "schema": "ee.test.provenance.v1",
                "source": "handoff pack attestation parity"
            })
            .to_string(),
            trust_class: "human_explicit".to_owned(),
            trust_subclass: Some("test".to_owned()),
        }];
        connection
            .insert_pack_record(
                pack_id,
                &crate::db::CreatePackRecordInput {
                    task_paths: Vec::new(),
                    workspace_id: workspace_id.to_owned(),
                    query: "handoff pack attestation parity".to_owned(),
                    profile: "compact".to_owned(),
                    max_tokens: 4000,
                    used_tokens: 11,
                    item_count: 1,
                    omitted_count: 0,
                    pack_hash: format!(
                        "blake3:{}",
                        blake3::hash(b"handoff-pack-attestation").to_hex()
                    ),
                    degraded_json: None,
                    created_by: Some("ee context".to_owned()),
                },
                &pack_items,
                &[],
            )
            .map_err(|error| format!("failed to insert pack record: {error}"))?;
        let direct = crate::core::attest::build_pack_attestation(&connection, pack_id)
            .map_err(|error| format!("direct pack attestation failed: {error}"))?
            .ok_or_else(|| "direct pack attestation must exist".to_owned())?;
        let public = crate::core::attest::public_attestation_bundle(&direct);
        let expected_hash = public.bundle_hash();
        ensure(
            expected_hash.starts_with("blake3:"),
            "direct pack attestation hash is blake3",
        )?;

        let output = workspace.join("handoff.json");
        let create = create_handoff(&CreateOptions {
            workspace: workspace.clone(),
            output: output.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: None,
            bind_to_machine: false,
            machine_salt_path: None,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        let created = create
            .pack_replay_summary
            .as_ref()
            .ok_or_else(|| "handoff create must embed a pack replay summary".to_owned())?;
        ensure_equal(
            &created
                .pointer("/packs/0/attestationBundle/bundleHash")
                .and_then(serde_json::Value::as_str),
            &Some(expected_hash.as_str()),
            "handoff create pack attestation bundle hash",
        )?;
        ensure_equal(
            &created
                .pointer("/packs/0/attestationBundle/subject/id")
                .and_then(serde_json::Value::as_str),
            &Some(public.subject.id.as_str()),
            "handoff create pack attestation public subject id",
        )?;

        let resume = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: workspace.clone(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: true,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure_equal(
            &resume
                .pack_replay_summary
                .as_ref()
                .and_then(|summary| summary.pointer("/packs/0/attestationBundle/bundleHash"))
                .and_then(serde_json::Value::as_str),
            &Some(expected_hash.as_str()),
            "handoff resume pack attestation bundle hash",
        )?;
        ensure(
            resume
                .status_summary
                .as_deref()
                .is_some_and(|summary| summary.contains(&expected_hash)),
            "handoff resume status summary must render the shared bundle hash",
        )
    }

    #[test]
    fn handoff_preview_create_and_resume_include_redacted_task_frame() -> TestResult {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let created = crate::core::task_frame::create_task_frame(
            &crate::core::task_frame::TaskFrameCreateOptions {
                workspace_path: dir.path().to_path_buf(),
                goal: "Continue release with api_key=sk-live-123".to_owned(),
                actor: "cod-pane6".to_owned(),
                status: crate::core::task_frame::TaskFrameStatus::Active,
                current_focus: Some("verify handoff".to_owned()),
                blockers: vec!["password=hunter2 still unavailable".to_owned()],
                evidence_links: vec![
                    crate::core::task_frame::TaskEvidenceLink {
                        kind: "memory".to_owned(),
                        id: "mem_task_frame".to_owned(),
                    },
                    crate::core::task_frame::TaskEvidenceLink {
                        kind: "context_pack".to_owned(),
                        id: "pack_task_frame".to_owned(),
                    },
                ],
                created_at: Some("2026-05-04T00:00:00Z".to_owned()),
                dry_run: false,
            },
        )
        .map_err(|error| error.message())?;
        let frame_id = created.frame.ok_or_else(|| "missing frame".to_owned())?.id;

        let preview = preview_handoff(&PreviewOptions {
            workspace: dir.path().to_path_buf(),
            profile: CapsuleProfile::Resume,
            since: None,
            include_estimates: true,
            task_frame_id: Some(frame_id.clone()),
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(preview.task_frame.is_some(), "preview includes task frame")?;
        ensure(
            preview
                .planned_sections
                .iter()
                .any(|section| section.id == "task_frame"),
            "preview includes task-frame section",
        )?;

        let output = dir.path().join("handoff.json");
        let create = create_handoff(&CreateOptions {
            workspace: dir.path().to_path_buf(),
            output: output.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: Some(frame_id.clone()),
            bind_to_machine: false,
            machine_salt_path: None,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(create.task_frame.is_some(), "create includes task frame")?;

        let capsule_text = std::fs::read_to_string(&output).map_err(|error| error.to_string())?;
        ensure(
            !capsule_text.contains("sk-live-123") && !capsule_text.contains("hunter2"),
            "capsule must contain redacted task-frame state",
        )?;

        let resume = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: true,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(resume.task_frame.is_some(), "resume includes task frame")?;
        ensure_equal(
            &resume.current_objective,
            &Some("Continue release with api_key=[REDACTED:api_key]".to_owned()),
            "resume objective comes from redacted task frame",
        )?;
        ensure(
            resume
                .selected_memories
                .iter()
                .any(|memory| memory.id == "mem_task_frame"),
            "resume links task-frame memory evidence",
        )?;
        ensure(
            resume
                .artifact_pointers
                .iter()
                .any(|artifact| artifact.id == "pack_task_frame"),
            "resume links task-frame artifacts",
        )
    }

    #[test]
    fn handoff_task_frame_redacts_path_like_mesh_labels() -> TestResult {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let origin_workspace = "/Users/alice/private/repo";
        let producer_peer = "/Users/alice/private/peer-agent";
        let created = crate::core::task_frame::create_task_frame(
            &crate::core::task_frame::TaskFrameCreateOptions {
                workspace_path: dir.path().to_path_buf(),
                goal: format!("Continue mesh handoff for origin {origin_workspace}."),
                actor: "cod-pane6".to_owned(),
                status: crate::core::task_frame::TaskFrameStatus::Active,
                current_focus: Some(format!("Verify producer peer {producer_peer}.")),
                blockers: vec![format!(
                    "Do not leak cached mesh material from {origin_workspace}."
                )],
                evidence_links: vec![crate::core::task_frame::TaskEvidenceLink {
                    kind: "memory".to_owned(),
                    id: "mem_mesh_task_frame".to_owned(),
                }],
                created_at: Some("2026-05-16T00:00:00Z".to_owned()),
                dry_run: false,
            },
        )
        .map_err(|error| error.message())?;
        let frame_id = created.frame.ok_or_else(|| "missing frame".to_owned())?.id;

        let preview = preview_handoff(&PreviewOptions {
            workspace: dir.path().to_path_buf(),
            profile: CapsuleProfile::Resume,
            since: None,
            include_estimates: true,
            task_frame_id: Some(frame_id.clone()),
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        let preview_text = serde_json::to_string(&preview.to_json())
            .map_err(|error| format!("preview report must serialize: {error}"))?;
        ensure(
            !preview_text.contains(origin_workspace) && !preview_text.contains(producer_peer),
            "preview handoff task frame must not leak raw mesh workspace or producer peer paths",
        )?;

        let output = dir.path().join("handoff.json");
        let create = create_handoff(&CreateOptions {
            workspace: dir.path().to_path_buf(),
            output: output.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: Some(frame_id),
            bind_to_machine: false,
            machine_salt_path: None,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        let create_text = serde_json::to_string(&create.to_json())
            .map_err(|error| format!("create report must serialize: {error}"))?;
        ensure(
            !create_text.contains(origin_workspace) && !create_text.contains(producer_peer),
            "create report task frame must not leak raw mesh workspace or producer peer paths",
        )?;

        let capsule_text = std::fs::read_to_string(&output).map_err(|error| error.to_string())?;
        ensure(
            !capsule_text.contains(origin_workspace) && !capsule_text.contains(producer_peer),
            "handoff capsule must not leak raw mesh workspace or producer peer paths",
        )?;
        ensure(
            capsule_text.contains(&crate::policy::redaction_placeholder("path")),
            "handoff capsule should preserve an explicit path-redaction marker",
        )?;

        let resume = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: true,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        let resume_text = serde_json::to_string(&resume.to_json())
            .map_err(|error| format!("resume report must serialize: {error}"))?;
        ensure(
            !resume_text.contains(origin_workspace) && !resume_text.contains(producer_peer),
            "resume report must not leak raw mesh workspace or producer peer paths",
        )
    }

    #[test]
    fn capsule_id_has_correct_prefix() -> TestResult {
        let id = generate_capsule_id();
        ensure(
            id.starts_with(HANDOFF_CAPSULE_ID_PREFIX),
            "capsule ID prefix",
        )
    }

    #[test]
    fn content_hash_is_deterministic() -> TestResult {
        let content = "test content";
        let hash1 = compute_content_hash(content);
        let hash2 = compute_content_hash(content);
        ensure_equal(&hash1, &hash2, "hash determinism")
    }

    #[test]
    fn token_estimation_approximates_word_count() -> TestResult {
        let text = "one two three four";
        let estimate = estimate_tokens(text);
        ensure(estimate >= 4, "at least one token per word")?;
        ensure(estimate <= 8, "not more than double word count")
    }

    fn create_test_capsule(
        workspace: &Path,
        bind_to_machine: bool,
        machine_salt_path: Option<PathBuf>,
    ) -> Result<PathBuf, String> {
        let output = workspace.join("handoff.json");
        create_handoff(&CreateOptions {
            workspace: workspace.to_path_buf(),
            output: output.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: None,
            bind_to_machine,
            machine_salt_path,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        Ok(output)
    }

    #[cfg(unix)]
    #[test]
    fn handoff_create_rejects_symlinked_output_parent() -> TestResult {
        let workspace = repo_tempdir()?;
        let outside = repo_tempdir()?;
        let link = workspace.path().join("capsule-link");
        plant_symlink(outside.path(), &link)?;
        let output = link.join("handoff.json");

        ensure_symlink_error(
            create_handoff(&CreateOptions {
                workspace: workspace.path().to_path_buf(),
                output,
                profile: CapsuleProfile::Resume,
                since: None,
                dry_run: false,
                task_frame_id: None,
                bind_to_machine: false,
                machine_salt_path: None,
                redaction_level: RedactionLevel::Standard,
                command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
                agent_mail: HandoffAgentMailOptions::default(),
            }),
            "create handoff through symlinked parent",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_inspect_rejects_symlinked_capsule() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let link = dir.path().join("handoff-link.json");
        plant_symlink(&output, &link)?;

        ensure_symlink_error(
            inspect_handoff(&InspectOptions {
                path: link,
                verify_hash: true,
                check_evidence: true,
            }),
            "inspect symlinked handoff capsule",
        )
    }

    #[test]
    fn handoff_inspect_rejects_non_regular_capsule() -> TestResult {
        let dir = repo_tempdir()?;
        let capsule_dir = dir.path().join("handoff-dir.json");
        fs::create_dir(&capsule_dir).map_err(|error| error.to_string())?;

        let error = match inspect_handoff(&InspectOptions {
            path: capsule_dir,
            verify_hash: true,
            check_evidence: true,
        }) {
            Ok(report) => return Err(format!("unexpected inspect report: {report:?}")),
            Err(error) => error,
        };

        ensure(
            error.to_string().contains("non-regular path"),
            "non-regular capsule error",
        )
    }

    #[test]
    fn handoff_create_rejects_non_regular_machine_salt_path() -> TestResult {
        let dir = repo_tempdir()?;
        let machine_salt_dir = dir.path().join("machine-salt");
        fs::create_dir(&machine_salt_dir).map_err(|error| error.to_string())?;

        let error = match create_handoff(&CreateOptions {
            workspace: dir.path().to_path_buf(),
            output: dir.path().join("handoff.json"),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: None,
            bind_to_machine: true,
            machine_salt_path: Some(machine_salt_dir),
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        }) {
            Ok(report) => return Err(format!("unexpected handoff report: {report:?}")),
            Err(error) => error,
        };

        ensure(
            error.to_string().contains("non-regular path"),
            "non-regular machine salt error",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_resume_rejects_symlinked_capsule() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let link = dir.path().join("handoff-link.json");
        plant_symlink(&output, &link)?;

        ensure_symlink_error(
            resume_handoff(&ResumeOptions {
                path: link.clone(),
                use_latest: false,
                workspace: dir.path().to_path_buf(),
                max_sections: None,
                task_frame_id: None,
                bound_workspace_id: None,
                bound_workspace_identity: None,
                include_prompt_fragment: false,
                require_fresh: false,
                insecure_skip_hmac: false,
                machine_salt_path: None,
                agent_mail: HandoffAgentMailOptions::default(),
            }),
            "resume symlinked handoff capsule",
        )?;
        ensure(
            fs::symlink_metadata(&link)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "rejected handoff capsule symlink should remain untouched",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_rotate_key_rejects_symlinked_capsule() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let link = dir.path().join("handoff-link.json");
        plant_symlink(&output, &link)?;

        ensure_symlink_error(
            rotate_handoff_key(&RotateKeyOptions {
                workspace: dir.path().to_path_buf(),
                capsule: link,
                machine_salt_path: None,
            }),
            "rotate symlinked handoff capsule",
        )
    }

    fn capsule_integrity(path: &Path) -> Result<serde_json::Value, String> {
        let capsule: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        capsule
            .get("integrity")
            .cloned()
            .ok_or_else(|| "missing integrity".to_owned())
    }

    #[test]
    fn handoff_hmac_default_mode_round_trips_same_workspace() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let capsule_text = fs::read_to_string(&output).map_err(|error| error.to_string())?;
        ensure(
            capsule_text.contains("\"integrity\""),
            "capsule carries integrity block",
        )?;

        let resume = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: false,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure(
            !resume
                .degradations
                .iter()
                .any(|degradation| degradation.code == HANDOFF_HMAC_SKIPPED_CODE),
            "verified resume must not emit hmac skipped degradation",
        )
    }

    #[test]
    fn handoff_hmac_signing_same_body_is_deterministic_three_times() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let capsule: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&output).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        let signed_body = signed_capsule_body(&capsule);
        let workspace_secret_bytes =
            fs::read(hmac_workspace_secret_path(dir.path())).map_err(|error| error.to_string())?;
        let workspace_secret: [u8; 32] = workspace_secret_bytes
            .as_slice()
            .try_into()
            .map_err(|_| "workspace hmac key should be 32 bytes".to_owned())?;
        let mut observed = Vec::new();

        for _ in 0..3 {
            let signed = sign_capsule_content_with_key_material(
                signed_body.clone(),
                &workspace_secret,
                None,
                false,
            )
            .map_err(|error| error.message())?;
            let hmac = signed
                .get("integrity")
                .and_then(|value| value.get("hmac"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "missing signed hmac".to_owned())?
                .to_owned();
            observed.push(hmac);
        }

        ensure_equal(&observed.len(), &3_usize, "three hmac observations")?;
        ensure_equal(&observed[0], &observed[1], "first two hmacs match")?;
        ensure_equal(&observed[1], &observed[2], "last two hmacs match")
    }

    #[test]
    fn handoff_hmac_missing_fails_closed() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let mut capsule: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&output).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        let Some(capsule_object) = capsule.as_object_mut() else {
            return Err("capsule object".to_owned());
        };
        capsule_object.remove("integrity");
        fs::write(
            &output,
            serde_json::to_string_pretty(&capsule).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;

        let error = match resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: false,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        }) {
            Ok(_) => panic!("unsigned capsule should fail closed"),
            Err(error) => error,
        };
        ensure_equal(&error.code(), &HANDOFF_HMAC_MISSING_CODE, "error code")
    }

    #[test]
    fn handoff_hmac_tampered_body_fails_closed() -> TestResult {
        let dir = repo_tempdir()?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let capsule: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&output).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;

        for index in 0..10 {
            let mut tampered = capsule.clone();
            if index == 0 {
                tampered["sections"][0]["content"] = serde_json::Value::String(
                    "tampered workspace section at signed body position zero".to_owned(),
                );
            } else {
                let key = format!("tamper_marker_{index:02}");
                tampered[key.as_str()] = serde_json::json!({
                    "mutation": index,
                    "signedBodyChange": true
                });
            }
            fs::write(
                &output,
                serde_json::to_string_pretty(&tampered).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;

            let error = match resume_handoff(&ResumeOptions {
                path: output.clone(),
                use_latest: false,
                workspace: dir.path().to_path_buf(),
                max_sections: None,
                task_frame_id: None,
                bound_workspace_id: None,
                bound_workspace_identity: None,
                include_prompt_fragment: false,
                require_fresh: false,
                insecure_skip_hmac: false,
                machine_salt_path: None,
                agent_mail: HandoffAgentMailOptions::default(),
            }) {
                Ok(_) => panic!("tampered capsule should fail closed"),
                Err(error) => error,
            };
            ensure_equal(
                &error.code(),
                &HANDOFF_CAPSULE_TAMPERED_CODE,
                &format!("error code for mutation {index}"),
            )?;
        }

        Ok(())
    }

    #[test]
    fn handoff_hmac_tampered_body_records_critical_audit() -> TestResult {
        let dir = repo_tempdir()?;
        let conn = init_test_audit_db(dir.path())?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let mut capsule: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&output).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        capsule["sections"][0]["content"] =
            serde_json::Value::String("tampered content must be audited".to_owned());
        fs::write(
            &output,
            serde_json::to_string_pretty(&capsule).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;

        let error = match resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: false,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        }) {
            Ok(_) => panic!("tampered capsule should fail closed"),
            Err(error) => error,
        };
        ensure_equal(&error.code(), &HANDOFF_CAPSULE_TAMPERED_CODE, "error code")?;
        let envelope = crate::output::error_response_json(&error);
        ensure(
            envelope.contains(r#""schema":"ee.error.v2""#),
            "tamper failure should render ee.error.v2",
        )?;
        ensure(
            envelope.contains(r#""severity":"critical""#),
            "tamper failure should render critical severity",
        )?;

        let audits = conn
            .list_audit_by_action(audit_actions::HANDOFF_HMAC_VERIFY_FAILURE, None)
            .map_err(|error| error.to_string())?;
        ensure_equal(&audits.len(), &1_usize, "one verify-failure audit")?;
        let details = audits[0]
            .details
            .as_deref()
            .ok_or_else(|| "missing audit details".to_owned())?;
        ensure(
            details.contains(r#""severity":"critical""#),
            "audit records critical severity",
        )?;
        ensure(
            details.contains(r#""errorCode":"handoff_capsule_tampered""#),
            "audit records tamper error code",
        )?;
        ensure(
            details.contains(r#""secretMaterialLogged":false"#),
            "audit confirms no secret material logged",
        )
    }

    #[test]
    fn handoff_hmac_insecure_skip_loads_with_high_degradation() -> TestResult {
        let dir = repo_tempdir()?;
        let _conn = init_test_audit_db(dir.path())?;
        let output = create_test_capsule(dir.path(), false, None)?;
        let mut capsule: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&output).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        capsule["sections"][0]["content"] =
            serde_json::Value::String("tampered but explicitly bypassed".to_owned());
        fs::write(
            &output,
            serde_json::to_string_pretty(&capsule).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;

        let report = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: false,
            require_fresh: false,
            insecure_skip_hmac: true,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        let degradation = report
            .degradations
            .iter()
            .find(|degradation| degradation.code == HANDOFF_HMAC_SKIPPED_CODE)
            .ok_or_else(|| "missing handoff_hmac_skipped degradation".to_owned())?;
        ensure_equal(
            &degradation.severity.as_deref(),
            &Some("high"),
            "degradation severity",
        )
    }

    #[test]
    fn handoff_hmac_strict_missing_salt_fails_closed() -> TestResult {
        let dir = repo_tempdir()?;
        let salt_dir = repo_tempdir()?;
        let create_salt = salt_dir.path().join("machine-a-salt");
        let resume_salt = salt_dir.path().join("missing-machine-b-salt");
        let output = create_test_capsule(dir.path(), true, Some(create_salt))?;

        let error = match resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: false,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: Some(resume_salt),
            agent_mail: HandoffAgentMailOptions::default(),
        }) {
            Ok(_) => panic!("strict capsule should fail when machine salt is missing"),
            Err(error) => error,
        };
        ensure_equal(&error.code(), &STRICT_MODE_NO_SALT_FILE_CODE, "error code")
    }

    #[test]
    fn handoff_hmac_rotate_key_preserves_body_and_changes_hmac() -> TestResult {
        let dir = repo_tempdir()?;
        let db_path = dir.path().join(".ee").join("ee.db");
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let conn = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;

        let output = create_test_capsule(dir.path(), false, None)?;
        let before = capsule_integrity(&output)?;
        let before_prefix = before
            .get("hmacPrefix")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "missing old hmac prefix".to_owned())?
            .to_owned();

        let report = rotate_handoff_key(&RotateKeyOptions {
            workspace: dir.path().to_path_buf(),
            capsule: output.clone(),
            machine_salt_path: None,
        })
        .map_err(|error| error.message())?;
        let after = capsule_integrity(&output)?;
        let after_prefix = after
            .get("hmacPrefix")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "missing new hmac prefix".to_owned())?
            .to_owned();

        ensure(report.body_preserved, "rotated capsule body preserved")?;
        ensure_equal(
            &report.canonical_content_hash_before,
            &report.canonical_content_hash_after,
            "canonical hash preserved",
        )?;
        ensure(before_prefix != after_prefix, "hmac prefix changed")?;
        ensure_equal(&report.new_hmac_prefix, &after_prefix, "report new prefix")?;
        ensure(report.audit_id.is_some(), "rotation audit id recorded")?;

        let resume = resume_handoff(&ResumeOptions {
            path: output,
            use_latest: false,
            workspace: dir.path().to_path_buf(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: false,
            require_fresh: false,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: HandoffAgentMailOptions::default(),
        })
        .map_err(|error| error.message())?;
        ensure_equal(
            &resume.capsule_id,
            &report.capsule_id,
            "rotated capsule resumes",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_hmac_key_files_are_private_on_posix() -> TestResult {
        use std::os::unix::fs::PermissionsExt;

        let dir = repo_tempdir()?;
        let salt_dir = repo_tempdir()?;
        // ExFAT/FAT temp mounts (agent shells on the Mac dev host point
        // TMPDIR at an ExFAT volume) silently ignore POSIX mode bits, so
        // the 0o600 contract is unverifiable there — skip rather than
        // fail on a filesystem limitation (bd-29o1y env-sensitivity
        // class). The contract stays enforced wherever modes stick.
        let probe = dir.path().join("mode-probe");
        fs::write(&probe, b"probe").map_err(|error| error.to_string())?;
        let mut probe_perms = fs::metadata(&probe)
            .map_err(|error| error.to_string())?
            .permissions();
        probe_perms.set_mode(0o600);
        fs::set_permissions(&probe, probe_perms).map_err(|error| error.to_string())?;
        let probe_mode = fs::metadata(&probe)
            .map_err(|error| error.to_string())?
            .permissions()
            .mode()
            & 0o777;
        if probe_mode != 0o600 {
            return Ok(());
        }

        let machine_salt = salt_dir.path().join("machine-salt");
        let _output = create_test_capsule(dir.path(), true, Some(machine_salt.clone()))?;

        let workspace_key = hmac_workspace_secret_path(dir.path());
        let workspace_mode = fs::metadata(&workspace_key)
            .map_err(|error| error.to_string())?
            .permissions()
            .mode()
            & 0o777;
        let salt_mode = fs::metadata(&machine_salt)
            .map_err(|error| error.to_string())?
            .permissions()
            .mode()
            & 0o777;
        ensure_equal(&workspace_mode, &0o600, "workspace hmac key mode")?;
        ensure_equal(&salt_mode, &0o600, "machine salt mode")
    }

    #[cfg(unix)]
    #[test]
    fn handoff_hmac_key_write_rejects_non_regular_final_path_before_open() -> TestResult {
        let dir = repo_tempdir()?;
        let key_path = dir.path().join("handoff_hmac_key");
        fs::create_dir(&key_path).map_err(|error| error.to_string())?;

        let error = expect_domain_error(
            write_private_secret(&key_path, &[7_u8; 32]),
            "non-regular key path should be rejected before write",
        )?;
        ensure(
            error.message().contains("non-regular path"),
            format!("unexpected error: {}", error.message()),
        )?;
        ensure(
            fs::symlink_metadata(&key_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_dir(),
            "directory key path should remain untouched",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_hmac_key_write_rejects_final_symlink() -> TestResult {
        let dir = repo_tempdir()?;
        let key_path = dir.path().join("handoff_hmac_key");
        let outside_path = dir.path().join("outside_key");
        fs::write(&outside_path, b"outside sentinel").map_err(|error| error.to_string())?;
        plant_symlink(&outside_path, &key_path)?;

        let error = expect_domain_error(
            write_private_secret(&key_path, &[7_u8; 32]),
            "symlinked key path should be rejected before write",
        )?;
        ensure(
            error.message().contains("symlink"),
            format!("unexpected symlink key error: {}", error.message()),
        )?;
        ensure_equal(
            &fs::read_to_string(&outside_path).map_err(|error| error.to_string())?,
            &"outside sentinel".to_owned(),
            "outside key content",
        )
    }

    #[test]
    fn handoff_capsule_write_rejects_non_regular_final_path_before_write() -> TestResult {
        let dir = repo_tempdir()?;
        let capsule_path = dir.path().join("capsule.json");
        fs::create_dir(&capsule_path).map_err(|error| error.to_string())?;

        let error = expect_domain_error(
            write_regular_file_no_symlinks(&capsule_path, "{}", "handoff capsule"),
            "non-regular capsule path should be rejected before write",
        )?;
        ensure(
            error.message().contains("non-regular path"),
            format!("unexpected error: {}", error.message()),
        )?;
        ensure(
            fs::symlink_metadata(&capsule_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_dir(),
            "directory capsule path should remain untouched",
        )
    }

    #[test]
    fn handoff_capsule_write_ignores_stale_legacy_temp_file_without_truncating() -> TestResult {
        let dir = repo_tempdir()?;
        let capsule_path = dir.path().join("capsule.json");
        let temp_path = handoff_temp_publish_path(&capsule_path);
        fs::write(&temp_path, "stale temp sentinel").map_err(|error| error.to_string())?;

        write_regular_file_no_symlinks(&capsule_path, "{}", "handoff capsule")
            .map_err(|error| error.message())?;
        ensure_equal(
            &fs::read_to_string(&temp_path).map_err(|error| error.to_string())?,
            &"stale temp sentinel".to_owned(),
            "stale temp content",
        )?;
        ensure_equal(
            &fs::read_to_string(&capsule_path).map_err(|error| error.to_string())?,
            &"{}".to_owned(),
            "final capsule content",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_capsule_publish_rechecks_final_symlink_before_rename() -> TestResult {
        let dir = repo_tempdir()?;
        let capsule_path = dir.path().join("capsule.json");
        let temp_path = handoff_temp_publish_path(&capsule_path);
        fs::write(&temp_path, "{}").map_err(|error| error.to_string())?;
        let outside_path = dir.path().join("outside-capsule.json");
        fs::write(&outside_path, "outside capsule").map_err(|error| error.to_string())?;
        plant_symlink(&outside_path, &capsule_path)?;

        let error = expect_domain_error(
            publish_handoff_temp_file(&temp_path, &capsule_path, "handoff capsule"),
            "symlinked final capsule path should reject before publish",
        )?;

        ensure(
            error.message().contains("symlink"),
            format!("unexpected final symlink error: {}", error.message()),
        )?;
        ensure_equal(
            &fs::read_to_string(&outside_path).map_err(|error| error.to_string())?,
            &"outside capsule".to_owned(),
            "outside capsule content",
        )?;
        ensure(
            temp_path.is_file(),
            "temp capsule should remain available after final path rejection",
        )?;
        ensure(
            fs::symlink_metadata(&capsule_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "final capsule symlink should remain untouched",
        )
    }

    #[cfg(unix)]
    #[test]
    fn handoff_capsule_publish_rechecks_temp_symlink_before_rename() -> TestResult {
        let dir = repo_tempdir()?;
        let capsule_path = dir.path().join("capsule.json");
        let temp_path = handoff_temp_publish_path(&capsule_path);
        let outside_path = dir.path().join("outside-capsule.json");
        fs::write(&outside_path, "outside capsule").map_err(|error| error.to_string())?;
        plant_symlink(&outside_path, &temp_path)?;

        let error = expect_domain_error(
            publish_handoff_temp_file(&temp_path, &capsule_path, "handoff capsule"),
            "symlinked temp capsule path should reject before publish",
        )?;

        ensure(
            error.message().contains("symlink"),
            format!("unexpected temp symlink error: {}", error.message()),
        )?;
        ensure(
            !capsule_path.exists(),
            "final capsule should not be published from a swapped temp symlink",
        )?;
        ensure_equal(
            &fs::read_to_string(&outside_path).map_err(|error| error.to_string())?,
            &"outside capsule".to_owned(),
            "outside capsule content",
        )?;
        ensure(
            fs::symlink_metadata(&temp_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "temp capsule symlink should remain untouched",
        )
    }

    #[test]
    fn latest_handoff_capsule_rejects_non_directory_handoffs_path() -> TestResult {
        let dir = repo_tempdir()?;
        let ee_dir = dir.path().join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        fs::write(ee_dir.join("handoffs"), "not a directory").map_err(|error| error.to_string())?;

        let error = expect_domain_error(
            find_latest_capsule(dir.path()),
            "latest lookup should reject non-directory handoffs path",
        )?;
        ensure(
            error.message().contains("non-directory path"),
            format!("unexpected handoffs path error: {}", error.message()),
        )
    }

    #[test]
    fn latest_handoff_capsule_rejects_non_regular_json_candidate() -> TestResult {
        let dir = repo_tempdir()?;
        let handoffs_dir = init_handoff_discovery_dir(dir.path())?;
        fs::create_dir(handoffs_dir.join("capsule.json")).map_err(|error| error.to_string())?;

        let error = expect_domain_error(
            find_latest_capsule(dir.path()),
            "latest lookup should reject non-regular .json candidates",
        )?;
        ensure(
            error
                .message()
                .contains("non-regular handoff capsule candidate"),
            format!("unexpected candidate error: {}", error.message()),
        )
    }

    #[cfg(unix)]
    #[test]
    fn latest_handoff_capsule_rejects_symlinked_json_candidate() -> TestResult {
        let dir = repo_tempdir()?;
        let handoffs_dir = init_handoff_discovery_dir(dir.path())?;
        let outside_path = dir.path().join("outside-capsule.json");
        fs::write(&outside_path, "{}").map_err(|error| error.to_string())?;
        let link_path = handoffs_dir.join("latest.json");
        plant_symlink(&outside_path, &link_path)?;

        let error = expect_domain_error(
            find_latest_capsule(dir.path()),
            "latest lookup should reject symlinked .json candidates",
        )?;
        ensure(
            error.message().contains("symlink") && error.message().contains("latest.json"),
            format!("unexpected symlink candidate error: {}", error.message()),
        )
    }

    #[test]
    fn handoff_hmac_rotate_report_redacts_secret_material() -> TestResult {
        let dir = repo_tempdir()?;
        let db_path = dir.path().join(".ee").join("ee.db");
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let conn = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;

        let output = create_test_capsule(dir.path(), false, None)?;
        let workspace_secret_bytes =
            fs::read(hmac_workspace_secret_path(dir.path())).map_err(|error| error.to_string())?;
        let workspace_secret_hex = bytes_to_lower_hex(&workspace_secret_bytes);
        let workspace_secret_b64 = URL_SAFE_NO_PAD.encode(&workspace_secret_bytes);
        let old_integrity = capsule_integrity(&output)?;
        let old_full_hmac = old_integrity
            .get("hmac")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "missing old full hmac".to_owned())?
            .to_owned();
        let report = rotate_handoff_key(&RotateKeyOptions {
            workspace: dir.path().to_path_buf(),
            capsule: output.clone(),
            machine_salt_path: None,
        })
        .map_err(|error| error.message())?;
        let new_integrity = capsule_integrity(&output)?;
        let new_full_hmac = new_integrity
            .get("hmac")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "missing new full hmac".to_owned())?
            .to_owned();
        let audit_id = report
            .audit_id
            .as_deref()
            .ok_or_else(|| "missing rotate audit id".to_owned())?;
        let audit = conn
            .get_audit(audit_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "missing rotate audit row".to_owned())?;
        let audit_details = audit.details.unwrap_or_default();
        let rendered = crate::core::serialize_or_error(&report);
        let redaction_surface = format!("{rendered}\n{audit_details}");

        ensure(
            !redaction_surface.contains(&old_full_hmac),
            "report/audit must not expose old full hmac",
        )?;
        ensure(
            !redaction_surface.contains(&new_full_hmac),
            "report/audit must not expose new full hmac",
        )?;
        ensure(
            !redaction_surface.contains(&workspace_secret_hex),
            "report/audit must not expose workspace secret hex",
        )?;
        ensure(
            !redaction_surface.contains(&workspace_secret_b64),
            "report/audit must not expose workspace secret base64url",
        )?;
        ensure(
            rendered.contains(&report.new_hmac_prefix),
            "report keeps bounded hmac prefix",
        )?;
        ensure(
            audit_details.contains("\"secretMaterialLogged\":false"),
            "audit row explicitly records that secret material was not logged",
        )
    }

    #[test]
    fn preview_handoff_returns_valid_report() -> TestResult {
        let options = PreviewOptions {
            workspace: PathBuf::from("."),
            profile: CapsuleProfile::Resume,
            since: None,
            include_estimates: true,
            task_frame_id: None,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        };

        let result = preview_handoff(&options);
        ensure(result.is_ok(), "preview should succeed")?;

        let report = result.map_err(|e| e.message())?;
        ensure(
            !report.planned_sections.is_empty(),
            "should have planned sections",
        )?;
        ensure(
            report
                .planned_sections
                .iter()
                .any(|section| section.id == "environment_attestation_summary"),
            "preview plans environment attestation summary section",
        )?;
        ensure(
            report.environment_attestation_summary.is_some(),
            "preview carries environment attestation summary JSON",
        )?;
        ensure(
            report
                .planned_sections
                .iter()
                .any(|section| section.id == "proof_broker_summary"),
            "preview plans proof broker summary section",
        )?;
        ensure(
            report.proof_broker_summary.is_some(),
            "preview carries proof broker summary JSON",
        )?;
        ensure(
            report
                .planned_sections
                .iter()
                .any(|section| section.id == "regression_causality_summary"),
            "preview plans regression causality summary section",
        )?;
        ensure(
            report.regression_causality_summary.is_some(),
            "preview carries regression causality summary JSON",
        )?;
        ensure(
            report
                .planned_sections
                .iter()
                .any(|section| section.id == "shadow_policy_summary"),
            "preview plans shadow policy summary section",
        )?;
        ensure(
            report.shadow_policy_summary.is_some(),
            "preview carries shadow policy summary JSON",
        )
    }

    #[test]
    fn handoff_includes_redaction_safe_singleflight_posture() -> TestResult {
        let options = PreviewOptions {
            workspace: PathBuf::from("."),
            profile: CapsuleProfile::Resume,
            since: None,
            include_estimates: true,
            task_frame_id: None,
            command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            agent_mail: HandoffAgentMailOptions::default(),
        };

        let report = preview_handoff(&options).map_err(|error| error.message())?;
        ensure(
            report
                .planned_sections
                .iter()
                .any(|section| section.id == "singleflight_posture"),
            "preview plans single-flight posture section",
        )?;

        let rendered = render_singleflight_posture_for_handoff(
            &SingleFlightPostureReport::from_surfaces(vec![SingleFlightSurfacePosture::new(
                SingleFlightSurface::GraphFeatureEnrichment,
                true,
                0,
                SingleFlightSurfaceCounters {
                    leader_start_count: 1,
                    completed_leader_count: 1,
                    follower_join_count: 2,
                    follower_timeout_count: 0,
                    leader_failure_count: 0,
                    reused_result_count: 2,
                    state_poisoned_count: 0,
                },
                250,
                Some(SingleFlightLastKeyPosture {
                    key_hash: "abc123redacted".to_owned(),
                    workspace_generation: 9,
                    index_generation: Some(4),
                    graph_generation: Some(7),
                }),
            )]),
        );
        ensure(
            rendered.contains("graph_feature_enrichment"),
            "handoff summary names configured surface",
        )?;
        ensure(
            rendered.contains("key_hash=abc123redacted")
                && rendered.contains("workspace_generation=9")
                && rendered.contains("index_generation=4")
                && rendered.contains("graph_generation=7"),
            "handoff summary includes redaction-safe key hash and generation details",
        )?;
        for forbidden in [
            "raw_query",
            "rawQuery",
            "queryText",
            "workspacePath",
            "workspaceIdentity",
            "memory_content",
            "memoryContent",
            "memory_body",
            "memoryBody",
            "mailBody",
            "sourcePath",
            "optionPairs",
            "optionHashInput",
            "release token secret",
            "BEGIN PRIVATE KEY",
            "sk-",
            "ghp_",
            "/private/",
        ] {
            ensure(
                !rendered.contains(forbidden),
                format!("handoff summary leaked forbidden single-flight text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_environment_attestation_posture() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.environment_attestation_summary.v1",
            "sourceSchema": "ee.environment_attestation.v1",
            "summaryHash": "blake3:abcdef1234567890",
            "verdict": "proof_environment_blocked",
            "summary": {
                "safeToClaim": false
            },
            "proofAdmission": {
                "remoteVerificationAdmitted": false,
                "sourceTestVerdict": "environment_blocked_before_source",
                "environmentVerdict": "proof_environment_blocked",
                "localCargoFallbackObserved": false,
                "separateFromSourceTestVerdict": true
            },
            "sourceAuthorityCounts": {
                "total": 3,
                "byStatus": {
                    "remote_blocked": 1,
                    "ok": 2
                },
                "byAuthority": {
                    "degraded": 1,
                    "authoritative": 2
                }
            },
            "degradedCodes": ["rch_worker_topology_blocked"],
            "firstFailure": {
                "code": "rch_worker_topology_blocked",
                "severity": "high",
                "message": "Remote verification was blocked before Cargo.",
                "repair": "rch status --json"
            },
            "redaction": {
                "rawMailBodiesIncluded": false,
                "rawWorkspacePathIncluded": false,
                "rawCommandArgvIncluded": false
            }
        });
        let mut report =
            ResumeReport::new("hcap_attestation".to_owned(), PathBuf::from("handoff.json"));

        add_environment_attestation_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains(
                "Embedded environment attestation summary: verdict=proof_environment_blocked",
            ),
            "resume status includes attestation verdict",
        )?;
        ensure(
            status.contains("remote_verification_admitted=false")
                && status.contains("source_test_verdict=environment_blocked_before_source")
                && status.contains("raw_mail_bodies_included=false")
                && status.contains("diagnostic_not_live=true"),
            "resume status keeps proof-admission and redaction posture",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some("ee diag environment-attestation --workspace . --include-rch --json")
            }),
            "resume next actions include fresh attestation command",
        )?;
        ensure(
            report.degradations.iter().any(|degradation| {
                degradation.code == "environment_attestation_rch_worker_topology_blocked"
            }),
            "resume degraded list includes attestation degraded code",
        )?;
        ensure(
            report
                .artifact_pointers
                .iter()
                .any(|pointer| pointer.id.starts_with("environment_attestation_summary:")),
            "resume artifact pointers include attestation summary evidence id",
        )?;
        for forbidden in [
            "raw mail body",
            "BEGIN PRIVATE KEY",
            "sk-",
            "ghp_",
            "/private/",
            "/Users/",
            "rawCommandArgv",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("attestation handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_proof_broker_summary_without_raw_inputs() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.proof_broker_summary.v1",
            "sourceSchema": "ee.proof_broker.v1",
            "status": "available_with_degraded_evidence",
            "summaryHash": "blake3:proofabcdef1234567890",
            "ledger": {
                "recordCount": 3,
                "staleRecordCount": 1,
                "redactionProblemCount": 0
            },
            "admissionCounts": {
                "reuse_existing": 1,
                "wait_for_inflight": 1,
                "environment_blocked": 1
            },
            "localCargoTripwireCounts": {
                "class:tripwire_clean": 2
            },
            "rchRuntimeCounts": {
                "class:rch_client_1_0_37_daemon_0_1_3": 2
            },
            "degradedCodes": ["proof_broker_evidence_stale"],
            "rchTopologyRecurrence": {
                "schema": "ee.support_bundle.rch_topology_recurrence.v1",
                "status": "active_topology_recurrence",
                "classification": "environment_blocked_before_source",
                "activeTopologyBlockerCount": 1,
                "oldestRetryAfter": "2026-06-09T20:24:29.320084Z",
                "newestRetryAfter": "2026-06-09T20:24:29.320084Z",
                "pathClosure": {
                    "hash": "blake3:pathclosure",
                    "rawPathsIncluded": false
                },
                "knownBlockers": [{
                    "knownBlockerFingerprint": "sha256:2d65a1881c41fb5e52c8b3e7ed7ac95085c25dfab7ab1a302471938fed165fc4",
                    "retryAfter": "2026-06-09T20:24:29.320084Z",
                    "remediationBead": "bd-17c65.10.17.1.2",
                    "degradedCodes": ["rch_verify_topology_blocked"],
                    "ownerRoute": "rch_owner"
                }],
                "canaryPosture": {
                    "status": "not_collected",
                    "displayCommand": "scripts/rch_lane_doctor.sh --worker-canary",
                    "runsCargo": false,
                    "mutatesWorkers": false
                },
                "ownerRouting": {
                    "primaryOwner": "rch_owner"
                }
            },
            "records": [{
                "rowId": "prow_safe",
                "owner": {
                    "agentName": "RubyWolf",
                    "mailThreadId": "8198",
                    "buildSlot": "proof:bd-1n3x1.1:broker",
                    "rchJobId": "rch-job-20260605-0001",
                    "rawMailBody": "secret mail body"
                },
                "rawCommand": "cargo test --lib --token sk-secret",
                "privatePath": "/Users/alice/private",
                "rawOutputIncluded": false
            }],
            "redaction": {
                "rawCommandsIncluded": false,
                "rawLogsIncluded": false,
                "rawMailBodiesIncluded": false,
                "rawMemoryBodiesIncluded": false,
                "environmentDumpsIncluded": false,
                "privatePathsIncluded": false
            }
        });
        let mut report = ResumeReport::new(
            "hcap_proof_broker".to_owned(),
            PathBuf::from("handoff.json"),
        );

        add_proof_broker_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status
                .contains("Embedded proof broker summary: status=available_with_degraded_evidence"),
            "resume status includes proof broker posture",
        )?;
        ensure(
            status.contains("records=3")
                && status.contains("stale_records=1")
                && status.contains("reuse_existing")
                && status.contains("wait_for_inflight")
                && status.contains("raw_commands_included=false")
                && status.contains("raw_mail_bodies_included=false")
                && status.contains("diagnostic_not_live=true")
                && status.contains("rch_topology_recurrence_status=active_topology_recurrence")
                && status.contains("path_closure_hash=blake3:pathclosure")
                && status.contains("canary_posture=not_collected")
                && status.contains("no_local_cargo=true"),
            "resume status includes compact redaction-safe proof broker counts",
        )?;
        ensure(
            report
                .artifact_pointers
                .iter()
                .any(|pointer| pointer.id.starts_with("proof_broker_summary:")),
            "resume artifact pointers include proof broker summary evidence id",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action
                    .suggested_command
                    .as_deref()
                    .is_some_and(|command| command.starts_with("ee proof admit --json"))
            }),
            "resume next actions include proof admit refresh command",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some(
                        "ee verify rch topology-audit --from-json <proof.json> --manifest Cargo.toml --json",
                    )
            }),
            "resume next actions include topology audit command",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some("scripts/rch_lane_doctor.sh --worker-canary")
            }),
            "resume next actions include worker root canary command",
        )?;
        ensure(
            report
                .degradations
                .iter()
                .any(|degradation| degradation.code == "proof_broker_evidence_stale"),
            "resume degraded list includes proof broker degraded code",
        )?;
        ensure(
            report
                .degradations
                .iter()
                .any(|degradation| degradation.code == "rch_topology_recurrence"),
            "resume degraded list includes topology recurrence",
        )?;
        for forbidden in [
            "/Users/alice",
            "secret mail body",
            "cargo test --lib",
            "sk-secret",
            "BEGIN PRIVATE KEY",
            "ghp_",
            "rawCommand",
            "privatePath",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("proof broker handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_memory_drift_posture_from_swarm_brief() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.swarm_brief_summary.v1",
            "reportHash": "blake3:abcdef1234567890",
            "resourcePressurePosture": "low",
            "counts": {
                "readyWorkCount": 3,
                "blockedWorkCount": 1,
                "activeConflictCount": 0,
                "degradedCount": 0
            },
            "degradedCodes": [],
            "memoryDrift": {
                "status": "attention_required",
                "affectedCount": 2,
                "changedCount": 1,
                "missingSourceCount": 1,
                "staleAnchorCount": 0,
                "unverifiableCount": 0,
                "topAffectedMemoryIds": ["mem_changed", "mem_missing"],
                "rawSnippetsIncluded": false,
                "rawCommandBodiesIncluded": false
            }
        });
        let mut report = ResumeReport::new(
            "hcap_memory_drift".to_owned(),
            PathBuf::from("handoff.json"),
        );

        add_swarm_brief_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains("Embedded memory drift posture: status=attention_required"),
            "resume status includes memory drift posture",
        )?;
        ensure(
            status.contains("affected=2")
                && status.contains("changed=1")
                && status.contains("missing_source=1")
                && status.contains("raw_sources_included=false"),
            "resume status includes compact redaction-safe drift counts",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some("ee memory drift --mode recent-pack-items --json")
            }),
            "resume next actions include memory drift revalidation command",
        )?;
        for forbidden in [
            "raw source body",
            "BEGIN PRIVATE KEY",
            "sk-",
            "ghp_",
            "/private/",
            "sourcePath",
            "rawSnippet",
            "commandOutputBody",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("memory drift handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_symbol_risk_posture_from_swarm_brief() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.swarm_brief_summary.v1",
            "reportHash": "blake3:abcdef1234567890",
            "resourcePressurePosture": "low",
            "counts": {
                "readyWorkCount": 1,
                "blockedWorkCount": 0,
                "activeConflictCount": 0,
                "degradedCount": 0
            },
            "degradedCodes": [],
            "symbolRiskSummary": {
                "schema": "ee.workspace_hygiene.symbol_risk.v1",
                "status": "available",
                "dirtyPathCount": 1,
                "summarizedPathCount": 1,
                "omittedPathCount": 0,
                "touchedSymbolCount": 2,
                "highRiskSymbolCount": 1,
                "linkedEvidenceCount": 1,
                "recentAgentActivityCount": 1,
                "topPaths": [{
                    "pathHash": "blake3:pathhash",
                    "symbols": [{
                        "symbolIdHash": "blake3:symbolhash",
                        "canonicalNameHash": "blake3:namehash",
                        "kind": "function",
                        "publicSurface": true
                    }],
                    "rawPathIncluded": false,
                    "rawSymbolNamesIncluded": false,
                    "rawAgentNamesIncluded": false
                }],
                "rawPathsIncluded": false,
                "rawSymbolNamesIncluded": false,
                "rawAgentNamesIncluded": false
            }
        });
        let mut report =
            ResumeReport::new("hcap_symbol_risk".to_owned(), PathBuf::from("handoff.json"));

        add_swarm_brief_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains("Embedded symbol-risk posture: status=available"),
            "resume status includes symbol-risk posture",
        )?;
        ensure(
            status.contains("dirty_paths=1")
                && status.contains("high_risk_symbols=1")
                && status.contains("linked_evidence=1")
                && status.contains("raw_symbol_names_included=false"),
            "resume status includes compact redaction-safe symbol-risk counts",
        )?;
        ensure(
            report
                .next_actions
                .iter()
                .any(|action| action.description.contains("Review high-risk symbols")),
            "resume should tell agents to review high-risk symbols before edits",
        )?;
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_incident_summary_without_raw_fixture_details() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.swarm_incident_summary.v1",
            "status": "available",
            "summaryHash": "blake3:abcdef1234567890",
            "redactionStatus": "scenario_ids_status_counts_hashes_only_no_raw_logs_no_mail_bodies_no_commands_no_paths",
            "counts": {
                "summarizedIncidentCount": 1,
                "omittedIncidentCount": 0,
                "malformedIncidentCount": 0
            },
            "degradedCodes": ["agent_mail_unavailable", "rch_worker_topology_blocked"],
            "redaction": {
                "rawLogsIncluded": false,
                "mailBodiesIncluded": false,
                "commandsIncluded": false,
                "commandArgsIncluded": false,
                "filesystemPathsIncluded": false,
                "workerHostnamesIncluded": false
            }
        });
        let mut report =
            ResumeReport::new("hcap_incident".to_owned(), PathBuf::from("handoff.json"));

        add_swarm_incident_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains("Embedded swarm incident summary: status=available"),
            "resume status includes incident posture",
        )?;
        ensure(
            status.contains("raw_logs_included=false")
                && status.contains("raw_commands_included=false")
                && status.contains("diagnostic_not_live=true"),
            "resume status records compact redaction and no-live-action posture",
        )?;
        ensure(
            report
                .artifact_pointers
                .iter()
                .any(|pointer| pointer.id.starts_with("swarm_incident_summary:")),
            "resume artifact pointers include incident summary evidence id",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref() == Some("ee diag incident --help")
            }),
            "resume next actions include incident replay command",
        )?;
        for forbidden in [
            "/Users/alice",
            "raw mail body",
            "rm -rf",
            "--token",
            "worker-host",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("incident handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_replay_summary_without_raw_artifact_details() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.swarm_replay_summary.v1",
            "status": "available",
            "summaryHash": "blake3:abcdef1234567890",
            "redactionStatus": "workload_run_ids_counts_hashes_only_no_raw_logs_no_commands_no_paths",
            "counts": {
                "summarizedReplayCount": 1,
                "omittedReplayCount": 0,
                "malformedReplayCount": 0
            },
            "degradedCodes": ["swarm_replay_slo_budget_warned"],
            "latestReplay": {
                "runId": "run_redacted",
                "status": "degraded",
                "proofCapsule": {
                    "proofLevel": "remote_verified",
                    "rchStatus": "passed"
                }
            },
            "redaction": {
                "rawCommandOutputIncluded": false,
                "commandArgsIncluded": false,
                "artifactPathsIncluded": false,
                "hostPathsIncluded": false,
                "mailBodiesIncluded": false,
                "environmentDumpsIncluded": false,
                "workerIdsIncluded": false
            }
        });
        let mut report = ResumeReport::new("hcap_replay".to_owned(), PathBuf::from("handoff.json"));

        add_swarm_replay_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains("Embedded swarm replay summary: status=available"),
            "resume status includes replay posture",
        )?;
        ensure(
            status.contains("proof_level=remote_verified")
                && status.contains("rch_status=passed")
                && status.contains("raw_logs_included=false")
                && status.contains("raw_command_args_included=false")
                && status.contains("diagnostic_not_live=true"),
            "resume status records compact replay proof and redaction posture",
        )?;
        ensure(
            report
                .artifact_pointers
                .iter()
                .any(|pointer| pointer.id.starts_with("swarm_replay_summary:")),
            "resume artifact pointers include replay summary evidence id",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some("ee support bundle --workspace . --out <dir> --json")
            }),
            "resume next actions include support bundle refresh command",
        )?;
        for forbidden in [
            "/Users/alice",
            "raw stdout",
            "--token",
            "worker-host",
            "vmi-private-worker",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("replay handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_regression_causality_without_raw_inputs() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.regression_causality_summary.v1",
            "sourceSchema": "ee.regression_causality.v1",
            "status": "ranked",
            "redactionStatus": "derived_redaction_safe_no_raw_logs",
            "inputSectionCount": 2,
            "normalizedRowCount": 3,
            "suppressedFieldCount": 4,
            "topHypotheses": [
                {"code": "source_not_materialized", "authoritative": false},
                {"code": "known_environment_blocker", "authoritative": false}
            ],
            "normalization": {
                "rows": [{
                    "artifactHash": "blake3:rowhash",
                    "provenance": {
                        "suppressedFields": ["stderrTail"],
                        "rawPath": "/Users/alice/private/src/lib.rs",
                        "rawMailBody": "secret mail body"
                    }
                }]
            },
            "ranking": {"hypotheses": []},
            "redaction": {
                "inputArtifactsCopied": false,
                "rawLogsPresent": false,
                "rawMailBodiesPresent": false,
                "rawMemoryBodiesPresent": false,
                "privatePathsPresent": false,
                "hashesOnly": true
            }
        });
        let mut report =
            ResumeReport::new("hcap_regression".to_owned(), PathBuf::from("handoff.json"));

        add_regression_causality_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains("Embedded regression causality summary: status=ranked"),
            "resume status includes regression causality posture",
        )?;
        ensure(
            status.contains("input_sections=2")
                && status.contains("normalized_rows=3")
                && status.contains("suppressed_fields=4")
                && status.contains(
                    "top_hypothesis_codes=source_not_materialized,known_environment_blocker",
                )
                && status.contains("raw_logs_present=false")
                && status.contains("private_paths_present=false")
                && status.contains("diagnostic_not_live=true"),
            "resume status includes compact redaction-safe causality counts",
        )?;
        ensure(
            report
                .artifact_pointers
                .iter()
                .any(|pointer| pointer.id.starts_with("regression_causality_summary:")),
            "resume artifact pointers include regression causality summary evidence id",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some("ee support bundle --workspace . --out <dir> --json")
            }),
            "resume next actions include support-bundle refresh command",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref() == Some("ee regress explain --help")
            }),
            "resume next actions include regress explain command",
        )?;
        for forbidden in [
            "/Users/alice",
            "secret mail body",
            "raw stdout",
            "BEGIN PRIVATE KEY",
            "sk-",
            "ghp_",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("regression causality handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn resume_handoff_surfaces_shadow_policy_summary_without_raw_inputs() -> TestResult {
        let summary = serde_json::json!({
            "schema": "ee.support_bundle.shadow_policy_summary.v1",
            "status": "degraded",
            "artifactCount": 2,
            "validArtifactCount": 1,
            "degradedCodes": ["shadow_policy_evidence_missing"],
            "latestVerdict": {
                "policyDomain": "pack_selection",
                "incumbentPolicyId": "incumbent.pack.mmr_redundancy",
                "candidatePolicyId": "candidate.pack.facility_location",
                "scoreVerdict": "needs_more_evidence",
                "verdict": "abstain",
                "metrics": {
                    "usableEvidence": 1,
                    "utilityDelta": 0.08,
                    "p99LatencyMs": 100
                }
            },
            "policyEvidence": [{
                "artifactHash": "blake3:abcdef1234567890",
                "policyDomain": "pack_selection",
                "degradedCodes": ["shadow_policy_evidence_missing"]
            }],
            "crossLinks": {
                "packReplayEvidenceHashes": ["blake3:packhash"]
            },
            "summaryHash": "blake3:shadowabcdef1234567890"
        });
        let mut report = ResumeReport::new(
            "hcap_shadow_policy".to_owned(),
            PathBuf::from("handoff.json"),
        );

        add_shadow_policy_summary_to_resume(&mut report, &summary);

        let status = report
            .status_summary
            .as_deref()
            .ok_or_else(|| "resume status summary missing".to_owned())?;
        ensure(
            status.contains("Embedded shadow policy summary: status=degraded"),
            "resume status includes shadow policy posture",
        )?;
        ensure(
            status.contains("candidate=candidate.pack.facility_location")
                && status.contains("promotion_verdict=abstain")
                && status.contains("usable_evidence=1")
                && status.contains("raw_memory_bodies_included=false")
                && status.contains("raw_policy_payloads_included=false")
                && status.contains("diagnostic_not_live=true"),
            "resume status includes compact shadow policy verdict and redaction posture",
        )?;
        ensure(
            report
                .artifact_pointers
                .iter()
                .any(|pointer| pointer.id.starts_with("shadow_policy_summary:")),
            "resume artifact pointers include shadow policy summary evidence id",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some("ee support bundle --workspace . --out <dir> --json")
            }),
            "resume next actions include support-bundle refresh command",
        )?;
        ensure(
            report.next_actions.iter().any(|action| {
                action.suggested_command.as_deref()
                    == Some(
                        "scripts/rch_verify.sh -- cargo test --test contracts shadow_run -- --nocapture",
                    )
            }),
            "resume next actions include focused shadow proof command",
        )?;
        ensure(
            report
                .degradations
                .iter()
                .any(|degradation| degradation.code == "shadow_policy_evidence_missing"),
            "resume degraded list includes shadow policy degraded code",
        )?;
        for forbidden in [
            "/Users/alice",
            "raw memory body",
            "raw mail body",
            "raw policy payload /",
            "BEGIN PRIVATE KEY",
            "sk-",
            "ghp_",
        ] {
            ensure(
                !status.contains(forbidden),
                format!("shadow policy handoff status leaked forbidden text {forbidden:?}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn validation_status_has_stable_string_representation() -> TestResult {
        ensure_equal(&ValidationStatus::Valid.as_str(), &"valid", "valid")?;
        ensure_equal(&ValidationStatus::Invalid.as_str(), &"invalid", "invalid")?;
        ensure_equal(&ValidationStatus::Stale.as_str(), &"stale", "stale")?;
        ensure_equal(&ValidationStatus::Partial.as_str(), &"partial", "partial")
    }

    /// Regression guard for the HMAC key-material size cap.
    ///
    /// Pre-fix: `fs::read(path)` pre-sized its `Vec<u8>` from the file's
    /// metadata length, so a peer-planted multi-GiB file at the
    /// workspace HMAC key path would force a matching allocation on
    /// every `ee handoff create` / `ee handoff resume` before
    /// `bytes_to_32_byte_secret`'s 32-byte check could reject the
    /// payload. Post-fix: `ensure_handoff_key_material_within_cap`
    /// stat's the file FIRST and refuses anything over the 1 KiB
    /// ceiling. This test exercises the read paths directly so it
    /// fails closed even when the broader handoff create/resume e2e
    /// is unavailable.
    #[test]
    fn handoff_hmac_key_read_rejects_oversize_payload() -> TestResult {
        let dir = repo_tempdir()?;
        let key_path = hmac_workspace_secret_path(dir.path());
        if let Some(parent) = key_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        // Write a file exactly one byte past the ceiling. Real key
        // files are 32 bytes; the ceiling is two orders of magnitude
        // above that, so this is unambiguously oversize regardless of
        // future tuning of the constant.
        let payload = vec![b'x'; (HANDOFF_KEY_MATERIAL_MAX_BYTES + 1) as usize];
        fs::write(&key_path, &payload).map_err(|error| error.to_string())?;

        // read_or_create_secret takes the regular-file path; the
        // pre-check has already passed because we just wrote a regular
        // file, so the size check is what must reject this.
        match read_or_create_secret(&key_path) {
            Ok(_) => {
                return Err("oversize handoff HMAC key must reject; got Ok(...)".to_owned());
            }
            Err(DomainError::Storage { message, repair }) => {
                ensure(
                    message.contains("byte ceiling"),
                    format!("error must name the ceiling; got {message:?}"),
                )?;
                ensure(
                    repair
                        .as_deref()
                        .is_some_and(|hint| hint.contains("exactly 32 bytes")),
                    format!("repair hint must reference the 32-byte invariant; got {repair:?}"),
                )?;
            }
            Err(other) => {
                return Err(format!(
                    "expected DomainError::Storage from oversize key read; got {other:?}",
                ));
            }
        }

        // read_existing_secret must reject the same way. The
        // missing_code is irrelevant on the size-rejection branch
        // because the size check fires before the bytes_to_32_byte_secret
        // length-mismatch check.
        match read_existing_secret(&key_path, "test_missing") {
            Ok(_) => Err(
                "oversize handoff HMAC key (existing-secret path) must reject; got Ok(...)"
                    .to_owned(),
            ),
            Err(DomainError::Storage { message, .. }) => ensure(
                message.contains("byte ceiling"),
                format!("existing-secret error must name the ceiling; got {message:?}"),
            ),
            Err(other) => Err(format!(
                "expected DomainError::Storage from oversize key read; got {other:?}",
            )),
        }
    }

    /// Contract test for `bd-xmhzk`: capsule `content_hash` uses the bare 16-char
    /// lowercase hex BLAKE3 prefix (`^[0-9a-f]{16}$`), whereas snapshot/fragment
    /// helper digests use the `blake3:<16-hex>` tagged form.
    #[test]
    fn handoff_hash_contract_distinguishes_bare_capsule_hash_from_tagged_snapshot_digests()
    -> TestResult {
        let capsule_hash = compute_content_hash("handoff-capsule-payload");
        ensure_equal(&capsule_hash.len(), &16, "bare capsule content_hash length")?;
        ensure(
            !capsule_hash.starts_with("blake3:"),
            "capsule content_hash must remain bare 16-char hex without blake3: prefix",
        )?;
        ensure(
            capsule_hash
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()),
            format!("capsule content_hash must be lowercase hex, got {capsule_hash:?}"),
        )?;

        let canonical_hash = compute_canonical_capsule_hash(&serde_json::json!({
            "objective": "verify bd-xmhzk hash contract",
            "generated_at": "2026-11-15T00:00:00Z"
        }));
        ensure_equal(
            &canonical_hash.len(),
            &16,
            "canonical capsule content_hash length",
        )?;
        ensure(
            !canonical_hash.starts_with("blake3:"),
            "canonical capsule content_hash must remain bare 16-char hex",
        )?;

        let tree_root = memory_snapshot_tree_root(&[]);
        ensure(
            tree_root.starts_with("blake3:") && tree_root.len() == 23,
            format!("memory_snapshot_tree_root must be blake3:<16-hex>, got {tree_root:?}"),
        )
    }
}
