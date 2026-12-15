//! Read-only next-action snapshot for swarm work allocation.
//!
//! This module intentionally builds on the existing `swarm brief` collectors.
//! SWA1 defines the stable input snapshot; later SWA beads can add ranking and
//! reservation suggestions without re-collecting source state.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::core::beads_integrity::{
    BeadsIntegrityInputs, BeadsIntegrityReport, compose_integrity_report,
    compose_integrity_report_from_br_doctor_json,
};
use crate::core::environment_attestation::{
    EnvironmentAttestationSourceTestVerdict, EnvironmentAttestationSummary,
    EnvironmentAttestationSummaryInputs, EnvironmentAttestationVerdict,
    environment_attestation_summary_from_inputs,
};
use crate::core::install::{
    INSTALL_FRESHNESS_CLAIM_GATE_REQUIRED_SURFACES, InstallCheckOptions,
    check_install_with_required_surfaces,
};
use crate::core::preflight_guard::classify_repair_command_for_preflight;
use crate::core::swarm_brief::{
    AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH, DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS, SwarmBriefBead,
    SwarmBriefCollectOptions, SwarmBriefCommandError, SwarmBriefCommandOutput,
    SwarmBriefCommandRunner, SwarmBriefCommit, SwarmBriefDegradation, SwarmBriefFileReservation,
    SwarmBriefFileSurfaceRisk, SwarmBriefHostProfileSummary, SwarmBriefReport,
    SwarmBriefSourceKind, SwarmBriefSourceStatus, SwarmBriefThreadSummary,
    agent_mail_snapshot_brief_retry_command_template,
    agent_mail_snapshot_producer_command_template, agent_mail_snapshot_session_argv,
    collect_swarm_brief, parse_beads_json,
};
use crate::core::verify_ledger::{RchVerifyRunView, list_rch_verify_blockers};
use crate::db::DbConnection;
use crate::models::InstallCheckReport;
use crate::shadow::{
    ResourceAdmissionInput, ResourceAdmissionReport, ResourceBudgetPosture, ResourceCostClass,
    ResourceDaemonPosture, ResourceHostCalibrationPosture, ResourceLanePressurePosture,
    ResourceLocalCargoPosture, ResourceOperatingProfile, ResourceRchPosture, ResourceReplayPosture,
    ResourceWorkloadPressurePosture, evaluate_resource_profile_budget_admission,
};

pub const SWARM_NEXT_ACTION_SCHEMA_V1: &str = "ee.swarm_next_action.v1";
pub const SWARM_NEXT_ACTION_REDACTION_STATUS: &str =
    "counts_ids_statuses_paths_redacted_no_mail_body_no_file_content";
pub const SWARM_WORK_PACKET_SCHEMA_V1: &str = "ee.swarm.work_packet.v1";
pub const SWARM_WORK_PACKET_CLAIM_GATE_SCHEMA_V1: &str = "ee.swarm.work_packet.claim_gate.v1";
pub const SWARM_REPAIR_PLAN_SCHEMA_V1: &str = "ee.swarm.repair_plan.v1";
pub const SOURCE_AUTHORITY_SNAPSHOT_SCHEMA_V1: &str = "ee.source_authority.snapshot.v1";
pub const SOURCE_AUTHORITY_REDACTION_STATUS: &str = "paths_counts_subjects_only_no_content";
pub const SWARM_WORK_PACKET_REDACTION_STATUS: &str =
    "counts_ids_statuses_path_patterns_command_templates_no_mail_body_no_file_content";
pub const SWARM_REPAIR_PLAN_REDACTION_STATUS: &str =
    "counts_ids_statuses_path_patterns_command_templates_no_mail_body_no_file_content";
const SAME_FILE_PROOF_DEBT_REASON: &str = "unproved_same_file_source_debt";
const EXTERNAL_AGENT_SPACE_ROOT: &str = "/Volumes/USBNVME16TB/temp_agent_space";
const AGENT_MAIL_UNAVAILABLE_CODE: &str = "agent_mail_unavailable";
const BEADS_TRACKER_METADATA_DRIFT_CODE: &str = "beads_tracker_metadata_drift";
const AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE: &str = "agent_mail_semantic_readiness_failed";
const CLAIM_GATE_INSTALL_FRESHNESS_REPAIR: &str = "Run ee install check --json --offline, adopt a current artifact, or request an operator exception.";

// ---------------------------------------------------------------------------
// Actionable-queue source authority (bd-3w4pv.7).
//
// `scripts/br_retry.sh actionable --json` is the swarm's safe claimable-leaf
// queue (open, unassigned, non-epic rows served through the transient-read
// retry guard). Raw `br ready` and `bv --robot-next` are broader advisory
// views, so the claim gate models the actionable queue as a first-class
// evidence source with distinct spawn/timeout/parse failure states.
// ---------------------------------------------------------------------------
const ACTIONABLE_QUEUE_COMMAND_ID: &str = "beads_actionable_queue";
const ACTIONABLE_QUEUE_COMMAND_TEMPLATE: &str = "scripts/br_retry.sh actionable --json";
const ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH: &str = "scripts/br_retry.sh";
// The template above is what agents run, and its bare `br ready` imports a
// newer issues.jsonl into beads.db, which keeps their queue current after a
// pull. The collector promises not to write, so it reads with the three flags
// instead (bd-cjc4r).
const ACTIONABLE_QUEUE_PROBE_ARGS: [&str; 6] = [
    ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH,
    "actionable",
    "--json",
    "--no-auto-import",
    "--no-auto-flush",
    "--allow-stale",
];
// What a copy of the script from before bd-cjc4r prints, with exit 2, when
// given those flags. The collector runs the target workspace's copy.
const ACTIONABLE_QUEUE_LEGACY_SCRIPT_REFUSAL: &str = "actionable only supports --json";
const ACTIONABLE_QUEUE_MAX_CANDIDATE_IDS: usize = 32;
const ACTIONABLE_QUEUE_MAX_CONTRADICTION_EVIDENCE: usize = 8;
const ACTIONABLE_QUEUE_STATE_NOT_EVALUATED: &str = "not_evaluated";
const ACTIONABLE_QUEUE_STATE_READY: &str = "ready";
const ACTIONABLE_QUEUE_STATE_UNAVAILABLE: &str = "unavailable";
const ACTIONABLE_QUEUE_STATE_TIMED_OUT: &str = "timed_out";
const ACTIONABLE_QUEUE_STATE_STALE_FALLBACK: &str = "stale_fallback";
const ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT: &str = "br_retry_script";
const ACTIONABLE_QUEUE_MODE_BRIEF_READY_FILTER: &str = "brief_ready_filter";
const ACTIONABLE_QUEUE_MODE_SKIPPED_BY_FLAG: &str = "skipped_by_flag";
const REQUESTED_CANDIDATE_LOOKUP_NOT_EVALUATED: &str = "not_evaluated";
const REQUESTED_CANDIDATE_LOOKUP_PRESENT: &str = "present";
const REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED: &str = "absent_confirmed";
const REQUESTED_CANDIDATE_LOOKUP_TIMED_OUT: &str = "timed_out";
const REQUESTED_CANDIDATE_LOOKUP_UNAVAILABLE: &str = "unavailable";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwarmNextActionSnapshot {
    pub schema: &'static str,
    pub workspace: String,
    pub redaction_status: &'static str,
    pub inputs: SwarmNextActionInputSummary,
    pub candidates: Vec<SwarmNextActionCandidate>,
    pub stale_work_proposals: Vec<SwarmNextActionStaleWorkProposal>,
    pub coordination: SwarmNextActionCoordinationSummary,
    pub checkout: SwarmNextActionCheckoutSummary,
    pub compile_health: SwarmNextActionCompileHealthSummary,
    pub verification: SwarmNextActionVerificationSummary,
    pub environment: SwarmNextActionEnvironmentSummary,
    pub degraded: Vec<SwarmNextActionDegradation>,
}

impl Serialize for SwarmNextActionSnapshot {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("SwarmNextActionSnapshot", 13)?;
        state.serialize_field("schema", &self.schema)?;
        state.serialize_field("workspace", &self.workspace)?;
        state.serialize_field("redactionStatus", &self.redaction_status)?;
        state.serialize_field("inputs", &self.inputs)?;
        state.serialize_field("candidates", &self.candidates)?;
        state.serialize_field("recommendationCards", &self.recommendation_cards())?;
        state.serialize_field("staleWorkProposals", &self.stale_work_proposals)?;
        state.serialize_field("coordination", &self.coordination)?;
        state.serialize_field("checkout", &self.checkout)?;
        state.serialize_field("compileHealth", &self.compile_health)?;
        state.serialize_field("verification", &self.verification)?;
        state.serialize_field("environment", &self.environment)?;
        state.serialize_field("degraded", &self.degraded)?;
        state.end()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionInputSummary {
    pub source_count: usize,
    pub ready_bead_count: usize,
    pub in_progress_bead_count: usize,
    pub blocked_bead_count: usize,
    pub bv_top_pick_count: usize,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionCandidate {
    pub id: String,
    pub title: String,
    pub source: &'static str,
    pub score_milli: Option<u32>,
    pub status: String,
    pub priority: Option<i64>,
    #[serde(skip)]
    pub issue_type: Option<String>,
    pub assignee: Option<String>,
    pub blocked_by: Vec<String>,
    pub blocked_by_compile_health: bool,
    pub action_hint: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionStaleWorkProposal {
    pub bead_id: String,
    pub title: String,
    pub assignee: Option<String>,
    pub decision: &'static str,
    pub confidence: &'static str,
    pub evidence: Vec<String>,
    pub caveats: Vec<String>,
    pub suggested_commands: Vec<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionRecommendationCard {
    pub card_id: String,
    pub candidate_id: Option<String>,
    pub candidate_source: &'static str,
    pub candidate_summary: String,
    pub decision: &'static str,
    pub confidence: &'static str,
    pub score_inputs: Vec<SwarmNextActionScoreInput>,
    pub suggested_reservations: Vec<SwarmNextActionSuggestedReservation>,
    pub do_not_take_because: Vec<String>,
    pub overlap: SwarmNextActionOverlapDecision,
    pub proof_obligations: Vec<String>,
    pub evidence_caveats: Vec<String>,
    pub fallback_decision: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionScoreInput {
    pub name: &'static str,
    pub value: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionSuggestedReservation {
    pub path_pattern: String,
    pub exclusive: bool,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionOverlapDecision {
    pub decision: &'static str,
    pub queries: Vec<String>,
    pub matched_existing_beads: Vec<String>,
    pub rejected_duplicate_reason: Option<&'static str>,
    pub selected_relation: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionCoordinationSummary {
    pub active_reservation_count: usize,
    pub reservation_holders: Vec<String>,
    pub unread_inbox_count: u64,
    pub ack_required_count: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionCheckoutSummary {
    pub dirty_path_count: usize,
    pub dirty_paths: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionCompileHealthSummary {
    pub safe_to_launch_rch: Option<bool>,
    pub blocker_count: usize,
    pub blockers: Vec<SwarmNextActionCompileHealthBlocker>,
    pub recommended_alternative_work: Vec<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionCompileHealthBlocker {
    pub path: String,
    pub severity: &'static str,
    pub reason: &'static str,
    pub owner_agent: Option<String>,
    pub owner_pattern: Option<String>,
    pub recent_first_error: Option<SwarmNextActionRecentFirstError>,
    pub affected_command_kinds: Vec<String>,
    pub suggested_next_action: &'static str,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionRecentFirstError {
    pub file: String,
    pub line: Option<u64>,
    pub command_kind: Option<String>,
    pub command: Option<String>,
    pub command_hash: Option<String>,
    pub status: Option<String>,
    pub degraded_codes: Vec<String>,
    #[serde(skip)]
    pub source_state_hash: Option<String>,
    #[serde(skip)]
    pub created_at: Option<String>,
    #[serde(skip)]
    pub error_codes: Vec<String>,
    #[serde(skip)]
    pub remote_required: Option<bool>,
    #[serde(skip)]
    pub local_fallback_refused: bool,
    #[serde(skip)]
    pub retry_after: Option<String>,
    #[serde(skip)]
    pub known_blocker: Option<SwarmWorkPacketKnownBlocker>,
    #[serde(skip)]
    pub selector_admission_probe: Option<SwarmWorkPacketRchSelectorAdmissionProbe>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwarmNextActionVerificationSummary {
    pub rch_source_enabled: bool,
    pub remote_only_required: bool,
    pub remote_only_safe: Option<bool>,
    pub healthy_worker_count: Option<u64>,
    pub active_remote_build_count: Option<u64>,
    pub queued_remote_build_count: Option<u64>,
    pub slots_available: Option<u64>,
    pub queue_head_slots_needed: Option<u64>,
    pub active_build_max_age_seconds: Option<u64>,
    pub queue_status: Option<String>,
    pub verifier_evidence: Vec<SwarmNextActionRecentFirstError>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct VerifierSuccessfulProof {
    command_hash: String,
    source_state_hash: String,
    created_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionAdmissionCertificate {
    pub schema: &'static str,
    pub action: &'static str,
    pub rule_id: &'static str,
    pub confidence: &'static str,
    pub service_class: &'static str,
    pub service_time_class: &'static str,
    pub service_time_interval_ms: SwarmNextActionServiceTimeIntervalMs,
    pub queue_risk_class: &'static str,
    pub predictor_coverage: &'static str,
    pub predictor_mode: &'static str,
    pub conservative_reason: Option<&'static str>,
    pub evidence: Vec<String>,
    pub assumptions: Vec<&'static str>,
    pub proof_obligations: Vec<&'static str>,
    pub safety_invariant: &'static str,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionServiceTimeIntervalMs {
    pub lower: u64,
    pub upper: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwarmNextActionServiceTimeEstimate {
    pub service_time_class: &'static str,
    pub service_time_interval_ms: SwarmNextActionServiceTimeIntervalMs,
    pub queue_risk_class: &'static str,
    pub predictor_coverage: &'static str,
    pub predictor_mode: &'static str,
    pub conservative_reason: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwarmNextActionServiceTimeEvidenceRecord {
    pub command_family: String,
    pub duration_ms: u64,
    pub queue_wait_ms: u64,
    pub observed_age_seconds: u64,
    pub failure_class: Option<String>,
    pub worker_class: Option<String>,
    pub duplicate_bead_attribution: bool,
}

impl Serialize for SwarmNextActionVerificationSummary {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("SwarmNextActionVerificationSummary", 14)?;
        state.serialize_field("rchSourceEnabled", &self.rch_source_enabled)?;
        state.serialize_field("remoteOnlyRequired", &self.remote_only_required)?;
        state.serialize_field("remoteOnlySafe", &self.remote_only_safe)?;
        state.serialize_field("healthyWorkerCount", &self.healthy_worker_count)?;
        state.serialize_field("activeRemoteBuildCount", &self.active_remote_build_count)?;
        state.serialize_field("queuedRemoteBuildCount", &self.queued_remote_build_count)?;
        state.serialize_field("slotsAvailable", &self.slots_available)?;
        state.serialize_field("queueHeadSlotsNeeded", &self.queue_head_slots_needed)?;
        state.serialize_field(
            "activeBuildMaxAgeSeconds",
            &self.active_build_max_age_seconds,
        )?;
        state.serialize_field("headOfLineBlocked", &self.head_of_line_blocked())?;
        state.serialize_field("queueRecommendation", &self.queue_recommendation())?;
        state.serialize_field("queueStatus", &self.queue_status)?;
        state.serialize_field("queueEvidence", &self.queue_evidence())?;
        state.serialize_field("admissionCertificate", &self.admission_certificate())?;
        state.end()
    }
}

impl SwarmNextActionVerificationSummary {
    #[must_use]
    pub fn head_of_line_blocked(&self) -> Option<bool> {
        let queued = self.queued_remote_build_count?;
        let slots_available = self.slots_available?;
        let queue_head_slots_needed = self.queue_head_slots_needed?;

        Some(queued > 0 && slots_available > 0 && slots_available < queue_head_slots_needed)
    }

    #[must_use]
    pub fn suspected_orphaned_queued_verifier_count(&self) -> Option<u64> {
        let queued = self.queued_remote_build_count?;
        let active = self.active_remote_build_count?;
        if queued == 0 {
            return Some(0);
        }
        let queue_head_can_start = self
            .slots_available
            .zip(self.queue_head_slots_needed)
            .is_some_and(|(available, needed)| available >= needed);
        let start_stalled = self.queue_status.as_deref() == Some("start_stalled");

        if active == 0 && (queue_head_can_start || start_stalled) {
            Some(queued)
        } else {
            Some(0)
        }
    }

    fn queue_evidence(&self) -> Vec<String> {
        let mut evidence = BTreeSet::new();
        if let Some(count) = self.active_remote_build_count {
            evidence.insert(format!("active_remote_build_count:{count}"));
        }
        if let Some(count) = self.queued_remote_build_count {
            evidence.insert(format!("queued_remote_build_count:{count}"));
        }
        if let Some(slots) = self.slots_available {
            evidence.insert(format!("slots_available:{slots}"));
        }
        if let Some(slots) = self.queue_head_slots_needed {
            evidence.insert(format!("queue_head_slots_needed:{slots}"));
        }
        if let Some(seconds) = self.active_build_max_age_seconds {
            evidence.insert(format!("active_build_max_age_seconds:{seconds}"));
        }
        if let Some(status) = &self.queue_status {
            evidence.insert(format!("queue_status:{status}"));
        }
        if let Some(blocked) = self.head_of_line_blocked() {
            evidence.insert(format!("head_of_line_blocked:{blocked}"));
        }
        if let Some(count) = self.suspected_orphaned_queued_verifier_count()
            && count > 0
        {
            evidence.insert(format!("suspected_orphaned_queued_verifier_count:{count}"));
            evidence.insert("orphaned_queue_cleanup:coordination_first".to_owned());
            evidence.insert("orphaned_queue_cancelability:unknown".to_owned());
        }
        evidence.into_iter().collect()
    }

    fn queue_recommendation(&self) -> Option<&'static str> {
        if self
            .suspected_orphaned_queued_verifier_count()
            .is_some_and(|count| count > 0)
        {
            return Some("avoid_duplicate_verifier_until_orphaned_queue_is_explained");
        }
        if self.head_of_line_blocked() == Some(true) {
            return Some("prefer_static_work_until_queue_head_fits");
        }
        if self.slots_available == Some(0)
            && (self.active_remote_build_count.unwrap_or(0) > 0
                || self.queued_remote_build_count.unwrap_or(0) > 0)
        {
            return Some("wait_for_remote_capacity");
        }
        if self.remote_only_required && self.remote_only_safe == Some(false) {
            return Some("inspect_rch_status_before_launching_more_remote_work");
        }
        if self.remote_only_required && self.remote_only_safe == Some(true) {
            return Some("remote_verification_can_launch_when_ready");
        }
        None
    }

    fn admission_certificate(&self) -> SwarmNextActionAdmissionCertificate {
        let mut assumptions = vec![
            "remote_cargo_is_required_for_build_or_test_work",
            "certificate_is_advisory_and_never_mutates_rch_state",
        ];
        let mut proof_obligations = vec![
            "do_not_launch_duplicate_verifier_without_capacity_evidence",
            "record_admission_decision_in_closeout",
        ];

        let (action, rule_id, confidence) = if self
            .suspected_orphaned_queued_verifier_count()
            .is_some_and(|count| count > 0)
        {
            assumptions.push("queued_verifier_may_be_orphaned_when_start_is_stalled");
            proof_obligations.push("coordinate_before_queue_cleanup_or_retry");
            (
                "coordinate",
                "rch_admission.orphaned_queued_verifier",
                "medium",
            )
        } else if self.head_of_line_blocked() == Some(true) {
            assumptions.push("queue_head_needs_more_slots_than_currently_available");
            proof_obligations.push("prefer_static_work_until_queue_head_fits");
            ("static_work", "rch_admission.head_of_line_convoy", "high")
        } else if self.slots_available == Some(0)
            && (self.active_remote_build_count.unwrap_or(0) > 0
                || self.queued_remote_build_count.unwrap_or(0) > 0)
        {
            assumptions.push("zero_free_slots_means_new_remote_work_extends_queue_delay");
            proof_obligations.push("wait_or_batch_remote_verification");
            ("wait", "rch_admission.no_remote_capacity", "high")
        } else if self.remote_only_required && self.remote_only_safe == Some(false) {
            assumptions.push("remote_only_policy_is_required_but_current_rch_posture_is_not_safe");
            proof_obligations.push("inspect_rch_status_before_launching_more_remote_work");
            ("coordinate", "rch_admission.remote_only_unsafe", "medium")
        } else if self.remote_only_required && self.remote_only_safe == Some(true) {
            assumptions.push("remote_only_policy_is_satisfied_by_current_rch_posture");
            proof_obligations.push("use_rch_wrapper_for_any_cargo_command");
            ("queue", "rch_admission.remote_capacity_available", "medium")
        } else {
            assumptions.push("missing_rch_queue_fields_are_treated_conservatively");
            proof_obligations.push("collect_rch_status_before_remote_verification");
            ("coordinate", "rch_admission.insufficient_evidence", "low")
        };

        let estimate = self.service_time_estimate_with_history(&[]);

        SwarmNextActionAdmissionCertificate {
            schema: "ee.swarm_next_action.rch_admission_certificate.v1",
            action,
            rule_id,
            confidence,
            service_class: if self.remote_only_required {
                "cargo_verifier"
            } else {
                "unknown"
            },
            service_time_class: estimate.service_time_class,
            service_time_interval_ms: estimate.service_time_interval_ms,
            queue_risk_class: estimate.queue_risk_class,
            predictor_coverage: estimate.predictor_coverage,
            predictor_mode: estimate.predictor_mode,
            conservative_reason: estimate.conservative_reason,
            evidence: self.queue_evidence(),
            assumptions,
            proof_obligations,
            safety_invariant: "monotonic_queue_pressure_never_increases_aggression",
        }
    }

    #[must_use]
    pub fn service_time_estimate_with_history(
        &self,
        records: &[SwarmNextActionServiceTimeEvidenceRecord],
    ) -> SwarmNextActionServiceTimeEstimate {
        if records.is_empty() {
            return self.conservative_service_time_estimate("missing", "missing_history");
        }
        if records.len() < 5 {
            return self.conservative_service_time_estimate("sparse", "sparse_history");
        }
        if records
            .iter()
            .all(|record| record.observed_age_seconds > 7 * 24 * 60 * 60)
        {
            return self.conservative_service_time_estimate("stale", "stale_history");
        }
        if records.iter().any(|record| {
            record
                .failure_class
                .as_deref()
                .is_some_and(|class| matches!(class, "coverage_miss" | "prediction_miss"))
        }) {
            return self
                .conservative_service_time_estimate("miscalibrated", "miscalibrated_predictor");
        }
        if records
            .iter()
            .any(|record| record.duplicate_bead_attribution)
            && self.queued_remote_build_count.unwrap_or(0) > 0
        {
            return self.conservative_service_time_estimate("sparse", "duplicate_queued_verifier");
        }

        let mut durations = records
            .iter()
            .map(|record| record.duration_ms.saturating_add(record.queue_wait_ms))
            .collect::<Vec<_>>();
        durations.sort_unstable();
        let p50 = percentile(&durations, 50);
        let p90 = percentile(&durations, 90);
        if p90 > p50.saturating_mul(4).max(1) {
            return self.conservative_service_time_estimate("heavy_tailed", "heavy_tailed_history");
        }

        let lower = percentile(&durations, 20);
        let upper = p90.max(lower).saturating_add(30_000);
        SwarmNextActionServiceTimeEstimate {
            service_time_class: service_time_class_for_upper_bound(upper),
            service_time_interval_ms: SwarmNextActionServiceTimeIntervalMs { lower, upper },
            queue_risk_class: self.queue_risk_class(),
            predictor_coverage: "healthy",
            predictor_mode: "calibrated",
            conservative_reason: None,
        }
    }

    fn conservative_service_time_estimate(
        &self,
        predictor_coverage: &'static str,
        conservative_reason: &'static str,
    ) -> SwarmNextActionServiceTimeEstimate {
        let queue_risk_class = self.queue_risk_class();
        let (lower, upper) = match queue_risk_class {
            "low" => (60_000, 600_000),
            "medium" => (180_000, 900_000),
            "high" => (300_000, 1_800_000),
            "blocked" => (900_000, 3_600_000),
            _ => (300_000, 1_800_000),
        };
        SwarmNextActionServiceTimeEstimate {
            service_time_class: service_time_class_for_upper_bound(upper),
            service_time_interval_ms: SwarmNextActionServiceTimeIntervalMs { lower, upper },
            queue_risk_class,
            predictor_coverage,
            predictor_mode: "fallback",
            conservative_reason: Some(conservative_reason),
        }
    }

    fn queue_risk_class(&self) -> &'static str {
        if self
            .suspected_orphaned_queued_verifier_count()
            .is_some_and(|count| count > 0)
        {
            return "blocked";
        }
        if self.head_of_line_blocked() == Some(true)
            || (self.slots_available == Some(0)
                && (self.active_remote_build_count.unwrap_or(0) > 0
                    || self.queued_remote_build_count.unwrap_or(0) > 0))
            || (self.remote_only_required && self.remote_only_safe == Some(false))
        {
            return "high";
        }
        if self.queued_remote_build_count.unwrap_or(0) > 0 {
            return "medium";
        }
        if self.remote_only_required
            && self.remote_only_safe == Some(true)
            && self.slots_available.unwrap_or(0) > 0
        {
            return "low";
        }
        "unknown"
    }
}

fn percentile(sorted_values: &[u64], percentile: usize) -> u64 {
    debug_assert!(!sorted_values.is_empty());
    let last = sorted_values.len() - 1;
    let index = (last * percentile + 99) / 100;
    sorted_values[index.min(last)]
}

fn service_time_class_for_upper_bound(upper_ms: u64) -> &'static str {
    match upper_ms {
        0..=120_000 => "short",
        120_001..=600_000 => "medium",
        600_001..=1_800_000 => "long",
        _ => "long_tail",
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionEnvironmentSummary {
    pub cargo_target_externalized: bool,
    pub tmpdir_externalized: bool,
    pub external_agent_space_present: bool,
    pub disk_pressure_hint_count: usize,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmNextActionDegradation {
    pub code: String,
    pub source: String,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacket {
    pub schema: &'static str,
    pub packet_id: String,
    pub workspace: String,
    pub redaction_status: &'static str,
    pub observed_state_class: &'static str,
    pub recommended_action: SwarmWorkPacketRecommendedAction,
    pub candidates: Vec<SwarmWorkPacketCandidate>,
    pub coordination: SwarmWorkPacketCoordination,
    pub tracker_integrity: BeadsIntegrityReport,
    pub rch_proof_posture: SwarmWorkPacketRchProofPosture,
    pub verification: SwarmWorkPacketVerification,
    pub source_provenance: Vec<SwarmWorkPacketSourceProvenance>,
    pub resource_admission: SwarmWorkPacketResourceAdmission,
    pub mutation_policy: SwarmWorkPacketMutationPolicy,
    pub degraded: Vec<SwarmWorkPacketDegradation>,
    #[serde(skip)]
    claim_gate_install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
    #[serde(skip)]
    claim_gate_actionable_queue: SwarmWorkPacketActionableQueueEvidence,
    #[serde(skip)]
    claim_gate_requested_candidate: SwarmWorkPacketRequestedCandidateEvidence,
    #[serde(skip)]
    source_authority_command_timeout_ms: u64,
    /// Bounded, redaction-safe host-profile evidence (recommended/effective
    /// operating profile and calibration freshness) derived once from the
    /// `ee swarm brief` host-profile summary. Carried outside the serialized
    /// packet body so the claim-gate projection re-derives resource admission
    /// from the same host evidence instead of pretending workstation/fresh.
    #[serde(skip)]
    host_profile_admission: SwarmWorkPacketHostProfileAdmission,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketRecommendedAction {
    pub action: &'static str,
    pub candidate_id: Option<String>,
    pub confidence: &'static str,
    pub safe_to_claim: Option<bool>,
    pub reasons: Vec<String>,
    pub proof_obligations: Vec<String>,
    pub suggested_commands: Vec<String>,
    pub suggested_command_actions: Vec<SwarmWorkPacketCommandAction>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketCommandAction {
    pub command_id: &'static str,
    pub display_command: String,
    pub argv: Vec<String>,
    pub shell_required: bool,
    pub copy_safety: &'static str,
    pub mutates_state: bool,
    pub required_substrate: &'static str,
    pub when: &'static str,
    pub rationale: &'static str,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketCandidate {
    pub id: String,
    pub title: String,
    pub source: &'static str,
    pub status: String,
    pub priority: Option<i64>,
    pub assignee: Option<String>,
    pub ownership: &'static str,
    pub edit_scope: SwarmWorkPacketCandidateEditScope,
    pub decision: &'static str,
    pub collision_risk: &'static str,
    pub unsafe_reasons: Vec<String>,
    pub stale_reasons: Vec<String>,
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketCandidateEditScope {
    pub state: &'static str,
    pub paths: Vec<String>,
    pub source_refs: Vec<String>,
}

/// Explicit operator input for one exact Bead lookup. Free text in the
/// tracker cannot supply this authority. Only existing repository files
/// are supported, so every component can be checked for aliases.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReviewedEditScope {
    candidate_id: String,
    workspace: String,
    tracker_sha256: String,
    paths: Vec<String>,
}

impl ReviewedEditScope {
    pub(crate) fn parse(
        json: &str,
        workspace: &Path,
        candidate: Option<&str>,
    ) -> Result<Self, &'static str> {
        if json.len() > 16_384 {
            return Err("Reviewed edit scope exceeds 16 KiB.");
        }
        let mut scope: Self = serde_json::from_str(json)
            .map_err(|_| "Expected candidateId, workspace, trackerSha256 and paths.")?;
        if scope.candidate_id.is_empty() || Some(scope.candidate_id.as_str()) != candidate {
            return Err("Reviewed scope must match the requested candidate exactly.");
        }
        if !(1..=32).contains(&scope.paths.len()) {
            return Err("Review between 1 and 32 exact file paths.");
        }
        scope.paths.sort();
        scope.validate(workspace)?;
        Ok(scope)
    }

    pub(crate) fn validate(&self, workspace: &Path) -> Result<(), &'static str> {
        use std::io::Read;

        let root = workspace
            .canonicalize()
            .map_err(|_| "Cannot resolve the workspace.")?;
        if root.to_str() != Some(self.workspace.as_str()) {
            return Err("Reviewed scope belongs to a different workspace.");
        }
        let mut unique = BTreeSet::new();
        for path in &self.paths {
            if path.len() > 512
                || !unique.insert(path.to_ascii_lowercase())
                || path.split('/').any(|part| {
                    part.is_empty()
                        || part.ends_with('.')
                        || part.eq_ignore_ascii_case(".git")
                        || part.eq_ignore_ascii_case(".beads")
                        || !part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
            {
                return Err("Expected distinct, literal repository-relative file paths.");
            }
            let file = root.join(path);
            if !file.is_file() || file.canonicalize().as_ref().ok() != Some(&file) {
                return Err("Reviewed paths must name existing files without symlinks.");
            }
        }
        let tracker = root.join(".beads/issues.jsonl");
        if !tracker.is_file() || tracker.canonicalize().as_ref().ok() != Some(&tracker) {
            return Err("Cannot bind review to the workspace tracker.");
        }
        let mut input = std::fs::File::open(tracker).map_err(|_| "Cannot open the tracker.")?;
        let mut hash = Sha256::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let size = input
                .read(&mut buffer)
                .map_err(|_| "Cannot read the tracker.")?;
            if size == 0 {
                break;
            }
            hash.update(&buffer[..size]);
        }
        if finalized_sha256_hex(hash) != self.tracker_sha256 {
            return Err("Tracker changed since review. Inspect the current Bead and paths again.");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGate {
    pub schema: &'static str,
    pub gate_id: String,
    pub packet_id: String,
    pub workspace: String,
    pub redaction_status: &'static str,
    pub requested_candidate_id: Option<String>,
    pub verdict: &'static str,
    pub safe_to_claim: bool,
    pub selected_candidate: Option<SwarmWorkPacketClaimGateCandidate>,
    pub recommended_action: &'static str,
    pub recommended_safe_to_claim: Option<bool>,
    pub source_authority: SwarmWorkPacketClaimGateSourceAuthority,
    pub source_authority_snapshot: SwarmWorkPacketClaimGateSourceAuthoritySnapshot,
    pub actionable_queue: SwarmWorkPacketClaimGateActionableQueue,
    pub resource_admission: SwarmWorkPacketResourceAdmission,
    pub unsafe_reasons: Vec<String>,
    pub stale_reasons: Vec<String>,
    pub source_refs: Vec<String>,
    pub degraded_codes: Vec<String>,
    pub next_command_actions: Vec<SwarmWorkPacketCommandAction>,
    pub claim_command_action: Option<SwarmWorkPacketCommandAction>,
    pub recovery_actions: Vec<SwarmWorkPacketClaimGateRecoveryAction>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateCandidate {
    pub id: String,
    pub title: String,
    pub source: &'static str,
    pub status: String,
    pub priority: Option<i64>,
    pub assignee: Option<String>,
    pub ownership: &'static str,
    pub edit_scope: SwarmWorkPacketCandidateEditScope,
    pub decision: &'static str,
    pub collision_risk: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateSourceAuthority {
    pub tracker_authoritative: bool,
    pub tracker_health: &'static str,
    pub agent_mail_status: &'static str,
    pub reservation_authoritative: Option<bool>,
    pub inbox_authoritative: Option<bool>,
    pub rch_remote_only_required: bool,
    pub rch_safe_to_launch_cargo_verification: Option<bool>,
    pub environment_verdict: &'static str,
    pub source_test_verdict: &'static str,
    pub remote_verification_admitted: Option<bool>,
    pub local_cargo_fallback_observed: Option<bool>,
    pub install_freshness_verdict: &'static str,
    pub install_freshness_authoritative: Option<bool>,
    pub install_freshness_repair: Option<&'static str>,
    pub source_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateSourceAuthoritySnapshot {
    pub schema: &'static str,
    pub snapshot_id: String,
    pub provenance_hash: String,
    pub redaction_status: &'static str,
    pub overall: SwarmWorkPacketClaimGateSourceAuthoritySnapshotOverall,
    pub candidate_evidence: Option<SwarmWorkPacketClaimGateSourceAuthoritySnapshotCandidate>,
    pub source_states: Vec<SwarmWorkPacketClaimGateSourceAuthoritySnapshotSourceState>,
    pub degraded_codes: Vec<String>,
    pub repair_guidance: Vec<SwarmWorkPacketClaimGateSourceAuthoritySnapshotRepair>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateSourceAuthoritySnapshotOverall {
    pub verdict: &'static str,
    pub fail_closed: bool,
    pub authoritative_source_count: u64,
    pub degraded_source_count: u64,
    pub unavailable_source_count: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateSourceAuthoritySnapshotCandidate {
    pub candidate_id: String,
    pub lookup_outcome: &'static str,
    pub stale_fallback_present: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateSourceAuthoritySnapshotSourceState {
    pub source_kind: &'static str,
    pub state: &'static str,
    pub authoritative: bool,
    pub freshness_state: &'static str,
    pub timed_out: bool,
    pub exit_class: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateSourceAuthoritySnapshotRepair {
    pub source_kind: &'static str,
    pub state: &'static str,
    pub guidance: Option<String>,
    pub command: Option<String>,
    pub safety: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketResourceAdmission {
    pub schema: &'static str,
    pub policy_domain: &'static str,
    pub policy_id: &'static str,
    pub side_effect_free: bool,
    pub advisory_only: bool,
    pub can_authorize_claim: bool,
    pub surface: &'static str,
    pub command_class: &'static str,
    pub decision: &'static str,
    pub requested_profile: Option<&'static str>,
    pub effective_profile: &'static str,
    pub recommended_profile: &'static str,
    pub estimated_cost_class: &'static str,
    pub source_posture: SwarmWorkPacketResourceAdmissionSourcePosture,
    pub evidence_freshness: &'static str,
    pub reason_codes: Vec<String>,
    pub abstention_reasons: Vec<String>,
    pub next_commands: Vec<String>,
    pub next_command_actions: Vec<SwarmWorkPacketCommandAction>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketResourceAdmissionSourcePosture {
    pub host_calibration: &'static str,
    pub resource_budget: &'static str,
    pub rch: &'static str,
    pub local_cargo: &'static str,
    pub lane_pressure: &'static str,
    pub workload_pressure: &'static str,
    pub daemon: &'static str,
    pub replay: &'static str,
    pub redaction_posture_verified: bool,
    pub source_count: usize,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateRecoveryAction {
    pub priority: u8,
    pub kind: &'static str,
    pub command_action: Option<SwarmWorkPacketCommandAction>,
    pub mutates_state: bool,
    pub required_substrate: &'static str,
    pub rationale: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlan {
    pub schema: &'static str,
    pub plan_id: String,
    pub packet_id: String,
    pub gate_id: String,
    pub generated_at: String,
    pub workspace: String,
    pub redaction_status: &'static str,
    pub ordering: SwarmRepairPlanOrdering,
    pub source_gate: SwarmRepairPlanSourceGate,
    pub source_evidence: Vec<SwarmRepairPlanSourceEvidence>,
    pub action_vocabulary: Vec<SwarmRepairPlanActionVocabularyEntry>,
    pub actions: Vec<SwarmRepairPlanAction>,
    pub stop_conditions: Vec<SwarmRepairPlanStopCondition>,
    pub non_mutation_policy: SwarmRepairPlanNonMutationPolicy,
    pub degraded: Vec<SwarmWorkPacketDegradation>,
    pub provenance_hash: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanOrdering {
    pub source_evidence: &'static str,
    pub action_vocabulary: &'static str,
    pub actions: &'static str,
    pub stop_conditions: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanSourceGate {
    pub gate_id: String,
    pub packet_id: String,
    pub requested_candidate_id: Option<String>,
    pub selected_candidate_id: Option<String>,
    pub verdict: &'static str,
    pub safe_to_claim: bool,
    pub recommended_action: &'static str,
    pub recommended_safe_to_claim: Option<bool>,
    pub unsafe_reason_count: usize,
    pub stale_reason_count: usize,
    pub degraded_codes: Vec<String>,
    pub claim_command_action_present: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanSourceEvidence {
    pub source_id: String,
    pub source_kind: &'static str,
    pub state: &'static str,
    pub authoritative: bool,
    pub freshness_state: &'static str,
    pub timed_out: bool,
    pub exit_class: &'static str,
    pub detail: String,
    pub degraded_codes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanActionVocabularyEntry {
    pub kind: &'static str,
    pub safety_class: &'static str,
    pub execution_boundary: &'static str,
    pub description: &'static str,
    pub requires_fresh_authority: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanAction {
    pub priority: u8,
    pub kind: &'static str,
    pub title: &'static str,
    pub safety: SwarmRepairPlanActionSafety,
    pub command_action: Option<SwarmWorkPacketCommandAction>,
    pub manual_step: Option<String>,
    pub source_refs: Vec<String>,
    pub rationale: String,
    pub stop_condition_refs: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanActionSafety {
    pub safety_class: &'static str,
    pub copy_safety: &'static str,
    pub mutates_state: bool,
    pub mutates_tracker_state: bool,
    pub mutates_external_state: bool,
    pub requires_human_approval: bool,
    pub preflight_required: bool,
    pub execution_boundary: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanStopCondition {
    pub id: &'static str,
    pub kind: &'static str,
    pub terminal: bool,
    pub description: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRepairPlanNonMutationPolicy {
    pub side_effect_free: bool,
    pub claims_beads: bool,
    pub reserves_files: bool,
    pub sends_agent_mail: bool,
    pub mutates_tracker: bool,
    pub runs_cargo: bool,
    pub stages_git: bool,
    pub deletes_files: bool,
    pub executes_repairs: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthoritySnapshot {
    pub schema: &'static str,
    pub snapshot_id: String,
    pub generated_at: String,
    pub workspace: SwarmSourceAuthorityWorkspace,
    pub redaction_status: &'static str,
    pub ordering: SwarmSourceAuthorityOrdering,
    pub sources: Vec<SwarmSourceAuthorityRecord>,
    pub candidate_evidence: Option<SwarmSourceAuthorityCandidateEvidence>,
    pub contradictions: Vec<SwarmSourceAuthorityContradiction>,
    pub overall: SwarmSourceAuthorityOverall,
    pub degraded: Vec<SwarmSourceAuthorityDegradation>,
    pub provenance_hash: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityWorkspace {
    pub workspace_label: String,
    pub workspace_id_hash: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityOrdering {
    pub sources: &'static str,
    pub evidence: &'static str,
    pub contradictions: &'static str,
}

impl SwarmSourceAuthorityOrdering {
    const fn stable() -> Self {
        Self {
            sources: "sourceKind ascending byte order",
            evidence: "evidenceId ascending byte order",
            contradictions: "contradictionId ascending byte order",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityRecord {
    pub source_kind: &'static str,
    pub state: &'static str,
    pub authoritative: bool,
    pub freshness: SwarmSourceAuthorityFreshness,
    pub budget: SwarmSourceAuthorityBudget,
    pub exit: SwarmSourceAuthorityExit,
    pub partial_data: SwarmSourceAuthorityPartialData,
    pub fallback: SwarmSourceAuthorityFallback,
    pub repair: SwarmSourceAuthorityRepair,
    pub evidence_id: String,
    pub status_detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actionable_queue: Option<SwarmSourceAuthorityActionableQueue>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityFreshness {
    pub captured_at: Option<String>,
    pub age_ms: Option<u64>,
    pub stale_after_ms: Option<u64>,
    /// The NORMALISED freshness vocabulary: **`"fresh" | "stale" | "unknown"`**,
    /// produced only by [`source_authority_freshness_from_provenance`], which is
    /// the single bridge from the raw vocabularies.
    ///
    /// **`"current"` belongs to the RAW vocabulary, not to this field** -- see
    /// [`crate::core::swarm_brief::SwarmBriefSourceFreshness::state`]
    /// (`"current" | "unknown" | "stale"`). The bridge maps `"current"` here to
    /// `"fresh"`; mixing the two in a comparison is bd-6zxuu's defect.
    ///
    /// **The field NAME is not a type.** `freshness_state` is also the name of a
    /// field on `recall.rs`'s memory-anchor types, which carry the RAW
    /// vocabulary, and of a `work_packet_source_status` parameter that is handed
    /// a value read off `SwarmBriefSourceFreshness::state`. So a value reaching
    /// something spelled `freshness_state` is NOT evidence it is normalised.
    /// This is why `scripts/check-freshness-vocabulary.py` gates only the
    /// unambiguous `.freshness.state` access path and documents the rest here.
    pub freshness_state: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityBudget {
    pub command_budget_ms: Option<u64>,
    pub elapsed_ms: Option<u64>,
    pub timed_out: bool,
    pub retries_used: u64,
    pub retry_budget: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityExit {
    pub exit_class: &'static str,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityPartialData {
    pub available: bool,
    pub dropped_sections: Vec<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityFallback {
    pub active: bool,
    pub fallback_kind: Option<&'static str>,
    pub fallback_age_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityRepair {
    pub guidance: Option<String>,
    pub command: Option<String>,
    pub safety: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityActionableQueue {
    pub command_id: &'static str,
    pub command_template: &'static str,
    pub row_count: Option<u64>,
    pub candidate_ids: Vec<String>,
    pub truncated_candidate_count: u64,
    pub filter_contract: SwarmWorkPacketActionableQueueFilterContract,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityCandidateEvidence {
    pub candidate_id: String,
    pub lookup_outcome: &'static str,
    pub present_in: Vec<String>,
    pub absent_from: Vec<String>,
    pub unavailable_in: Vec<String>,
    pub stale_fallback_presence: SwarmSourceAuthorityStaleFallbackPresence,
    pub explanation: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityStaleFallbackPresence {
    pub present: Option<bool>,
    pub source_kind: Option<&'static str>,
    pub fallback_age_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityContradiction {
    pub contradiction_id: String,
    pub source_a: &'static str,
    pub source_b: &'static str,
    pub field: &'static str,
    pub classification: &'static str,
    pub resolution: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityOverall {
    pub verdict: &'static str,
    pub fail_closed: bool,
    pub authoritative_source_count: u64,
    pub degraded_source_count: u64,
    pub unavailable_source_count: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSourceAuthorityDegradation {
    pub code: String,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
    pub source_kind: Option<String>,
}

impl From<&SwarmSourceAuthoritySnapshot> for SwarmWorkPacketClaimGateSourceAuthoritySnapshot {
    fn from(snapshot: &SwarmSourceAuthoritySnapshot) -> Self {
        let mut degraded_codes = snapshot
            .degraded
            .iter()
            .map(|entry| entry.code.clone())
            .collect::<Vec<_>>();
        degraded_codes.sort();
        degraded_codes.dedup();

        let repair_guidance = snapshot
            .sources
            .iter()
            .filter(|source| {
                source.state != "ready"
                    || source.repair.guidance.is_some()
                    || source.repair.command.is_some()
            })
            .map(
                |source| SwarmWorkPacketClaimGateSourceAuthoritySnapshotRepair {
                    source_kind: source.source_kind,
                    state: source.state,
                    guidance: source.repair.guidance.clone(),
                    command: source.repair.command.clone(),
                    safety: source.repair.safety,
                },
            )
            .collect();

        Self {
            schema: snapshot.schema,
            snapshot_id: snapshot.snapshot_id.clone(),
            provenance_hash: snapshot.provenance_hash.clone(),
            redaction_status: snapshot.redaction_status,
            overall: SwarmWorkPacketClaimGateSourceAuthoritySnapshotOverall {
                verdict: snapshot.overall.verdict,
                fail_closed: snapshot.overall.fail_closed,
                authoritative_source_count: snapshot.overall.authoritative_source_count,
                degraded_source_count: snapshot.overall.degraded_source_count,
                unavailable_source_count: snapshot.overall.unavailable_source_count,
            },
            candidate_evidence: snapshot.candidate_evidence.as_ref().map(|candidate| {
                SwarmWorkPacketClaimGateSourceAuthoritySnapshotCandidate {
                    candidate_id: candidate.candidate_id.clone(),
                    lookup_outcome: candidate.lookup_outcome,
                    stale_fallback_present: candidate.stale_fallback_presence.present,
                }
            }),
            source_states: snapshot
                .sources
                .iter()
                .map(
                    |source| SwarmWorkPacketClaimGateSourceAuthoritySnapshotSourceState {
                        source_kind: source.source_kind,
                        state: source.state,
                        authoritative: source.authoritative,
                        freshness_state: source.freshness.freshness_state,
                        timed_out: source.budget.timed_out,
                        exit_class: source.exit.exit_class,
                    },
                )
                .collect(),
            degraded_codes,
            repair_guidance,
        }
    }
}

/// Raw actionable-queue evidence collected once per work packet
/// (bd-3w4pv.7). The queue command is `scripts/br_retry.sh actionable
/// --json`, run read-only with the bounded source-command timeout.
///
/// Precedence contract (also documented in
/// `docs/swarm/source_authority_snapshot.md`):
///
/// 1. Actionable-queue presence is necessary but never sufficient: a
///    present candidate still needs tracker authority, Agent Mail
///    reservation evidence, RCH posture, and the conflict gate to agree
///    before `claimCommandAction` is emitted.
/// 2. BV recommendations stay advisory unless the recommended id is in
///    the actionable queue AND the gate passes; a BV pick that Beads
///    marks blocked or that is absent from the queue surfaces as a
///    `bv_advisory_contradiction`, never as a claim command.
/// 3. Raw `br ready` rows never override the actionable queue or gate
///    safety; rows the queue excludes are reported through the bounded
///    exclusion accounting, not promoted to claims.
/// 4. Timeout is not absence: a timed-out queue read keeps the distinct
///    `timed_out` state and fails closed instead of reporting the
///    candidate as absent.
/// 5. `queue_state == "not_evaluated"` (packets built without the
///    collector, e.g. archived payloads or snapshot-only consumers)
///    never blocks; consumers can see the queue was not consulted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwarmWorkPacketActionableQueueEvidence {
    pub collection_mode: &'static str,
    pub queue_state: &'static str,
    pub exit_class: &'static str,
    pub row_count: Option<u64>,
    /// Full sorted, deduplicated id set used for membership checks.
    /// Bounded to `ACTIONABLE_QUEUE_MAX_CANDIDATE_IDS` only at claim-gate
    /// serialization time so truncation never corrupts presence checks.
    pub candidate_ids: Vec<String>,
    pub exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting,
}

impl SwarmWorkPacketActionableQueueEvidence {
    #[must_use]
    pub const fn not_evaluated() -> Self {
        Self {
            collection_mode: ACTIONABLE_QUEUE_STATE_NOT_EVALUATED,
            queue_state: ACTIONABLE_QUEUE_STATE_NOT_EVALUATED,
            exit_class: ACTIONABLE_QUEUE_STATE_NOT_EVALUATED,
            row_count: None,
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        }
    }
}

/// Bounded accounting of tracker rows the actionable queue excludes
/// (counts only, never row content). `raw_ready_count` is the raw
/// `br ready` row count; the structural buckets count rows the filter
/// contract excludes by definition, and the ready-row buckets classify
/// ready rows absent from the queue (parent epics, assigned rows).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketActionableQueueExclusionAccounting {
    pub raw_ready_count: Option<u64>,
    pub excluded_epic_count: u64,
    pub excluded_assigned_count: u64,
    pub excluded_blocked_count: u64,
    pub excluded_deferred_count: u64,
    pub excluded_in_progress_count: u64,
    pub excluded_other_count: u64,
}

impl SwarmWorkPacketActionableQueueExclusionAccounting {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            raw_ready_count: None,
            excluded_epic_count: 0,
            excluded_assigned_count: 0,
            excluded_blocked_count: 0,
            excluded_deferred_count: 0,
            excluded_in_progress_count: 0,
            excluded_other_count: 0,
        }
    }
}

/// The static filter contract of `scripts/br_retry.sh actionable --json`:
/// only open, unassigned, non-epic rows pass; blocked, deferred, and
/// in-progress rows are structurally excluded because the queue is built
/// from `br ready`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketActionableQueueFilterContract {
    pub excludes_epics: bool,
    pub excludes_assigned: bool,
    pub excludes_blocked: bool,
    pub excludes_deferred: bool,
    pub excludes_in_progress: bool,
}

impl SwarmWorkPacketActionableQueueFilterContract {
    #[must_use]
    pub const fn actionable() -> Self {
        Self {
            excludes_epics: true,
            excludes_assigned: true,
            excludes_blocked: true,
            excludes_deferred: true,
            excludes_in_progress: true,
        }
    }
}

/// Claim-gate projection of the actionable-queue evidence chain
/// (bd-3w4pv.7). Redaction: bounded bead ids and counts only — no row
/// titles, no raw command stdout, no host-private paths.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketClaimGateActionableQueue {
    pub command_id: &'static str,
    pub display_command: &'static str,
    pub mutates_state: bool,
    pub collection_mode: &'static str,
    pub queue_state: &'static str,
    pub exit_class: &'static str,
    pub authoritative: bool,
    pub row_count: Option<u64>,
    pub candidate_ids: Vec<String>,
    pub truncated_candidate_count: u64,
    pub filter_contract: SwarmWorkPacketActionableQueueFilterContract,
    pub exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting,
    pub candidate_state: &'static str,
    pub bv_advisory_contradiction: bool,
    pub tracker_authority_degraded: bool,
    pub contradiction_evidence: Vec<String>,
}

/// Hidden direct-Beads evidence for an explicitly requested candidate.
/// The row is redacted and evaluated into the same candidate contract as
/// packet candidates, but it is deliberately excluded from packet
/// serialization and packet-id material so a claim-gate lookup cannot
/// rewrite recommendation ranking or the bounded candidate projection.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SwarmWorkPacketRequestedCandidateEvidence {
    candidate_id: Option<String>,
    lookup_state: &'static str,
    exit_class: &'static str,
    structurally_actionable: Option<bool>,
    candidate: Option<SwarmWorkPacketCandidate>,
}

impl SwarmWorkPacketRequestedCandidateEvidence {
    const fn not_evaluated() -> Self {
        Self {
            candidate_id: None,
            lookup_state: REQUESTED_CANDIDATE_LOOKUP_NOT_EVALUATED,
            exit_class: REQUESTED_CANDIDATE_LOOKUP_NOT_EVALUATED,
            structurally_actionable: None,
            candidate: None,
        }
    }

    fn applies_to(&self, candidate_id: &str) -> bool {
        self.candidate_id.as_deref() == Some(candidate_id)
            && self.lookup_state != REQUESTED_CANDIDATE_LOOKUP_NOT_EVALUATED
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RequestedCandidateLookup {
    Present {
        bead: SwarmBriefBead,
        blocked_by: Vec<String>,
    },
    AbsentConfirmed,
    TimedOut,
    Unavailable {
        exit_class: &'static str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SwarmWorkPacketClaimGateInstallFreshness {
    verdict: &'static str,
    authoritative: Option<bool>,
    repair: Option<&'static str>,
    blocks_claim: bool,
}

impl SwarmWorkPacketClaimGateInstallFreshness {
    const fn not_evaluated() -> Self {
        Self {
            verdict: "not_evaluated",
            authoritative: None,
            repair: None,
            blocks_claim: false,
        }
    }

    const fn fresh() -> Self {
        Self {
            verdict: "fresh",
            authoritative: Some(true),
            repair: None,
            blocks_claim: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketCoordination {
    pub active_claim_count: usize,
    pub dirty_path_count: usize,
    pub file_collision_count: usize,
    pub agent_mail: SwarmWorkPacketAgentMail,
    pub active_claims: Vec<SwarmWorkPacketActiveClaim>,
    pub file_collisions: Vec<SwarmWorkPacketFileCollision>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketAgentMail {
    pub status: &'static str,
    pub health_level: Option<&'static str>,
    pub unread_count: Option<u64>,
    pub ack_required_count: Option<u64>,
    pub degraded_codes: Vec<String>,
    pub recovery_mode: Option<&'static str>,
    pub archive_index_parity: Option<&'static str>,
    pub reservation_authoritative: Option<bool>,
    pub inbox_authoritative: Option<bool>,
    pub fallback_actions: Vec<SwarmWorkPacketAgentMailFallbackAction>,
    pub semantic_readiness: Option<SwarmWorkPacketAgentMailSemanticReadiness>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<SwarmWorkPacketAgentMailRecovery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub durability_state: Option<&'static str>,
    /// Fresh, validated snapshot identity used only to distinguish this
    /// agent's claims and reservations from peer ownership. The public
    /// contract exposes the derived ownership class, never the raw identity.
    #[serde(skip)]
    pub agent_name: Option<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketAgentMailFallbackAction {
    pub kind: &'static str,
    pub summary: &'static str,
    pub command: Option<String>,
    pub command_action: Option<SwarmWorkPacketCommandAction>,
    pub manual_step: Option<&'static str>,
    pub repair_safety: SwarmWorkPacketRepairSafety,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketRepairSafety {
    pub risk_class: &'static str,
    pub preflight_command: Option<String>,
    pub requires_human_approval: bool,
    pub mutates_external_state: bool,
    pub mutates_tracker_state: bool,
    pub privacy_class: &'static str,
    pub next_action: &'static str,
    pub rule_id: &'static str,
    pub source: &'static str,
    pub reason_code: &'static str,
    pub evidence: Vec<&'static str>,
    pub preconditions: Vec<&'static str>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketAgentMailSemanticReadiness {
    pub status: &'static str,
    pub reason: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketAgentMailRecovery {
    pub mode: &'static str,
    pub status: Option<&'static str>,
    pub reason: Option<&'static str>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketActiveClaim {
    pub bead_id: String,
    pub assignee: Option<String>,
    pub status: String,
    pub updated_at: Option<String>,
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketFileCollision {
    pub path_pattern: String,
    pub risk: &'static str,
    pub owners: Vec<String>,
    pub related_bead_ids: Vec<String>,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketRchProofPosture {
    pub source_enabled: bool,
    pub remote_only_required: bool,
    pub posture: &'static str,
    pub healthy_worker_count: Option<u64>,
    pub safe_to_launch_cargo_verification: Option<bool>,
    pub local_fallback_prevented: bool,
    pub blocker_codes: Vec<String>,
    pub known_blockers: Vec<SwarmWorkPacketKnownBlocker>,
    pub retry_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector_admission_probe: Option<SwarmWorkPacketRchSelectorAdmissionProbe>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketRchSelectorAdmissionBlocker {
    pub kind: String,
    pub retry_guidance: String,
    pub evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_build_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_command_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_command_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_posture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slots_owned: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workers_healthy: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workers_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slots_available: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slots_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_escalation: Option<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketRchSelectorAdmissionProbe {
    pub schema: &'static str,
    pub status: Option<String>,
    pub required_runtime: Option<String>,
    pub workers_reported: Vec<String>,
    pub daemon_workers_reported: Vec<String>,
    pub workers_reported_count: u64,
    pub daemon_workers_reported_count: u64,
    pub selected_worker: Option<String>,
    pub selection_failure_reason: Option<String>,
    pub workers_vs_selection_contradiction: bool,
    pub path_normalization_warning: Option<String>,
    pub remote_required: bool,
    pub local_fallback_refused: bool,
    pub admission_blocker: Option<SwarmWorkPacketRchSelectorAdmissionBlocker>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketKnownBlocker {
    pub code: String,
    pub fingerprint: String,
    pub command_hash: Option<String>,
    pub message: Option<String>,
    pub remediation_bead: Option<String>,
    pub retry_after: Option<String>,
    pub remote_required: bool,
    pub local_fallback_refused: bool,
    pub degraded_codes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketVerification {
    pub required_commands: Vec<SwarmWorkPacketVerificationCommand>,
    pub static_checks: Vec<SwarmWorkPacketVerificationCommand>,
    pub closeout_evidence_required: bool,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketVerificationCommand {
    pub command_id: &'static str,
    pub command_template: String,
    pub command_action: SwarmWorkPacketCommandAction,
    pub required_substrate: &'static str,
    pub when: &'static str,
    pub last_outcome: &'static str,
    pub last_command_hash: Option<String>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketSourceProvenance {
    pub source: String,
    pub collector: &'static str,
    /// A THIRD vocabulary, overlapping both freshness ones without matching
    /// either: **`"fresh" | "stale" | "degraded" | "unavailable" | "skipped"`**.
    /// Produced only by [`work_packet_source_status`], which is also the only
    /// place the raw `"ready" | "degraded" | "unavailable" | "skipped" |
    /// "not_configured"` source-status spelling is read.
    pub status: &'static str,
    /// Carries the RAW vocabulary -- **`"current" | "unknown" | "stale"`** --
    /// because its one producer (`work_packet_source_provenance`) copies
    /// [`crate::core::swarm_brief::SwarmBriefSourceFreshness::state`] straight in.
    ///
    /// So the `Some("current" | "fresh")` arm of
    /// [`source_authority_freshness_from_provenance`] never sees `"fresh"` from
    /// this tree. That alternative is deliberate tolerance, not bd-6zxuu's
    /// defect: both spellings map to the same output, so the dead alternative
    /// changes no behaviour, whereas bd-6zxuu's dead guard silently rerouted a
    /// healthy source. Keep it -- `"fresh"` is the spelling a caller is most
    /// likely to reach for -- and do not read its deadness as a bug to fix.
    pub freshness: Option<String>,
    pub digest: Option<String>,
    pub redaction: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketMutationPolicy {
    pub side_effect_free: bool,
    pub claims_beads: bool,
    pub reserves_files: bool,
    pub sends_agent_mail: bool,
    pub runs_cargo: bool,
    pub stages_git: bool,
    pub deletes_files: bool,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorkPacketDegradation {
    pub code: String,
    pub source: String,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
}

#[must_use]
pub fn collect_swarm_next_action_snapshot(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
) -> SwarmNextActionSnapshot {
    collect_swarm_next_action_snapshot_with_verifier_evidence(options, runner, &[])
}

#[must_use]
pub fn collect_swarm_next_action_snapshot_with_verifier_evidence(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    verifier_evidence: &[SwarmNextActionRecentFirstError],
) -> SwarmNextActionSnapshot {
    let brief = collect_swarm_brief(options, runner);
    SwarmNextActionSnapshot::from_swarm_brief_with_verifier_evidence(&brief, verifier_evidence)
}

#[must_use]
pub fn collect_swarm_work_packet_with_verifier_evidence(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    verifier_evidence: &[SwarmNextActionRecentFirstError],
    requested_candidate_id: Option<&str>,
) -> SwarmWorkPacket {
    collect_swarm_work_packet_with_review(
        options,
        runner,
        verifier_evidence,
        requested_candidate_id,
        None,
    )
}

pub(crate) fn collect_swarm_work_packet_with_review(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    verifier_evidence: &[SwarmNextActionRecentFirstError],
    requested_candidate_id: Option<&str>,
    reviewed: Option<&ReviewedEditScope>,
) -> SwarmWorkPacket {
    let brief = collect_swarm_brief(options, runner);
    let tracker_integrity = collect_work_packet_tracker_integrity(options, runner, &brief);
    let actionable_queue = collect_work_packet_actionable_queue_evidence(options, runner, &brief);
    let mut verifier_evidence = verifier_evidence.to_vec();
    verifier_evidence.extend(collect_work_packet_ledger_verifier_evidence(
        &options.workspace,
    ));
    let snapshot = SwarmNextActionSnapshot::from_swarm_brief_with_verifier_evidence(
        &brief,
        &verifier_evidence,
    );
    let mut packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
        &brief,
        &snapshot,
        tracker_integrity,
    );
    packet.source_authority_command_timeout_ms = options.command_timeout_ms;
    packet.apply_claim_gate_install_freshness(collect_work_packet_claim_gate_install_freshness());
    packet.apply_claim_gate_actionable_queue(actionable_queue);
    if let Some(candidate_id) = requested_candidate_id {
        let lookup = collect_requested_candidate_lookup(options, runner, candidate_id);
        let evidence = work_packet_requested_candidate_evidence_from_lookup(
            candidate_id,
            lookup,
            &brief,
            &snapshot,
            &packet,
            reviewed,
        );
        packet.apply_claim_gate_requested_candidate(evidence);
    }
    packet
}

#[must_use]
pub fn collect_source_authority_snapshot_for_work_packet(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    verifier_evidence: &[SwarmNextActionRecentFirstError],
    requested_candidate_id: Option<&str>,
) -> SwarmSourceAuthoritySnapshot {
    let packet = collect_swarm_work_packet_with_verifier_evidence(
        options,
        runner,
        verifier_evidence,
        requested_candidate_id,
    );
    packet.source_authority_snapshot(requested_candidate_id)
}

fn collect_work_packet_claim_gate_install_freshness() -> SwarmWorkPacketClaimGateInstallFreshness {
    let report = check_install_with_required_surfaces(
        &InstallCheckOptions {
            current_binary: env::current_exe().ok(),
            offline: true,
            ..InstallCheckOptions::default()
        },
        INSTALL_FRESHNESS_CLAIM_GATE_REQUIRED_SURFACES,
    );
    work_packet_claim_gate_install_freshness_from_report(&report)
}

fn collect_work_packet_ledger_verifier_evidence(
    workspace: &Path,
) -> Vec<SwarmNextActionRecentFirstError> {
    let Ok(database_path) =
        crate::core::config_surface::resolve_workspace_database_path(workspace, None)
    else {
        return Vec::new();
    };
    if !database_path.exists() {
        return Vec::new();
    }
    let Ok(connection) = DbConnection::open_file(&database_path) else {
        return Vec::new();
    };
    let canonical_workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let requested = crate::core::curate::stable_workspace_id(&canonical_workspace);
    let workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        &connection,
        &requested,
        &[workspace, canonical_workspace.as_path()],
    )
    .unwrap_or(requested);
    let Ok(report) =
        list_rch_verify_blockers(&connection, &workspace_id, None, &Utc::now().to_rfc3339())
    else {
        return Vec::new();
    };
    report
        .blockers
        .iter()
        .map(verifier_evidence_from_ledger_blocker)
        .collect()
}

fn collect_work_packet_tracker_integrity(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    brief: &SwarmBriefReport,
) -> BeadsIntegrityReport {
    if !options
        .enabled_sources
        .contains(&SwarmBriefSourceKind::Beads)
    {
        return fallback_work_packet_tracker_integrity(brief, true);
    }

    match runner.run(
        "br",
        &["doctor", "--json", "--no-db"],
        &options.workspace,
        options.command_timeout_ms,
    ) {
        Ok(output) => work_packet_tracker_integrity_from_doctor_stdout(&output.stdout)
            .unwrap_or_else(|| fallback_work_packet_tracker_integrity(brief, true)),
        Err(crate::core::swarm_brief::SwarmBriefCommandError::Failed { stdout, .. }) => {
            work_packet_tracker_integrity_from_doctor_stdout(&stdout)
                .unwrap_or_else(|| fallback_work_packet_tracker_integrity(brief, true))
        }
        Err(_) => fallback_work_packet_tracker_integrity(brief, true),
    }
}

fn work_packet_tracker_integrity_from_doctor_stdout(stdout: &str) -> Option<BeadsIntegrityReport> {
    compose_integrity_report_from_br_doctor_json(
        stdout,
        ".beads/issues.jsonl",
        ".beads/beads.db",
        true,
    )
    .ok()
}

fn default_work_packet_tracker_integrity(brief: &SwarmBriefReport) -> BeadsIntegrityReport {
    fallback_work_packet_tracker_integrity(brief, false)
}

fn fallback_work_packet_tracker_integrity(
    brief: &SwarmBriefReport,
    force_non_authoritative: bool,
) -> BeadsIntegrityReport {
    let record_count = brief_beads_record_count(brief);
    let merge_artifact_paths: &[String] = &[];
    compose_integrity_report(BeadsIntegrityInputs {
        jsonl_path: ".beads/issues.jsonl",
        db_path: ".beads/beads.db",
        jsonl_record_count: record_count,
        db_record_count: record_count,
        auto_import_enabled: true,
        external_changes_pending_import: force_non_authoritative
            || brief_has_pending_beads_import(brief),
        dirty_issue_count: 0,
        merge_artifact_paths,
        jsonl_parse_error: None,
    })
}

fn brief_beads_record_count(brief: &SwarmBriefReport) -> u64 {
    (brief.beads.ready.len()
        + brief.beads.blocked.len()
        + brief.beads.in_progress.len()
        + brief.beads.deferred.len()) as u64
}

fn brief_has_pending_beads_import(brief: &SwarmBriefReport) -> bool {
    brief.degraded.iter().any(|degradation| {
        degradation.source == SwarmBriefSourceKind::Beads
            && degradation.code == "beads_tracker_stale"
    })
}

/// Collect the actionable-queue evidence (bd-3w4pv.7) read-only.
///
/// When the workspace ships `scripts/br_retry.sh`, the queue is read as
/// `scripts/br_retry.sh actionable --json --no-auto-import --no-auto-flush
/// --allow-stale` through the bounded source-command timeout
/// (`collection_mode = "br_retry_script"`). Spawn failure, timeout (runner
/// timeout or the script's own exit 124), and parse failure stay distinct
/// states — a timed-out read must never be collapsed into candidate absence.
///
/// Workspaces without the script, or with a copy from before bd-cjc4r that
/// refuses the three flags, fall back to applying the same filter contract
/// (open, unassigned, non-epic) to the brief's `br ready` rows
/// (`collection_mode = "brief_ready_filter"`); when the brief's Beads
/// source was itself degraded or stale the fallback evidence is marked
/// `stale_fallback` and stays advisory.
///
/// This collector never claims Beads, reserves files, sends Agent Mail,
/// runs Cargo, changes git state, or writes beads.db: the only command it
/// may spawn is the queue probe, and the flags stop br from importing.
#[must_use]
pub fn collect_work_packet_actionable_queue_evidence(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    brief: &SwarmBriefReport,
) -> SwarmWorkPacketActionableQueueEvidence {
    if !options
        .enabled_sources
        .contains(&SwarmBriefSourceKind::Beads)
    {
        return SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_SKIPPED_BY_FLAG,
            queue_state: ACTIONABLE_QUEUE_STATE_UNAVAILABLE,
            exit_class: "unknown",
            row_count: None,
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        };
    }
    // Never execute a repository-controlled script by default from declared
    // read-only work-packet / repair-plan commands (#97). Only callers that
    // explicitly opt in via `allow_workspace_br_retry_script` invoke the
    // workspace helper; default collection filters the `br ready` rows
    // gathered directly from PATH in-process.
    if options.allow_workspace_br_retry_script
        && options
            .workspace
            .join(ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH)
            .is_file()
    {
        let outcome = runner.run(
            "bash",
            &ACTIONABLE_QUEUE_PROBE_ARGS,
            &options.workspace,
            options.command_timeout_ms,
        );
        match outcome {
            Err(SwarmBriefCommandError::Failed {
                status: Some(2),
                stderr,
                ..
            }) if stderr.contains(ACTIONABLE_QUEUE_LEGACY_SCRIPT_REFUSAL) => {
                actionable_queue_evidence_from_brief_fallback(brief)
            }
            outcome => actionable_queue_evidence_from_script_outcome(outcome, brief),
        }
    } else {
        actionable_queue_evidence_from_brief_fallback(brief)
    }
}

fn actionable_queue_failure_evidence(
    queue_state: &'static str,
    exit_class: &'static str,
    brief: &SwarmBriefReport,
) -> SwarmWorkPacketActionableQueueEvidence {
    SwarmWorkPacketActionableQueueEvidence {
        collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
        queue_state,
        exit_class,
        row_count: None,
        candidate_ids: Vec::new(),
        exclusion_accounting: actionable_queue_exclusion_accounting(brief, &[]),
    }
}

fn actionable_queue_evidence_from_script_outcome(
    outcome: Result<SwarmBriefCommandOutput, SwarmBriefCommandError>,
    brief: &SwarmBriefReport,
) -> SwarmWorkPacketActionableQueueEvidence {
    match outcome {
        Ok(output) => actionable_queue_evidence_from_script_stdout(&output.stdout, brief),
        Err(SwarmBriefCommandError::TimedOut { .. }) => {
            actionable_queue_failure_evidence(ACTIONABLE_QUEUE_STATE_TIMED_OUT, "timeout", brief)
        }
        // The retry wrapper signals its own per-attempt br timeout as 124.
        Err(SwarmBriefCommandError::Failed {
            status: Some(124), ..
        }) => actionable_queue_failure_evidence(ACTIONABLE_QUEUE_STATE_TIMED_OUT, "timeout", brief),
        // 127: bash could not resolve the script or the script could not
        // resolve br — a spawn failure, not a tracker answer.
        Err(SwarmBriefCommandError::Failed {
            status: Some(127), ..
        })
        | Err(SwarmBriefCommandError::Unavailable(_)) => actionable_queue_failure_evidence(
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE,
            "spawn_failed",
            brief,
        ),
        Err(SwarmBriefCommandError::InvalidUtf8(_)) => actionable_queue_failure_evidence(
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE,
            "parse_failed",
            brief,
        ),
        Err(SwarmBriefCommandError::Failed { .. }) => {
            actionable_queue_failure_evidence(ACTIONABLE_QUEUE_STATE_UNAVAILABLE, "unknown", brief)
        }
    }
}

/// Parse `scripts/br_retry.sh actionable --json` stdout (a JSON array of
/// already-filtered ready rows) into actionable-queue evidence. Public so
/// fixture-driven conformance tests can replay captured queue output
/// without spawning processes. Only bead ids and counts are retained.
#[must_use]
pub fn actionable_queue_evidence_from_script_stdout(
    stdout: &str,
    brief: &SwarmBriefReport,
) -> SwarmWorkPacketActionableQueueEvidence {
    let Ok(rows) = serde_json::from_str::<Vec<Value>>(stdout.trim()) else {
        return actionable_queue_failure_evidence(
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE,
            "parse_failed",
            brief,
        );
    };
    let mut candidate_ids = rows
        .iter()
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    candidate_ids.sort();
    candidate_ids.dedup();
    SwarmWorkPacketActionableQueueEvidence {
        collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
        queue_state: ACTIONABLE_QUEUE_STATE_READY,
        exit_class: "ok",
        row_count: Some(rows.len() as u64),
        exclusion_accounting: actionable_queue_exclusion_accounting(brief, &candidate_ids),
        candidate_ids,
    }
}

fn actionable_queue_evidence_from_brief_fallback(
    brief: &SwarmBriefReport,
) -> SwarmWorkPacketActionableQueueEvidence {
    let beads_source = brief
        .sources
        .iter()
        .find(|source| source.source == SwarmBriefSourceKind::Beads);
    let (queue_state, exit_class) = match beads_source {
        // `"current"`, NOT `"fresh"`. `SwarmBriefSourceFreshness::state` is a
        // `&'static str` whose value domain is exactly {"current", "unknown",
        // "stale"} -- every construction goes through
        // `SwarmBriefSourceFreshness::current()` (state "current"),
        // `::unknown()` (state "unknown"), or one of the two struct literals in
        // swarm_brief.rs that set "stale"/"current". Nothing anywhere produces
        // "fresh", so this guard could never be true and this arm was
        // unreachable: a Ready AND current Beads source fell through to the
        // `stale_fallback` arm below.
        //
        // That was not a cosmetic mislabel. `stale_fallback` sets
        // `stale_source_kind` (:3181) and maps to `external_state_required`
        // (:4842), and `authoritative` requires READY (:5188) -- so the brief
        // fallback asked for external state and declined to call its own
        // evidence authoritative even on a perfectly healthy brief. The
        // sibling check on the AgentMail source in handoff.rs:175 compares
        // against "current", which is the correct vocabulary.
        Some(source)
            if source.status == SwarmBriefSourceStatus::Ready
                && source.freshness.state == "current" =>
        {
            (ACTIONABLE_QUEUE_STATE_READY, "ok")
        }
        Some(source)
            if matches!(
                source.status,
                SwarmBriefSourceStatus::Ready | SwarmBriefSourceStatus::Degraded
            ) =>
        {
            (ACTIONABLE_QUEUE_STATE_STALE_FALLBACK, "ok")
        }
        _ => (ACTIONABLE_QUEUE_STATE_UNAVAILABLE, "unknown"),
    };
    let mut candidate_ids = brief
        .beads
        .ready
        .iter()
        .filter(|bead| brief_bead_is_actionable(bead))
        .map(|bead| bead.id.clone())
        .collect::<Vec<_>>();
    candidate_ids.sort();
    candidate_ids.dedup();
    SwarmWorkPacketActionableQueueEvidence {
        collection_mode: ACTIONABLE_QUEUE_MODE_BRIEF_READY_FILTER,
        queue_state,
        exit_class,
        row_count: (queue_state != ACTIONABLE_QUEUE_STATE_UNAVAILABLE)
            .then(|| candidate_ids.len() as u64),
        exclusion_accounting: actionable_queue_exclusion_accounting(brief, &candidate_ids),
        candidate_ids,
    }
}

/// The same filter contract `scripts/br_retry.sh actionable --json`
/// applies to `br ready` rows: open, unassigned, non-epic.
fn brief_bead_is_actionable(bead: &SwarmBriefBead) -> bool {
    bead.status == "open"
        && bead
            .assignee
            .as_deref()
            .is_none_or(|assignee| assignee.is_empty())
        && bead.issue_type.as_deref() != Some("epic")
}

/// Resolve one explicitly requested id from Beads without relying on the
/// bounded packet recommendation set. The argument vector is fixed and
/// shell-free; auto import/flush are disabled so this remains a read-only
/// authority probe. Only the structured ISSUE_NOT_FOUND error confirms
/// absence. Every other failed, malformed, or mismatched response stays
/// unavailable or timed out and must fail closed.
fn collect_requested_candidate_lookup(
    options: &SwarmBriefCollectOptions,
    runner: &impl SwarmBriefCommandRunner,
    candidate_id: &str,
) -> RequestedCandidateLookup {
    if !options
        .enabled_sources
        .contains(&SwarmBriefSourceKind::Beads)
    {
        return RequestedCandidateLookup::Unavailable {
            exit_class: "skipped_by_flag",
        };
    }
    let outcome = runner.run(
        "br",
        &[
            "show",
            candidate_id,
            "--json",
            "--no-auto-import",
            "--no-auto-flush",
            "--allow-stale",
        ],
        &options.workspace,
        options.command_timeout_ms,
    );
    match outcome {
        Ok(output) => requested_candidate_lookup_from_stdout(&output.stdout, candidate_id),
        Err(SwarmBriefCommandError::TimedOut { .. })
        | Err(SwarmBriefCommandError::Failed {
            status: Some(124), ..
        }) => RequestedCandidateLookup::TimedOut,
        Err(SwarmBriefCommandError::Failed { stdout, stderr, .. })
            if requested_candidate_absence_error(&stdout, candidate_id)
                || requested_candidate_absence_error(&stderr, candidate_id) =>
        {
            RequestedCandidateLookup::AbsentConfirmed
        }
        Err(SwarmBriefCommandError::Failed {
            status: Some(127), ..
        })
        | Err(SwarmBriefCommandError::Unavailable(_)) => RequestedCandidateLookup::Unavailable {
            exit_class: "spawn_failed",
        },
        Err(SwarmBriefCommandError::InvalidUtf8(_)) => RequestedCandidateLookup::Unavailable {
            exit_class: "parse_failed",
        },
        Err(SwarmBriefCommandError::Failed { .. }) => RequestedCandidateLookup::Unavailable {
            exit_class: "nonzero_exit",
        },
    }
}

fn requested_candidate_lookup_from_stdout(
    stdout: &str,
    candidate_id: &str,
) -> RequestedCandidateLookup {
    let Ok(mut beads) = parse_beads_json(stdout, "direct_lookup") else {
        return RequestedCandidateLookup::Unavailable {
            exit_class: "parse_failed",
        };
    };
    if beads.len() != 1 || beads[0].id != candidate_id {
        return RequestedCandidateLookup::Unavailable {
            exit_class: "parse_failed",
        };
    }
    let Some(blocked_by) = requested_candidate_blockers(stdout, candidate_id) else {
        return RequestedCandidateLookup::Unavailable {
            exit_class: "parse_failed",
        };
    };
    RequestedCandidateLookup::Present {
        bead: beads.remove(0),
        blocked_by,
    }
}

fn requested_candidate_absence_error(payload: &str, candidate_id: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(payload.trim()) else {
        return false;
    };
    if value.pointer("/error/code").and_then(Value::as_str) != Some("ISSUE_NOT_FOUND") {
        return false;
    }
    value
        .pointer("/error/context/searched_id")
        .and_then(Value::as_str)
        == Some(candidate_id)
}

fn requested_candidate_blockers(stdout: &str, candidate_id: &str) -> Option<Vec<String>> {
    let value = serde_json::from_str::<Value>(stdout.trim()).ok()?;
    let rows = value
        .as_array()
        .or_else(|| value.get("items").and_then(Value::as_array))
        .or_else(|| value.get("issues").and_then(Value::as_array))
        .or_else(|| value.get("result").and_then(Value::as_array))?;
    if rows.len() != 1 || rows[0].get("id").and_then(Value::as_str) != Some(candidate_id) {
        return None;
    }
    let row = &rows[0];
    let mut blocked_by = BTreeSet::new();
    for key in ["blocked_by", "blockedBy"] {
        if let Some(values) = row.get(key).and_then(Value::as_array) {
            for value in values {
                if let Some(id) = value
                    .as_str()
                    .or_else(|| value.get("id").and_then(Value::as_str))
                {
                    blocked_by.insert(id.to_owned());
                }
            }
        }
    }
    if let Some(dependencies) = row.get("dependencies").and_then(Value::as_array) {
        for dependency in dependencies {
            let dependency_type = dependency
                .get("dependency_type")
                .or_else(|| dependency.get("dependencyType"))
                .and_then(Value::as_str);
            let active = dependency
                .get("status")
                .and_then(Value::as_str)
                .is_none_or(|status| status != "closed");
            if matches!(dependency_type, Some("blocks" | "blocked_by"))
                && active
                && let Some(id) = dependency.get("id").and_then(Value::as_str)
            {
                blocked_by.insert(id.to_owned());
            }
        }
    }
    Some(blocked_by.into_iter().collect())
}

fn actionable_queue_exclusion_accounting(
    brief: &SwarmBriefReport,
    queue_ids: &[String],
) -> SwarmWorkPacketActionableQueueExclusionAccounting {
    let mut accounting = SwarmWorkPacketActionableQueueExclusionAccounting {
        raw_ready_count: Some(brief.beads.ready.len() as u64),
        excluded_blocked_count: brief.beads.blocked.len() as u64,
        excluded_deferred_count: brief.beads.deferred.len() as u64,
        excluded_in_progress_count: brief.beads.in_progress.len() as u64,
        ..SwarmWorkPacketActionableQueueExclusionAccounting::empty()
    };
    for bead in &brief.beads.ready {
        if queue_ids.iter().any(|id| id == &bead.id) {
            continue;
        }
        if bead.issue_type.as_deref() == Some("epic") {
            accounting.excluded_epic_count += 1;
        } else if bead
            .assignee
            .as_deref()
            .is_some_and(|assignee| !assignee.is_empty())
        {
            accounting.excluded_assigned_count += 1;
        } else {
            accounting.excluded_other_count += 1;
        }
    }
    accounting
}

fn work_packet_source_authority_snapshot(
    packet: &SwarmWorkPacket,
    requested_candidate_id: Option<&str>,
) -> SwarmSourceAuthoritySnapshot {
    let candidate = work_packet_claim_gate_candidate(packet, requested_candidate_id);
    let lookup_candidate_id = requested_candidate_id.or_else(|| {
        candidate
            .map(|candidate| candidate.id.as_str())
            .filter(|candidate_id| {
                packet
                    .claim_gate_requested_candidate
                    .applies_to(candidate_id)
            })
    });
    let actionable_queue =
        work_packet_claim_gate_actionable_queue(packet, candidate, requested_candidate_id);
    let install_freshness = work_packet_claim_gate_install_freshness(packet);
    work_packet_source_authority_snapshot_from_gate(
        packet,
        lookup_candidate_id,
        candidate,
        &actionable_queue,
        install_freshness,
    )
}

fn work_packet_source_authority_snapshot_from_gate(
    packet: &SwarmWorkPacket,
    requested_candidate_id: Option<&str>,
    candidate: Option<&SwarmWorkPacketCandidate>,
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
    install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
) -> SwarmSourceAuthoritySnapshot {
    let candidate_id = candidate
        .map(|candidate| candidate.id.as_str())
        .or(requested_candidate_id);

    let mut sources = source_authority_source_kinds()
        .iter()
        .map(|kind| {
            source_authority_record(
                packet,
                kind,
                actionable_queue,
                install_freshness,
                requested_candidate_id,
            )
        })
        .collect::<Vec<_>>();
    sources.sort_by(|left, right| left.source_kind.cmp(right.source_kind));

    let candidate_evidence = candidate_id.map(|id| {
        source_authority_candidate_evidence(
            packet,
            &actionable_queue,
            id,
            requested_candidate_id.is_some(),
        )
    });
    let mut contradictions =
        source_authority_contradictions(&actionable_queue, candidate_evidence.as_ref());
    contradictions.sort_by(|left, right| left.contradiction_id.cmp(&right.contradiction_id));
    let mut degraded = source_authority_degraded(packet, &sources, candidate_evidence.as_ref());
    degraded.sort();
    degraded.dedup();
    let overall = source_authority_overall(&sources, candidate_evidence.as_ref(), &contradictions);
    let hash_input = serde_json::to_vec(&(
        packet.workspace.as_str(),
        &sources,
        &candidate_evidence,
        &contradictions,
        &overall,
        &degraded,
    ))
    .unwrap_or_default();
    let hash = blake3::hash(&hash_input).to_hex().to_string();
    let workspace_hash = blake3::hash(packet.workspace.as_bytes())
        .to_hex()
        .to_string();

    SwarmSourceAuthoritySnapshot {
        schema: SOURCE_AUTHORITY_SNAPSHOT_SCHEMA_V1,
        snapshot_id: format!("sas-{}", &hash[..16]),
        generated_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        workspace: SwarmSourceAuthorityWorkspace {
            workspace_label: packet.workspace.clone(),
            workspace_id_hash: format!("blake3:{}", &workspace_hash[..16]),
        },
        redaction_status: SOURCE_AUTHORITY_REDACTION_STATUS,
        ordering: SwarmSourceAuthorityOrdering::stable(),
        sources,
        candidate_evidence,
        contradictions,
        overall,
        degraded,
        provenance_hash: format!("blake3:{hash}"),
    }
}

fn source_authority_source_kinds() -> [&'static str; 12] {
    [
        "actionable_queue",
        "agent_mail",
        "beads",
        "bv",
        "git",
        "host_profile",
        "installed_binary",
        "memory_drift",
        "rch",
        "support_bundle",
        "toolchain",
        "workspace_hygiene",
    ]
}

fn source_authority_record(
    packet: &SwarmWorkPacket,
    source_kind: &'static str,
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
    install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
    candidate_id: Option<&str>,
) -> SwarmSourceAuthorityRecord {
    match source_kind {
        "actionable_queue" => {
            return source_authority_actionable_queue_record(packet, actionable_queue);
        }
        "beads" => {
            if let Some(record) =
                source_authority_requested_candidate_beads_record(packet, candidate_id)
            {
                return record;
            }
        }
        "installed_binary" => return source_authority_install_record(packet, install_freshness),
        "workspace_hygiene" => return source_authority_workspace_hygiene_record(packet),
        "support_bundle" => {
            return source_authority_unavailable_record(
                packet,
                source_kind,
                "support bundle evidence was not supplied for this decision",
                None,
            );
        }
        _ => {}
    }

    let provenance = packet
        .source_provenance
        .iter()
        .find(|source| source_authority_normalize_source(&source.source) == source_kind);
    let Some(provenance) = provenance else {
        return source_authority_unavailable_record(
            packet,
            source_kind,
            "source was not consulted by the work-packet collector",
            None,
        );
    };

    let degraded = source_authority_degradations_for(packet, source_kind);
    let mut state = source_authority_state_from_provenance(source_kind, provenance, &degraded);
    if source_kind == "agent_mail" && agent_mail_blocks_claim(&packet.coordination.agent_mail) {
        state = if agent_mail_recovery_is_corrupt(&packet.coordination.agent_mail) {
            "corrupt_recovery"
        } else {
            "degraded_read_only"
        };
    }
    if source_kind == "rch"
        && packet.rch_proof_posture.remote_only_required
        && packet.rch_proof_posture.safe_to_launch_cargo_verification != Some(true)
        && state == "ready"
    {
        state = "degraded_read_only";
    }
    let authoritative = state == "ready"
        && source_kind != "bv"
        && !(source_kind == "agent_mail"
            && agent_mail_blocks_claim(&packet.coordination.agent_mail));
    let freshness = source_authority_freshness_from_provenance(provenance);
    let timed_out = state == "timed_out";
    let repair = source_authority_repair_for(source_kind, state, degraded.first());
    let status_detail = source_authority_status_detail(source_kind, state, provenance.status);
    source_authority_record_with(
        packet,
        source_kind,
        state,
        authoritative,
        freshness,
        source_authority_budget(packet, source_kind, timed_out),
        SwarmSourceAuthorityExit {
            exit_class: if timed_out { "timeout" } else { "ok" },
            exit_code: None,
        },
        source_authority_partial_data(source_kind, state),
        source_authority_fallback(state, provenance.freshness.as_deref()),
        repair,
        status_detail,
        None,
    )
}

fn source_authority_requested_candidate_beads_record(
    packet: &SwarmWorkPacket,
    candidate_id: Option<&str>,
) -> Option<SwarmSourceAuthorityRecord> {
    let evidence = &packet.claim_gate_requested_candidate;
    let candidate_id = candidate_id?;
    if !evidence.applies_to(candidate_id) {
        return None;
    }
    let state = match evidence.lookup_state {
        REQUESTED_CANDIDATE_LOOKUP_TIMED_OUT => "timed_out",
        REQUESTED_CANDIDATE_LOOKUP_UNAVAILABLE => "unavailable",
        _ if !packet.tracker_integrity.br_reads_authoritative => "stale_fallback",
        REQUESTED_CANDIDATE_LOOKUP_PRESENT | REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED => "ready",
        _ => "unavailable",
    };
    let timed_out = state == "timed_out";
    let exit_class = match (state, evidence.exit_class) {
        ("timed_out", _) => "timeout",
        ("unavailable", "spawn_failed") => "spawn_failed",
        ("unavailable", "parse_failed") => "parse_failed",
        ("unavailable", _) => "unknown",
        _ => "ok",
    };
    let display_command =
        format!("br show {candidate_id} --json --no-auto-import --no-auto-flush --allow-stale");
    Some(source_authority_record_with(
        packet,
        "beads",
        state,
        state == "ready",
        SwarmSourceAuthorityFreshness {
            captured_at: None,
            age_ms: (state == "ready").then_some(0),
            stale_after_ms: Some(300_000),
            freshness_state: if state == "ready" { "fresh" } else { "unknown" },
        },
        SwarmSourceAuthorityBudget {
            command_budget_ms: Some(packet.source_authority_command_timeout_ms),
            elapsed_ms: timed_out.then_some(packet.source_authority_command_timeout_ms),
            timed_out,
            retries_used: 0,
            retry_budget: 0,
        },
        SwarmSourceAuthorityExit {
            exit_class,
            exit_code: timed_out.then_some(124),
        },
        SwarmSourceAuthorityPartialData {
            available: matches!(state, "ready" | "stale_fallback"),
            dropped_sections: (!matches!(state, "ready" | "stale_fallback"))
                .then(|| vec!["candidate_row".to_owned()])
                .unwrap_or_default(),
            reason: (state != "ready").then(|| {
                "direct candidate lookup did not provide fresh authoritative row evidence"
                    .to_owned()
            }),
        },
        SwarmSourceAuthorityFallback {
            active: state == "stale_fallback",
            fallback_kind: (state == "stale_fallback").then_some("stale_safe_snapshot"),
            fallback_age_ms: None,
        },
        SwarmSourceAuthorityRepair {
            guidance: (state != "ready").then(|| {
                "Retry the bounded read-only candidate lookup; only a structured exact-id not-found answer confirms absence."
                    .to_owned()
            }),
            command: (state != "ready").then_some(display_command),
            safety: "read_only_probe",
        },
        match state {
            "ready" => "direct Beads candidate lookup answered authoritatively".to_owned(),
            "timed_out" => {
                "direct Beads candidate lookup timed out; absence is not confirmed".to_owned()
            }
            "stale_fallback" => {
                "direct Beads candidate lookup is stale-safe fallback only".to_owned()
            }
            _ => "direct Beads candidate lookup was unavailable or malformed".to_owned(),
        },
        None,
    ))
}

fn source_authority_actionable_queue_record(
    packet: &SwarmWorkPacket,
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
) -> SwarmSourceAuthorityRecord {
    let state = match actionable_queue.queue_state {
        ACTIONABLE_QUEUE_STATE_READY => "ready",
        ACTIONABLE_QUEUE_STATE_TIMED_OUT => "timed_out",
        ACTIONABLE_QUEUE_STATE_STALE_FALLBACK => "stale_fallback",
        ACTIONABLE_QUEUE_STATE_UNAVAILABLE | ACTIONABLE_QUEUE_STATE_NOT_EVALUATED => "unavailable",
        _ => "unavailable",
    };
    let mut candidate_ids = actionable_queue.candidate_ids.clone();
    // `actionable_queue.candidate_ids` is already the bounded claim-gate
    // projection. Preserve the truncation count computed from the raw queue;
    // recomputing it from this vector would collapse every non-zero count to
    // zero in the source-authority snapshot.
    let truncated_candidate_count = actionable_queue.truncated_candidate_count;
    candidate_ids.truncate(ACTIONABLE_QUEUE_MAX_CANDIDATE_IDS);
    let timed_out = state == "timed_out";
    let partial_data = SwarmSourceAuthorityPartialData {
        available: actionable_queue.row_count.is_some(),
        dropped_sections: if timed_out {
            vec!["actionable_rows".to_owned()]
        } else {
            Vec::new()
        },
        reason: timed_out.then(|| {
            "actionable queue exhausted its budget; candidate absence is not confirmed".to_owned()
        }),
    };
    let repair = SwarmSourceAuthorityRepair {
        guidance: (state != "ready").then(|| {
            "Retry the safe claimable-leaf queue; timeout or stale fallback is not absence."
                .to_owned()
        }),
        command: Some(ACTIONABLE_QUEUE_COMMAND_TEMPLATE.to_owned()),
        safety: "read_only_probe",
    };
    source_authority_record_with(
        packet,
        "actionable_queue",
        state,
        actionable_queue.authoritative && state == "ready",
        SwarmSourceAuthorityFreshness {
            captured_at: None,
            age_ms: if state == "ready" { Some(0) } else { None },
            stale_after_ms: Some(300_000),
            freshness_state: if state == "ready" { "fresh" } else { "unknown" },
        },
        SwarmSourceAuthorityBudget {
            command_budget_ms: Some(packet.source_authority_command_timeout_ms),
            elapsed_ms: timed_out.then_some(packet.source_authority_command_timeout_ms),
            timed_out,
            retries_used: 0,
            retry_budget: if actionable_queue.collection_mode
                == ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT
            {
                3
            } else {
                0
            },
        },
        SwarmSourceAuthorityExit {
            exit_class: actionable_queue.exit_class,
            exit_code: timed_out.then_some(124),
        },
        partial_data,
        SwarmSourceAuthorityFallback {
            active: state == "stale_fallback",
            fallback_kind: (state == "stale_fallback").then_some("stale_safe_snapshot"),
            fallback_age_ms: None,
        },
        repair,
        match state {
            "ready" => "actionable queue answered with bounded candidate ids".to_owned(),
            "timed_out" => {
                "actionable queue timed out before answering; absence is not confirmed".to_owned()
            }
            "stale_fallback" => {
                "actionable queue fell back to stale-safe Beads evidence".to_owned()
            }
            _ => "actionable queue was unavailable or skipped".to_owned(),
        },
        Some(SwarmSourceAuthorityActionableQueue {
            command_id: ACTIONABLE_QUEUE_COMMAND_ID,
            command_template: ACTIONABLE_QUEUE_COMMAND_TEMPLATE,
            row_count: actionable_queue.row_count,
            candidate_ids,
            truncated_candidate_count,
            filter_contract: SwarmWorkPacketActionableQueueFilterContract::actionable(),
        }),
    )
}

fn source_authority_install_record(
    packet: &SwarmWorkPacket,
    install: SwarmWorkPacketClaimGateInstallFreshness,
) -> SwarmSourceAuthorityRecord {
    let (state, authoritative) = match (install.verdict, install.authoritative) {
        ("fresh", Some(true)) => ("ready", true),
        ("not_evaluated", _) => ("unavailable", false),
        (_, Some(false)) => ("stale_fallback", false),
        _ => ("degraded_read_only", false),
    };
    source_authority_record_with(
        packet,
        "installed_binary",
        state,
        authoritative,
        SwarmSourceAuthorityFreshness {
            captured_at: None,
            age_ms: None,
            stale_after_ms: Some(900_000),
            freshness_state: if state == "ready" { "fresh" } else { "unknown" },
        },
        source_authority_budget(packet, "installed_binary", false),
        SwarmSourceAuthorityExit {
            exit_class: "ok",
            exit_code: None,
        },
        source_authority_partial_data("installed_binary", state),
        SwarmSourceAuthorityFallback {
            active: state == "stale_fallback",
            fallback_kind: (state == "stale_fallback").then_some("cached_read_only"),
            fallback_age_ms: None,
        },
        SwarmSourceAuthorityRepair {
            guidance: install.blocks_claim.then(|| {
                "Installed ee is not authoritative for the claim-gate contract.".to_owned()
            }),
            command: install
                .repair
                .map(str::to_owned)
                .or_else(|| Some("ee install check --json --offline".to_owned())),
            safety: "read_only_probe",
        },
        format!("installed binary freshness verdict {}", install.verdict),
        None,
    )
}

fn source_authority_workspace_hygiene_record(
    packet: &SwarmWorkPacket,
) -> SwarmSourceAuthorityRecord {
    let clean = packet.observed_state_class == "clean";
    let state = if clean { "ready" } else { "degraded_read_only" };
    source_authority_record_with(
        packet,
        "workspace_hygiene",
        state,
        clean,
        SwarmSourceAuthorityFreshness {
            captured_at: None,
            age_ms: Some(0),
            stale_after_ms: Some(120_000),
            freshness_state: "fresh",
        },
        source_authority_budget(packet, "workspace_hygiene", false),
        SwarmSourceAuthorityExit {
            exit_class: "ok",
            exit_code: None,
        },
        source_authority_partial_data("workspace_hygiene", state),
        SwarmSourceAuthorityFallback {
            active: false,
            fallback_kind: None,
            fallback_age_ms: None,
        },
        SwarmSourceAuthorityRepair {
            guidance: (!clean).then(|| {
                "Review dirty checkout, reservations, and proof-debt evidence before claiming."
                    .to_owned()
            }),
            command: Some("git status --short --branch".to_owned()),
            safety: "read_only_probe",
        },
        format!(
            "workspace hygiene observed state {}",
            packet.observed_state_class
        ),
        None,
    )
}

fn source_authority_unavailable_record(
    packet: &SwarmWorkPacket,
    source_kind: &'static str,
    status_detail: impl Into<String>,
    command: Option<String>,
) -> SwarmSourceAuthorityRecord {
    source_authority_record_with(
        packet,
        source_kind,
        "unavailable",
        false,
        SwarmSourceAuthorityFreshness {
            captured_at: None,
            age_ms: None,
            stale_after_ms: None,
            freshness_state: "unknown",
        },
        source_authority_budget(packet, source_kind, false),
        SwarmSourceAuthorityExit {
            exit_class: "unknown",
            exit_code: None,
        },
        source_authority_partial_data(source_kind, "unavailable"),
        SwarmSourceAuthorityFallback {
            active: false,
            fallback_kind: None,
            fallback_age_ms: None,
        },
        SwarmSourceAuthorityRepair {
            guidance: None,
            command,
            safety: "unavailable_or_manual_only",
        },
        status_detail.into(),
        None,
    )
}

fn source_authority_record_with(
    packet: &SwarmWorkPacket,
    source_kind: &'static str,
    state: &'static str,
    authoritative: bool,
    freshness: SwarmSourceAuthorityFreshness,
    budget: SwarmSourceAuthorityBudget,
    exit: SwarmSourceAuthorityExit,
    partial_data: SwarmSourceAuthorityPartialData,
    fallback: SwarmSourceAuthorityFallback,
    repair: SwarmSourceAuthorityRepair,
    status_detail: String,
    actionable_queue: Option<SwarmSourceAuthorityActionableQueue>,
) -> SwarmSourceAuthorityRecord {
    let evidence_hash = blake3::hash(
        format!(
            "{}:{}:{}:{}:{}",
            packet.packet_id, source_kind, state, authoritative, status_detail
        )
        .as_bytes(),
    )
    .to_hex()
    .to_string();
    SwarmSourceAuthorityRecord {
        source_kind,
        state,
        authoritative,
        freshness,
        budget,
        exit,
        partial_data,
        fallback,
        repair,
        evidence_id: format!("sre-{source_kind}-{}", &evidence_hash[..8]),
        status_detail: source_authority_bound_text(status_detail, 240),
        actionable_queue,
    }
}

fn source_authority_state_from_provenance(
    source_kind: &str,
    provenance: &SwarmWorkPacketSourceProvenance,
    degraded: &[&SwarmWorkPacketDegradation],
) -> &'static str {
    if degraded.iter().any(|entry| {
        entry.code.contains("timeout") || entry.message.to_ascii_lowercase().contains("timed out")
    }) {
        return "timed_out";
    }
    if source_kind == "agent_mail" && degraded.iter().any(|entry| entry.code.contains("corrupt")) {
        return "corrupt_recovery";
    }
    if source_kind == "bv" && provenance.status == "fresh" {
        return "degraded_read_only";
    }
    match provenance.status {
        "fresh" => "ready",
        "stale" => "stale_fallback",
        "degraded" => "degraded_read_only",
        "unavailable" | "skipped" => "unavailable",
        _ => "degraded_read_only",
    }
}

fn source_authority_freshness_from_provenance(
    provenance: &SwarmWorkPacketSourceProvenance,
) -> SwarmSourceAuthorityFreshness {
    let state = match provenance.freshness.as_deref() {
        Some("current" | "fresh") => "fresh",
        Some("stale") => "stale",
        _ => "unknown",
    };
    SwarmSourceAuthorityFreshness {
        captured_at: None,
        age_ms: (state == "fresh").then_some(0),
        stale_after_ms: None,
        freshness_state: state,
    }
}

fn source_authority_budget(
    packet: &SwarmWorkPacket,
    source_kind: &str,
    timed_out: bool,
) -> SwarmSourceAuthorityBudget {
    let retry_budget = match source_kind {
        "actionable_queue" => 3,
        "agent_mail" | "memory_drift" | "rch" => 1,
        _ => 0,
    };
    SwarmSourceAuthorityBudget {
        command_budget_ms: Some(packet.source_authority_command_timeout_ms),
        elapsed_ms: timed_out.then_some(packet.source_authority_command_timeout_ms),
        timed_out,
        retries_used: 0,
        retry_budget,
    }
}

fn source_authority_partial_data(
    source_kind: &str,
    state: &str,
) -> SwarmSourceAuthorityPartialData {
    let available = matches!(
        state,
        "ready" | "degraded_read_only" | "stale_fallback" | "corrupt_recovery" | "contradicted"
    );
    let dropped_sections = if available {
        Vec::new()
    } else {
        vec![format!("{source_kind}_evidence")]
    };
    let reason = match state {
        "timed_out" => Some("source budget exhausted before an authoritative answer".to_owned()),
        "unavailable" => Some("source unavailable, skipped, or not configured".to_owned()),
        "stale_fallback" => {
            Some("live evidence unavailable; stale-safe fallback is advisory".to_owned())
        }
        _ => None,
    };
    SwarmSourceAuthorityPartialData {
        available,
        dropped_sections,
        reason,
    }
}

fn source_authority_fallback(state: &str, freshness: Option<&str>) -> SwarmSourceAuthorityFallback {
    let active = state == "stale_fallback";
    SwarmSourceAuthorityFallback {
        active,
        fallback_kind: active.then_some("stale_safe_snapshot"),
        fallback_age_ms: freshness.filter(|value| *value == "stale").map(|_| 0),
    }
}

fn source_authority_repair_for(
    source_kind: &str,
    state: &str,
    degraded: Option<&&SwarmWorkPacketDegradation>,
) -> SwarmSourceAuthorityRepair {
    let command = degraded
        .and_then(|entry| entry.repair.clone())
        .or_else(|| source_authority_default_repair(source_kind, state));
    SwarmSourceAuthorityRepair {
        guidance: (state != "ready").then(|| source_authority_repair_guidance(source_kind, state)),
        command,
        safety: match state {
            "ready" => "read_only_probe",
            "unavailable" => "unavailable_or_manual_only",
            _ => "read_only_probe",
        },
    }
}

fn source_authority_default_repair(source_kind: &str, state: &str) -> Option<String> {
    match (source_kind, state) {
        ("beads", "timed_out" | "stale_fallback" | "unavailable") => {
            Some("scripts/br_retry.sh actionable --json".to_owned())
        }
        ("bv", "unavailable" | "timed_out") => Some("bv --robot-triage".to_owned()),
        ("git", "unavailable" | "timed_out") => Some("git status --short --branch".to_owned()),
        ("rch", "unavailable" | "timed_out" | "degraded_read_only") => {
            Some("rch status --json".to_owned())
        }
        ("memory_drift", "unavailable" | "timed_out" | "degraded_read_only") => {
            Some("ee doctor --json".to_owned())
        }
        ("toolchain", "unavailable" | "timed_out" | "degraded_read_only") => {
            Some("ee diag toolchain-provenance --json".to_owned())
        }
        ("agent_mail", "unavailable" | "corrupt_recovery" | "degraded_read_only") => {
            Some(agent_mail_snapshot_producer_command_template().to_owned())
        }
        _ => None,
    }
}

fn source_authority_repair_guidance(source_kind: &str, state: &str) -> String {
    match state {
        "timed_out" => format!(
            "{source_kind} timed out; retry the read-only probe and do not treat missing rows as absence."
        ),
        "stale_fallback" => {
            format!("{source_kind} is using stale-safe fallback evidence; treat it as advisory.")
        }
        "corrupt_recovery" => format!(
            "{source_kind} is in recovery or corrupt posture; do not authorize mutation from it."
        ),
        "unavailable" => format!("{source_kind} did not provide evidence for this decision."),
        _ => format!("{source_kind} answered but is not authoritative for claims."),
    }
}

fn source_authority_status_detail(
    source_kind: &str,
    state: &str,
    provenance_status: &str,
) -> String {
    match state {
        "ready" => format!("{source_kind} source answered with status {provenance_status}"),
        "timed_out" => format!("{source_kind} source timed out; absence is not confirmed"),
        "stale_fallback" => format!("{source_kind} source is stale-safe fallback only"),
        "corrupt_recovery" => format!("{source_kind} source is in corrupt recovery posture"),
        "unavailable" => format!("{source_kind} source is unavailable or skipped"),
        _ => format!("{source_kind} source status {provenance_status} is read-only advisory"),
    }
}

fn source_authority_candidate_evidence(
    packet: &SwarmWorkPacket,
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
    candidate_id: &str,
    explicitly_requested: bool,
) -> SwarmSourceAuthorityCandidateEvidence {
    let direct_evidence = &packet.claim_gate_requested_candidate;
    let direct_applies = explicitly_requested && direct_evidence.applies_to(candidate_id);
    let direct_present =
        direct_applies && direct_evidence.lookup_state == REQUESTED_CANDIDATE_LOOKUP_PRESENT;
    let packet_beads_fallback_present = packet
        .candidates
        .iter()
        .any(|candidate| candidate.id == candidate_id && candidate.source == "beads_ready");
    let candidate_present_in_queue =
        actionable_queue.candidate_state == "candidate_present_actionable";
    let candidate_listed_in_queue = packet
        .claim_gate_actionable_queue
        .candidate_ids
        .iter()
        .any(|id| id == candidate_id);
    let mut present_in = Vec::new();
    let mut absent_from = Vec::new();
    let mut unavailable_in = Vec::new();
    let packet_candidate_present = packet
        .candidates
        .iter()
        .any(|candidate| candidate.id == candidate_id);
    let direct_lookup_missing = explicitly_requested
        && !direct_evidence.applies_to(candidate_id)
        && !packet_candidate_present;
    let lookup_outcome = if direct_lookup_missing {
        unavailable_in.push("beads".to_owned());
        "candidate_lookup_unavailable"
    } else {
        work_packet_requested_candidate_lookup_outcome(
            packet,
            candidate_id,
            actionable_queue,
            explicitly_requested,
        )
        .unwrap_or_else(|| match actionable_queue.candidate_state {
            "candidate_present_actionable" if actionable_queue.authoritative => {
                present_in.push("actionable_queue".to_owned());
                "candidate_present"
            }
            "candidate_present_actionable" => "candidate_stale_fallback_only",
            "candidate_absent_from_actionable" => {
                absent_from.push("actionable_queue".to_owned());
                "candidate_absent_confirmed"
            }
            "actionable_queue_timed_out" => {
                unavailable_in.push("actionable_queue".to_owned());
                "candidate_lookup_timed_out"
            }
            "actionable_queue_stale_fallback" => {
                if candidate_listed_in_queue || packet_beads_fallback_present || direct_present {
                    "candidate_stale_fallback_only"
                } else {
                    unavailable_in.push("actionable_queue".to_owned());
                    "candidate_lookup_unavailable"
                }
            }
            "actionable_queue_unavailable" => {
                unavailable_in.push("actionable_queue".to_owned());
                "candidate_lookup_unavailable"
            }
            _ if actionable_queue.bv_advisory_contradiction => "candidate_contradicted",
            _ => "candidate_lookup_unavailable",
        })
    };
    if direct_applies {
        match lookup_outcome {
            "candidate_present" => {
                present_in.extend(["actionable_queue".to_owned(), "beads".to_owned()]);
            }
            "candidate_absent_confirmed" => {
                absent_from.extend(["actionable_queue".to_owned(), "beads".to_owned()]);
            }
            "candidate_known_non_actionable" => {
                present_in.push("beads".to_owned());
                absent_from.push("actionable_queue".to_owned());
            }
            "candidate_lookup_timed_out"
            | "candidate_lookup_unavailable"
            | "candidate_stale_fallback_only" => {
                match direct_evidence.lookup_state {
                    REQUESTED_CANDIDATE_LOOKUP_PRESENT => {
                        present_in.push("beads".to_owned());
                    }
                    REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED => {
                        absent_from.push("beads".to_owned());
                    }
                    REQUESTED_CANDIDATE_LOOKUP_TIMED_OUT
                    | REQUESTED_CANDIDATE_LOOKUP_UNAVAILABLE => {
                        unavailable_in.push("beads".to_owned());
                    }
                    _ => {}
                }
                match actionable_queue.queue_state {
                    ACTIONABLE_QUEUE_STATE_READY if candidate_present_in_queue => {
                        present_in.push("actionable_queue".to_owned());
                    }
                    ACTIONABLE_QUEUE_STATE_READY => {
                        absent_from.push("actionable_queue".to_owned());
                    }
                    ACTIONABLE_QUEUE_STATE_TIMED_OUT | ACTIONABLE_QUEUE_STATE_UNAVAILABLE => {
                        unavailable_in.push("actionable_queue".to_owned());
                    }
                    _ => {}
                }
            }
            "candidate_contradicted" => {
                if direct_present {
                    present_in.push("beads".to_owned());
                } else if direct_evidence.lookup_state
                    == REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED
                {
                    absent_from.push("beads".to_owned());
                }
                if candidate_present_in_queue {
                    present_in.push("actionable_queue".to_owned());
                } else if actionable_queue.queue_state == ACTIONABLE_QUEUE_STATE_READY {
                    absent_from.push("actionable_queue".to_owned());
                }
            }
            _ => {}
        }
    } else if packet_candidate_present {
        match lookup_outcome {
            "candidate_present" => present_in.push("actionable_queue".to_owned()),
            "candidate_known_non_actionable" => {
                present_in.push("beads".to_owned());
                absent_from.push("actionable_queue".to_owned());
            }
            "candidate_lookup_timed_out" | "candidate_lookup_unavailable" => {
                if packet_beads_fallback_present {
                    present_in.push("beads".to_owned());
                }
                unavailable_in.push("actionable_queue".to_owned());
            }
            "candidate_stale_fallback_only" => {}
            "candidate_contradicted" => {
                present_in.push("beads".to_owned());
                absent_from.push("actionable_queue".to_owned());
            }
            _ => {}
        }
    }
    present_in.sort();
    present_in.dedup();
    absent_from.sort();
    absent_from.dedup();
    unavailable_in.sort();
    unavailable_in.dedup();
    let stale_source_kind = if actionable_queue.queue_state == ACTIONABLE_QUEUE_STATE_STALE_FALLBACK
        && candidate_listed_in_queue
    {
        Some("actionable_queue")
    } else if !packet.tracker_integrity.br_reads_authoritative
        && (direct_present || packet_beads_fallback_present)
    {
        Some("beads")
    } else if packet_beads_fallback_present
        && !direct_present
        && matches!(
            lookup_outcome,
            "candidate_lookup_timed_out"
                | "candidate_lookup_unavailable"
                | "candidate_stale_fallback_only"
        )
    {
        Some("beads")
    } else {
        None
    };
    SwarmSourceAuthorityCandidateEvidence {
        candidate_id: candidate_id.to_owned(),
        lookup_outcome,
        present_in,
        absent_from,
        unavailable_in,
        stale_fallback_presence: SwarmSourceAuthorityStaleFallbackPresence {
            present: Some(stale_source_kind.is_some()),
            source_kind: stale_source_kind,
            fallback_age_ms: None,
        },
        explanation: source_authority_candidate_explanation(lookup_outcome, candidate_id),
    }
}

fn source_authority_candidate_explanation(outcome: &str, candidate_id: &str) -> String {
    match outcome {
        "candidate_present" => {
            format!("{candidate_id} is present in authoritative candidate evidence.")
        }
        "candidate_absent_confirmed" => format!(
            "{candidate_id} is absent from authoritative direct Beads and actionable-queue evidence; absence is confirmed."
        ),
        "candidate_known_non_actionable" => format!(
            "{candidate_id} exists in Beads but is excluded by the authoritative actionable queue under the safe claimable-leaf contract."
        ),
        "candidate_lookup_timed_out" => format!(
            "{candidate_id} lookup timed out; absence is not confirmed and claims must fail closed."
        ),
        "candidate_stale_fallback_only" => format!(
            "{candidate_id} may have live identity evidence, but required claimability evidence is stale-safe fallback only; claims must fail closed."
        ),
        "candidate_contradicted" => format!(
            "{candidate_id} has contradictory source evidence; prefer fail-closed coordination."
        ),
        _ => format!("{candidate_id} could not be looked up in authoritative source evidence."),
    }
}

fn source_authority_contradictions(
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
    candidate_evidence: Option<&SwarmSourceAuthorityCandidateEvidence>,
) -> Vec<SwarmSourceAuthorityContradiction> {
    let mut contradictions = Vec::new();
    if candidate_evidence
        .is_some_and(|evidence| evidence.lookup_outcome == "candidate_contradicted")
    {
        let candidate_id = candidate_evidence
            .map(|evidence| evidence.candidate_id.as_str())
            .unwrap_or_default();
        let digest = blake3::hash(candidate_id.as_bytes()).to_hex().to_string();
        contradictions.push(SwarmSourceAuthorityContradiction {
            contradiction_id: format!("ctr-{}", &digest[..8]),
            source_a: "beads",
            source_b: "actionable_queue",
            field: "candidate_presence",
            classification: "candidate_presence_conflict",
            resolution: "prefer_fail_closed",
        });
    }
    if actionable_queue.bv_advisory_contradiction
        || !actionable_queue.contradiction_evidence.is_empty()
    {
        let digest = blake3::hash(actionable_queue.contradiction_evidence.join("|").as_bytes())
            .to_hex()
            .to_string();
        contradictions.push(SwarmSourceAuthorityContradiction {
            contradiction_id: format!("ctr-{}", &digest[..8]),
            source_a: "bv",
            source_b: "actionable_queue",
            field: "candidate_presence",
            classification: "candidate_presence_conflict",
            resolution: "prefer_fail_closed",
        });
    }
    contradictions
}

fn source_authority_overall(
    sources: &[SwarmSourceAuthorityRecord],
    candidate_evidence: Option<&SwarmSourceAuthorityCandidateEvidence>,
    contradictions: &[SwarmSourceAuthorityContradiction],
) -> SwarmSourceAuthorityOverall {
    let authoritative_source_count =
        sources.iter().filter(|source| source.authoritative).count() as u64;
    let degraded_source_count = sources
        .iter()
        .filter(|source| {
            matches!(
                source.state,
                "degraded_read_only" | "stale_fallback" | "corrupt_recovery" | "contradicted"
            )
        })
        .count() as u64;
    let unavailable_source_count = sources
        .iter()
        .filter(|source| matches!(source.state, "unavailable" | "timed_out"))
        .count() as u64;
    let required_unavailable = sources.iter().any(|source| {
        matches!(
            source.source_kind,
            "actionable_queue" | "agent_mail" | "beads" | "git" | "installed_binary" | "rch"
        ) && matches!(source.state, "unavailable")
    });
    let required_degraded = sources.iter().any(|source| {
        source.source_kind == "toolchain"
            && matches!(
                source.state,
                "degraded_read_only" | "stale_fallback" | "corrupt_recovery" | "contradicted"
            )
    });
    let any_timeout = sources.iter().any(|source| source.state == "timed_out");
    let candidate_blocks = candidate_evidence.is_some_and(|evidence| {
        matches!(
            evidence.lookup_outcome,
            "candidate_known_non_actionable"
                | "candidate_lookup_unavailable"
                | "candidate_lookup_timed_out"
                | "candidate_stale_fallback_only"
                | "candidate_contradicted"
        )
    });
    let verdict = if !contradictions.is_empty() {
        "fail_closed_contradiction"
    } else if any_timeout {
        "fail_closed_timeout"
    } else if required_unavailable || required_degraded || candidate_blocks {
        "fail_closed_insufficient_authority"
    } else if degraded_source_count > 0 || unavailable_source_count > 0 {
        "degraded_but_decidable"
    } else {
        "all_sources_authoritative"
    };
    SwarmSourceAuthorityOverall {
        verdict,
        fail_closed: verdict.starts_with("fail_closed"),
        authoritative_source_count,
        degraded_source_count,
        unavailable_source_count,
    }
}

fn source_authority_degraded(
    packet: &SwarmWorkPacket,
    sources: &[SwarmSourceAuthorityRecord],
    candidate_evidence: Option<&SwarmSourceAuthorityCandidateEvidence>,
) -> Vec<SwarmSourceAuthorityDegradation> {
    let mut degraded = packet
        .degraded
        .iter()
        .map(|entry| SwarmSourceAuthorityDegradation {
            code: entry.code.clone(),
            severity: entry.severity,
            message: source_authority_bound_text(entry.message.clone(), 240),
            repair: entry.repair.clone(),
            source_kind: source_authority_degraded_source_kind(&entry.source),
        })
        .collect::<Vec<_>>();
    degraded.extend(sources.iter().filter_map(|source| {
        if source.state == "ready" {
            return None;
        }
        Some(SwarmSourceAuthorityDegradation {
            code: format!("source_authority_{}_{}", source.source_kind, source.state),
            severity: match source.state {
                "timed_out" => "medium",
                "corrupt_recovery" | "contradicted" => "high",
                _ => "warning",
            },
            message: source.status_detail.clone(),
            repair: source.repair.command.clone(),
            source_kind: Some(source.source_kind.to_owned()),
        })
    }));
    if let Some(candidate) = candidate_evidence
        .filter(|candidate| candidate.lookup_outcome == "candidate_known_non_actionable")
    {
        degraded.push(SwarmSourceAuthorityDegradation {
            code: "source_authority_candidate_known_non_actionable".to_owned(),
            severity: "warning",
            message: "Candidate exists in Beads but is excluded by the safe actionable queue; do not report candidate_not_found."
                .to_owned(),
            repair: Some(
                requested_candidate_lookup_command_action(&candidate.candidate_id)
                    .display_command,
            ),
            source_kind: Some("actionable_queue".to_owned()),
        });
    }
    degraded
}

fn source_authority_degradations_for<'a>(
    packet: &'a SwarmWorkPacket,
    source_kind: &str,
) -> Vec<&'a SwarmWorkPacketDegradation> {
    packet
        .degraded
        .iter()
        .filter(|entry| {
            source_authority_degraded_source_kind(&entry.source).as_deref() == Some(source_kind)
        })
        .collect()
}

fn source_authority_degraded_source_kind(source: &str) -> Option<String> {
    let normalized = source_authority_normalize_source(source);
    source_authority_source_kinds()
        .iter()
        .any(|kind| *kind == normalized)
        .then_some(normalized)
}

fn source_authority_normalize_source(source: &str) -> String {
    source.replace('-', "_")
}

fn source_authority_bound_text(mut text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    text = text.chars().take(max_chars.saturating_sub(3)).collect();
    text.push_str("...");
    text
}

impl SwarmNextActionSnapshot {
    #[must_use]
    pub fn from_swarm_brief(brief: &SwarmBriefReport) -> Self {
        Self::from_swarm_brief_with_verifier_evidence(brief, &[])
    }

    #[must_use]
    pub fn from_swarm_brief_with_verifier_evidence(
        brief: &SwarmBriefReport,
        verifier_evidence: &[SwarmNextActionRecentFirstError],
    ) -> Self {
        let compile_health = compile_health_summary(brief, verifier_evidence);
        let blocked_by_compile_health = compile_health.safe_to_launch_rch == Some(false);
        let mut candidates = candidates_from_brief(brief, blocked_by_compile_health);
        candidates.sort_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then_with(|| {
                    candidate_source_rank(left.source).cmp(&candidate_source_rank(right.source))
                })
                .then_with(|| right.score_milli.cmp(&left.score_milli))
                .then_with(|| left.title.cmp(&right.title))
        });
        candidates.dedup_by(|left, right| left.id == right.id);

        let mut dirty_paths = brief
            .dirty_files
            .iter()
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>();
        dirty_paths.sort();
        dirty_paths.dedup();

        let mut degraded = brief
            .degraded
            .iter()
            .map(SwarmNextActionDegradation::from_brief)
            .collect::<Vec<_>>();
        degraded.sort();
        degraded.dedup();

        Self {
            schema: SWARM_NEXT_ACTION_SCHEMA_V1,
            workspace: brief.workspace.clone(),
            redaction_status: SWARM_NEXT_ACTION_REDACTION_STATUS,
            inputs: SwarmNextActionInputSummary {
                source_count: brief.sources.len(),
                ready_bead_count: brief.beads.ready.len(),
                in_progress_bead_count: brief.beads.in_progress.len(),
                blocked_bead_count: brief.beads.blocked.len(),
                bv_top_pick_count: brief
                    .bv
                    .as_ref()
                    .map_or(0, |summary| summary.top_picks.len()),
            },
            candidates,
            stale_work_proposals: stale_work_proposals_from_brief(brief),
            coordination: coordination_summary(brief),
            checkout: SwarmNextActionCheckoutSummary {
                dirty_path_count: dirty_paths.len(),
                dirty_paths,
            },
            compile_health,
            verification: verification_summary(brief, verifier_evidence),
            environment: environment_summary(brief),
            degraded,
        }
    }

    #[must_use]
    pub fn recommendation_cards(&self) -> Vec<SwarmNextActionRecommendationCard> {
        recommendation_cards_from_snapshot(self)
    }
}

impl SwarmWorkPacket {
    #[must_use]
    pub fn from_swarm_brief_with_verifier_evidence(
        brief: &SwarmBriefReport,
        verifier_evidence: &[SwarmNextActionRecentFirstError],
    ) -> Self {
        Self::from_swarm_brief_with_verifier_evidence_and_tracker_integrity(
            brief,
            verifier_evidence,
            default_work_packet_tracker_integrity(brief),
        )
    }

    #[must_use]
    pub fn from_swarm_brief_with_verifier_evidence_and_tracker_integrity(
        brief: &SwarmBriefReport,
        verifier_evidence: &[SwarmNextActionRecentFirstError],
        tracker_integrity: BeadsIntegrityReport,
    ) -> Self {
        let snapshot = SwarmNextActionSnapshot::from_swarm_brief_with_verifier_evidence(
            brief,
            verifier_evidence,
        );
        Self::from_brief_and_next_action_with_tracker_integrity(brief, &snapshot, tracker_integrity)
    }

    #[must_use]
    pub fn from_brief_and_next_action(
        brief: &SwarmBriefReport,
        snapshot: &SwarmNextActionSnapshot,
    ) -> Self {
        Self::from_brief_and_next_action_with_tracker_integrity(
            brief,
            snapshot,
            default_work_packet_tracker_integrity(brief),
        )
    }

    #[must_use]
    pub fn from_brief_and_next_action_with_tracker_integrity(
        brief: &SwarmBriefReport,
        snapshot: &SwarmNextActionSnapshot,
        tracker_integrity: BeadsIntegrityReport,
    ) -> Self {
        let mut degraded = snapshot
            .degraded
            .iter()
            .map(SwarmWorkPacketDegradation::from_next_action)
            .collect::<Vec<_>>();
        if tracker_integrity.doctor_metadata_message_only()
            && !degraded
                .iter()
                .any(|degradation| degradation.code == BEADS_TRACKER_METADATA_DRIFT_CODE)
        {
            degraded.push(work_packet_tracker_metadata_contradiction_degradation());
        }
        degraded.sort();
        degraded.dedup();

        let coordination = work_packet_coordination(brief, snapshot);
        let mut candidates = work_packet_candidates(
            brief,
            snapshot,
            coordination.agent_mail.agent_name.as_deref(),
        );
        candidates.sort();
        candidates.dedup();
        apply_coordination_collision_candidate_downgrade(&mut candidates, snapshot, &coordination);
        apply_agent_mail_authority_candidate_downgrade(&mut candidates, &coordination.agent_mail);
        apply_tracker_integrity_candidate_downgrade(&mut candidates, &tracker_integrity);

        let rch_proof_posture = work_packet_rch_proof_posture(snapshot, &degraded);
        let verification = work_packet_verification(snapshot, &rch_proof_posture);
        let source_provenance = work_packet_source_provenance(brief);
        let recommended_action = work_packet_recommended_action(
            snapshot,
            &candidates,
            &coordination.agent_mail,
            &rch_proof_posture,
            &tracker_integrity,
        );
        let observed_state_class =
            work_packet_observed_state_class(&coordination, &rch_proof_posture, &degraded);
        let host_profile_admission =
            work_packet_host_profile_admission(brief.host_profile.as_ref());
        let resource_admission = work_packet_resource_admission(
            "work_packet",
            "read_only",
            &coordination,
            &tracker_integrity,
            &rch_proof_posture,
            &degraded,
            observed_state_class,
            source_provenance.len(),
            host_profile_admission,
        );

        let mut packet = Self {
            schema: SWARM_WORK_PACKET_SCHEMA_V1,
            packet_id: String::new(),
            workspace: brief.workspace.clone(),
            redaction_status: SWARM_WORK_PACKET_REDACTION_STATUS,
            observed_state_class,
            recommended_action,
            candidates,
            coordination,
            tracker_integrity,
            rch_proof_posture,
            verification,
            source_provenance,
            resource_admission,
            mutation_policy: SwarmWorkPacketMutationPolicy::default_read_only(),
            degraded,
            claim_gate_install_freshness: SwarmWorkPacketClaimGateInstallFreshness::not_evaluated(),
            claim_gate_actionable_queue: SwarmWorkPacketActionableQueueEvidence::not_evaluated(),
            claim_gate_requested_candidate:
                SwarmWorkPacketRequestedCandidateEvidence::not_evaluated(),
            source_authority_command_timeout_ms: DEFAULT_SWARM_SOURCE_COMMAND_TIMEOUT_MS,
            host_profile_admission,
        };
        packet.packet_id = work_packet_id(&packet);
        packet
    }

    /// Attach actionable-queue evidence collected by
    /// [`collect_work_packet_actionable_queue_evidence`] (bd-3w4pv.7).
    /// The evidence is carried outside the serialized packet body and
    /// only surfaces through the claim-gate projection, so applying it
    /// never changes the packet contract or its content id.
    pub fn apply_claim_gate_actionable_queue(
        &mut self,
        evidence: SwarmWorkPacketActionableQueueEvidence,
    ) {
        self.claim_gate_actionable_queue = evidence;
    }

    fn apply_claim_gate_requested_candidate(
        &mut self,
        evidence: SwarmWorkPacketRequestedCandidateEvidence,
    ) {
        self.claim_gate_requested_candidate = evidence;
    }

    /// Build the read-only source-authority snapshot consumed by later
    /// claim-gate integration slices. This is a projection over already
    /// collected work-packet evidence; it never runs Beads, BV, Agent Mail,
    /// RCH, Cargo, git, or memory commands itself.
    #[must_use]
    pub fn source_authority_snapshot(
        &self,
        requested_candidate_id: Option<&str>,
    ) -> SwarmSourceAuthoritySnapshot {
        work_packet_source_authority_snapshot(self, requested_candidate_id)
    }

    fn apply_claim_gate_install_freshness(
        &mut self,
        install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
    ) {
        self.claim_gate_install_freshness = install_freshness;
        if let Some(degradation) =
            work_packet_claim_gate_install_freshness_degradation(install_freshness)
        {
            self.degraded.push(degradation);
            self.degraded.sort();
            self.degraded.dedup();
        }
        self.packet_id = work_packet_id(self);
    }

    #[must_use]
    pub fn claim_gate(&self, requested_candidate_id: Option<&str>) -> SwarmWorkPacketClaimGate {
        let candidate = work_packet_claim_gate_candidate(self, requested_candidate_id);
        let lookup_candidate_id = requested_candidate_id.or_else(|| {
            candidate
                .map(|candidate| candidate.id.as_str())
                .filter(|candidate_id| self.claim_gate_requested_candidate.applies_to(candidate_id))
        });
        let actionable_queue =
            work_packet_claim_gate_actionable_queue(self, candidate, requested_candidate_id);
        let requested_lookup_outcome = lookup_candidate_id.and_then(|candidate_id| {
            work_packet_requested_candidate_lookup_outcome(
                self,
                candidate_id,
                &actionable_queue,
                true,
            )
        });
        let recommended_safe_to_claim = candidate.map(|candidate| {
            work_packet_claim_gate_candidate_recommended_safe_to_claim(
                self,
                candidate,
                requested_candidate_id.is_some(),
            ) && requested_lookup_outcome.is_none_or(|outcome| outcome == "candidate_present")
        });
        let install_freshness = work_packet_claim_gate_install_freshness(self);
        let source_authority_snapshot = work_packet_source_authority_snapshot_from_gate(
            self,
            lookup_candidate_id,
            candidate,
            &actionable_queue,
            install_freshness,
        );
        let source_authority_attestation =
            work_packet_claim_gate_attestation_summary_for_candidate(self, candidate);
        let resource_admission = work_packet_resource_admission(
            "claim_gate",
            "coordination",
            &self.coordination,
            &self.tracker_integrity,
            &self.rch_proof_posture,
            &self.degraded,
            self.observed_state_class,
            self.source_provenance.len(),
            self.host_profile_admission,
        );
        let verdict = work_packet_claim_gate_verdict(
            self,
            requested_candidate_id,
            candidate,
            install_freshness,
            requested_lookup_outcome,
        );
        let safe_to_claim = verdict == "safe_to_claim" && recommended_safe_to_claim == Some(true);
        let recommended_action =
            work_packet_claim_gate_recommended_action(self, candidate, verdict);
        let actions = work_packet_suggested_command_actions(
            candidate
                .map(|candidate| candidate.id.as_str())
                .or(requested_candidate_id),
            candidate.map(|candidate| candidate.decision),
            &self.coordination.agent_mail,
            &self.rch_proof_posture,
            &self.tracker_integrity,
            true,
        );
        let mut next_command_actions = actions
            .iter()
            .filter(|action| !action.mutates_state)
            .cloned()
            .collect::<Vec<_>>();
        sort_work_packet_command_actions(&mut next_command_actions);
        let claim_command_action = safe_to_claim
            .then(|| {
                actions
                    .iter()
                    .find(|action| action.command_id == "bead_claim_candidate")
                    .cloned()
            })
            .flatten();
        let mut unsafe_reasons = work_packet_claim_gate_unsafe_reasons(
            self,
            requested_candidate_id,
            lookup_candidate_id,
            candidate,
            verdict,
            &actionable_queue,
        );
        let mut stale_reasons = candidate
            .map(|candidate| candidate.stale_reasons.clone())
            .unwrap_or_default();
        let mut source_refs = candidate
            .map(|candidate| candidate.source_refs.clone())
            .unwrap_or_default();
        let mut degraded_codes = self
            .degraded
            .iter()
            .map(|degradation| degradation.code.clone())
            .collect::<Vec<_>>();
        degraded_codes.extend(actionable_queue_degraded_codes(&actionable_queue));
        degraded_codes.extend(work_packet_rch_claim_gate_degraded_codes(
            &self.rch_proof_posture,
        ));
        unsafe_reasons.sort();
        unsafe_reasons.dedup();
        stale_reasons.sort();
        stale_reasons.dedup();
        source_refs.sort();
        source_refs.dedup();
        degraded_codes.sort();
        degraded_codes.dedup();
        let selected_candidate = (requested_lookup_outcome != Some("candidate_absent_confirmed"))
            .then(|| candidate.map(SwarmWorkPacketClaimGateCandidate::from))
            .flatten();
        let gate_id = work_packet_claim_gate_id(
            &self.packet_id,
            requested_candidate_id,
            verdict,
            safe_to_claim,
            selected_candidate.as_ref().map(|row| &row.edit_scope),
        );
        let recovery_actions = work_packet_claim_gate_recovery_actions(
            install_freshness,
            &self.rch_proof_posture,
            lookup_candidate_id,
            requested_lookup_outcome,
            lookup_candidate_id.and_then(|candidate_id| {
                if self.claim_gate_requested_candidate.applies_to(candidate_id) {
                    Some(self.claim_gate_requested_candidate.lookup_state)
                } else {
                    self.candidates
                        .iter()
                        .any(|candidate| candidate.id == candidate_id)
                        .then_some(REQUESTED_CANDIDATE_LOOKUP_PRESENT)
                }
            }),
            actionable_queue.queue_state,
        );

        SwarmWorkPacketClaimGate {
            schema: SWARM_WORK_PACKET_CLAIM_GATE_SCHEMA_V1,
            gate_id,
            packet_id: self.packet_id.clone(),
            workspace: self.workspace.clone(),
            redaction_status: SWARM_WORK_PACKET_REDACTION_STATUS,
            requested_candidate_id: requested_candidate_id.map(str::to_owned),
            verdict,
            safe_to_claim,
            selected_candidate,
            recommended_action,
            recommended_safe_to_claim,
            source_authority: SwarmWorkPacketClaimGateSourceAuthority {
                tracker_authoritative: self.tracker_integrity.br_reads_authoritative,
                tracker_health: self.tracker_integrity.tracker_authority_state.label(),
                agent_mail_status: self.coordination.agent_mail.status,
                reservation_authoritative: self.coordination.agent_mail.reservation_authoritative,
                inbox_authoritative: self.coordination.agent_mail.inbox_authoritative,
                rch_remote_only_required: self.rch_proof_posture.remote_only_required,
                rch_safe_to_launch_cargo_verification: self
                    .rch_proof_posture
                    .safe_to_launch_cargo_verification,
                environment_verdict: environment_attestation_verdict_label(
                    source_authority_attestation.environment_verdict,
                ),
                source_test_verdict: environment_attestation_source_test_verdict_label(
                    source_authority_attestation.source_test_verdict,
                ),
                remote_verification_admitted: source_authority_attestation
                    .remote_verification_admitted,
                local_cargo_fallback_observed: Some(
                    source_authority_attestation.local_cargo_fallback_observed,
                ),
                install_freshness_verdict: install_freshness.verdict,
                install_freshness_authoritative: install_freshness.authoritative,
                install_freshness_repair: install_freshness.repair,
                source_count: self.source_provenance.len(),
            },
            source_authority_snapshot: SwarmWorkPacketClaimGateSourceAuthoritySnapshot::from(
                &source_authority_snapshot,
            ),
            actionable_queue,
            resource_admission,
            unsafe_reasons,
            stale_reasons,
            source_refs,
            degraded_codes,
            next_command_actions,
            claim_command_action,
            recovery_actions,
        }
    }
}

impl From<&SwarmWorkPacketCandidate> for SwarmWorkPacketClaimGateCandidate {
    fn from(candidate: &SwarmWorkPacketCandidate) -> Self {
        Self {
            id: candidate.id.clone(),
            title: candidate.title.clone(),
            source: candidate.source,
            status: candidate.status.clone(),
            priority: candidate.priority,
            assignee: candidate.assignee.clone(),
            ownership: candidate.ownership,
            edit_scope: candidate.edit_scope.clone(),
            decision: candidate.decision,
            collision_risk: candidate.collision_risk,
        }
    }
}

impl SwarmWorkPacketMutationPolicy {
    const fn default_read_only() -> Self {
        Self {
            side_effect_free: true,
            claims_beads: false,
            reserves_files: false,
            sends_agent_mail: false,
            runs_cargo: false,
            stages_git: false,
            deletes_files: false,
        }
    }
}

impl SwarmRepairPlanOrdering {
    const fn stable() -> Self {
        Self {
            source_evidence: "sourceKind ascending byte order",
            action_vocabulary: "action kind enum order",
            actions: "priority ascending, then action kind enum order",
            stop_conditions: "stop condition id ascending byte order",
        }
    }
}

impl SwarmRepairPlanNonMutationPolicy {
    const fn advisory_only() -> Self {
        Self {
            side_effect_free: true,
            claims_beads: false,
            reserves_files: false,
            sends_agent_mail: false,
            mutates_tracker: false,
            runs_cargo: false,
            stages_git: false,
            deletes_files: false,
            executes_repairs: false,
        }
    }
}

#[must_use]
pub fn build_swarm_repair_plan_from_claim_gate(
    packet: &SwarmWorkPacket,
    gate: &SwarmWorkPacketClaimGate,
) -> SwarmRepairPlan {
    let source_gate = SwarmRepairPlanSourceGate {
        gate_id: gate.gate_id.clone(),
        packet_id: gate.packet_id.clone(),
        requested_candidate_id: gate.requested_candidate_id.clone(),
        selected_candidate_id: gate
            .selected_candidate
            .as_ref()
            .map(|candidate| candidate.id.clone()),
        verdict: gate.verdict,
        safe_to_claim: gate.safe_to_claim,
        recommended_action: gate.recommended_action,
        recommended_safe_to_claim: gate.recommended_safe_to_claim,
        unsafe_reason_count: gate.unsafe_reasons.len(),
        stale_reason_count: gate.stale_reasons.len(),
        degraded_codes: gate.degraded_codes.clone(),
        claim_command_action_present: gate.claim_command_action.is_some(),
    };
    let source_evidence = swarm_repair_plan_source_evidence(packet, gate);
    let action_vocabulary = swarm_repair_plan_action_vocabulary();
    let actions = swarm_repair_plan_actions(packet, gate);
    let stop_conditions = swarm_repair_plan_stop_conditions();
    let provenance_hash =
        swarm_repair_plan_provenance_hash(&packet.packet_id, gate, &source_evidence, &actions);
    let plan_id = format!(
        "swarm_repair_plan_{}",
        &provenance_hash
            .strip_prefix("blake3:")
            .unwrap_or(provenance_hash.as_str())[..24]
    );

    SwarmRepairPlan {
        schema: SWARM_REPAIR_PLAN_SCHEMA_V1,
        plan_id,
        packet_id: packet.packet_id.clone(),
        gate_id: gate.gate_id.clone(),
        generated_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        workspace: gate.workspace.clone(),
        redaction_status: SWARM_REPAIR_PLAN_REDACTION_STATUS,
        ordering: SwarmRepairPlanOrdering::stable(),
        source_gate,
        source_evidence,
        action_vocabulary,
        actions,
        stop_conditions,
        non_mutation_policy: SwarmRepairPlanNonMutationPolicy::advisory_only(),
        degraded: packet.degraded.clone(),
        provenance_hash,
    }
}

fn swarm_repair_plan_action_vocabulary() -> Vec<SwarmRepairPlanActionVocabularyEntry> {
    vec![
        SwarmRepairPlanActionVocabularyEntry {
            kind: "wait_for_rch_build",
            safety_class: "read_only_or_wait",
            execution_boundary: "agent_may_wait_or_probe",
            description: "Wait for remote proof capacity or run a read-only RCH lane/admission probe.",
            requires_fresh_authority: false,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "message_holder",
            safety_class: "coordination_mutation",
            execution_boundary: "agent_after_review",
            description: "Contact the active reservation, claim, or proof holder; does not change source.",
            requires_fresh_authority: true,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "repair_agent_mail_archive",
            safety_class: "external_repair",
            execution_boundary: "operator_or_human_after_review",
            description: "Repair Agent Mail storage or recovery metadata outside ee; ee only describes the need.",
            requires_fresh_authority: true,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "rerun_snapshot",
            safety_class: "read_only_probe",
            execution_boundary: "agent_after_review",
            description: "Regenerate redacted coordination evidence such as an Agent Mail snapshot.",
            requires_fresh_authority: false,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "refresh_bv_bounded",
            safety_class: "read_only_probe",
            execution_boundary: "agent_may_run",
            description: "Refresh graph triage with the robot-safe BV surface; BV remains advisory.",
            requires_fresh_authority: false,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "inspect_beads_doctor",
            safety_class: "read_only_probe",
            execution_boundary: "agent_may_run",
            description: "Inspect tracker health before trusting Beads claim authority.",
            requires_fresh_authority: false,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "rerun_claim_gate",
            safety_class: "read_only_probe",
            execution_boundary: "agent_may_run",
            description: "Recompute the read-only claim gate after evidence changes.",
            requires_fresh_authority: false,
        },
        SwarmRepairPlanActionVocabularyEntry {
            kind: "ask_human_for_destructive_repair",
            safety_class: "human_approval_required",
            execution_boundary: "human_only",
            description: "Ask for explicit approval before any destructive or policy-suppressed repair.",
            requires_fresh_authority: true,
        },
    ]
}

fn swarm_repair_plan_stop_conditions() -> Vec<SwarmRepairPlanStopCondition> {
    vec![
        SwarmRepairPlanStopCondition {
            id: "agent_mail_or_tracker_not_authoritative",
            kind: "authority_gap",
            terminal: false,
            description: "Do not claim while Agent Mail or tracker evidence is non-authoritative.",
        },
        SwarmRepairPlanStopCondition {
            id: "fresh_claim_gate_safe_to_claim",
            kind: "success",
            terminal: true,
            description: "Stop repairing and use the fresh claim gate when safeToClaim=true.",
        },
        SwarmRepairPlanStopCondition {
            id: "human_approval_required_before_destructive_repair",
            kind: "human_approval",
            terminal: true,
            description: "Stop before destructive or external repair unless the human approves the exact action.",
        },
        SwarmRepairPlanStopCondition {
            id: "no_source_verdict_without_rch_cargo",
            kind: "proof_gap",
            terminal: false,
            description: "Do not treat RCH admission failure as a source verdict unless RCH reached Cargo.",
        },
        SwarmRepairPlanStopCondition {
            id: "source_authority_fail_closed",
            kind: "fail_closed",
            terminal: false,
            description: "When source authority fails closed, repair evidence first instead of claiming through it.",
        },
    ]
}

fn swarm_repair_plan_source_evidence(
    packet: &SwarmWorkPacket,
    gate: &SwarmWorkPacketClaimGate,
) -> Vec<SwarmRepairPlanSourceEvidence> {
    let mut sources = gate
        .source_authority_snapshot
        .source_states
        .iter()
        .map(|source| {
            let degraded_codes = gate
                .degraded_codes
                .iter()
                .filter(|code| repair_plan_code_matches_source(code, source.source_kind))
                .cloned()
                .collect::<Vec<_>>();
            SwarmRepairPlanSourceEvidence {
                source_id: format!("source:{}", source.source_kind),
                source_kind: source.source_kind,
                state: source.state,
                authoritative: source.authoritative,
                freshness_state: source.freshness_state,
                timed_out: source.timed_out,
                exit_class: source.exit_class,
                detail: repair_plan_source_detail(packet, source),
                degraded_codes,
            }
        })
        .collect::<Vec<_>>();
    sources.sort_by(|left, right| left.source_kind.cmp(right.source_kind));
    sources
}

fn repair_plan_source_detail(
    packet: &SwarmWorkPacket,
    source: &SwarmWorkPacketClaimGateSourceAuthoritySnapshotSourceState,
) -> String {
    let base = format!(
        "{} source is {}; authoritative={}",
        source.source_kind, source.state, source.authoritative
    );
    if source.source_kind != "rch" {
        return base;
    }

    let mut parts = vec![
        base,
        format!("posture={}", packet.rch_proof_posture.posture),
    ];
    if let Some(blocker) = packet
        .rch_proof_posture
        .selector_admission_probe
        .as_ref()
        .and_then(|probe| probe.admission_blocker.as_ref())
    {
        parts.push(format!("blocker_kind={}", blocker.kind));
        if let Some(active_build_id) = blocker.active_build_id {
            parts.push(format!("active_build_id={active_build_id}"));
        }
        if let Some(worker_id) = blocker.worker_id.as_deref() {
            parts.push(format!("worker_id={worker_id}"));
        }
        if let Some(progress_age_secs) = blocker.progress_age_secs {
            parts.push(format!("progress_age_secs={progress_age_secs}"));
        }
        if let Some(next_action) = blocker.next_action.as_deref() {
            parts.push(format!("next_action={next_action}"));
        }
        if let Some(retry_after_hint) = blocker.retry_after_hint.as_deref() {
            parts.push(format!("retry_after_hint={retry_after_hint}"));
        }
    }
    if let Some(retry_after) = packet.rch_proof_posture.retry_after.as_deref() {
        parts.push(format!("retry_after={retry_after}"));
    }
    if !packet.rch_proof_posture.blocker_codes.is_empty() {
        parts.push(format!(
            "blocker_codes={}",
            packet.rch_proof_posture.blocker_codes.join(",")
        ));
    }
    parts.join("; ")
}

fn repair_plan_code_matches_source(code: &str, source_kind: &str) -> bool {
    let normalized_source = source_kind.replace('_', "-");
    code.contains(source_kind) || code.replace('_', "-").contains(&normalized_source)
}

fn swarm_repair_plan_actions(
    packet: &SwarmWorkPacket,
    gate: &SwarmWorkPacketClaimGate,
) -> Vec<SwarmRepairPlanAction> {
    let mut actions = Vec::new();

    if gate.safe_to_claim {
        actions.push(swarm_repair_plan_action(
            10,
            "rerun_claim_gate",
            "Fresh claim gate is already safe",
            repair_plan_safety_read_only(),
            Some(repair_plan_claim_gate_action(gate)),
            None,
            vec![gate.gate_id.clone()],
            "The source gate already reports safeToClaim=true; no repair action is required beyond preserving the fresh gate.",
            vec!["fresh_claim_gate_safe_to_claim"],
        ));
        return actions;
    }

    if repair_plan_has_any(
        gate,
        &[
            "agent_mail",
            "archive_corruption",
            "green_transport_does_not_imply_authoritative_reads",
            "inbox_evidence_not_authoritative",
            "reservation_evidence_not_authoritative",
            "source_authority_agent_mail",
        ],
    ) || agent_mail_authoritative_flag(gate.source_authority.agent_mail_status) != Some(true)
    {
        actions.push(swarm_repair_plan_action(
            20,
            "rerun_snapshot",
            "Regenerate Agent Mail evidence",
            SwarmRepairPlanActionSafety {
                copy_safety: "display_only",
                execution_boundary: "agent_after_review",
                ..repair_plan_safety_read_only()
            },
            Some(repair_plan_agent_mail_snapshot_action()),
            None,
            vec!["source:agent_mail".to_owned()],
            "Agent Mail evidence is missing, stale, corrupt, or non-authoritative; regenerate a redacted snapshot before trusting coordination state.",
            vec!["agent_mail_or_tracker_not_authoritative", "source_authority_fail_closed"],
        ));
        actions.push(swarm_repair_plan_action(
            30,
            "repair_agent_mail_archive",
            "Repair Agent Mail archive outside ee",
            repair_plan_safety_external_repair(),
            None,
            Some("Have an operator inspect Agent Mail durability/recovery state; ee must not repair the archive itself.".to_owned()),
            vec!["source:agent_mail".to_owned()],
            "Archive repair can mutate coordination storage and is outside this read-only planner's authority.",
            vec!["human_approval_required_before_destructive_repair"],
        ));
    }

    if repair_plan_has_any(
        gate,
        &[
            "reservation_collision",
            "active_claim",
            "candidate_assigned_to",
            "reserved_file_overlap",
            "fallback_row_already_owned",
            "active_owner_or_compile_health_blocker_present",
        ],
    ) {
        actions.push(swarm_repair_plan_action(
            40,
            "message_holder",
            "Coordinate with the holder",
            repair_plan_safety_coordination_mutation(),
            None,
            Some("Send a short holder handoff request naming the candidate, source refs, and fresh claim-gate verdict; do not edit until the holder responds or releases.".to_owned()),
            gate.source_refs.clone(),
            "A live reservation, owner, or active claim may hold the surface; coordination is the repair, not a forced claim.",
            vec!["agent_mail_or_tracker_not_authoritative", "source_authority_fail_closed"],
        ));
    }

    if repair_plan_has_any(
        gate,
        &[
            "beads",
            "tracker_",
            "actionable_queue",
            "candidate_not_found",
            "gate_verdict",
            "packet_recommendation",
            "blocked_by",
            "source_authority_beads",
            "source_authority_actionable_queue",
        ],
    ) || !gate.source_authority.tracker_authoritative
    {
        actions.push(swarm_repair_plan_action(
            50,
            "inspect_beads_doctor",
            "Inspect Beads tracker authority",
            repair_plan_safety_read_only(),
            Some(repair_plan_beads_doctor_action()),
            None,
            vec!["source:beads".to_owned(), "source:actionable_queue".to_owned()],
            "Tracker or actionable-queue authority is degraded, contradictory, or absent; inspect tracker health before updating Beads state.",
            vec!["agent_mail_or_tracker_not_authoritative", "source_authority_fail_closed"],
        ));
        actions.push(swarm_repair_plan_action(
            60,
            "rerun_claim_gate",
            "Rerun the claim gate after tracker evidence changes",
            repair_plan_safety_read_only(),
            Some(repair_plan_claim_gate_action(gate)),
            None,
            vec![gate.gate_id.clone()],
            "The only claim authority is a fresh claim gate over fresh evidence; rerun it after Beads/actionable-queue evidence is repaired.",
            vec!["fresh_claim_gate_safe_to_claim", "source_authority_fail_closed"],
        ));
    }

    if repair_plan_has_any(
        gate,
        &[
            "bv_",
            "graph_triage_unavailable",
            "source_authority_bv",
            "bv_advisory_contradiction",
        ],
    ) {
        actions.push(swarm_repair_plan_action(
            70,
            "refresh_bv_bounded",
            "Refresh BV advisory ranking",
            repair_plan_safety_read_only(),
            Some(repair_plan_bv_action()),
            None,
            vec!["source:bv".to_owned()],
            "BV contradicted the actionable queue or failed to answer; refresh only through the robot-safe triage surface and keep it advisory.",
            vec!["source_authority_fail_closed"],
        ));
    }

    if repair_plan_has_any(
        gate,
        &[
            "rch_",
            "active_project_exclusion",
            "no_worker_selected",
            "selector_admission_failed",
            "resource_",
            "source_authority_rch",
        ],
    ) || gate.source_authority.rch_safe_to_launch_cargo_verification == Some(false)
    {
        actions.push(swarm_repair_plan_action(
            80,
            "wait_for_rch_build",
            "Wait for remote proof authority",
            repair_plan_safety_read_only(),
            Some(repair_plan_rch_lane_doctor_action()),
            None,
            vec!["source:rch".to_owned()],
            repair_plan_rch_action_rationale(packet),
            vec![
                "no_source_verdict_without_rch_cargo",
                "source_authority_fail_closed",
            ],
        ));
    }

    if repair_plan_has_any(
        gate,
        &[
            "memory_drift",
            "memory_probe",
            "source_authority_memory_drift",
        ],
    ) {
        actions.push(swarm_repair_plan_action(
            90,
            "rerun_snapshot",
            "Refresh memory-drift evidence",
            repair_plan_safety_read_only(),
            Some(repair_plan_memory_drift_action()),
            None,
            vec!["source:memory_drift".to_owned()],
            "Memory-drift evidence is unavailable or not authoritative; refresh it as a read-only source before using memory freshness to justify a claim.",
            vec!["source_authority_fail_closed"],
        ));
    }

    if repair_plan_has_any(
        gate,
        &[
            "action_suppress",
            "suppressed_",
            "release_operator_required",
            "local_cargo_bypass_detected",
            "destructive",
        ],
    ) {
        actions.push(swarm_repair_plan_action(
            100,
            "ask_human_for_destructive_repair",
            "Ask for explicit human approval",
            repair_plan_safety_human_only(),
            None,
            Some("Stop and ask for explicit approval for the exact repair command; do not infer permission from this plan.".to_owned()),
            Vec::new(),
            "Policy-suppression or destructive-repair evidence is present; only a human can authorize the exact command.",
            vec!["human_approval_required_before_destructive_repair"],
        ));
    }

    if actions.is_empty() {
        actions.push(swarm_repair_plan_action(
            110,
            "rerun_claim_gate",
            "Rerun the claim gate with a fresh snapshot",
            repair_plan_safety_read_only(),
            Some(repair_plan_claim_gate_action(gate)),
            None,
            vec![gate.gate_id.clone()],
            "The unsafe gate did not map to a narrower repair family; preserve the blocker and rerun a fresh claim gate before any mutation.",
            vec!["fresh_claim_gate_safe_to_claim", "source_authority_fail_closed"],
        ));
    }

    actions.sort_by(|left, right| {
        left.priority.cmp(&right.priority).then_with(|| {
            repair_plan_action_rank(left.kind).cmp(&repair_plan_action_rank(right.kind))
        })
    });
    actions
        .dedup_by(|left, right| left.kind == right.kind && left.source_refs == right.source_refs);
    if packet.rch_proof_posture.remote_only_required
        && !actions
            .iter()
            .any(|action| action.kind == "wait_for_rch_build")
        && gate
            .degraded_codes
            .iter()
            .any(|code| code.contains("rch") || code.contains("resource"))
    {
        actions.push(swarm_repair_plan_action(
            120,
            "wait_for_rch_build",
            "Preserve remote-only proof posture",
            repair_plan_safety_read_only(),
            Some(repair_plan_rch_lane_doctor_action()),
            None,
            vec!["source:rch".to_owned()],
            "RCH is the required proof substrate for this workspace; use read-only admission checks instead of local Cargo fallback.",
            vec!["no_source_verdict_without_rch_cargo"],
        ));
    }
    actions
}

fn repair_plan_rch_action_rationale(packet: &SwarmWorkPacket) -> String {
    let mut rationale = "Remote proof authority is blocked or under pressure; do not replace it with local Cargo, and do not treat admission failure as a source verdict.".to_owned();
    if let Some(blocker) = packet
        .rch_proof_posture
        .selector_admission_probe
        .as_ref()
        .and_then(|probe| probe.admission_blocker.as_ref())
    {
        rationale.push_str(&format!(" Blocker kind: {}.", blocker.kind));
        if let Some(active_build_id) = blocker.active_build_id {
            rationale.push_str(&format!(" Active build id: {active_build_id}."));
        }
        if let Some(worker_id) = blocker.worker_id.as_deref() {
            rationale.push_str(&format!(" Worker: {worker_id}."));
        }
        if let Some(progress_age_secs) = blocker.progress_age_secs {
            rationale.push_str(&format!(" Progress age seconds: {progress_age_secs}."));
        }
        if let Some(next_action) = blocker.next_action.as_deref() {
            rationale.push_str(&format!(" Next action: {next_action}."));
        }
    }
    if let Some(retry_after) = packet.rch_proof_posture.retry_after.as_deref() {
        rationale.push_str(&format!(" Retry after: {retry_after}."));
    }
    rationale
}

fn repair_plan_has_any(gate: &SwarmWorkPacketClaimGate, needles: &[&str]) -> bool {
    gate.unsafe_reasons
        .iter()
        .chain(gate.stale_reasons.iter())
        .chain(gate.degraded_codes.iter())
        .any(|reason| {
            let head = reason.split(':').next().unwrap_or(reason);
            needles.iter().any(|needle| {
                head == *needle || head.starts_with(needle) || reason.contains(needle)
            })
        })
}

fn repair_plan_action_rank(kind: &str) -> usize {
    swarm_repair_plan_action_vocabulary()
        .iter()
        .position(|entry| entry.kind == kind)
        .unwrap_or(usize::MAX)
}

fn swarm_repair_plan_action(
    priority: u8,
    kind: &'static str,
    title: &'static str,
    safety: SwarmRepairPlanActionSafety,
    command_action: Option<SwarmWorkPacketCommandAction>,
    manual_step: Option<String>,
    source_refs: Vec<String>,
    rationale: impl Into<String>,
    stop_condition_refs: Vec<&'static str>,
) -> SwarmRepairPlanAction {
    SwarmRepairPlanAction {
        priority,
        kind,
        title,
        safety,
        command_action,
        manual_step,
        source_refs,
        rationale: rationale.into(),
        stop_condition_refs,
    }
}

const fn repair_plan_safety_read_only() -> SwarmRepairPlanActionSafety {
    SwarmRepairPlanActionSafety {
        safety_class: "read_only_probe",
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        mutates_tracker_state: false,
        mutates_external_state: false,
        requires_human_approval: false,
        preflight_required: false,
        execution_boundary: "agent_may_run",
    }
}

const fn repair_plan_safety_coordination_mutation() -> SwarmRepairPlanActionSafety {
    SwarmRepairPlanActionSafety {
        safety_class: "coordination_mutation",
        copy_safety: "display_only",
        mutates_state: true,
        mutates_tracker_state: false,
        mutates_external_state: true,
        requires_human_approval: false,
        preflight_required: false,
        execution_boundary: "agent_after_review",
    }
}

const fn repair_plan_safety_external_repair() -> SwarmRepairPlanActionSafety {
    SwarmRepairPlanActionSafety {
        safety_class: "external_repair",
        copy_safety: "display_only",
        mutates_state: true,
        mutates_tracker_state: false,
        mutates_external_state: true,
        requires_human_approval: true,
        preflight_required: true,
        execution_boundary: "operator_or_human_after_review",
    }
}

const fn repair_plan_safety_human_only() -> SwarmRepairPlanActionSafety {
    SwarmRepairPlanActionSafety {
        safety_class: "human_approval_required",
        copy_safety: "forbidden_until_human_approval",
        mutates_state: true,
        mutates_tracker_state: true,
        mutates_external_state: true,
        requires_human_approval: true,
        preflight_required: true,
        execution_boundary: "human_only",
    }
}

fn repair_plan_agent_mail_snapshot_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: "agent_mail_snapshot_refresh",
        required_substrate: "agent-mail",
        when: "before_claim_gate_retry",
        ..agent_mail_snapshot_generate_command_action()
    }
}

fn repair_plan_beads_doctor_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: "beads_doctor_read_only",
        display_command: "br doctor --json --no-db".to_owned(),
        argv: vec![
            "br".to_owned(),
            "doctor".to_owned(),
            "--json".to_owned(),
            "--no-db".to_owned(),
        ],
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "beads",
        when: "before_tracker_mutation",
        rationale: "Inspect Beads tracker health without importing or claiming.",
    }
}

fn repair_plan_claim_gate_action(gate: &SwarmWorkPacketClaimGate) -> SwarmWorkPacketCommandAction {
    let mut argv = vec![
        "ee".to_owned(),
        "swarm".to_owned(),
        "work-packet".to_owned(),
        "--workspace".to_owned(),
        ".".to_owned(),
        "--include-rch".to_owned(),
        "--claim-gate".to_owned(),
    ];
    let mut display_command =
        "ee swarm work-packet --workspace . --include-rch --claim-gate".to_owned();
    if let Some(candidate_id) = &gate.requested_candidate_id {
        argv.push("--candidate".to_owned());
        argv.push(candidate_id.clone());
        display_command.push_str(&format!(" --candidate {candidate_id}"));
    }
    argv.push("--json".to_owned());
    display_command.push_str(" --json");
    SwarmWorkPacketCommandAction {
        command_id: "repair_plan_rerun_claim_gate",
        display_command,
        argv,
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "ee",
        when: "after_repair_before_claim",
        rationale: "Recompute claim authority after the repair-plan evidence changes.",
    }
}

fn repair_plan_bv_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: "bv_robot_triage_refresh",
        display_command: "bv --robot-triage".to_owned(),
        argv: vec!["bv".to_owned(), "--robot-triage".to_owned()],
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "bv",
        when: "before_using_graph_rank_advice",
        rationale: "Refresh BV's advisory graph ranking through the robot-safe surface.",
    }
}

fn repair_plan_rch_lane_doctor_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: "rch_lane_doctor_probe",
        display_command: "scripts/rch_lane_doctor.sh --emit-env".to_owned(),
        argv: vec![
            "scripts/rch_lane_doctor.sh".to_owned(),
            "--emit-env".to_owned(),
        ],
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "rch",
        when: "before_remote_cargo_verification",
        rationale: "Inspect remote verification lane posture without launching Cargo locally.",
    }
}

fn repair_plan_memory_drift_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: "memory_drift_recent_pack_probe",
        display_command: "ee memory drift --mode recent-pack-items --json".to_owned(),
        argv: vec![
            "ee".to_owned(),
            "memory".to_owned(),
            "drift".to_owned(),
            "--mode".to_owned(),
            "recent-pack-items".to_owned(),
            "--json".to_owned(),
        ],
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "ee",
        when: "before_using_memory_freshness",
        rationale: "Refresh read-only memory-drift evidence before treating memory freshness as authoritative.",
    }
}

fn swarm_repair_plan_provenance_hash(
    packet_id: &str,
    gate: &SwarmWorkPacketClaimGate,
    source_evidence: &[SwarmRepairPlanSourceEvidence],
    actions: &[SwarmRepairPlanAction],
) -> String {
    let material = serde_json::json!({
        "packetId": packet_id,
        "gateId": &gate.gate_id,
        "requestedCandidateId": &gate.requested_candidate_id,
        "verdict": gate.verdict,
        "safeToClaim": gate.safe_to_claim,
        "unsafeReasons": &gate.unsafe_reasons,
        "staleReasons": &gate.stale_reasons,
        "degradedCodes": &gate.degraded_codes,
        "sourceEvidence": source_evidence,
        "actions": actions.iter().map(|action| {
            serde_json::json!({
                "priority": action.priority,
                "kind": action.kind,
                "sourceRefs": &action.source_refs,
                "safetyClass": action.safety.safety_class,
            })
        }).collect::<Vec<_>>(),
    });
    let bytes = serde_json::to_vec(&material).unwrap_or_default();
    format!("blake3:{}", blake3::hash(&bytes).to_hex())
}

impl SwarmWorkPacketDegradation {
    fn from_next_action(degradation: &SwarmNextActionDegradation) -> Self {
        Self {
            code: degradation.code.clone(),
            source: work_packet_source_label(&degradation.source),
            severity: degradation.severity,
            message: degradation.message.clone(),
            repair: degradation.repair.clone(),
        }
    }
}

fn work_packet_id(packet: &SwarmWorkPacket) -> String {
    let mut stable = packet.clone();
    stable.packet_id.clear();
    match serde_json::to_vec(&stable) {
        Ok(bytes) => {
            let digest = blake3::hash(&bytes).to_hex().to_string();
            format!("swarm_work_packet_{}", &digest[..24])
        }
        // The packet tree is strings/bools/integers today, so
        // serialization cannot fail; if a future field breaks that
        // invariant the id must say so instead of impersonating a
        // normal content hash derived from empty bytes.
        Err(_) => "swarm_work_packet_unhashable".to_owned(),
    }
}

fn work_packet_claim_gate_id(
    packet_id: &str,
    requested_candidate_id: Option<&str>,
    verdict: &str,
    safe_to_claim: bool,
    scope: Option<&SwarmWorkPacketCandidateEditScope>,
) -> String {
    let candidate = requested_candidate_id.unwrap_or("recommended");
    let mut material = format!("{packet_id}:{candidate}:{verdict}:{safe_to_claim}");
    if let Some(scope) = scope
        && let Some(source) = scope
            .source_refs
            .iter()
            .find(|r| r.starts_with("reviewed_scope."))
    {
        material.push_str(source);
        for path in &scope.paths {
            material.push('\0');
            material.push_str(path);
        }
    }
    let digest = blake3::hash(material.as_bytes()).to_hex().to_string();
    format!("swarm_work_packet_claim_gate_{}", &digest[..24])
}

fn work_packet_claim_gate_candidate<'a>(
    packet: &'a SwarmWorkPacket,
    requested_candidate_id: Option<&str>,
) -> Option<&'a SwarmWorkPacketCandidate> {
    if let Some(candidate_id) = requested_candidate_id {
        if packet
            .claim_gate_requested_candidate
            .applies_to(candidate_id)
        {
            if let Some(candidate) = packet.claim_gate_requested_candidate.candidate.as_ref() {
                return Some(candidate);
            }
            if packet.claim_gate_requested_candidate.lookup_state
                == REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED
            {
                // An authoritative exact-id absence answer supersedes a stale
                // candidate captured in the earlier bounded packet snapshot.
                // Timeout/unavailable evidence may still fall back to that
                // row for identity, but confirmed absence must select no row.
                return None;
            }
        }
        return packet
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id);
    }
    let packet_candidate = packet
        .recommended_action
        .candidate_id
        .as_deref()
        .and_then(|candidate_id| {
            packet
                .candidates
                .iter()
                .find(|candidate| candidate.id == candidate_id)
        })
        .or_else(|| packet.candidates.first());
    if let Some(packet_candidate) = packet_candidate
        && packet
            .claim_gate_requested_candidate
            .applies_to(&packet_candidate.id)
        && let Some(hydrated_candidate) = packet.claim_gate_requested_candidate.candidate.as_ref()
    {
        return Some(hydrated_candidate);
    }
    packet_candidate
}

fn work_packet_claim_gate_candidate_recommended_safe_to_claim(
    packet: &SwarmWorkPacket,
    candidate: &SwarmWorkPacketCandidate,
    explicitly_requested: bool,
) -> bool {
    candidate.decision == "safe_to_claim"
        && candidate.ownership == "unassigned"
        && candidate.edit_scope.state == "known"
        && !candidate.edit_scope.paths.is_empty()
        && candidate.collision_risk == "none"
        && (explicitly_requested
            || (packet.recommended_action.safe_to_claim == Some(true)
                && packet.recommended_action.candidate_id.as_deref()
                    == Some(candidate.id.as_str())))
        && packet.tracker_integrity.br_reads_authoritative
        && !agent_mail_blocks_claim(&packet.coordination.agent_mail)
        && work_packet_rch_allows_claim(&packet.rch_proof_posture)
        && work_packet_actionable_queue_allows_claim(packet, candidate)
}

/// Actionable-queue admission for one candidate (bd-3w4pv.7).
///
/// Presence in the actionable queue is necessary but never sufficient:
/// this helper can only veto a claim, all other gate checks still apply.
/// `not_evaluated` evidence (packet built without the collector) never
/// blocks. Every evaluated non-ready state — unavailable, timed out,
/// stale fallback — fails closed, and a ready queue admits only ids it
/// actually contains; raw `br ready` or BV evidence never overrides it.
fn work_packet_actionable_queue_allows_claim(
    packet: &SwarmWorkPacket,
    candidate: &SwarmWorkPacketCandidate,
) -> bool {
    let evidence = &packet.claim_gate_actionable_queue;
    match evidence.queue_state {
        ACTIONABLE_QUEUE_STATE_NOT_EVALUATED => true,
        ACTIONABLE_QUEUE_STATE_READY => evidence.candidate_ids.iter().any(|id| id == &candidate.id),
        _ => false,
    }
}

/// Verdict-level actionable-queue blocker. Evaluated failure states keep
/// the gate on `external_state_required` (evidence is missing, late, or
/// advisory-only — absence is NOT confirmed); a ready queue that does not
/// contain the candidate downgrades to `coordinate_first` because raw
/// `br ready`/BV visibility never overrides the safe claimable-leaf queue.
fn work_packet_actionable_queue_blocking_verdict(
    packet: &SwarmWorkPacket,
    candidate: &SwarmWorkPacketCandidate,
) -> Option<&'static str> {
    let evidence = &packet.claim_gate_actionable_queue;
    match evidence.queue_state {
        ACTIONABLE_QUEUE_STATE_UNAVAILABLE
        | ACTIONABLE_QUEUE_STATE_TIMED_OUT
        | ACTIONABLE_QUEUE_STATE_STALE_FALLBACK => Some("external_state_required"),
        ACTIONABLE_QUEUE_STATE_READY
            if !evidence.candidate_ids.iter().any(|id| id == &candidate.id) =>
        {
            Some("coordinate_first")
        }
        _ => None,
    }
}

fn work_packet_claim_gate_verdict(
    packet: &SwarmWorkPacket,
    requested_candidate_id: Option<&str>,
    candidate: Option<&SwarmWorkPacketCandidate>,
    install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
    requested_lookup_outcome: Option<&str>,
) -> &'static str {
    let Some(candidate) = candidate else {
        return if requested_candidate_id.is_some() {
            if requested_lookup_outcome == Some("candidate_absent_confirmed") {
                "candidate_not_found"
            } else {
                "external_state_required"
            }
        } else {
            "no_candidate"
        };
    };
    if install_freshness.blocks_claim {
        return "blocked_by_verification";
    }
    if work_packet_toolchain_blocks_claim(packet) {
        return "blocked_by_verification";
    }
    if requested_lookup_outcome.is_some_and(|outcome| {
        matches!(
            outcome,
            "candidate_lookup_unavailable"
                | "candidate_lookup_timed_out"
                | "candidate_stale_fallback_only"
        )
    }) {
        return "external_state_required";
    }
    if candidate.decision != "safe_to_claim" {
        return candidate.decision;
    }
    if requested_lookup_outcome.is_some_and(|outcome| outcome != "candidate_present") {
        return "external_state_required";
    }
    if !packet.tracker_integrity.br_reads_authoritative {
        return "external_state_required";
    }
    if agent_mail_blocks_claim(&packet.coordination.agent_mail) {
        return "external_state_required";
    }
    if work_packet_rch_remote_verification_reason(&packet.rch_proof_posture).is_some() {
        return "blocked_by_verification";
    }
    if let Some(verdict) = work_packet_actionable_queue_blocking_verdict(packet, candidate) {
        return verdict;
    }
    if work_packet_has_coordination_degradation(packet) {
        return "coordinate_first";
    }
    if !work_packet_claim_gate_candidate_recommended_safe_to_claim(
        packet,
        candidate,
        requested_candidate_id.is_some(),
    ) {
        return "coordinate_first";
    }
    "safe_to_claim"
}

fn work_packet_claim_gate_recommended_action(
    packet: &SwarmWorkPacket,
    candidate: Option<&SwarmWorkPacketCandidate>,
    verdict: &str,
) -> &'static str {
    if verdict == "already_owned"
        && candidate.is_some_and(|candidate| {
            candidate.ownership == "self" && candidate.decision == "already_owned"
        })
    {
        return "continue_owned_work";
    }
    match verdict {
        "safe_to_claim" => "inspect_and_claim",
        "coordinate_first" | "already_owned" | "unsafe_due_to_conflict" => {
            "coordinate_before_claim"
        }
        "stale_but_reclaimable" => "reopen_stale_work",
        "external_state_required" if agent_mail_blocks_claim(&packet.coordination.agent_mail) => {
            "coordinate_before_claim"
        }
        _ => packet.recommended_action.action,
    }
}

fn work_packet_claim_gate_unsafe_reasons(
    packet: &SwarmWorkPacket,
    requested_candidate_id: Option<&str>,
    lookup_candidate_id: Option<&str>,
    candidate: Option<&SwarmWorkPacketCandidate>,
    verdict: &str,
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
) -> Vec<String> {
    let mut reasons = candidate
        .map(|candidate| candidate.unsafe_reasons.clone())
        .unwrap_or_default();
    let requested_lookup_outcome = lookup_candidate_id.and_then(|candidate_id| {
        work_packet_requested_candidate_lookup_outcome(packet, candidate_id, actionable_queue, true)
    });
    let queue_candidate_id = candidate
        .map(|candidate| candidate.id.as_str())
        .or(requested_candidate_id)
        .unwrap_or("recommended");
    match actionable_queue.candidate_state {
        "candidate_absent_from_actionable" => {
            reasons.push(format!(
                "actionable_queue_candidate_absent:{queue_candidate_id}"
            ));
        }
        state @ ("actionable_queue_unavailable"
        | "actionable_queue_timed_out"
        | "actionable_queue_stale_fallback") => reasons.push(state.to_owned()),
        _ => {}
    }
    if actionable_queue.bv_advisory_contradiction {
        reasons.push(format!("bv_advisory_contradiction:{queue_candidate_id}"));
    }
    match candidate {
        Some(candidate) if candidate.decision != "safe_to_claim" => {
            reasons.push(format!("candidate_decision:{}", candidate.decision));
        }
        None => {
            if let Some(candidate_id) = requested_candidate_id {
                match requested_lookup_outcome {
                    Some("candidate_absent_confirmed") => {
                        reasons.push(format!("candidate_not_found:{candidate_id}"));
                    }
                    Some(outcome) => {
                        reasons.push(format!("candidate_lookup_outcome:{outcome}:{candidate_id}"));
                    }
                    None => {
                        reasons.push(format!("candidate_lookup_not_evaluated:{candidate_id}"));
                        if !packet.tracker_integrity.br_reads_authoritative {
                            reasons.push(format!(
                                "candidate_unresolved_due_to_tracker_state:{}:{candidate_id}",
                                packet.tracker_integrity.tracker_authority_state.label()
                            ));
                        }
                    }
                }
            } else {
                reasons.push("no_candidate_available".to_owned());
            }
        }
        _ => {}
    }
    if candidate.is_some()
        && let (Some(candidate_id), Some(outcome)) = (lookup_candidate_id, requested_lookup_outcome)
        && outcome != "candidate_present"
    {
        reasons.push(format!("candidate_lookup_outcome:{outcome}:{candidate_id}"));
    }
    if let Some(candidate_id) = lookup_candidate_id
        && packet
            .claim_gate_requested_candidate
            .applies_to(candidate_id)
        && requested_lookup_outcome.is_some_and(|outcome| {
            matches!(
                outcome,
                "candidate_lookup_unavailable"
                    | "candidate_lookup_timed_out"
                    | "candidate_stale_fallback_only"
                    | "candidate_contradicted"
            )
        })
    {
        reasons.push(format!(
            "candidate_lookup_exit_class:{}",
            packet.claim_gate_requested_candidate.exit_class
        ));
    }
    if !packet.tracker_integrity.br_reads_authoritative {
        reasons.push(format!(
            "beads_tracker_not_authoritative:{}",
            packet.tracker_integrity.tracker_authority_state.label()
        ));
    }
    if agent_mail_blocks_claim(&packet.coordination.agent_mail) {
        reasons.push(agent_mail_claim_blocker_reason(&packet.coordination.agent_mail).to_owned());
        if packet.coordination.agent_mail.reservation_authoritative != Some(true) {
            reasons.push("reservation_evidence_not_authoritative".to_owned());
        }
        if packet.coordination.agent_mail.inbox_authoritative != Some(true) {
            reasons.push("inbox_evidence_not_authoritative".to_owned());
        }
    }
    if let Some(reason) = work_packet_rch_remote_verification_reason(&packet.rch_proof_posture) {
        reasons.push(reason.to_owned());
        reasons.extend(work_packet_rch_claim_gate_unsafe_reasons(
            &packet.rch_proof_posture,
        ));
    }
    reasons.extend(work_packet_coordination_degradation_codes(packet));
    let install_freshness = work_packet_claim_gate_install_freshness(packet);
    if install_freshness.blocks_claim {
        reasons.push(format!("install_freshness:{}", install_freshness.verdict));
        reasons.push("claim_gate_install_freshness_not_authoritative".to_owned());
    }
    reasons.extend(
        work_packet_toolchain_claim_blockers(packet)
            .into_iter()
            .map(|code| format!("toolchain_authority:{code}")),
    );
    if requested_candidate_id.is_none() {
        if packet.recommended_action.safe_to_claim != Some(true) {
            reasons.push(format!(
                "packet_recommendation_not_claim_safe:{}",
                packet.recommended_action.action
            ));
        }
        if let Some(candidate) = candidate {
            match packet.recommended_action.candidate_id.as_deref() {
                Some(recommended) if recommended != candidate.id => {
                    reasons.push(format!(
                        "packet_recommendation_candidate_mismatch:{recommended}:{}",
                        candidate.id
                    ));
                }
                None => reasons.push("packet_recommendation_candidate_missing".to_owned()),
                _ => {}
            }
        }
    }
    if verdict != "safe_to_claim" && !reasons.iter().any(|reason| reason == verdict) {
        reasons.push(format!("gate_verdict:{verdict}"));
    }
    reasons
}

fn work_packet_rch_claim_gate_degraded_codes(rch: &SwarmWorkPacketRchProofPosture) -> Vec<String> {
    let mut codes = rch.blocker_codes.iter().cloned().collect::<BTreeSet<_>>();
    for blocker in &rch.known_blockers {
        codes.insert(blocker.code.clone());
        codes.extend(blocker.degraded_codes.iter().cloned());
    }
    codes.into_iter().collect()
}

fn work_packet_rch_claim_gate_unsafe_reasons(rch: &SwarmWorkPacketRchProofPosture) -> Vec<String> {
    let mut reasons = BTreeSet::new();
    for code in &rch.blocker_codes {
        reasons.insert(format!("rch_blocker_code:{code}"));
    }
    if let Some(retry_after) = &rch.retry_after {
        reasons.insert(format!("rch_retry_after:{retry_after}"));
    }
    for blocker in &rch.known_blockers {
        reasons.insert(format!("rch_known_blocker_code:{}", blocker.code));
        reasons.insert(format!(
            "rch_known_blocker_fingerprint:{}",
            blocker.fingerprint
        ));
        if let Some(command_hash) = &blocker.command_hash {
            reasons.insert(format!("rch_known_blocker_command_hash:{command_hash}"));
        }
        if let Some(remediation_bead) = &blocker.remediation_bead {
            reasons.insert(format!("rch_known_blocker_remediation:{remediation_bead}"));
        }
        if let Some(retry_after) = &blocker.retry_after {
            reasons.insert(format!("rch_known_blocker_retry_after:{retry_after}"));
        }
    }
    reasons.into_iter().collect()
}

fn work_packet_toolchain_blocks_claim(packet: &SwarmWorkPacket) -> bool {
    !work_packet_toolchain_claim_blockers(packet).is_empty()
}

fn work_packet_toolchain_claim_blockers(packet: &SwarmWorkPacket) -> Vec<String> {
    let mut blockers = packet
        .degraded
        .iter()
        .filter(|degradation| degradation.source == "toolchain")
        .filter(|degradation| {
            matches!(
                degradation.code.as_str(),
                "agent_mail_semantic_readiness_failed"
                    | "agent_mail_unavailable"
                    | "beads_command_timeout"
                    | "beads_unavailable"
                    | "missing_required_surface"
                    | "stale_binary_suspected"
            )
        })
        .map(|degradation| degradation.code.clone())
        .collect::<Vec<_>>();
    blockers.sort();
    blockers.dedup();
    blockers
}

/// Build the claim-gate actionable-queue block (bd-3w4pv.7) from the
/// packet's collected evidence. Candidate ids are bounded here (the full
/// set is kept on the evidence for membership checks); the candidate
/// state explains which precise failure class applies instead of
/// collapsing everything into `candidate_not_found`.
fn work_packet_claim_gate_actionable_queue(
    packet: &SwarmWorkPacket,
    candidate: Option<&SwarmWorkPacketCandidate>,
    requested_candidate_id: Option<&str>,
) -> SwarmWorkPacketClaimGateActionableQueue {
    let evidence = &packet.claim_gate_actionable_queue;
    let evaluated = evidence.queue_state != ACTIONABLE_QUEUE_STATE_NOT_EVALUATED;
    let candidate_id = candidate
        .map(|candidate| candidate.id.as_str())
        .or(requested_candidate_id);
    let candidate_state = actionable_queue_candidate_state(evidence, candidate_id);
    let tracker_authority_degraded = evaluated && !packet.tracker_integrity.br_reads_authoritative;
    let contradiction_evidence = if evaluated {
        actionable_queue_bv_contradiction_evidence(packet, evidence)
    } else {
        Vec::new()
    };
    let bv_advisory_contradiction = evaluated
        && candidate.is_some_and(|candidate| {
            actionable_queue_candidate_contradicts_bv(candidate, evidence)
        });
    let mut candidate_ids = evidence.candidate_ids.clone();
    let truncated_candidate_count = candidate_ids
        .len()
        .saturating_sub(ACTIONABLE_QUEUE_MAX_CANDIDATE_IDS)
        as u64;
    candidate_ids.truncate(ACTIONABLE_QUEUE_MAX_CANDIDATE_IDS);
    SwarmWorkPacketClaimGateActionableQueue {
        command_id: ACTIONABLE_QUEUE_COMMAND_ID,
        display_command: ACTIONABLE_QUEUE_COMMAND_TEMPLATE,
        mutates_state: false,
        collection_mode: evidence.collection_mode,
        queue_state: evidence.queue_state,
        exit_class: evidence.exit_class,
        authoritative: evidence.queue_state == ACTIONABLE_QUEUE_STATE_READY
            && !tracker_authority_degraded,
        row_count: evidence.row_count,
        candidate_ids,
        truncated_candidate_count,
        filter_contract: SwarmWorkPacketActionableQueueFilterContract::actionable(),
        exclusion_accounting: evidence.exclusion_accounting.clone(),
        candidate_state,
        bv_advisory_contradiction,
        tracker_authority_degraded,
        contradiction_evidence,
    }
}

fn actionable_queue_candidate_state(
    evidence: &SwarmWorkPacketActionableQueueEvidence,
    candidate_id: Option<&str>,
) -> &'static str {
    let Some(candidate_id) = candidate_id else {
        return ACTIONABLE_QUEUE_STATE_NOT_EVALUATED;
    };
    match evidence.queue_state {
        ACTIONABLE_QUEUE_STATE_READY => {
            if evidence.candidate_ids.iter().any(|id| id == candidate_id) {
                "candidate_present_actionable"
            } else {
                "candidate_absent_from_actionable"
            }
        }
        ACTIONABLE_QUEUE_STATE_UNAVAILABLE => "actionable_queue_unavailable",
        ACTIONABLE_QUEUE_STATE_TIMED_OUT => "actionable_queue_timed_out",
        ACTIONABLE_QUEUE_STATE_STALE_FALLBACK => "actionable_queue_stale_fallback",
        _ => ACTIONABLE_QUEUE_STATE_NOT_EVALUATED,
    }
}

/// Reconcile direct Beads hydration with the authoritative actionable
/// queue. This is the only path that may classify an explicit id as
/// absent: both sources must answer authoritatively and exclude it.
fn work_packet_requested_candidate_lookup_outcome(
    packet: &SwarmWorkPacket,
    requested_candidate_id: &str,
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
    use_direct_evidence: bool,
) -> Option<&'static str> {
    let evidence = &packet.claim_gate_requested_candidate;
    if !use_direct_evidence || !evidence.applies_to(requested_candidate_id) {
        let Some(candidate) = packet
            .candidates
            .iter()
            .find(|candidate| candidate.id == requested_candidate_id)
        else {
            return (actionable_queue.queue_state != ACTIONABLE_QUEUE_STATE_NOT_EVALUATED)
                .then_some("candidate_lookup_unavailable");
        };
        return match actionable_queue.queue_state {
            ACTIONABLE_QUEUE_STATE_TIMED_OUT => Some("candidate_lookup_timed_out"),
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE => Some("candidate_lookup_unavailable"),
            ACTIONABLE_QUEUE_STATE_STALE_FALLBACK => Some("candidate_stale_fallback_only"),
            ACTIONABLE_QUEUE_STATE_READY if !packet.tracker_integrity.br_reads_authoritative => {
                Some("candidate_stale_fallback_only")
            }
            ACTIONABLE_QUEUE_STATE_READY
                if actionable_queue.candidate_state == "candidate_present_actionable" =>
            {
                Some("candidate_present")
            }
            ACTIONABLE_QUEUE_STATE_READY if candidate.decision == "safe_to_claim" => {
                Some("candidate_contradicted")
            }
            ACTIONABLE_QUEUE_STATE_READY => Some("candidate_known_non_actionable"),
            _ => None,
        };
    }
    if evidence.lookup_state == REQUESTED_CANDIDATE_LOOKUP_TIMED_OUT
        || actionable_queue.queue_state == ACTIONABLE_QUEUE_STATE_TIMED_OUT
    {
        return Some("candidate_lookup_timed_out");
    }
    if evidence.lookup_state == REQUESTED_CANDIDATE_LOOKUP_UNAVAILABLE
        || matches!(
            actionable_queue.queue_state,
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE | ACTIONABLE_QUEUE_STATE_NOT_EVALUATED
        )
    {
        return Some("candidate_lookup_unavailable");
    }
    if !packet.tracker_integrity.br_reads_authoritative
        || actionable_queue.queue_state == ACTIONABLE_QUEUE_STATE_STALE_FALLBACK
    {
        return Some("candidate_stale_fallback_only");
    }
    match evidence.lookup_state {
        REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED => match actionable_queue.queue_state {
            ACTIONABLE_QUEUE_STATE_READY
                if actionable_queue.candidate_state == "candidate_absent_from_actionable" =>
            {
                Some("candidate_absent_confirmed")
            }
            ACTIONABLE_QUEUE_STATE_READY => Some("candidate_contradicted"),
            _ => Some("candidate_lookup_unavailable"),
        },
        REQUESTED_CANDIDATE_LOOKUP_PRESENT => match actionable_queue.queue_state {
            ACTIONABLE_QUEUE_STATE_READY => {
                let queue_contains =
                    actionable_queue.candidate_state == "candidate_present_actionable";
                match (queue_contains, evidence.structurally_actionable) {
                    (true, Some(true)) => Some("candidate_present"),
                    (false, Some(false)) => Some("candidate_known_non_actionable"),
                    _ => Some("candidate_contradicted"),
                }
            }
            _ => Some("candidate_lookup_unavailable"),
        },
        _ => Some("candidate_lookup_unavailable"),
    }
}

/// True when the selected candidate is a BV recommendation that Beads
/// contradicts: Beads marks it blocked, or the ready actionable queue
/// does not contain it. BV stays advisory in both cases.
fn actionable_queue_candidate_contradicts_bv(
    candidate: &SwarmWorkPacketCandidate,
    evidence: &SwarmWorkPacketActionableQueueEvidence,
) -> bool {
    if candidate.source != "bv_top_pick" {
        return false;
    }
    let absent_from_ready_queue = evidence.queue_state == ACTIONABLE_QUEUE_STATE_READY
        && !evidence.candidate_ids.iter().any(|id| id == &candidate.id);
    let beads_marks_blocked =
        candidate.decision == "blocked_by_dependency" || candidate.status == "blocked";
    absent_from_ready_queue || beads_marks_blocked
}

/// Bounded packet-wide BV-vs-Beads contradiction evidence: ids only,
/// sorted, capped at `ACTIONABLE_QUEUE_MAX_CONTRADICTION_EVIDENCE`.
fn actionable_queue_bv_contradiction_evidence(
    packet: &SwarmWorkPacket,
    evidence: &SwarmWorkPacketActionableQueueEvidence,
) -> Vec<String> {
    let mut entries = BTreeSet::new();
    for candidate in &packet.candidates {
        if candidate.source != "bv_top_pick" {
            continue;
        }
        if candidate.decision == "blocked_by_dependency" || candidate.status == "blocked" {
            entries.insert(format!("bv_recommends_blocked_id:{}", candidate.id));
        }
        if evidence.queue_state == ACTIONABLE_QUEUE_STATE_READY
            && !evidence.candidate_ids.iter().any(|id| id == &candidate.id)
        {
            entries.insert(format!(
                "bv_recommends_id_absent_from_actionable_queue:{}",
                candidate.id
            ));
        }
    }
    entries
        .into_iter()
        .take(ACTIONABLE_QUEUE_MAX_CONTRADICTION_EVIDENCE)
        .collect()
}

/// Gate-level degraded codes derived from evaluated actionable-queue
/// evidence. `not_evaluated` evidence contributes nothing so archived
/// payloads and snapshot-only consumers keep their existing shape.
fn actionable_queue_degraded_codes(
    actionable_queue: &SwarmWorkPacketClaimGateActionableQueue,
) -> Vec<String> {
    let mut codes = Vec::new();
    match actionable_queue.queue_state {
        ACTIONABLE_QUEUE_STATE_UNAVAILABLE => {
            codes.push("actionable_queue_unavailable".to_owned());
        }
        ACTIONABLE_QUEUE_STATE_TIMED_OUT => codes.push("actionable_queue_timed_out".to_owned()),
        ACTIONABLE_QUEUE_STATE_STALE_FALLBACK => {
            codes.push("actionable_queue_stale_fallback".to_owned());
        }
        _ => {}
    }
    if actionable_queue.bv_advisory_contradiction
        || !actionable_queue.contradiction_evidence.is_empty()
    {
        codes.push("bv_advisory_contradiction".to_owned());
    }
    if actionable_queue.tracker_authority_degraded {
        codes.push("tracker_authority_degraded".to_owned());
    }
    codes
}

fn work_packet_claim_gate_install_freshness(
    packet: &SwarmWorkPacket,
) -> SwarmWorkPacketClaimGateInstallFreshness {
    if packet.claim_gate_install_freshness.blocks_claim {
        return packet.claim_gate_install_freshness;
    }
    if let Some(degraded_freshness) = work_packet_claim_gate_install_freshness_from_degraded(packet)
    {
        return degraded_freshness;
    }
    if packet.claim_gate_install_freshness.authoritative.is_some() {
        return packet.claim_gate_install_freshness;
    }
    SwarmWorkPacketClaimGateInstallFreshness::not_evaluated()
}

fn work_packet_resource_admission(
    surface: &'static str,
    command_class: &'static str,
    coordination: &SwarmWorkPacketCoordination,
    tracker_integrity: &BeadsIntegrityReport,
    rch: &SwarmWorkPacketRchProofPosture,
    degraded: &[SwarmWorkPacketDegradation],
    observed_state_class: &'static str,
    source_count: usize,
    host_profile_admission: SwarmWorkPacketHostProfileAdmission,
) -> SwarmWorkPacketResourceAdmission {
    let input = work_packet_resource_admission_input(
        coordination,
        tracker_integrity,
        rch,
        degraded,
        observed_state_class,
        host_profile_admission,
    );
    let report = evaluate_resource_profile_budget_admission(input);
    work_packet_resource_admission_from_report(surface, command_class, input, report, source_count)
}

/// Bounded, redaction-safe projection of the `ee swarm brief` host-profile
/// summary into the resource-admission profile/calibration dimensions.
///
/// Derived once during work-packet construction so the work-packet and
/// claim-gate admission projections agree on the same host evidence. Absent or
/// unparseable host evidence is treated conservatively (`Missing`/`Unavailable`
/// calibration, no requested profile) rather than silently pretending the host
/// is a fresh workstation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SwarmWorkPacketHostProfileAdmission {
    requested_profile: Option<ResourceOperatingProfile>,
    effective_profile: ResourceOperatingProfile,
    host_calibration: ResourceHostCalibrationPosture,
}

impl SwarmWorkPacketHostProfileAdmission {
    /// Conservative posture used when no host-profile evidence is available:
    /// honest `Missing` calibration (drives an abstain with
    /// `missing_required_signal`) and a neutral non-swarm effective profile so
    /// swarm-heavy workloads still earn a split recommendation.
    const fn missing() -> Self {
        Self {
            requested_profile: None,
            effective_profile: ResourceOperatingProfile::Workstation,
            host_calibration: ResourceHostCalibrationPosture::Missing,
        }
    }
}

/// Map the brief's recommended-profile string onto a resource operating
/// profile. Returns `None` for an unknown/unparseable label so the caller can
/// fall back conservatively instead of guessing a ceiling.
fn resource_operating_profile_from_brief(value: &str) -> Option<ResourceOperatingProfile> {
    match value {
        "constrained" => Some(ResourceOperatingProfile::Constrained),
        "portable" => Some(ResourceOperatingProfile::Portable),
        "workstation" => Some(ResourceOperatingProfile::Workstation),
        "swarm" => Some(ResourceOperatingProfile::Swarm),
        _ => None,
    }
}

/// Map the brief's calibration-freshness string onto the admission host
/// calibration posture, preserving stale/partial/synthetic/contradictory/
/// missing/unavailable states. An unknown label is treated as `Unavailable`
/// (calibration evidence present but unreadable) so admission abstains rather
/// than pretending the calibration is fresh.
fn resource_host_calibration_from_brief(value: &str) -> ResourceHostCalibrationPosture {
    match value {
        "fresh" => ResourceHostCalibrationPosture::Fresh,
        "stale" => ResourceHostCalibrationPosture::Stale,
        "partial" => ResourceHostCalibrationPosture::Partial,
        "synthetic_only" => ResourceHostCalibrationPosture::SyntheticOnly,
        "contradictory" => ResourceHostCalibrationPosture::Contradictory,
        "missing" => ResourceHostCalibrationPosture::Missing,
        _ => ResourceHostCalibrationPosture::Unavailable,
    }
}

/// Derive the bounded host-profile admission posture from the brief's
/// host-profile summary. The summary itself stays out of the admission input;
/// only the deterministic profile/calibration mapping is threaded through.
fn work_packet_host_profile_admission(
    host_profile: Option<&SwarmBriefHostProfileSummary>,
) -> SwarmWorkPacketHostProfileAdmission {
    let Some(profile) = host_profile else {
        return SwarmWorkPacketHostProfileAdmission::missing();
    };
    let host_calibration = resource_host_calibration_from_brief(&profile.calibration_freshness);
    match resource_operating_profile_from_brief(&profile.recommended_profile) {
        Some(operating_profile) => SwarmWorkPacketHostProfileAdmission {
            requested_profile: Some(operating_profile),
            effective_profile: operating_profile,
            host_calibration,
        },
        // Host profile present but the recommended profile is unparseable:
        // keep the readable calibration evidence but fall back to a neutral
        // non-swarm effective profile and request nothing.
        None => SwarmWorkPacketHostProfileAdmission {
            requested_profile: None,
            effective_profile: ResourceOperatingProfile::Workstation,
            host_calibration,
        },
    }
}

fn work_packet_resource_admission_input(
    coordination: &SwarmWorkPacketCoordination,
    tracker_integrity: &BeadsIntegrityReport,
    rch: &SwarmWorkPacketRchProofPosture,
    degraded: &[SwarmWorkPacketDegradation],
    observed_state_class: &'static str,
    host_profile_admission: SwarmWorkPacketHostProfileAdmission,
) -> ResourceAdmissionInput {
    ResourceAdmissionInput {
        requested_profile: host_profile_admission.requested_profile,
        effective_profile: host_profile_admission.effective_profile,
        estimated_cost_class: work_packet_resource_cost_class(coordination),
        host_calibration: host_profile_admission.host_calibration,
        resource_budget: work_packet_resource_budget(coordination, degraded),
        rch: work_packet_resource_rch_posture(rch),
        local_cargo: work_packet_resource_local_cargo_posture(rch, degraded),
        lane_pressure: work_packet_resource_lane_pressure(rch, coordination),
        workload_pressure: work_packet_resource_workload_pressure(
            coordination,
            observed_state_class,
        ),
        daemon: ResourceDaemonPosture::NotRequired,
        replay: ResourceReplayPosture::NotRequired,
        redaction_posture_verified: tracker_integrity.br_reads_authoritative
            && coordination.agent_mail.reservation_authoritative != Some(false)
            && coordination.agent_mail.inbox_authoritative != Some(false),
    }
}

fn work_packet_resource_cost_class(
    coordination: &SwarmWorkPacketCoordination,
) -> ResourceCostClass {
    let pressure_count = coordination.dirty_path_count
        + coordination.active_claim_count
        + coordination.file_collision_count;
    if pressure_count >= 25 {
        ResourceCostClass::SwarmHeavy
    } else {
        ResourceCostClass::Standard
    }
}

fn work_packet_resource_budget(
    coordination: &SwarmWorkPacketCoordination,
    degraded: &[SwarmWorkPacketDegradation],
) -> ResourceBudgetPosture {
    if degraded
        .iter()
        .any(|entry| entry.code == "disk_pressure" || entry.code == "cache_pressure")
        || coordination.dirty_path_count >= 5
        || coordination.file_collision_count >= 3
    {
        ResourceBudgetPosture::RecommendDecrease
    } else {
        ResourceBudgetPosture::WithinBudget
    }
}

fn work_packet_resource_rch_posture(rch: &SwarmWorkPacketRchProofPosture) -> ResourceRchPosture {
    if !rch.remote_only_required && !rch.source_enabled {
        return ResourceRchPosture::NotRequired;
    }
    if rch.safe_to_launch_cargo_verification == Some(true) {
        return ResourceRchPosture::RemoteReady;
    }
    if rch
        .selector_admission_probe
        .as_ref()
        .and_then(|probe| probe.admission_blocker.as_ref())
        .is_some_and(|blocker| blocker.kind == "active_project_exclusion")
    {
        return ResourceRchPosture::ActiveProjectExclusion;
    }
    if rch.retry_after.is_some() {
        return ResourceRchPosture::ProgressStale;
    }
    if rch.safe_to_launch_cargo_verification == Some(false)
        || rch.remote_only_required
        || !rch.blocker_codes.is_empty()
    {
        return ResourceRchPosture::Blocked;
    }
    ResourceRchPosture::NotRequired
}

fn work_packet_resource_local_cargo_posture(
    rch: &SwarmWorkPacketRchProofPosture,
    degraded: &[SwarmWorkPacketDegradation],
) -> ResourceLocalCargoPosture {
    if degraded
        .iter()
        .any(|entry| entry.code == "local_cargo_bypass_detected")
    {
        ResourceLocalCargoPosture::Unsafe
    } else if rch.local_fallback_prevented || rch.remote_only_required {
        ResourceLocalCargoPosture::Refused
    } else {
        ResourceLocalCargoPosture::NotRequired
    }
}

fn work_packet_resource_lane_pressure(
    rch: &SwarmWorkPacketRchProofPosture,
    coordination: &SwarmWorkPacketCoordination,
) -> ResourceLanePressurePosture {
    if work_packet_rch_remote_verification_reason(rch).is_some() {
        ResourceLanePressurePosture::VerificationPressure
    } else if coordination.active_claim_count > 0 {
        ResourceLanePressurePosture::ForegroundPressure
    } else {
        ResourceLanePressurePosture::Clear
    }
}

fn work_packet_resource_workload_pressure(
    coordination: &SwarmWorkPacketCoordination,
    observed_state_class: &'static str,
) -> ResourceWorkloadPressurePosture {
    if observed_state_class == "crowded_checkout" || coordination.dirty_path_count > 0 {
        ResourceWorkloadPressurePosture::CachePressure
    } else if observed_state_class == "degraded_mail_rch_topology" {
        ResourceWorkloadPressurePosture::MixedPressure
    } else {
        ResourceWorkloadPressurePosture::WithinBudget
    }
}

fn work_packet_resource_admission_from_report(
    surface: &'static str,
    command_class: &'static str,
    input: ResourceAdmissionInput,
    report: ResourceAdmissionReport,
    source_count: usize,
) -> SwarmWorkPacketResourceAdmission {
    let mut next_command_actions =
        work_packet_resource_admission_command_actions(surface, command_class, input, &report);
    sort_work_packet_command_actions(&mut next_command_actions);
    SwarmWorkPacketResourceAdmission {
        schema: report.schema,
        policy_domain: report.policy_domain,
        policy_id: report.policy_id,
        side_effect_free: report.side_effect_free,
        advisory_only: report.advisory_only,
        can_authorize_claim: false,
        surface,
        command_class,
        decision: report.decision.as_str(),
        requested_profile: report
            .requested_profile
            .map(ResourceOperatingProfile::as_str),
        effective_profile: report.effective_profile.as_str(),
        recommended_profile: report.recommended_profile.as_str(),
        estimated_cost_class: input.estimated_cost_class.as_str(),
        source_posture: SwarmWorkPacketResourceAdmissionSourcePosture {
            host_calibration: resource_host_calibration_label(input.host_calibration),
            resource_budget: resource_budget_label(input.resource_budget),
            rch: resource_rch_label(input.rch),
            local_cargo: resource_local_cargo_label(input.local_cargo),
            lane_pressure: resource_lane_pressure_label(input.lane_pressure),
            workload_pressure: resource_workload_pressure_label(input.workload_pressure),
            daemon: resource_daemon_label(input.daemon),
            replay: resource_replay_label(input.replay),
            redaction_posture_verified: input.redaction_posture_verified,
            source_count,
        },
        evidence_freshness: resource_admission_evidence_freshness(&input),
        reason_codes: report.reason_codes,
        abstention_reasons: report.abstention_reasons,
        next_commands: report.next_commands,
        next_command_actions,
    }
}

fn work_packet_resource_admission_command_actions(
    surface: &'static str,
    command_class: &'static str,
    input: ResourceAdmissionInput,
    report: &ResourceAdmissionReport,
) -> Vec<SwarmWorkPacketCommandAction> {
    let mut actions = vec![resource_admission_diag_command_action(
        surface,
        command_class,
        input,
    )];
    match report.decision.as_str() {
        "wait_for_rch" => actions.push(work_packet_command_action(
            "resource_admission_rch_status",
            "rch status --json",
            &["rch", "status", "--json"],
            false,
            "rch",
            "before_claim_or_verification",
            "Refresh RCH lane pressure before retrying remote-required work.",
        )),
        "refuse_local_cargo" => actions.push(work_packet_command_action(
            "resource_admission_local_cargo_tripwire",
            "scripts/check-local-cargo-tripwire.sh --probe-processes --json",
            &[
                "scripts/check-local-cargo-tripwire.sh",
                "--probe-processes",
                "--json",
            ],
            false,
            "static_local",
            "before_verification",
            "Refresh local Cargo tripwire evidence before deciding on verification work.",
        )),
        _ => {}
    }
    actions
}

fn resource_admission_diag_command_action(
    surface: &'static str,
    command_class: &'static str,
    input: ResourceAdmissionInput,
) -> SwarmWorkPacketCommandAction {
    let mut argv = vec![
        "ee".to_owned(),
        "diag".to_owned(),
        "resource-admission".to_owned(),
        "--surface".to_owned(),
        resource_cli_label(surface),
        "--command-class".to_owned(),
        resource_cli_label(command_class),
        "--effective-profile".to_owned(),
        resource_cli_label(input.effective_profile.as_str()),
        "--estimated-cost-class".to_owned(),
        resource_cli_label(input.estimated_cost_class.as_str()),
        "--host-calibration".to_owned(),
        resource_cli_label(resource_host_calibration_label(input.host_calibration)),
        "--resource-budget".to_owned(),
        resource_cli_label(resource_budget_label(input.resource_budget)),
        "--rch".to_owned(),
        resource_cli_label(resource_rch_label(input.rch)),
        "--local-cargo".to_owned(),
        resource_cli_label(resource_local_cargo_label(input.local_cargo)),
        "--lane-pressure".to_owned(),
        resource_cli_label(resource_lane_pressure_label(input.lane_pressure)),
        "--workload-pressure".to_owned(),
        resource_cli_label(resource_workload_pressure_label(input.workload_pressure)),
        "--daemon".to_owned(),
        resource_cli_label(resource_daemon_label(input.daemon)),
        "--replay".to_owned(),
        resource_cli_label(resource_replay_label(input.replay)),
        "--json".to_owned(),
    ];
    if let Some(requested_profile) = input.requested_profile {
        argv.insert(5, resource_cli_label(requested_profile.as_str()));
        argv.insert(5, "--requested-profile".to_owned());
    }
    SwarmWorkPacketCommandAction {
        command_id: "resource_admission_diag",
        display_command: argv.join(" "),
        argv,
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "ee",
        when: "inspect_resource_admission_advice",
        rationale: "Reproduce the side-effect-free resource admission advice with bounded posture inputs.",
    }
}

fn resource_cli_label(value: &str) -> String {
    value.replace('_', "-")
}

fn resource_admission_evidence_freshness(input: &ResourceAdmissionInput) -> &'static str {
    if !input.redaction_posture_verified {
        "unsafe"
    } else if matches!(
        input.rch,
        ResourceRchPosture::Blocked
            | ResourceRchPosture::ActiveProjectExclusion
            | ResourceRchPosture::ProgressStale
    ) {
        "degraded"
    } else if matches!(
        input.host_calibration,
        ResourceHostCalibrationPosture::Partial | ResourceHostCalibrationPosture::SyntheticOnly
    ) || matches!(
        input.resource_budget,
        ResourceBudgetPosture::RecommendDecrease | ResourceBudgetPosture::OverrideClamped
    ) {
        "partial"
    } else {
        "fresh"
    }
}

fn resource_host_calibration_label(posture: ResourceHostCalibrationPosture) -> &'static str {
    match posture {
        ResourceHostCalibrationPosture::Fresh => "fresh",
        ResourceHostCalibrationPosture::Stale => "stale",
        ResourceHostCalibrationPosture::Partial => "partial",
        ResourceHostCalibrationPosture::SyntheticOnly => "synthetic_only",
        ResourceHostCalibrationPosture::Contradictory => "contradictory",
        ResourceHostCalibrationPosture::Missing => "missing",
        ResourceHostCalibrationPosture::Unavailable => "unavailable",
        ResourceHostCalibrationPosture::NotApplicable => "not_applicable",
    }
}

fn resource_budget_label(posture: ResourceBudgetPosture) -> &'static str {
    match posture {
        ResourceBudgetPosture::WithinBudget => "within_budget",
        ResourceBudgetPosture::RecommendDecrease => "recommend_decrease",
        ResourceBudgetPosture::RecommendIncrease => "recommend_increase",
        ResourceBudgetPosture::OverrideClamped => "override_clamped",
        ResourceBudgetPosture::Missing => "missing",
        ResourceBudgetPosture::Contradictory => "contradictory",
    }
}

fn resource_rch_label(posture: ResourceRchPosture) -> &'static str {
    match posture {
        ResourceRchPosture::RemoteReady => "remote_ready",
        ResourceRchPosture::ActiveProjectExclusion => "active_project_exclusion",
        ResourceRchPosture::ProgressStale => "progress_stale",
        ResourceRchPosture::Blocked => "blocked",
        ResourceRchPosture::NotRequired => "not_required",
        ResourceRchPosture::Unknown => "unknown",
    }
}

fn resource_local_cargo_label(posture: ResourceLocalCargoPosture) -> &'static str {
    match posture {
        ResourceLocalCargoPosture::Clean => "clean",
        ResourceLocalCargoPosture::Refused => "refused",
        ResourceLocalCargoPosture::Unsafe => "unsafe",
        ResourceLocalCargoPosture::Unknown => "unknown",
        ResourceLocalCargoPosture::NotRequired => "not_required",
    }
}

fn resource_lane_pressure_label(posture: ResourceLanePressurePosture) -> &'static str {
    match posture {
        ResourceLanePressurePosture::Clear => "clear",
        ResourceLanePressurePosture::ForegroundPressure => "foreground_pressure",
        ResourceLanePressurePosture::BackgroundPressure => "background_pressure",
        ResourceLanePressurePosture::VerificationPressure => "verification_pressure",
        ResourceLanePressurePosture::MaintenancePressure => "maintenance_pressure",
        ResourceLanePressurePosture::MixedPressure => "mixed_pressure",
        ResourceLanePressurePosture::Unknown => "unknown",
    }
}

fn resource_workload_pressure_label(posture: ResourceWorkloadPressurePosture) -> &'static str {
    match posture {
        ResourceWorkloadPressurePosture::WithinBudget => "within_budget",
        ResourceWorkloadPressurePosture::CachePressure => "cache_pressure",
        ResourceWorkloadPressurePosture::WriteSpoolPressure => "write_spool_pressure",
        ResourceWorkloadPressurePosture::ReadPoolPressure => "read_pool_pressure",
        ResourceWorkloadPressurePosture::PackSloPressure => "pack_slo_pressure",
        ResourceWorkloadPressurePosture::IndexPressure => "index_pressure",
        ResourceWorkloadPressurePosture::GraphPressure => "graph_pressure",
        ResourceWorkloadPressurePosture::MixedPressure => "mixed_pressure",
        ResourceWorkloadPressurePosture::Unknown => "unknown",
    }
}

fn resource_daemon_label(posture: ResourceDaemonPosture) -> &'static str {
    match posture {
        ResourceDaemonPosture::Available => "available",
        ResourceDaemonPosture::Unavailable => "unavailable",
        ResourceDaemonPosture::Degraded => "degraded",
        ResourceDaemonPosture::NotRequired => "not_required",
        ResourceDaemonPosture::Unknown => "unknown",
    }
}

fn resource_replay_label(posture: ResourceReplayPosture) -> &'static str {
    match posture {
        ResourceReplayPosture::Healthy => "healthy",
        ResourceReplayPosture::Regression => "regression",
        ResourceReplayPosture::Stale => "stale",
        ResourceReplayPosture::Missing => "missing",
        ResourceReplayPosture::NotRequired => "not_required",
        ResourceReplayPosture::Unknown => "unknown",
    }
}

fn work_packet_claim_gate_install_freshness_from_degraded(
    packet: &SwarmWorkPacket,
) -> Option<SwarmWorkPacketClaimGateInstallFreshness> {
    let stale_binary_suspected = packet
        .degraded
        .iter()
        .any(|degradation| degradation.code == "stale_binary_suspected");
    let stale_claim_gate_binary = packet
        .degraded
        .iter()
        .any(|degradation| degradation.code == "stale_claim_gate_binary");
    let unsupported_claim_gate_binary = packet.degraded.iter().any(|degradation| {
        matches!(
            degradation.code.as_str(),
            "unsupported_claim_gate_binary" | "missing_required_surface"
        )
    });

    if stale_binary_suspected || stale_claim_gate_binary {
        return Some(SwarmWorkPacketClaimGateInstallFreshness {
            verdict: "stale",
            authoritative: Some(false),
            repair: Some(CLAIM_GATE_INSTALL_FRESHNESS_REPAIR),
            blocks_claim: true,
        });
    }
    if unsupported_claim_gate_binary {
        return Some(SwarmWorkPacketClaimGateInstallFreshness {
            verdict: "missing_required_surface",
            authoritative: Some(false),
            repair: Some(CLAIM_GATE_INSTALL_FRESHNESS_REPAIR),
            blocks_claim: true,
        });
    }
    None
}

fn work_packet_claim_gate_install_freshness_from_report(
    report: &InstallCheckReport,
) -> SwarmWorkPacketClaimGateInstallFreshness {
    if report.freshness.authoritative {
        return SwarmWorkPacketClaimGateInstallFreshness::fresh();
    }
    SwarmWorkPacketClaimGateInstallFreshness {
        verdict: report.freshness.verdict.as_str(),
        authoritative: Some(false),
        repair: Some(CLAIM_GATE_INSTALL_FRESHNESS_REPAIR),
        blocks_claim: true,
    }
}

fn work_packet_claim_gate_install_freshness_degradation(
    install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
) -> Option<SwarmWorkPacketDegradation> {
    if !install_freshness.blocks_claim {
        return None;
    }
    let code = match install_freshness.verdict {
        "missing_required_surface" => "missing_required_surface",
        _ => "stale_binary_suspected",
    };
    Some(SwarmWorkPacketDegradation {
        code: code.to_owned(),
        source: "install-freshness".to_owned(),
        severity: "warning",
        message: format!(
            "Installed ee claim-gate freshness verdict is `{}`; installed binary is not authoritative for claims.",
            install_freshness.verdict
        ),
        repair: install_freshness.repair.map(str::to_owned),
    })
}

fn work_packet_claim_gate_recovery_actions(
    install_freshness: SwarmWorkPacketClaimGateInstallFreshness,
    rch: &SwarmWorkPacketRchProofPosture,
    requested_candidate_id: Option<&str>,
    requested_lookup_outcome: Option<&str>,
    requested_direct_lookup_state: Option<&str>,
    actionable_queue_state: &str,
) -> Vec<SwarmWorkPacketClaimGateRecoveryAction> {
    let mut actions = Vec::new();
    if work_packet_rch_topology_recurrence_active(rch) {
        actions.push(SwarmWorkPacketClaimGateRecoveryAction {
            priority: 0,
            kind: "run_rch_topology_audit",
            command_action: Some(rch_topology_audit_command_action()),
            mutates_state: false,
            required_substrate: "ee",
            rationale: "Run the bounded read-only topology audit before retrying RCH Cargo proof.",
        });
        actions.push(SwarmWorkPacketClaimGateRecoveryAction {
            priority: 1,
            kind: "run_rch_worker_root_canary",
            command_action: Some(rch_worker_root_canary_command_action()),
            mutates_state: false,
            required_substrate: "rch",
            rationale: "Check worker root topology with the read-only canary before launching another verifier.",
        });
    }
    if let Some(candidate_id) = requested_candidate_id {
        let contradicted = requested_lookup_outcome == Some("candidate_contradicted");
        if requested_direct_lookup_state.is_none_or(|state| {
            matches!(
                state,
                REQUESTED_CANDIDATE_LOOKUP_TIMED_OUT | REQUESTED_CANDIDATE_LOOKUP_UNAVAILABLE
            )
        }) || contradicted
        {
            actions.push(SwarmWorkPacketClaimGateRecoveryAction {
                priority: 5,
                kind: "retry_claim_gate",
                command_action: Some(requested_candidate_lookup_command_action(candidate_id)),
                mutates_state: false,
                required_substrate: "beads",
                rationale: "Retry the bounded direct Beads lookup before recollecting the claim gate; a failed lookup never confirms absence.",
            });
        }
        if matches!(
            actionable_queue_state,
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE
                | ACTIONABLE_QUEUE_STATE_TIMED_OUT
                | ACTIONABLE_QUEUE_STATE_STALE_FALLBACK
        ) || contradicted
        {
            actions.push(SwarmWorkPacketClaimGateRecoveryAction {
                priority: 6,
                kind: "retry_claim_gate",
                command_action: Some(actionable_queue_retry_command_action()),
                mutates_state: false,
                required_substrate: "beads",
                rationale: "Retry the authoritative actionable queue; timeout, unavailability, and stale fallback never confirm candidate absence.",
            });
        }
    }
    if install_freshness.blocks_claim {
        actions.extend([
            SwarmWorkPacketClaimGateRecoveryAction {
                priority: 10,
                kind: "verify_source_version",
                command_action: Some(work_packet_command_action(
                    "install_check_offline",
                    "ee install check --json --offline",
                    &["ee", "install", "check", "--json", "--offline"],
                    false,
                    "ee",
                    "before_claim_gate_retry",
                    "Verify installed binary freshness against the source checkout before trusting claim-gate authority.",
                )),
                mutates_state: false,
                required_substrate: "ee",
                rationale: "Confirm whether the installed ee binary is fresh enough for the current claim-gate contract.",
            },
            SwarmWorkPacketClaimGateRecoveryAction {
                priority: 11,
                kind: "plan_current_artifact_adoption",
                command_action: Some(work_packet_command_action(
                    "install_plan_offline",
                    "ee install plan --json --offline --manifest <release-manifest.json> --artifact-root <release-artifact-dir>",
                    &[
                        "ee",
                        "install",
                        "plan",
                        "--json",
                        "--offline",
                        "--manifest",
                        "<release-manifest.json>",
                        "--artifact-root",
                        "<release-artifact-dir>",
                    ],
                    false,
                    "ee",
                    "after_stale_install_check",
                    "Plan adoption from a verified current artifact without running local Cargo.",
                )),
                mutates_state: false,
                required_substrate: "ee",
                rationale: "Find a verified current artifact path before any operator-approved install action.",
            },
            SwarmWorkPacketClaimGateRecoveryAction {
                priority: 12,
                kind: "request_operator_exception",
                command_action: None,
                mutates_state: true,
                required_substrate: "human",
                rationale: "Adopting or overwriting an installed binary is an operator action and needs explicit approval.",
            },
        ]);
    }
    actions.sort();
    actions.dedup();
    actions
}

fn requested_candidate_lookup_command_action(candidate_id: &str) -> SwarmWorkPacketCommandAction {
    let argv = vec![
        "br".to_owned(),
        "show".to_owned(),
        candidate_id.to_owned(),
        "--json".to_owned(),
        "--no-auto-import".to_owned(),
        "--no-auto-flush".to_owned(),
        "--allow-stale".to_owned(),
    ];
    SwarmWorkPacketCommandAction {
        command_id: "beads_show_requested_candidate",
        display_command: argv.join(" "),
        argv,
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "beads",
        when: "before_claim_gate_retry",
        rationale: "Refresh direct authoritative candidate evidence without importing, flushing, or mutating tracker state.",
    }
}

fn actionable_queue_retry_command_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: ACTIONABLE_QUEUE_COMMAND_ID,
        display_command: ACTIONABLE_QUEUE_COMMAND_TEMPLATE.to_owned(),
        argv: [
            "bash",
            ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH,
            "actionable",
            "--json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state: false,
        required_substrate: "beads",
        when: "before_claim_gate_retry",
        rationale: "Refresh the authoritative safe claimable-leaf queue through its bounded retry wrapper.",
    }
}

fn work_packet_rch_topology_recurrence_active(rch: &SwarmWorkPacketRchProofPosture) -> bool {
    rch.posture == "topology_blocked"
        || rch
            .blocker_codes
            .iter()
            .any(|code| code == "rch_worker_topology_blocked")
        || rch.known_blockers.iter().any(|blocker| {
            blocker.code == "RCH-E327"
                || blocker
                    .degraded_codes
                    .iter()
                    .any(|code| code == "rch_verify_topology_blocked")
        })
}

fn work_packet_rch_topology_recurrence_command_actions() -> Vec<SwarmWorkPacketCommandAction> {
    vec![
        rch_topology_audit_command_action(),
        rch_worker_root_canary_command_action(),
    ]
}

fn rch_topology_audit_command_action() -> SwarmWorkPacketCommandAction {
    work_packet_command_action(
        "rch_topology_audit",
        "ee verify rch topology-audit --from-json <proof.json> --manifest Cargo.toml --json",
        &[
            "ee",
            "verify",
            "rch",
            "topology-audit",
            "--from-json",
            "<proof.json>",
            "--manifest",
            "Cargo.toml",
            "--json",
        ],
        false,
        "ee",
        "before_rch_verification_retry",
        "Run the bounded read-only topology closure audit before retrying RCH Cargo proof.",
    )
}

fn rch_worker_root_canary_command_action() -> SwarmWorkPacketCommandAction {
    work_packet_command_action(
        "rch_worker_root_canary",
        "scripts/rch_lane_doctor.sh --worker-canary",
        &["scripts/rch_lane_doctor.sh", "--worker-canary"],
        false,
        "rch",
        "before_rch_verification_retry",
        "Probe worker root topology without running Cargo or mutating workers.",
    )
}

#[cfg(test)]
fn work_packet_claim_gate_attestation_summary(
    packet: &SwarmWorkPacket,
) -> EnvironmentAttestationSummary {
    work_packet_claim_gate_attestation_summary_for_candidate(
        packet,
        work_packet_claim_gate_candidate(packet, None),
    )
}

fn work_packet_claim_gate_attestation_summary_for_candidate(
    packet: &SwarmWorkPacket,
    candidate: Option<&SwarmWorkPacketCandidate>,
) -> EnvironmentAttestationSummary {
    let remote_verification_admitted = work_packet_claim_gate_remote_verification_admitted(packet);
    let local_cargo_fallback_observed = packet
        .degraded
        .iter()
        .any(|degradation| degradation.code == "local_cargo_bypass_detected");
    let remote_environment_blocked = packet.rch_proof_posture.safe_to_launch_cargo_verification
        == Some(false)
        || packet.rch_proof_posture.blocker_codes.iter().any(|code| {
            code == "rch_worker_topology_blocked"
                || code == "rch_source_materialization_blocked"
                || code == "rch_remote_required_fallback_prevented"
                || code == "build_admission_blocked"
        });
    let stale_binary_suspected = packet
        .degraded
        .iter()
        .any(|degradation| degradation.code == "stale_binary_suspected");
    let candidate_edit_scope_unknown =
        candidate.is_some_and(|candidate| candidate.edit_scope.state == "unknown");
    let source_authority_ambiguous = candidate_edit_scope_unknown
        || (packet.rch_proof_posture.remote_only_required
            && remote_verification_admitted != Some(true));

    environment_attestation_summary_from_inputs(EnvironmentAttestationSummaryInputs {
        local_cargo_fallback_observed,
        remote_environment_blocked,
        stale_source_observed: false,
        tracker_stale: !packet.tracker_integrity.br_reads_authoritative,
        reservation_conflict: candidate.is_some_and(|candidate| {
            work_packet_candidate_has_active_reservation_conflict(packet, candidate)
        }),
        stale_binary_suspected,
        coordination_blocked: agent_mail_blocks_claim(&packet.coordination.agent_mail)
            || work_packet_has_coordination_degradation(packet),
        source_authority_ambiguous,
        remote_verification_admitted,
        evidence_available: true,
    })
}

fn work_packet_claim_gate_remote_verification_admitted(packet: &SwarmWorkPacket) -> Option<bool> {
    match packet.rch_proof_posture.safe_to_launch_cargo_verification {
        Some(true) if work_packet_has_coordination_degradation(packet) => Some(false),
        verdict => verdict,
    }
}

fn environment_attestation_verdict_label(verdict: EnvironmentAttestationVerdict) -> &'static str {
    match verdict {
        EnvironmentAttestationVerdict::SafeToClaim => "safe_to_claim",
        EnvironmentAttestationVerdict::CoordinateBeforeClaim => "coordinate_before_claim",
        EnvironmentAttestationVerdict::UnsafeDueToConflict => "unsafe_due_to_conflict",
        EnvironmentAttestationVerdict::RemoteVerificationAdmitted => "remote_verification_admitted",
        EnvironmentAttestationVerdict::ProofEnvironmentBlocked => "proof_environment_blocked",
        EnvironmentAttestationVerdict::SourceAuthorityAmbiguous => "source_authority_ambiguous",
        EnvironmentAttestationVerdict::StaleBinarySuspected => "stale_binary_suspected",
        EnvironmentAttestationVerdict::TrackerStale => "tracker_stale",
        EnvironmentAttestationVerdict::LocalCargoBypassDetected => "local_cargo_bypass_detected",
        EnvironmentAttestationVerdict::UnknownInsufficientEvidence => {
            "unknown_insufficient_evidence"
        }
    }
}

fn environment_attestation_source_test_verdict_label(
    verdict: EnvironmentAttestationSourceTestVerdict,
) -> &'static str {
    match verdict {
        EnvironmentAttestationSourceTestVerdict::NotEvaluated => "not_evaluated",
        EnvironmentAttestationSourceTestVerdict::SourceNotTested => "source_not_tested",
        EnvironmentAttestationSourceTestVerdict::SourcePassed => "source_passed",
        EnvironmentAttestationSourceTestVerdict::SourceFailed => "source_failed",
        EnvironmentAttestationSourceTestVerdict::EnvironmentBlockedBeforeSource => {
            "environment_blocked_before_source"
        }
        EnvironmentAttestationSourceTestVerdict::StaleSource => "stale_source",
        EnvironmentAttestationSourceTestVerdict::Unknown => "unknown",
    }
}

fn work_packet_candidate_has_active_reservation_conflict(
    packet: &SwarmWorkPacket,
    candidate: &SwarmWorkPacketCandidate,
) -> bool {
    if candidate.edit_scope.state != "known" {
        return false;
    }
    packet
        .coordination
        .file_collisions
        .iter()
        .filter(|collision| {
            candidate
                .edit_scope
                .paths
                .iter()
                .any(|path| path_patterns_overlap(path, &collision.path_pattern))
        })
        .any(|collision| {
            collision.owners.iter().any(|owner| {
                packet.coordination.agent_mail.agent_name.as_deref() != Some(owner.as_str())
            })
        })
}

fn work_packet_has_coordination_degradation(packet: &SwarmWorkPacket) -> bool {
    packet
        .degraded
        .iter()
        .any(|degradation| is_coordination_degradation_code(&degradation.code))
}

fn work_packet_coordination_degradation_codes(packet: &SwarmWorkPacket) -> Vec<String> {
    packet
        .degraded
        .iter()
        .filter(|degradation| is_coordination_degradation_code(&degradation.code))
        .map(|degradation| degradation.code.clone())
        .collect()
}

fn snapshot_coordination_degradation_codes(snapshot: &SwarmNextActionSnapshot) -> Vec<String> {
    snapshot
        .degraded
        .iter()
        .filter(|degradation| is_coordination_degradation_code(&degradation.code))
        .map(|degradation| degradation.code.clone())
        .collect()
}

fn is_coordination_degradation_code(code: &str) -> bool {
    matches!(
        code,
        "agent_mail_unavailable"
            | "agent_mail_semantic_readiness_failed"
            | "agent_mail_probe_mismatch"
            | "bv_command_timeout"
            | "bv_no_output"
            | "bv_unavailable"
            | "bv_recommendation_stale"
            | "memory_drift_lock_contention"
            | "memory_drift_report_unavailable"
            | "memory_drift_source_unverifiable"
    )
}

fn work_packet_candidates(
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
    current_agent_name: Option<&str>,
) -> Vec<SwarmWorkPacketCandidate> {
    let cards_by_candidate = snapshot
        .recommendation_cards()
        .into_iter()
        .filter_map(|card| card.candidate_id.clone().map(|id| (id, card)))
        .collect::<BTreeMap<_, _>>();
    let stale_by_bead = snapshot
        .stale_work_proposals
        .iter()
        .map(|proposal| (proposal.bead_id.as_str(), proposal))
        .collect::<BTreeMap<_, _>>();

    snapshot
        .candidates
        .iter()
        .map(|candidate| {
            let card = cards_by_candidate.get(&candidate.id);
            let stale = stale_by_bead.get(candidate.id.as_str());
            work_packet_candidate_from_next_action(
                candidate,
                card.map(|card| card.decision),
                stale.map(|proposal| proposal.decision),
                card.map_or_else(Vec::new, |card| card.do_not_take_because.clone()),
                stale.map_or_else(Vec::new, |proposal| proposal.evidence.clone()),
                brief,
                snapshot,
                current_agent_name,
                None,
            )
        })
        .collect()
}

fn work_packet_candidate_from_next_action(
    candidate: &SwarmNextActionCandidate,
    card_decision: Option<&'static str>,
    stale_decision: Option<&'static str>,
    mut unsafe_reasons: Vec<String>,
    stale_reasons: Vec<String>,
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
    current_agent_name: Option<&str>,
    reviewed: Option<&ReviewedEditScope>,
) -> SwarmWorkPacketCandidate {
    let ownership =
        work_packet_candidate_ownership(candidate.assignee.as_deref(), current_agent_name);
    let mut edit_scope = work_packet_candidate_edit_scope(candidate, brief);
    if let Some(review) = reviewed.filter(|review| review.candidate_id == candidate.id) {
        edit_scope.state = "known";
        edit_scope.paths.extend(review.paths.iter().cloned());
        edit_scope.paths.sort();
        edit_scope.paths.dedup();
        edit_scope
            .source_refs
            .retain(|source| source != "candidate_edit_scope.no_matching_bounded_surface");
        edit_scope.source_refs.push(format!(
            "reviewed_scope.tracker_sha256={}",
            review.tracker_sha256
        ));
        edit_scope.source_refs.sort();
    }
    let decision = work_packet_candidate_decision(
        candidate,
        card_decision,
        stale_decision,
        ownership,
        &edit_scope,
        brief,
        snapshot,
        current_agent_name,
    );
    if decision == "unsafe_due_to_conflict" {
        unsafe_reasons.extend(work_packet_candidate_conflict_evidence(
            candidate,
            &edit_scope,
            ownership,
            brief,
            snapshot,
            current_agent_name,
        ));
    }
    if edit_scope.state == "unknown" {
        unsafe_reasons.push("candidate_edit_scope_unknown".to_owned());
        unsafe_reasons.push("inspect_candidate_before_edit_scope_resolution".to_owned());
    }
    match ownership {
        "self" => {
            unsafe_reasons.push("candidate_owned_by_self".to_owned());
        }
        "peer" => unsafe_reasons.push("candidate_owned_by_peer".to_owned()),
        "unknown" if candidate.assignee.is_some() => {
            unsafe_reasons.push("candidate_ownership_unknown".to_owned());
        }
        _ => {}
    }
    if decision == "release_operator_required" {
        unsafe_reasons.extend(candidate_release_operator_reasons(candidate));
    }
    unsafe_reasons.sort();
    unsafe_reasons.dedup();
    let collision_risk = work_packet_collision_risk(candidate, ownership, &edit_scope);
    SwarmWorkPacketCandidate {
        id: candidate.id.clone(),
        title: candidate.title.clone(),
        source: work_packet_candidate_source(candidate.source),
        status: candidate.status.clone(),
        priority: candidate.priority,
        assignee: candidate.assignee.clone(),
        ownership,
        edit_scope,
        decision,
        collision_risk,
        unsafe_reasons,
        stale_reasons,
        source_refs: work_packet_candidate_source_refs(candidate),
    }
}

/// A foreign lease may name a directory, including the root. Keep this
/// conservative check separate from the ranking of inferred edit scopes.
fn reviewed_path_reserved(path: &str, pattern: &str) -> bool {
    let mut parts = Vec::new();
    for part in pattern.trim().split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return true,
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return true;
    }
    let mut pattern = parts.join("/");
    let folded;
    let path = if cfg!(any(target_os = "macos", target_os = "windows")) {
        pattern.make_ascii_lowercase();
        folded = path.to_ascii_lowercase();
        folded.as_str()
    } else {
        path
    };
    if path_patterns_overlap(path, &pattern) || Path::new(path).starts_with(&pattern) {
        return true;
    }
    // The byte matcher understands * and ? only. A class or alternation
    // cannot prove a path outside the lease unless its literal prefix differs.
    if pattern.contains(['[', '{']) {
        let prefix = pattern
            .split(['*', '?', '[', '{'])
            .next()
            .unwrap_or_default();
        return path.starts_with(prefix);
    }
    // **/ consumes zero or more directories. A literal slash after a star
    // in the byte matcher would miss files directly under the reserved root.
    if !pattern.contains("**/") {
        return false;
    }
    let components: Vec<_> = path.split('/').collect();
    let mut matched = vec![false; components.len() + 1];
    matched[0] = true;
    for part in pattern.split('/') {
        if part == "**" {
            if let Some(first) = matched.iter().position(|&value| value) {
                matched[first..].fill(true);
            }
        } else {
            for index in (0..components.len()).rev() {
                matched[index + 1] =
                    matched[index] && path_matches_pattern(components[index], part);
            }
            matched[0] = false;
        }
    }
    matched[components.len()]
}

/// The explicit review only supplies paths. It cannot replace an authoritative
/// lookup, the complete actionable queue, a live source or a clear checkout.
fn check_reviewed_scope_authority(
    requested: &str,
    candidate: &mut SwarmWorkPacketCandidate,
    brief: &SwarmBriefReport,
    packet: &SwarmWorkPacket,
) {
    let mail = &packet.coordination.agent_mail;
    let git_ready = brief.sources.iter().any(|source| {
        source.source == SwarmBriefSourceKind::Git && source.status == SwarmBriefSourceStatus::Ready
    });
    if candidate.id != requested
        || !git_ready
        || !packet.tracker_integrity.br_reads_authoritative
        || packet.claim_gate_actionable_queue.queue_state != ACTIONABLE_QUEUE_STATE_READY
        || !packet
            .claim_gate_actionable_queue
            .candidate_ids
            .contains(&candidate.id)
        || mail.agent_name.is_none()
        || mail.status != "fresh"
        || mail.reservation_authoritative != Some(true)
        || mail.inbox_authoritative != Some(true)
        || packet.rch_proof_posture.safe_to_launch_cargo_verification != Some(true)
    {
        candidate
            .unsafe_reasons
            .push("reviewed_scope_source_unavailable".to_owned());
        if candidate.decision == "safe_to_claim" {
            candidate.decision = "external_state_required";
        }
    }
    // Also inspect individual reservations. A single foreign holder need
    // not appear in the summary of competing reservations.
    for path in &candidate.edit_scope.paths {
        let dirty = brief.dirty_files.iter().any(|entry| {
            path_patterns_overlap(path, &entry.path)
                || (entry.path.ends_with('/') && path.starts_with(&entry.path))
        });
        let reserved = brief.file_reservations.iter().any(|entry| {
            mail.agent_name.as_deref() != Some(entry.holder.as_str())
                && reviewed_path_reserved(path, &entry.path_pattern)
        });
        if dirty || reserved {
            candidate.collision_risk = "high";
            candidate
                .unsafe_reasons
                .push(format!("reviewed_scope_conflict:{path}"));
            if candidate.decision == "safe_to_claim" {
                candidate.decision = "unsafe_due_to_conflict";
            }
        }
    }
    candidate.unsafe_reasons.sort();
    candidate.unsafe_reasons.dedup();
}

fn work_packet_requested_candidate_evidence_from_lookup(
    candidate_id: &str,
    lookup: RequestedCandidateLookup,
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
    packet: &SwarmWorkPacket,
    reviewed: Option<&ReviewedEditScope>,
) -> SwarmWorkPacketRequestedCandidateEvidence {
    match lookup {
        RequestedCandidateLookup::Present { bead, blocked_by } => {
            let structurally_actionable = brief_bead_is_actionable(&bead) && blocked_by.is_empty();
            let source_candidate = SwarmNextActionCandidate {
                id: bead.id,
                title: bead.title,
                source: "beads_ready",
                score_milli: None,
                status: bead.status,
                priority: bead.priority,
                issue_type: bead.issue_type,
                assignee: bead.assignee,
                blocked_by,
                blocked_by_compile_health: snapshot.compile_health.safe_to_launch_rch
                    == Some(false),
                action_hint: "reserve_files_and_start_smallest_useful_slice".to_owned(),
            };
            let mut candidate = work_packet_candidate_from_next_action(
                &source_candidate,
                None,
                None,
                Vec::new(),
                Vec::new(),
                brief,
                snapshot,
                packet.coordination.agent_mail.agent_name.as_deref(),
                reviewed,
            );
            if reviewed.is_some() {
                check_reviewed_scope_authority(candidate_id, &mut candidate, brief, packet);
            }
            apply_candidate_coordination_collision_downgrade(
                &mut candidate,
                snapshot,
                &packet.coordination,
            );
            apply_agent_mail_authority_candidate_downgrade(
                std::slice::from_mut(&mut candidate),
                &packet.coordination.agent_mail,
            );
            apply_tracker_integrity_candidate_downgrade(
                std::slice::from_mut(&mut candidate),
                &packet.tracker_integrity,
            );
            SwarmWorkPacketRequestedCandidateEvidence {
                candidate_id: Some(candidate_id.to_owned()),
                lookup_state: REQUESTED_CANDIDATE_LOOKUP_PRESENT,
                exit_class: "ok",
                structurally_actionable: Some(structurally_actionable),
                candidate: Some(candidate),
            }
        }
        RequestedCandidateLookup::AbsentConfirmed => SwarmWorkPacketRequestedCandidateEvidence {
            candidate_id: Some(candidate_id.to_owned()),
            lookup_state: REQUESTED_CANDIDATE_LOOKUP_ABSENT_CONFIRMED,
            exit_class: "not_found",
            structurally_actionable: None,
            candidate: None,
        },
        RequestedCandidateLookup::TimedOut => SwarmWorkPacketRequestedCandidateEvidence {
            candidate_id: Some(candidate_id.to_owned()),
            lookup_state: REQUESTED_CANDIDATE_LOOKUP_TIMED_OUT,
            exit_class: "timeout",
            structurally_actionable: None,
            candidate: None,
        },
        RequestedCandidateLookup::Unavailable { exit_class } => {
            SwarmWorkPacketRequestedCandidateEvidence {
                candidate_id: Some(candidate_id.to_owned()),
                lookup_state: REQUESTED_CANDIDATE_LOOKUP_UNAVAILABLE,
                exit_class,
                structurally_actionable: None,
                candidate: None,
            }
        }
    }
}

fn apply_tracker_integrity_candidate_downgrade(
    candidates: &mut [SwarmWorkPacketCandidate],
    tracker_integrity: &BeadsIntegrityReport,
) {
    if tracker_integrity.br_reads_authoritative {
        return;
    }

    let unsafe_reason = format!(
        "beads_tracker_not_authoritative:{}",
        tracker_integrity.tracker_authority_state.label()
    );
    for candidate in candidates {
        if candidate.decision == "safe_to_claim" {
            candidate.decision = "external_state_required";
        }
        candidate.unsafe_reasons.push(unsafe_reason.clone());
        candidate.unsafe_reasons.sort();
        candidate.unsafe_reasons.dedup();
    }
}

/// Warning-severity contradiction signal for the
/// `doctor_metadata_message_only` tracker authority state (bd-3w4pv.6):
/// the doctor `sync.metadata` message claims pending external changes
/// while every concrete dirty/import signal is clean. Bounded message
/// id and prose only — never raw `br` output — so the packet stays
/// support-bundle-safe. This degradation never blocks claims; tracker
/// reads remain authoritative in this state.
fn work_packet_tracker_metadata_contradiction_degradation() -> SwarmWorkPacketDegradation {
    SwarmWorkPacketDegradation {
        code: BEADS_TRACKER_METADATA_DRIFT_CODE.to_owned(),
        source: "beads".to_owned(),
        severity: "warning",
        message: "Beads tracker metadata reports external changes pending import, but concrete \
                  evidence is clean (dirty issues 0, DB/JSONL counts equal, no merge artifacts, \
                  no JSONL parse error); br reads remain authoritative."
            .to_owned(),
        repair: Some("br sync --import-only --json".to_owned()),
    }
}

fn apply_agent_mail_authority_candidate_downgrade(
    candidates: &mut [SwarmWorkPacketCandidate],
    agent_mail: &SwarmWorkPacketAgentMail,
) {
    if !agent_mail_blocks_claim(agent_mail) {
        return;
    }

    let unsafe_reason = agent_mail_claim_blocker_reason(agent_mail);
    for candidate in candidates {
        if candidate.decision == "safe_to_claim" {
            candidate.decision = "external_state_required";
        }
        candidate.unsafe_reasons.push(unsafe_reason.to_owned());
        if agent_mail_recovery_is_corrupt(agent_mail) {
            candidate
                .unsafe_reasons
                .push("agent_mail_recovery_corrupt".to_owned());
        }
        candidate.unsafe_reasons.sort();
        candidate.unsafe_reasons.dedup();
    }
}

fn apply_coordination_collision_candidate_downgrade(
    candidates: &mut [SwarmWorkPacketCandidate],
    snapshot: &SwarmNextActionSnapshot,
    coordination: &SwarmWorkPacketCoordination,
) {
    if snapshot.checkout.dirty_paths.is_empty() && coordination.file_collisions.is_empty() {
        return;
    }

    for candidate in candidates {
        apply_candidate_coordination_collision_downgrade(candidate, snapshot, coordination);
    }
}

fn apply_candidate_coordination_collision_downgrade(
    candidate: &mut SwarmWorkPacketCandidate,
    snapshot: &SwarmNextActionSnapshot,
    coordination: &SwarmWorkPacketCoordination,
) {
    let (reasons, collision_risk) =
        candidate_coordination_collision_reasons(candidate, snapshot, coordination);
    if reasons.is_empty() {
        return;
    }
    if candidate.decision == "safe_to_claim"
        || (candidate.ownership == "self" && candidate.decision == "already_owned")
    {
        candidate.decision = "unsafe_due_to_conflict";
    }
    if collision_risk == "high" || candidate.collision_risk == "none" {
        candidate.collision_risk = collision_risk;
    }
    candidate.unsafe_reasons.extend(reasons);
    candidate.unsafe_reasons.sort();
    candidate.unsafe_reasons.dedup();
}

fn candidate_coordination_collision_reasons(
    candidate: &SwarmWorkPacketCandidate,
    snapshot: &SwarmNextActionSnapshot,
    coordination: &SwarmWorkPacketCoordination,
) -> (Vec<String>, &'static str) {
    let likely_paths = &candidate.edit_scope.paths;
    if likely_paths.is_empty() {
        return (Vec::new(), "unknown");
    }

    let mut reasons = BTreeSet::new();
    let mut high_risk = false;
    for collision in &coordination.file_collisions {
        if !likely_paths
            .iter()
            .any(|path| path_patterns_overlap(path, &collision.path_pattern))
        {
            continue;
        }
        let peer_owners = collision
            .owners
            .iter()
            .filter(|owner| coordination.agent_mail.agent_name.as_deref() != Some(owner.as_str()))
            .collect::<Vec<_>>();
        let competing_bead_ids = collision
            .related_bead_ids
            .iter()
            .filter(|bead_id| bead_id.as_str() != candidate.id)
            .collect::<Vec<_>>();
        if peer_owners.is_empty() && competing_bead_ids.is_empty() {
            continue;
        }
        if collision.risk == "high" {
            high_risk = true;
        }
        reasons.insert(format!(
            "file_collision:{}:{}",
            collision.risk, collision.path_pattern
        ));
        for owner in peer_owners {
            reasons.insert(format!(
                "file_collision_owner:{owner}:{}",
                collision.path_pattern
            ));
        }
        for bead_id in competing_bead_ids {
            reasons.insert(format!("file_collision_related_bead:{bead_id}"));
        }
    }

    for dirty_path in &snapshot.checkout.dirty_paths {
        if likely_paths
            .iter()
            .any(|path| path_patterns_overlap(path, dirty_path))
            && candidate.ownership != "self"
            && !candidate_dirty_path_covered_by_self_reservation(
                candidate,
                dirty_path,
                coordination,
            )
        {
            reasons.insert(format!("dirty_path_overlap:{dirty_path}"));
        }
    }

    let collision_risk = if high_risk {
        "high"
    } else if reasons.is_empty() {
        "none"
    } else {
        "medium"
    };
    (reasons.into_iter().collect(), collision_risk)
}

fn candidate_dirty_path_covered_by_self_reservation(
    candidate: &SwarmWorkPacketCandidate,
    dirty_path: &str,
    coordination: &SwarmWorkPacketCoordination,
) -> bool {
    let Some(agent_name) = coordination.agent_mail.agent_name.as_deref() else {
        return false;
    };
    coordination.file_collisions.iter().any(|collision| {
        path_patterns_overlap(&collision.path_pattern, dirty_path)
            && collision.owners.iter().any(|owner| owner == agent_name)
            && collision.owners.iter().all(|owner| owner == agent_name)
            && collision
                .related_bead_ids
                .iter()
                .all(|bead_id| bead_id == &candidate.id)
    })
}

fn work_packet_candidate_ownership(
    assignee: Option<&str>,
    current_agent_name: Option<&str>,
) -> &'static str {
    match (
        assignee.filter(|value| !value.is_empty()),
        current_agent_name,
    ) {
        (None, _) => "unassigned",
        (Some(assignee), Some(current_agent_name)) if assignee == current_agent_name => "self",
        (Some(_), Some(_)) => "peer",
        (Some(_), None) => "unknown",
    }
}

/// Resolve one candidate's prospective edit scope from every bounded source
/// available to the work-packet builder. The brief's ready-pressure view is
/// authoritative for its own `likelySurfaces`; specialized mappings add the
/// concrete packet/claim-gate surfaces that the general brief heuristic does
/// not know about. Callers must preserve `unknown` rather than widening it to
/// every dirty or reserved path in the checkout.
fn work_packet_candidate_edit_scope(
    candidate: &SwarmNextActionCandidate,
    brief: &SwarmBriefReport,
) -> SwarmWorkPacketCandidateEditScope {
    let decision = if candidate.status == "unknown" {
        "new_bead_recommended"
    } else {
        "refine_existing_bead"
    };
    let mut paths = suggested_reservations_for_candidate(candidate, decision)
        .into_iter()
        .map(|reservation| reservation.path_pattern)
        .filter(|path| path != ".beads/issues.jsonl")
        .collect::<BTreeSet<_>>();
    let mut source_refs = BTreeSet::new();
    if !paths.is_empty() {
        source_refs.insert("work_packet.specialized_title_mapping".to_owned());
    }
    for pressure in brief
        .ready_reservation_pressure
        .iter()
        .filter(|pressure| pressure.bead_id == candidate.id)
    {
        for path in &pressure.likely_surfaces {
            if !path.is_empty() && path != ".beads/issues.jsonl" {
                paths.insert(path.clone());
            }
        }
        if !pressure.likely_surfaces.is_empty() {
            source_refs.insert("swarm_brief.ready_reservation_pressure.likely_surfaces".to_owned());
        }
    }
    let mut paths = paths.into_iter().collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        source_refs.insert("candidate_edit_scope.no_matching_bounded_surface".to_owned());
    }
    SwarmWorkPacketCandidateEditScope {
        state: if paths.is_empty() { "unknown" } else { "known" },
        paths,
        source_refs: source_refs.into_iter().collect(),
    }
}

fn path_patterns_overlap(left: &str, right: &str) -> bool {
    path_matches_pattern(left, right) || path_matches_pattern(right, left)
}

fn work_packet_candidate_source(source: &'static str) -> &'static str {
    match source {
        "bv_top_pick" => "bv_top_pick",
        "beads_ready" => "beads_ready",
        _ => "manual",
    }
}

fn work_packet_candidate_decision(
    candidate: &SwarmNextActionCandidate,
    card_decision: Option<&'static str>,
    stale_decision: Option<&'static str>,
    ownership: &'static str,
    edit_scope: &SwarmWorkPacketCandidateEditScope,
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
    current_agent_name: Option<&str>,
) -> &'static str {
    if card_decision == Some("duplicate_rejected") {
        return "skip";
    }
    if !candidate.blocked_by.is_empty() {
        return "blocked_by_dependency";
    }
    match candidate.status.as_str() {
        "blocked" => return "blocked_by_dependency",
        "closed" => return "skip",
        "deferred" => return "external_state_required",
        // Stale-work evidence must override bare in_progress ownership
        // (the work_packet_uses_stale_thresholds_before_owned_claims
        // contract): an in_progress row whose owner shows no reservation,
        // commit, or mail activity is reclaimable, not silently owned.
        // 10499e2c regressed this by hard-returning before the stale match.
        "in_progress" => match stale_decision {
            Some("reopenSuggested") => return "stale_but_reclaimable",
            Some("contactSuggested") => return "stale_review",
            _ if ownership == "unknown" => return "coordinate_first",
            _ => return "already_owned",
        },
        _ => {}
    }
    if !candidate_release_operator_reasons(candidate).is_empty() {
        return "release_operator_required";
    }
    if candidate.blocked_by_compile_health {
        return "blocked_by_verification";
    }
    match stale_decision {
        Some("reopenSuggested") => return "stale_but_reclaimable",
        Some("contactSuggested") => return "stale_review",
        Some("leaveAloneActive") => return "already_owned",
        _ => {}
    }
    if candidate.assignee.is_some() {
        return if ownership == "unknown" {
            "coordinate_first"
        } else {
            "already_owned"
        };
    }
    if card_decision == Some("blocked_by_owner") {
        return "already_owned";
    }
    if candidate_is_rollup(candidate) {
        return "blocked_rollup";
    }
    if edit_scope.state == "unknown" {
        return "coordinate_first";
    }
    if work_packet_candidate_conflict_present(
        candidate,
        edit_scope,
        ownership,
        brief,
        snapshot,
        current_agent_name,
    ) {
        return "unsafe_due_to_conflict";
    }
    match card_decision {
        Some("new_bead_recommended" | "refine_existing_bead") => "safe_to_claim",
        Some("reuse_recent_evidence") => "blocked_by_verification",
        Some("no_action_recommended") => "blocked",
        _ => "safe_to_claim",
    }
}

fn candidate_release_operator_reasons(candidate: &SwarmNextActionCandidate) -> Vec<String> {
    let title = candidate.title.to_ascii_lowercase();
    let mut reasons = BTreeSet::new();
    if title.contains("publish-dep:") || title.contains("upstream-publish:") {
        reasons.insert("release_operator_required:dependency_publish");
    }
    if title.contains("crates.io") || title.contains("cargo publish") {
        reasons.insert("release_operator_required:crates_io_publish");
    }
    if title.contains("homebrew") || title.contains("publish_flip") {
        reasons.insert("release_operator_required:distribution_publish");
    }
    if title.contains("tag recovery")
        || title.contains("signed release")
        || title.contains("release signing")
    {
        reasons.insert("release_operator_required:release_authority");
    }
    if title.contains("operator approval")
        || title.contains("credential-required")
        || title.contains("credentials")
    {
        reasons.insert("release_operator_required:operator_approval");
    }
    reasons.into_iter().map(str::to_owned).collect()
}

fn work_packet_candidate_conflict_present(
    candidate: &SwarmNextActionCandidate,
    edit_scope: &SwarmWorkPacketCandidateEditScope,
    ownership: &'static str,
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
    current_agent_name: Option<&str>,
) -> bool {
    !work_packet_candidate_conflict_evidence(
        candidate,
        edit_scope,
        ownership,
        brief,
        snapshot,
        current_agent_name,
    )
    .is_empty()
}

fn work_packet_candidate_conflict_evidence(
    candidate: &SwarmNextActionCandidate,
    edit_scope: &SwarmWorkPacketCandidateEditScope,
    ownership: &'static str,
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
    current_agent_name: Option<&str>,
) -> Vec<String> {
    let likely_paths = &edit_scope.paths;
    if likely_paths.is_empty() {
        return Vec::new();
    }

    let mut evidence = BTreeSet::new();
    let dirty_overlaps = snapshot
        .checkout
        .dirty_paths
        .iter()
        .filter(|dirty_path| {
            if ownership == "self" {
                return false;
            }
            likely_paths
                .iter()
                .any(|path| path_patterns_overlap(path, dirty_path))
                && !candidate_dirty_path_covered_by_self_reservation_in_brief(
                    &candidate.id,
                    dirty_path,
                    brief,
                    current_agent_name,
                )
        })
        .collect::<Vec<_>>();
    if !dirty_overlaps.is_empty() {
        evidence.insert(format!(
            "dirty_checkout_path_count:{}",
            snapshot.checkout.dirty_path_count
        ));
        for dirty_path in dirty_overlaps {
            evidence.insert(format!("dirty_path_overlap:{dirty_path}"));
        }
    }
    let unowned_plans = work_packet_unowned_plans(brief);
    for risk in &brief.file_surface_risks {
        if !likely_paths
            .iter()
            .any(|path| path_patterns_overlap(path, &risk.path_pattern))
        {
            continue;
        }
        let peer_reservation_holders = risk
            .reservation_holders
            .iter()
            .filter(|holder| current_agent_name != Some(holder.as_str()))
            .collect::<Vec<_>>();
        let has_competing_beads = risk
            .related_bead_ids
            .iter()
            .any(|id| id != &candidate.id && !unowned_plans.contains(id.as_str()));
        if !peer_reservation_holders.is_empty()
            || risk.related_bead_ids.iter().any(|id| id != &candidate.id)
        {
            evidence.extend(work_packet_same_file_proof_debt_evidence(
                risk,
                likely_paths,
                snapshot,
            ));
        }
        if peer_reservation_holders.is_empty() && !has_competing_beads {
            continue;
        }
        if risk.severity == "high" {
            evidence.insert(format!("high_risk_dirty_surface:{}", risk.path_pattern));
        }
        if !peer_reservation_holders.is_empty() {
            evidence.insert(format!("reservation_collision:{}", risk.path_pattern));
        }
        if has_competing_beads {
            evidence.insert(format!("related_bead_collision:{}", risk.path_pattern));
        }
    }
    evidence.into_iter().collect()
}

fn candidate_dirty_path_covered_by_self_reservation_in_brief(
    candidate_id: &str,
    dirty_path: &str,
    brief: &SwarmBriefReport,
    current_agent_name: Option<&str>,
) -> bool {
    let Some(agent_name) = current_agent_name else {
        return false;
    };
    brief.file_surface_risks.iter().any(|risk| {
        path_patterns_overlap(&risk.path_pattern, dirty_path)
            && risk
                .reservation_holders
                .iter()
                .any(|holder| holder == agent_name)
            && risk
                .reservation_holders
                .iter()
                .all(|holder| holder == agent_name)
            && risk
                .related_bead_ids
                .iter()
                .all(|bead_id| bead_id == candidate_id)
    })
}

fn work_packet_same_file_proof_debt_evidence(
    risk: &SwarmBriefFileSurfaceRisk,
    likely_paths: &[String],
    snapshot: &SwarmNextActionSnapshot,
) -> Vec<String> {
    if risk.related_bead_ids.is_empty()
        || !same_file_proof_debt_has_path_evidence(risk, likely_paths, snapshot)
        || same_file_proof_debt_is_settled(risk)
        || !same_file_proof_debt_has_blocked_source_evidence(risk)
    {
        return Vec::new();
    }

    vec![SAME_FILE_PROOF_DEBT_REASON.to_owned()]
}

fn same_file_proof_debt_has_path_evidence(
    risk: &SwarmBriefFileSurfaceRisk,
    likely_paths: &[String],
    snapshot: &SwarmNextActionSnapshot,
) -> bool {
    if !risk.reservation_holders.is_empty() {
        return true;
    }
    if risk.risk_factors.iter().any(|factor| {
        matches!(
            factor.as_str(),
            "ready_bead_likely_surface"
                | "ready_bead_surface_overlap"
                | "active_exclusive_reservation"
                | "active_shared_reservation"
        )
    }) {
        return true;
    }

    snapshot.checkout.dirty_paths.iter().any(|dirty_path| {
        path_patterns_overlap(dirty_path, &risk.path_pattern)
            && likely_paths
                .iter()
                .any(|path| path_patterns_overlap(path, dirty_path))
    })
}

fn same_file_proof_debt_has_blocked_source_evidence(risk: &SwarmBriefFileSurfaceRisk) -> bool {
    let evidence = same_file_proof_debt_evidence_text(risk);
    let has_source_complete = evidence.iter().any(|entry| {
        entry.contains("source-complete")
            || entry.contains("source_complete")
            || entry.contains("source complete")
    });
    let has_blocked_proof = evidence.iter().any(|entry| {
        entry.contains("proof owed")
            || entry.contains("proof_block")
            || entry.contains("proof blocked")
            || entry.contains("not_reached_cargo")
            || entry.contains("remote_marker_missing")
            || entry.contains("telemetry_gap")
            || entry.contains("local_fallback_refused")
            || entry.contains("environment_blocked")
            || entry.contains("rch-e327")
            || entry.contains("rch_verify_")
    });

    has_source_complete && has_blocked_proof
}

fn same_file_proof_debt_is_settled(risk: &SwarmBriefFileSurfaceRisk) -> bool {
    same_file_proof_debt_evidence_text(risk)
        .iter()
        .any(|entry| {
            entry.contains("remote_pass")
                || entry.contains("source_passed")
                || entry.contains("rch_proof_pass")
                || entry.contains("cargo_passed")
        })
}

fn same_file_proof_debt_evidence_text(risk: &SwarmBriefFileSurfaceRisk) -> Vec<String> {
    risk.evidence
        .iter()
        .chain(risk.risk_factors.iter())
        .map(|entry| entry.to_ascii_lowercase())
        .collect()
}

fn work_packet_collision_risk(
    candidate: &SwarmNextActionCandidate,
    ownership: &'static str,
    edit_scope: &SwarmWorkPacketCandidateEditScope,
) -> &'static str {
    if ownership == "peer" {
        "high"
    } else if edit_scope.state == "unknown" || ownership == "unknown" {
        "unknown"
    } else if candidate.blocked_by_compile_health {
        "medium"
    } else {
        "none"
    }
}

fn work_packet_candidate_source_refs(candidate: &SwarmNextActionCandidate) -> Vec<String> {
    let mut refs = BTreeSet::new();
    if candidate.status != "unknown" {
        refs.insert(format!("br://{}", candidate.id));
    }
    if candidate.source == "bv_top_pick" {
        refs.insert(format!("bv://top-pick/{}", candidate.id));
    }
    refs.into_iter().collect()
}

fn work_packet_unowned_plans(brief: &SwarmBriefReport) -> BTreeSet<&str> {
    let pending = brief.beads.ready.iter().chain(&brief.beads.blocked);
    let mut unowned_plans = pending
        .clone()
        .filter(|bead| bead.status == "open" && bead.assignee.is_none())
        .map(|bead| bead.id.as_str())
        .collect::<BTreeSet<_>>();
    // Conflicting tracker observations can occur as a bead is being claimed.
    for bead in pending
        .filter(|bead| bead.status != "open" || bead.assignee.is_some())
        .chain(&brief.beads.in_progress)
    {
        unowned_plans.remove(bead.id.as_str());
    }
    unowned_plans
}

fn work_packet_coordination(
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
) -> SwarmWorkPacketCoordination {
    let mut active_claims = brief
        .beads
        .in_progress
        .iter()
        .map(|bead| SwarmWorkPacketActiveClaim {
            bead_id: bead.id.clone(),
            assignee: bead.assignee.clone(),
            status: bead.status.clone(),
            updated_at: None,
            source_refs: vec![format!("br://{}", bead.id)],
        })
        .collect::<Vec<_>>();
    active_claims.sort();
    active_claims.dedup();

    let unowned_plans = work_packet_unowned_plans(brief);
    let mut file_collisions = brief
        .file_surface_risks
        .iter()
        .filter_map(|risk| {
            let related_bead_ids = risk
                .related_bead_ids
                .iter()
                .filter(|id| !unowned_plans.contains(id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if risk.reservation_holders.is_empty()
                && related_bead_ids.is_empty()
                && risk.severity != "high"
            {
                return None;
            }
            Some(SwarmWorkPacketFileCollision {
                path_pattern: risk.path_pattern.clone(),
                risk: work_packet_file_collision_risk(&risk.severity),
                owners: risk.reservation_holders.clone(),
                related_bead_ids,
                evidence: risk.evidence.clone(),
            })
        })
        .collect::<Vec<_>>();
    file_collisions.sort();
    file_collisions.dedup();

    SwarmWorkPacketCoordination {
        active_claim_count: active_claims.len(),
        dirty_path_count: snapshot.checkout.dirty_path_count,
        file_collision_count: file_collisions.len(),
        agent_mail: work_packet_agent_mail(brief, snapshot),
        active_claims,
        file_collisions,
    }
}

fn work_packet_file_collision_risk(severity: &str) -> &'static str {
    match severity {
        "high" | "critical" => "high",
        "medium" | "warning" => "medium",
        _ => "low",
    }
}

fn work_packet_agent_mail(
    brief: &SwarmBriefReport,
    snapshot: &SwarmNextActionSnapshot,
) -> SwarmWorkPacketAgentMail {
    let source = brief
        .sources
        .iter()
        .find(|source| source.source == SwarmBriefSourceKind::AgentMail);
    let mut degraded_codes = snapshot
        .degraded
        .iter()
        .filter(|degradation| degradation.source == "agent_mail")
        .map(|degradation| degradation.code.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let status = source.map_or("skipped", |source| match source.status {
        SwarmBriefSourceStatus::Ready => "fresh",
        SwarmBriefSourceStatus::Degraded => "degraded_read_only",
        SwarmBriefSourceStatus::Unavailable | SwarmBriefSourceStatus::NotConfigured => {
            "unavailable"
        }
        SwarmBriefSourceStatus::Skipped => "skipped",
    });
    let unavailable_reason = agent_mail_unavailable_reason(snapshot);
    let semantic_failure_reason = agent_mail_semantic_failure_reason(snapshot);
    let recovery = agent_mail_recovery_from_degraded(snapshot);
    let recovery_blocks_authority = recovery
        .as_ref()
        .is_some_and(agent_mail_recovery_blocks_authority);
    let agent_mail_unavailable_degraded = degraded_codes
        .iter()
        .any(|code| code == AGENT_MAIL_UNAVAILABLE_CODE);
    let status = if semantic_failure_reason.is_some() {
        "semantic_readiness_failed"
    } else if recovery_blocks_authority {
        "unavailable"
    } else if agent_mail_unavailable_degraded {
        "unavailable"
    } else {
        status
    };
    if status == "semantic_readiness_failed"
        && !degraded_codes
            .iter()
            .any(|code| code == AGENT_MAIL_UNAVAILABLE_CODE)
    {
        degraded_codes.push(AGENT_MAIL_UNAVAILABLE_CODE.to_owned());
        degraded_codes.sort();
        degraded_codes.dedup();
    }
    let health_level = match status {
        "fresh" => Some("green"),
        "semantic_readiness_failed" => agent_mail_health_level_from_semantic_failure(snapshot),
        "unavailable" if recovery_blocks_authority => {
            agent_mail_health_level_from_recovery(snapshot).or(Some("green"))
        }
        "degraded_read_only" | "unavailable" => Some("red"),
        _ => None,
    };
    let counts_available = status == "fresh";
    let reservation_authoritative = agent_mail_authoritative_flag(status);
    let inbox_authoritative = agent_mail_authoritative_flag(status);
    let semantic_readiness = if let Some(reason) = semantic_failure_reason {
        Some(SwarmWorkPacketAgentMailSemanticReadiness {
            status: "fail",
            reason: Some(reason),
        })
    } else {
        agent_mail_semantic_status_from_recovery(snapshot).map(|status| {
            SwarmWorkPacketAgentMailSemanticReadiness {
                status,
                reason: None,
            }
        })
    };
    let durability_state = agent_mail_durability_state_from_recovery(recovery.as_ref());
    SwarmWorkPacketAgentMail {
        status,
        health_level,
        unread_count: counts_available.then_some(snapshot.coordination.unread_inbox_count),
        ack_required_count: counts_available.then_some(snapshot.coordination.ack_required_count),
        degraded_codes,
        recovery_mode: agent_mail_recovery_mode(status),
        archive_index_parity: agent_mail_archive_index_parity(status, snapshot),
        reservation_authoritative,
        inbox_authoritative,
        fallback_actions: agent_mail_fallback_actions(
            status,
            unavailable_reason,
            recovery.as_ref(),
        ),
        semantic_readiness,
        recovery,
        durability_state,
        agent_name: if status == "fresh" {
            brief.agent_mail_agent_name.clone()
        } else {
            None
        },
    }
}

fn agent_mail_unavailable_reason(snapshot: &SwarmNextActionSnapshot) -> &'static str {
    snapshot
        .degraded
        .iter()
        .find(|degradation| {
            degradation.source == "agent_mail" && degradation.code == AGENT_MAIL_UNAVAILABLE_CODE
        })
        .map_or("agent_mail_unavailable", |degradation| {
            let message = degradation.message.as_str();
            if message.contains("health endpoint") && message.contains("not reachable") {
                "health_probe_unreachable"
            } else if message.contains("No redacted Agent Mail snapshot path was configured") {
                "snapshot_missing"
            } else if message.contains("refusing to read Agent Mail snapshot")
                || message.contains("not a file")
                || message.contains("not a regular file")
                || message.contains("No such file")
                || message.contains("permission denied")
                || message.contains("exceeds the")
            {
                "snapshot_unreadable"
            } else if message.contains("stale") {
                "snapshot_stale"
            } else if message.contains("Agent Mail snapshot JSON could not be parsed")
                || message.contains("parsed snapshot")
                || (message.contains("snapshot") && message.contains("degraded"))
            {
                "parsed_snapshot_degraded"
            } else if message.contains("snapshot") {
                "snapshot_malformed"
            } else {
                "agent_mail_unavailable"
            }
        })
}

fn agent_mail_semantic_failure_reason(snapshot: &SwarmNextActionSnapshot) -> Option<&'static str> {
    snapshot.degraded.iter().find_map(|degradation| {
        if degradation.source != "agent_mail"
            || degradation.code != AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE
        {
            return None;
        }
        Some(agent_mail_semantic_reason_from_message(
            &degradation.message,
        ))
    })
}

fn agent_mail_semantic_reason_from_message(message: &str) -> &'static str {
    if message.contains("malformed_sqlite") {
        "malformed_sqlite"
    } else if message.contains("archive_corruption") {
        "archive_corruption"
    } else if message.contains("index_rebuild_required") {
        "index_rebuild_required"
    } else if message.contains("permission_denied") {
        "permission_denied"
    } else {
        "unknown"
    }
}

fn agent_mail_recovery_from_degraded(
    snapshot: &SwarmNextActionSnapshot,
) -> Option<SwarmWorkPacketAgentMailRecovery> {
    snapshot.degraded.iter().find_map(|degradation| {
        if degradation.source != "agent_mail" || degradation.code != AGENT_MAIL_UNAVAILABLE_CODE {
            return None;
        }
        let message = degradation.message.as_str();
        if !message.contains("recovery posture is degraded") && !message.contains("mode=") {
            return None;
        }
        let mode = agent_mail_recovery_mode_from_message(message)?;
        Some(SwarmWorkPacketAgentMailRecovery {
            mode,
            status: agent_mail_recovery_status_from_mode(mode),
            reason: Some(agent_mail_recovery_reason_from_message(message)),
        })
    })
}

fn agent_mail_recovery_mode_from_message(message: &str) -> Option<&'static str> {
    if message.contains("mode=corrupt") {
        Some("corrupt")
    } else if message.contains("mode=repair_required") {
        Some("repair")
    } else if message.contains("mode=unknown_recovery") {
        Some("unknown")
    } else {
        None
    }
}

fn agent_mail_recovery_status_from_mode(mode: &str) -> Option<&'static str> {
    match mode {
        "corrupt" => Some("corrupt"),
        "repair" | "recover" | "restore" => Some("repair_required"),
        "unknown" => Some("unknown"),
        _ => None,
    }
}

fn agent_mail_recovery_reason_from_message(message: &str) -> &'static str {
    if message.contains("archive_corruption") {
        "archive_corruption"
    } else if message.contains("storage_recovery_required") {
        "storage_recovery_required"
    } else if message.contains("repair_required") {
        "repair_required"
    } else {
        "unknown"
    }
}

fn agent_mail_recovery_blocks_authority(recovery: &SwarmWorkPacketAgentMailRecovery) -> bool {
    matches!(
        recovery.mode,
        "corrupt" | "repair" | "recover" | "restore" | "unknown"
    ) || recovery
        .status
        .is_some_and(|status| status != "ok" && status != "healthy")
}

fn agent_mail_recovery_is_corrupt(agent_mail: &SwarmWorkPacketAgentMail) -> bool {
    agent_mail
        .recovery
        .as_ref()
        .is_some_and(|recovery| recovery.mode == "corrupt" || recovery.status == Some("corrupt"))
        || agent_mail.durability_state == Some("corrupt")
}

fn agent_mail_durability_state_from_recovery(
    recovery: Option<&SwarmWorkPacketAgentMailRecovery>,
) -> Option<&'static str> {
    recovery
        .filter(|recovery| recovery.mode == "corrupt" || recovery.status == Some("corrupt"))
        .map(|_| "corrupt")
}

fn agent_mail_health_level_from_recovery(
    snapshot: &SwarmNextActionSnapshot,
) -> Option<&'static str> {
    snapshot
        .degraded
        .iter()
        .filter(|degradation| {
            degradation.source == "agent_mail" && degradation.code == AGENT_MAIL_UNAVAILABLE_CODE
        })
        .find_map(|degradation| {
            let message = degradation.message.as_str();
            if message.contains("healthLevel=green") {
                Some("green")
            } else if message.contains("healthLevel=yellow") {
                Some("yellow")
            } else if message.contains("healthLevel=red") {
                Some("red")
            } else {
                None
            }
        })
}

fn agent_mail_semantic_status_from_recovery(
    snapshot: &SwarmNextActionSnapshot,
) -> Option<&'static str> {
    snapshot
        .degraded
        .iter()
        .filter(|degradation| {
            degradation.source == "agent_mail" && degradation.code == AGENT_MAIL_UNAVAILABLE_CODE
        })
        .find_map(|degradation| {
            let message = degradation.message.as_str();
            if message.contains("semanticStatus=pass") {
                Some("pass")
            } else if message.contains("semanticStatus=fail") {
                Some("fail")
            } else if message.contains("semanticStatus=unknown") {
                Some("unknown")
            } else {
                None
            }
        })
}

fn agent_mail_health_level_from_semantic_failure(
    snapshot: &SwarmNextActionSnapshot,
) -> Option<&'static str> {
    snapshot
        .degraded
        .iter()
        .filter(|degradation| {
            degradation.source == "agent_mail"
                && degradation.code == AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE
        })
        .find_map(|degradation| {
            let message = degradation.message.as_str();
            if message.contains("healthLevel=green") {
                Some("green")
            } else if message.contains("healthLevel=yellow") {
                Some("yellow")
            } else if message.contains("healthLevel=red") {
                Some("red")
            } else {
                None
            }
        })
        .or(Some("green"))
}

fn agent_mail_authoritative_flag(status: &str) -> Option<bool> {
    match status {
        "fresh" | "healthy" => Some(true),
        "degraded_read_only"
        | "archive_ahead_of_sqlite"
        | "inbox_unavailable"
        | "reservation_unavailable"
        | "outbox_only"
        | "semantic_readiness_failed"
        | "unreachable"
        | "unavailable" => Some(false),
        _ => None,
    }
}

fn agent_mail_recovery_mode(status: &str) -> Option<&'static str> {
    match status {
        "fresh" | "healthy" => Some("none"),
        "semantic_readiness_failed" => Some("manual_coordination"),
        "degraded_read_only" | "archive_ahead_of_sqlite" => Some("proceed_via_beads"),
        "unavailable" | "unreachable" => Some("wait_for_repair"),
        "inbox_unavailable" | "reservation_unavailable" | "outbox_only" => {
            Some("manual_coordination")
        }
        _ => None,
    }
}

fn agent_mail_archive_index_parity(
    status: &str,
    snapshot: &SwarmNextActionSnapshot,
) -> Option<&'static str> {
    if status == "fresh" || status == "healthy" {
        return Some("aligned");
    }
    if snapshot
        .degraded
        .iter()
        .any(|degradation| degradation.code == "archive_index_parity_drift")
    {
        return Some("archive_ahead");
    }
    match status {
        "semantic_readiness_failed" | "degraded_read_only" | "unavailable" => Some("unknown"),
        _ => None,
    }
}

fn agent_mail_fallback_actions(
    status: &str,
    unavailable_reason: &'static str,
    recovery: Option<&SwarmWorkPacketAgentMailRecovery>,
) -> Vec<SwarmWorkPacketAgentMailFallbackAction> {
    if status == "fresh" || status == "healthy" || status == "skipped" {
        return Vec::new();
    }

    let mut actions = Vec::new();
    let recovery_corrupt = recovery
        .is_some_and(|recovery| recovery.mode == "corrupt" || recovery.status == Some("corrupt"));
    if status == "unavailable" && !recovery_corrupt {
        let generate = agent_mail_snapshot_generate_command_action();
        let retry_brief = agent_mail_snapshot_retry_brief_command_action();
        let retry_work_packet = agent_mail_snapshot_retry_work_packet_command_action(None);
        actions.push(agent_mail_fallback_action(
            unavailable_reason,
            "Generate a read-only redacted Agent Mail snapshot; replace <AGENT_NAME> with this session's Agent Mail identity before running.",
            Some(generate.display_command.clone()),
            Some(generate),
            None,
        ));
        actions.push(agent_mail_fallback_action(
            "retry_brief_with_snapshot",
            "Retry swarm brief with the generated redacted Agent Mail snapshot.",
            Some(retry_brief.display_command.clone()),
            Some(retry_brief),
            None,
        ));
        actions.push(agent_mail_fallback_action(
            "retry_claim_gate_with_snapshot",
            "Retry the work-packet claim gate with the generated redacted Agent Mail snapshot; this only refreshes coordination evidence and does not make unsafe claims safe.",
            Some(retry_work_packet.display_command.clone()),
            Some(retry_work_packet),
            None,
        ));
    }

    actions.extend([
        agent_mail_fallback_action(
            "manual_coordination",
            "Coordinate file ownership outside Agent Mail while reservation and inbox reads are unavailable.",
            None,
            None,
            Some(
                "Confirm lane ownership in the active coordination channel before touching shared paths.",
            ),
        ),
        agent_mail_fallback_action(
            "retry_later",
            "Retry Agent Mail health after the storage layer or index is repaired.",
            None,
            None,
            Some("Re-run the work-packet collector after Agent Mail reads recover."),
        ),
        agent_mail_fallback_action(
            "switch_to_static_work",
            "Prefer static or docs-first work while coordination authority is unavailable.",
            None,
            None,
            Some("Avoid claiming peer-touched lanes until Agent Mail reads recover."),
        ),
    ]);
    if status == "semantic_readiness_failed" || recovery_corrupt {
        let (comment_summary, comment_step, support_when, support_summary) = if recovery_corrupt {
            (
                "Record the Agent Mail recovery-corrupt authority loss in Beads with bounded reason archive_corruption.",
                "Add a Beads comment before claiming work so peers can see the coordination fallback.",
                "after_recovery_corrupt",
                "Plan a redacted support bundle for recovery reason archive_corruption without raw paths or page offsets.",
            )
        } else {
            (
                "Record the Agent Mail semantic-readiness failure in Beads and coordinate there until storage repair completes.",
                "Add a Beads comment before claiming work so peers can see the coordination fallback.",
                "after_semantic_readiness_failure",
                "Plan a redacted support bundle so the storage class and reason can be triaged without raw paths or page offsets.",
            )
        };
        actions.push(agent_mail_fallback_action(
            "beads_comment",
            comment_summary,
            None,
            None,
            Some(comment_step),
        ));
        let support_bundle_command = "ee support bundle --workspace . --redacted --dry-run --json";
        actions.push(agent_mail_fallback_action(
            "support_bundle",
            support_summary,
            Some(support_bundle_command.to_owned()),
            Some(work_packet_command_action(
                "agent_mail_support_bundle",
                support_bundle_command,
                &[
                    "ee",
                    "support",
                    "bundle",
                    "--workspace",
                    ".",
                    "--redacted",
                    "--dry-run",
                    "--json",
                ],
                false,
                "ee_cli",
                support_when,
                "Plan bounded support diagnostics without shell evaluation.",
            )),
            None,
        ));
    }
    actions.sort();
    actions.dedup();
    actions
}

fn agent_mail_snapshot_generate_command_action() -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id: "agent_mail_snapshot_generate",
        display_command: agent_mail_snapshot_producer_command_template().to_owned(),
        argv: agent_mail_snapshot_session_argv(),
        shell_required: false,
        copy_safety: "display_only",
        mutates_state: false,
        required_substrate: "agent_mail",
        when: "before_claim",
        rationale: "Supply your Agent Mail identity or verify AGENT_MAIL_AGENT or AGENT_NAME before generating a redacted snapshot.",
    }
}

fn agent_mail_snapshot_retry_brief_command_action() -> SwarmWorkPacketCommandAction {
    work_packet_command_action(
        "swarm_brief_retry_with_agent_mail_snapshot",
        agent_mail_snapshot_brief_retry_command_template(),
        &[
            "ee",
            "swarm",
            "brief",
            "--workspace",
            ".",
            "--agent-mail-snapshot",
            AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH,
            "--json",
        ],
        false,
        "ee",
        "after_agent_mail_snapshot",
        "Retry swarm brief with the generated redacted Agent Mail snapshot.",
    )
}

fn agent_mail_snapshot_retry_work_packet_command_action(
    candidate_id: Option<&str>,
) -> SwarmWorkPacketCommandAction {
    if let Some(candidate_id) = candidate_id {
        work_packet_command_action(
            "swarm_work_packet_retry_with_agent_mail_snapshot",
            format!(
                "ee swarm work-packet --workspace . --include-rch --agent-mail-snapshot {AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH} --candidate {candidate_id} --claim-gate --json"
            ),
            &[
                "ee",
                "swarm",
                "work-packet",
                "--workspace",
                ".",
                "--include-rch",
                "--agent-mail-snapshot",
                AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH,
                "--candidate",
                candidate_id,
                "--claim-gate",
                "--json",
            ],
            false,
            "ee",
            "after_agent_mail_snapshot",
            "Retry this claim gate with the generated redacted Agent Mail snapshot.",
        )
    } else {
        work_packet_command_action(
            "swarm_work_packet_retry_with_agent_mail_snapshot",
            format!(
                "ee swarm work-packet --workspace . --include-rch --agent-mail-snapshot {AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH} --claim-gate --json"
            ),
            &[
                "ee",
                "swarm",
                "work-packet",
                "--workspace",
                ".",
                "--include-rch",
                "--agent-mail-snapshot",
                AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH,
                "--claim-gate",
                "--json",
            ],
            false,
            "ee",
            "after_agent_mail_snapshot",
            "Retry this claim gate with the generated redacted Agent Mail snapshot.",
        )
    }
}

fn agent_mail_fallback_action(
    kind: &'static str,
    summary: &'static str,
    command: Option<String>,
    command_action: Option<SwarmWorkPacketCommandAction>,
    manual_step: Option<&'static str>,
) -> SwarmWorkPacketAgentMailFallbackAction {
    let repair_safety = command.as_deref().map_or_else(
        || manual_agent_mail_fallback_repair_safety(kind),
        work_packet_command_repair_safety,
    );
    SwarmWorkPacketAgentMailFallbackAction {
        kind,
        summary,
        command,
        command_action,
        manual_step,
        repair_safety,
    }
}

fn work_packet_command_repair_safety(command: &str) -> SwarmWorkPacketRepairSafety {
    let assessment = classify_repair_command_for_preflight(command);
    SwarmWorkPacketRepairSafety {
        risk_class: assessment.risk_class,
        preflight_command: assessment.preflight_command,
        requires_human_approval: assessment.requires_human_approval,
        mutates_external_state: assessment.mutates_external_state,
        mutates_tracker_state: assessment.mutates_tracker_state,
        privacy_class: assessment.privacy_class,
        next_action: assessment.next_action.as_str(),
        rule_id: assessment.rule_id,
        source: assessment.source,
        reason_code: assessment.reason_code,
        evidence: assessment.evidence,
        preconditions: assessment.preconditions,
    }
}

fn manual_agent_mail_fallback_repair_safety(kind: &str) -> SwarmWorkPacketRepairSafety {
    let reason_code = match kind {
        "manual_coordination" => "manual_coordination_fallback",
        "retry_later" => "retry_later_fallback",
        "switch_to_static_work" => "static_work_fallback",
        "beads_comment" => "manual_beads_coordination_fallback",
        _ => "manual_only_fallback",
    };
    let mut preconditions = vec!["no_agent_runnable_command"];
    if kind == "manual_coordination" || kind == "beads_comment" {
        preconditions.push("shared_state_coordination_required");
    }
    SwarmWorkPacketRepairSafety {
        risk_class: "unavailable_or_manual_only",
        preflight_command: None,
        requires_human_approval: false,
        mutates_external_state: false,
        mutates_tracker_state: false,
        privacy_class: "no_command",
        next_action: "manual_only",
        rule_id: "repair_safety:unavailable_or_manual_only",
        source: "work_packet_manual_fallback",
        reason_code,
        evidence: vec!["agent_mail_fallback_without_command"],
        preconditions,
    }
}

fn work_packet_rch_proof_posture(
    snapshot: &SwarmNextActionSnapshot,
    degraded: &[SwarmWorkPacketDegradation],
) -> SwarmWorkPacketRchProofPosture {
    let known_blockers = work_packet_known_blockers(&snapshot.verification.verifier_evidence);
    let selector_admission_probe =
        work_packet_selector_admission_probe(&snapshot.verification.verifier_evidence);
    let mut blocker_codes = degraded
        .iter()
        .filter(|degradation| degradation.source == "rch")
        .map(|degradation| degradation.code.clone())
        .collect::<BTreeSet<_>>();
    for evidence in &snapshot.verification.verifier_evidence {
        blocker_codes.extend(normalized_rch_blocker_codes_from_evidence(evidence));
    }
    let blocker_codes = blocker_codes.into_iter().collect::<Vec<_>>();
    let topology_blocked = blocker_codes
        .iter()
        .any(|code| code == "rch_worker_topology_blocked");
    let selector_admission_contradiction = selector_admission_probe
        .as_ref()
        .is_some_and(|probe| probe.workers_vs_selection_contradiction);
    let remote_only_required = snapshot.verification.remote_only_required
        || known_blockers.iter().any(|blocker| blocker.remote_required);
    let local_fallback_prevented = remote_only_required
        || blocker_codes
            .iter()
            .any(|code| code == "rch_remote_required_fallback_prevented")
        || snapshot
            .verification
            .verifier_evidence
            .iter()
            .any(|evidence| evidence.local_fallback_refused);
    let source_enabled = snapshot.verification.rch_source_enabled
        || !snapshot.verification.verifier_evidence.is_empty();
    let verifier_blocks_cargo = snapshot
        .verification
        .verifier_evidence
        .iter()
        .any(verifier_evidence_is_environment_blocked);
    let posture = if !source_enabled {
        "unavailable"
    } else if topology_blocked {
        "topology_blocked"
    } else if selector_admission_contradiction {
        "degraded_capacity"
    } else if snapshot.verification.remote_only_safe == Some(true) {
        "remote_ready"
    } else if snapshot.verification.remote_only_safe == Some(false)
        || snapshot.verification.head_of_line_blocked() == Some(true)
    {
        "degraded_capacity"
    } else {
        "unknown"
    };
    let retry_after =
        work_packet_retry_after(&snapshot.verification.verifier_evidence, &known_blockers);
    SwarmWorkPacketRchProofPosture {
        source_enabled,
        remote_only_required,
        posture,
        healthy_worker_count: snapshot.verification.healthy_worker_count,
        safe_to_launch_cargo_verification: if verifier_blocks_cargo {
            Some(false)
        } else {
            snapshot
                .compile_health
                .safe_to_launch_rch
                .and_then(|compile_safe| {
                    let remote_safe = snapshot.verification.remote_only_safe;
                    if remote_only_required {
                        remote_safe.map(|remote_safe| compile_safe && remote_safe)
                    } else {
                        remote_safe
                            .map(|remote_safe| compile_safe && remote_safe)
                            .or(Some(compile_safe))
                    }
                })
        },
        local_fallback_prevented,
        blocker_codes,
        known_blockers,
        retry_after,
        selector_admission_probe,
    }
}

fn work_packet_selector_admission_probe(
    verifier_evidence: &[SwarmNextActionRecentFirstError],
) -> Option<SwarmWorkPacketRchSelectorAdmissionProbe> {
    verifier_evidence
        .iter()
        .filter_map(|evidence| evidence.selector_admission_probe.clone())
        .find(|probe| probe.workers_vs_selection_contradiction)
        .or_else(|| {
            verifier_evidence
                .iter()
                .filter_map(|evidence| evidence.selector_admission_probe.clone())
                .next()
        })
}

fn work_packet_known_blockers(
    verifier_evidence: &[SwarmNextActionRecentFirstError],
) -> Vec<SwarmWorkPacketKnownBlocker> {
    let mut known_blockers = verifier_evidence
        .iter()
        .filter_map(|evidence| evidence.known_blocker.clone())
        .collect::<Vec<_>>();
    known_blockers.sort();
    known_blockers.dedup();
    known_blockers
}

fn normalized_rch_blocker_codes_from_evidence(
    evidence: &SwarmNextActionRecentFirstError,
) -> Vec<String> {
    let mut codes = BTreeSet::new();
    if evidence.error_codes.iter().any(|code| code == "RCH-E327")
        || evidence
            .degraded_codes
            .iter()
            .any(|code| code == "rch_verify_topology_blocked")
    {
        codes.insert("rch_worker_topology_blocked".to_owned());
    }
    if evidence.local_fallback_refused
        || evidence
            .degraded_codes
            .iter()
            .any(|code| code == "rch_verify_local_fallback_refused")
    {
        codes.insert("rch_remote_required_fallback_prevented".to_owned());
    }
    if evidence
        .selector_admission_probe
        .as_ref()
        .is_some_and(|probe| probe.workers_vs_selection_contradiction)
    {
        codes.insert("rch_selector_admission_contradiction".to_owned());
    }
    codes.into_iter().collect()
}

fn work_packet_retry_after(
    verifier_evidence: &[SwarmNextActionRecentFirstError],
    known_blockers: &[SwarmWorkPacketKnownBlocker],
) -> Option<String> {
    let mut retry_after = verifier_evidence
        .iter()
        .filter_map(|evidence| evidence.retry_after.clone())
        .chain(
            known_blockers
                .iter()
                .filter_map(|blocker| blocker.retry_after.clone()),
        )
        .collect::<Vec<_>>();
    retry_after.sort();
    retry_after.dedup();
    retry_after.into_iter().next()
}

fn work_packet_verification(
    snapshot: &SwarmNextActionSnapshot,
    rch: &SwarmWorkPacketRchProofPosture,
) -> SwarmWorkPacketVerification {
    let mut required_commands = Vec::new();
    if rch.remote_only_required {
        let when = if rch.safe_to_launch_cargo_verification == Some(false) {
            "only_after_rch_remote_workers_recover"
        } else {
            "after_substantive_rust_changes"
        };
        required_commands.push(SwarmWorkPacketVerificationCommand {
            command_id: "cargo_check_all_targets",
            command_template: "RCH_REQUIRE_REMOTE=1 scripts/rch_verify.sh -- cargo check --all-targets"
                .to_owned(),
            command_action: work_packet_command_action(
                "cargo_check_all_targets",
                "RCH_REQUIRE_REMOTE=1 scripts/rch_verify.sh -- cargo check --all-targets",
                &[
                    "env",
                    "RCH_REQUIRE_REMOTE=1",
                    "scripts/rch_verify.sh",
                    "--",
                    "cargo",
                    "check",
                    "--all-targets",
                ],
                true,
                "rch",
                when,
                "Run remote-only Cargo verification through the project RCH wrapper.",
            ),
            required_substrate: "rch",
            when,
            last_outcome: work_packet_rch_last_outcome(snapshot),
            last_command_hash: work_packet_rch_last_command_hash(snapshot),
        });
    }
    let mut static_checks = vec![SwarmWorkPacketVerificationCommand {
        command_id: "diff_check",
        command_template: "git diff --check".to_owned(),
        command_action: work_packet_command_action(
            "diff_check",
            "git diff --check",
            &["git", "diff", "--check"],
            false,
            "git",
            "before_closeout",
            "Reject whitespace errors before preparing a closeout commit.",
        ),
        required_substrate: "static_local",
        when: "before_closeout",
        last_outcome: "not_run",
        last_command_hash: None,
    }];
    if !snapshot.checkout.dirty_paths.is_empty() {
        static_checks.push(SwarmWorkPacketVerificationCommand {
            command_id: "dirty_path_review",
            command_template: "git status --short --branch".to_owned(),
            command_action: work_packet_command_action(
                "dirty_path_review",
                "git status --short --branch",
                &["git", "status", "--short", "--branch"],
                false,
                "git",
                "before_claim_or_closeout",
                "Review shared-checkout dirt before claiming or closing work.",
            ),
            required_substrate: "static_local",
            when: "before_claim_or_closeout",
            last_outcome: "not_run",
            last_command_hash: None,
        });
    }
    static_checks.sort();
    static_checks.dedup();
    SwarmWorkPacketVerification {
        required_commands,
        static_checks,
        closeout_evidence_required: true,
    }
}

fn work_packet_command_action(
    command_id: &'static str,
    display_command: impl Into<String>,
    argv: &[&str],
    mutates_state: bool,
    required_substrate: &'static str,
    when: &'static str,
    rationale: &'static str,
) -> SwarmWorkPacketCommandAction {
    SwarmWorkPacketCommandAction {
        command_id,
        display_command: display_command.into(),
        argv: argv.iter().map(|part| (*part).to_owned()).collect(),
        shell_required: false,
        copy_safety: "safe_structured_argv",
        mutates_state,
        required_substrate,
        when,
        rationale,
    }
}

fn work_packet_rch_last_outcome(snapshot: &SwarmNextActionSnapshot) -> &'static str {
    if snapshot
        .verification
        .verifier_evidence
        .iter()
        .any(verifier_evidence_is_environment_blocked)
    {
        "environment_blocked"
    } else {
        "not_run"
    }
}

fn work_packet_rch_last_command_hash(snapshot: &SwarmNextActionSnapshot) -> Option<String> {
    snapshot
        .verification
        .verifier_evidence
        .iter()
        .filter_map(|evidence| evidence.command_hash.clone())
        .min()
}

fn work_packet_source_provenance(brief: &SwarmBriefReport) -> Vec<SwarmWorkPacketSourceProvenance> {
    let mut provenance = brief
        .sources
        .iter()
        .map(|source| {
            let source_label = work_packet_source_label(source.source.as_str());
            let degraded_codes = source
                .degraded
                .iter()
                .map(|degradation| degradation.code.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let freshness_state = source.freshness.state;
            let digest_input = format!(
                "{}:{}:{}:{}:{}",
                source_label,
                source.status.as_str(),
                freshness_state,
                source.item_count,
                degraded_codes
            );
            let digest_hex = blake3::hash(digest_input.as_bytes()).to_hex().to_string();
            SwarmWorkPacketSourceProvenance {
                source: source_label,
                collector: match source.source {
                    SwarmBriefSourceKind::Bv => "swarm next-action",
                    _ => "swarm brief",
                },
                status: work_packet_source_status(source.status.as_str(), freshness_state),
                freshness: Some(freshness_state.to_owned()),
                digest: Some(format!("blake3:{}", &digest_hex[..16])),
                redaction: match source.source {
                    SwarmBriefSourceKind::AgentMail => "counts_subjects_no_bodies",
                    SwarmBriefSourceKind::Git => "path_patterns_statuses",
                    SwarmBriefSourceKind::Rch => "counts_worker_labels_no_raw_logs",
                    _ => "ids_statuses_counts",
                },
            }
        })
        .collect::<Vec<_>>();
    provenance.sort();
    provenance.dedup();
    provenance
}

fn work_packet_source_status(status: &str, freshness_state: &str) -> &'static str {
    // bd-2z5ly.5: when a source is reachable but its freshness signal says the
    // snapshot is stale (e.g. beads JSONL/DB drift), surface it as "stale" so
    // agents can distinguish "evidence existed but is past TTL" from harder
    // "degraded" signals that mean the collector itself misbehaved. Hard
    // states (unavailable, skipped/not_configured) take precedence.
    match status {
        "unavailable" => "unavailable",
        "skipped" | "not_configured" => "skipped",
        "ready" if freshness_state == "stale" => "stale",
        "ready" => "fresh",
        "degraded" if freshness_state == "stale" => "stale",
        "degraded" => "degraded",
        _ => "degraded",
    }
}

fn work_packet_source_label(source: &str) -> String {
    source.replace('_', "-")
}

fn work_packet_recommended_action(
    snapshot: &SwarmNextActionSnapshot,
    candidates: &[SwarmWorkPacketCandidate],
    agent_mail: &SwarmWorkPacketAgentMail,
    rch: &SwarmWorkPacketRchProofPosture,
    tracker_integrity: &BeadsIntegrityReport,
) -> SwarmWorkPacketRecommendedAction {
    let cards = snapshot.recommendation_cards();
    let selected_card = cards.first();
    let selected_candidate = selected_card
        .and_then(|card| card.candidate_id.as_deref())
        .and_then(|id| candidates.iter().find(|candidate| candidate.id == id))
        .or_else(|| candidates.first());
    let coordination_degradation_codes = snapshot_coordination_degradation_codes(snapshot);
    let coordination_degraded = !coordination_degradation_codes.is_empty();
    let mut reasons = selected_card.map_or_else(Vec::new, |card| card.do_not_take_because.clone());
    if reasons.is_empty() {
        reasons.extend(
            selected_card
                .map(|card| {
                    card.score_inputs
                        .iter()
                        .map(|input| input.name.to_owned())
                        .collect()
                })
                .unwrap_or_else(|| vec!["no_candidate_evidence".to_owned()]),
        );
    }
    if let Some(rch_reason) = work_packet_rch_remote_verification_reason(rch) {
        reasons.push(rch_reason.to_owned());
    }
    reasons.extend(coordination_degradation_codes.iter().cloned());
    if let Some(candidate) = selected_candidate {
        reasons.extend(candidate.unsafe_reasons.iter().cloned());
        if candidate.ownership == "self" && candidate.decision == "already_owned" {
            reasons.push("continue_owned_work".to_owned());
        }
    }
    if agent_mail_blocks_claim(agent_mail) {
        reasons.push(agent_mail_claim_blocker_reason(agent_mail).to_owned());
        if agent_mail.status == "semantic_readiness_failed" {
            reasons.push("green_transport_does_not_imply_authoritative_reads".to_owned());
        }
        if agent_mail_recovery_is_corrupt(agent_mail) {
            reasons.push("agent_mail_recovery_corrupt".to_owned());
            reasons.push("archive_corruption".to_owned());
            reasons.push("green_transport_does_not_imply_authoritative_reads".to_owned());
        }
        if agent_mail.reservation_authoritative != Some(true) {
            reasons.push("reservation_evidence_not_authoritative".to_owned());
        }
        if agent_mail.inbox_authoritative != Some(true) {
            reasons.push("inbox_evidence_not_authoritative".to_owned());
        }
    }
    if !tracker_integrity.br_reads_authoritative {
        reasons.push(format!(
            "beads_tracker_not_authoritative:{}",
            tracker_integrity.tracker_authority_state.label()
        ));
    }
    reasons.sort();
    reasons.dedup();

    let mut proof_obligations = selected_card.map_or_else(
        || vec!["repair_degraded_sources_before_claim".to_owned()],
        |card| card.proof_obligations.clone(),
    );
    if work_packet_rch_remote_verification_reason(rch).is_some() {
        proof_obligations.push("do_not_run_local_cargo_fallback".to_owned());
    }
    if rch.remote_only_required && rch.safe_to_launch_cargo_verification != Some(true) {
        proof_obligations.push("collect_rch_status_before_claim".to_owned());
    }
    if agent_mail_blocks_claim(agent_mail) {
        proof_obligations.push("do_not_treat_zero_inbox_count_as_no_peer_messages".to_owned());
        proof_obligations.push("do_not_treat_zero_reservation_count_as_no_conflict".to_owned());
        if agent_mail.status == "semantic_readiness_failed" {
            proof_obligations
                .push("do_not_treat_green_health_level_as_coordination_authority".to_owned());
            proof_obligations
                .push("record_agent_mail_semantic_readiness_failure_in_beads".to_owned());
        }
        if agent_mail_recovery_is_corrupt(agent_mail) {
            proof_obligations
                .push("do_not_treat_green_health_level_as_coordination_authority".to_owned());
            proof_obligations
                .push("do_not_treat_semantic_readiness_pass_as_durability_authority".to_owned());
            proof_obligations.push("record_agent_mail_recovery_corrupt_in_beads".to_owned());
        }
    }
    if !tracker_integrity.br_reads_authoritative {
        proof_obligations.push("repair_beads_tracker_before_claim".to_owned());
    }
    if coordination_degraded {
        proof_obligations.push("repair_degraded_sources_before_claim".to_owned());
    }
    if selected_candidate.is_some_and(|candidate| candidate.decision == "safe_to_claim") {
        proof_obligations.push("run_claim_gate_before_claim".to_owned());
    }
    if selected_candidate.is_some_and(|candidate| candidate.edit_scope.state == "unknown") {
        proof_obligations.push("resolve_candidate_edit_scope_before_claim".to_owned());
    }
    if selected_candidate.is_some_and(|candidate| {
        candidate.ownership == "self" && candidate.decision == "already_owned"
    }) {
        proof_obligations.push("continue_owned_work_without_reclaiming".to_owned());
    }
    proof_obligations.sort();
    proof_obligations.dedup();

    let candidate_id = selected_candidate.map(|candidate| candidate.id.clone());
    let suggested_command_actions = work_packet_suggested_command_actions(
        candidate_id.as_deref(),
        selected_candidate.map(|candidate| candidate.decision),
        agent_mail,
        rch,
        tracker_integrity,
        false,
    );
    let suggested_commands = work_packet_display_commands(&suggested_command_actions);
    SwarmWorkPacketRecommendedAction {
        action: work_packet_action(
            selected_card.map(|card| card.decision),
            selected_candidate.map(|candidate| candidate.decision),
            selected_candidate.map(|candidate| candidate.ownership),
            agent_mail,
            rch,
            tracker_integrity,
            coordination_degraded,
        ),
        confidence: selected_card.map_or("low", |card| card.confidence),
        safe_to_claim: selected_candidate.map(|candidate| {
            candidate.decision == "safe_to_claim"
                && !agent_mail_blocks_claim(agent_mail)
                && work_packet_rch_allows_claim(rch)
                && tracker_integrity.br_reads_authoritative
                && !coordination_degraded
        }),
        suggested_commands,
        suggested_command_actions,
        candidate_id,
        reasons,
        proof_obligations,
    }
}

fn work_packet_action(
    card_decision: Option<&'static str>,
    candidate_decision: Option<&'static str>,
    candidate_ownership: Option<&'static str>,
    agent_mail: &SwarmWorkPacketAgentMail,
    rch: &SwarmWorkPacketRchProofPosture,
    tracker_integrity: &BeadsIntegrityReport,
    coordination_degraded: bool,
) -> &'static str {
    if agent_mail.status == "semantic_readiness_failed"
        || agent_mail_recovery_is_corrupt(agent_mail)
    {
        return "prefer_static_docs_work";
    }
    if agent_mail_blocks_claim(agent_mail) {
        return "coordinate_before_claim";
    }
    if !tracker_integrity.br_reads_authoritative {
        return if tracker_integrity.requires_candidate_downgrade {
            "blocked_no_action"
        } else {
            "coordinate_before_claim"
        };
    }
    if candidate_ownership == Some("self") && candidate_decision == Some("already_owned") {
        return "continue_owned_work";
    }
    if work_packet_rch_remote_verification_reason(rch).is_some() {
        return "prefer_static_docs_work";
    }
    if coordination_degraded {
        return "coordinate_before_claim";
    }
    match candidate_decision {
        Some("safe_to_claim") => "inspect_and_claim",
        Some("stale_but_reclaimable") => "reopen_stale_work",
        Some(
            "already_owned"
            | "unsafe_due_to_conflict"
            | "stale_review"
            | "coordinate_first"
            | "stale_or_advisory",
        ) => "coordinate_before_claim",
        Some(
            "blocked_by_dependency"
            | "blocked_by_verification"
            | "external_state_required"
            | "release_operator_required"
            | "rollup_only"
            | "blocked_rollup"
            | "blocked"
            | "skip",
        ) => "blocked_no_action",
        _ => match card_decision {
            Some("new_bead_recommended" | "refine_existing_bead") => "inspect_and_claim",
            Some("blocked_by_owner" | "duplicate_rejected" | "reuse_recent_evidence") => {
                "coordinate_before_claim"
            }
            Some("no_action_recommended") => "blocked_no_action",
            _ => "blocked_no_action",
        },
    }
}

fn agent_mail_blocks_claim(agent_mail: &SwarmWorkPacketAgentMail) -> bool {
    agent_mail.status == "semantic_readiness_failed"
        || agent_mail.status == "unavailable"
        || agent_mail.status == "unreachable"
        || agent_mail.reservation_authoritative == Some(false)
        || agent_mail.inbox_authoritative == Some(false)
}

fn agent_mail_claim_blocker_reason(agent_mail: &SwarmWorkPacketAgentMail) -> &'static str {
    if agent_mail.status == "semantic_readiness_failed" {
        AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE
    } else if agent_mail
        .degraded_codes
        .iter()
        .any(|code| code == AGENT_MAIL_UNAVAILABLE_CODE)
    {
        AGENT_MAIL_UNAVAILABLE_CODE
    } else {
        "agent_mail_not_authoritative"
    }
}

fn work_packet_rch_remote_verification_reason(
    rch: &SwarmWorkPacketRchProofPosture,
) -> Option<&'static str> {
    if rch.safe_to_launch_cargo_verification == Some(false) {
        Some("rch_remote_verification_blocked")
    } else if rch.remote_only_required && rch.safe_to_launch_cargo_verification != Some(true) {
        Some("rch_remote_verification_required")
    } else {
        None
    }
}

fn work_packet_rch_allows_claim(rch: &SwarmWorkPacketRchProofPosture) -> bool {
    work_packet_rch_remote_verification_reason(rch).is_none()
}

fn work_packet_display_commands(actions: &[SwarmWorkPacketCommandAction]) -> Vec<String> {
    actions
        .iter()
        .map(|action| action.display_command.clone())
        .collect()
}

fn sort_work_packet_command_actions(actions: &mut Vec<SwarmWorkPacketCommandAction>) {
    actions.sort_by(|left, right| {
        left.display_command
            .cmp(&right.display_command)
            .then_with(|| left.command_id.cmp(right.command_id))
            .then_with(|| left.argv.cmp(&right.argv))
    });
    actions.dedup();
}

fn work_packet_suggested_command_actions(
    candidate_id: Option<&str>,
    candidate_decision: Option<&str>,
    agent_mail: &SwarmWorkPacketAgentMail,
    rch: &SwarmWorkPacketRchProofPosture,
    tracker_integrity: &BeadsIntegrityReport,
    include_mutating_actions: bool,
) -> Vec<SwarmWorkPacketCommandAction> {
    let mut actions = Vec::new();
    if let Some(candidate_id) = candidate_id {
        if tracker_integrity.br_reads_authoritative {
            actions.push(work_packet_command_action(
                "bead_show_candidate",
                format!("br show {candidate_id} --json"),
                &["br", "show", candidate_id, "--json"],
                false,
                "beads",
                "before_claim",
                "Inspect the selected bead before deciding whether to claim it.",
            ));
        } else {
            actions.push(work_packet_command_action(
                "bead_show_candidate_stale_safe",
                format!("br --no-auto-import --allow-stale show {candidate_id} --json"),
                &[
                    "br",
                    "--no-auto-import",
                    "--allow-stale",
                    "show",
                    candidate_id,
                    "--json",
                ],
                false,
                "beads",
                "before_claim",
                "Inspect the selected bead without mutating a stale tracker index.",
            ));
        }
        if tracker_integrity.br_reads_authoritative
            && work_packet_rch_allows_claim(rch)
            && !agent_mail_blocks_claim(agent_mail)
            && candidate_decision == Some("safe_to_claim")
            && include_mutating_actions
        {
            actions.push(work_packet_command_action(
                "bead_claim_candidate",
                format!("br update {candidate_id} --status in_progress --json"),
                &[
                    "br",
                    "update",
                    candidate_id,
                    "--status",
                    "in_progress",
                    "--json",
                ],
                true,
                "beads",
                "after_inspection",
                "Claim the selected bead after safety checks pass.",
            ));
        }
        if include_mutating_actions && agent_mail.status == "semantic_readiness_failed" {
            actions.push(work_packet_command_action(
                "bead_comment_agent_mail_semantic_readiness",
                format!(
                    "br comments add {candidate_id} --message 'agent_mail semantic_readiness=fail; coordinating via beads until repair'"
                ),
                &[
                    "br",
                    "comments",
                    "add",
                    candidate_id,
                    "--message",
                    "agent_mail semantic_readiness=fail; coordinating via beads until repair",
                ],
                true,
                "beads",
                "before_claim",
                "Record that Beads is the coordination fallback while Agent Mail is not authoritative.",
            ));
        }
        if include_mutating_actions && agent_mail_recovery_is_corrupt(agent_mail) {
            actions.push(work_packet_command_action(
                "bead_comment_agent_mail_recovery_corrupt",
                format!(
                    "br comments add {candidate_id} --message 'agent_mail recovery_corrupt archive_corruption; coordinating via beads'"
                ),
                &[
                    "br",
                    "comments",
                    "add",
                    candidate_id,
                    "--message",
                    "agent_mail recovery_corrupt archive_corruption; coordinating via beads",
                ],
                true,
                "beads",
                "before_claim",
                "Record that Beads is the coordination fallback while Agent Mail recovery is corrupt.",
            ));
        }
    }
    if work_packet_rch_topology_recurrence_active(rch) {
        actions.extend(work_packet_rch_topology_recurrence_command_actions());
    }
    if agent_mail
        .degraded_codes
        .iter()
        .any(|code| code == AGENT_MAIL_UNAVAILABLE_CODE)
        && agent_mail.status != "fresh"
        && !agent_mail_recovery_is_corrupt(agent_mail)
    {
        actions.push(agent_mail_snapshot_generate_command_action());
        actions.push(agent_mail_snapshot_retry_work_packet_command_action(
            candidate_id,
        ));
    }
    if !tracker_integrity.br_reads_authoritative {
        actions.push(work_packet_command_action(
            "beads_doctor_no_db",
            "br doctor --json --no-db",
            &["br", "doctor", "--json", "--no-db"],
            false,
            "beads",
            "before_claim",
            "Inspect tracker health without relying on the stale database.",
        ));
    }
    actions.push(work_packet_command_action(
        "swarm_brief_refresh",
        "ee swarm brief --workspace . --json",
        &["ee", "swarm", "brief", "--workspace", ".", "--json"],
        false,
        "ee",
        "before_claim_or_closeout",
        "Refresh the read-only swarm input snapshot before acting.",
    ));
    sort_work_packet_command_actions(&mut actions);
    actions
}

fn work_packet_observed_state_class(
    coordination: &SwarmWorkPacketCoordination,
    rch: &SwarmWorkPacketRchProofPosture,
    degraded: &[SwarmWorkPacketDegradation],
) -> &'static str {
    let agent_mail_degraded = matches!(
        coordination.agent_mail.status,
        "degraded_read_only" | "semantic_readiness_failed" | "unavailable"
    );
    let rch_degraded = matches!(rch.posture, "topology_blocked" | "degraded_capacity");
    if agent_mail_recovery_is_corrupt(&coordination.agent_mail) {
        "agent_mail_recovery_corrupt"
    } else if agent_mail_degraded || rch_degraded {
        "degraded_mail_rch_topology"
    } else if coordination.active_claim_count > 0
        || coordination.file_collision_count > 0
        || coordination.dirty_path_count > 0
    {
        "crowded_checkout"
    } else if degraded.is_empty() {
        "healthy_small_repo"
    } else {
        "unknown"
    }
}

#[must_use]
pub fn verifier_evidence_from_json(value: &Value) -> Vec<SwarmNextActionRecentFirstError> {
    let mut evidence = Vec::new();
    collect_verifier_evidence_items(value, &mut evidence);
    let mut successes = Vec::new();
    collect_verifier_success_items(value, &mut successes);
    successes.sort();
    successes.dedup();
    evidence.retain(|item| !verifier_evidence_superseded_by_success(item, &successes));
    evidence.sort();
    evidence.dedup();
    evidence
}

fn verifier_evidence_from_ledger_blocker(
    run: &RchVerifyRunView,
) -> SwarmNextActionRecentFirstError {
    let local_fallback_refused = run
        .degraded_codes
        .iter()
        .any(|code| code == "rch_verify_local_fallback_refused");
    let code = run
        .degraded_codes
        .first()
        .cloned()
        .unwrap_or_else(|| "rch_verify_known_blocker_active".to_owned());
    let known_blocker = run
        .blocker_fingerprint
        .as_ref()
        .map(|fingerprint| SwarmWorkPacketKnownBlocker {
            code,
            fingerprint: fingerprint.clone(),
            command_hash: Some(run.command_hash.clone()),
            message: Some(
                "Active durable verifier-ledger blocker; avoid duplicate RCH until retry_after or an exact-key successful proof clears it."
                    .to_owned(),
            ),
            remediation_bead: run.remediation_bead.clone(),
            retry_after: run.retry_after.clone(),
            remote_required: run.remote_required,
            local_fallback_refused,
            degraded_codes: run.degraded_codes.clone(),
        });
    SwarmNextActionRecentFirstError {
        file: "rch_verify_ledger".to_owned(),
        line: None,
        command_kind: Some(run.command_kind.clone()),
        command: run.command_text.clone(),
        command_hash: Some(run.command_hash.clone()),
        status: Some(run.status.clone()),
        degraded_codes: run.degraded_codes.clone(),
        source_state_hash: Some(run.source_state_hash.clone()),
        created_at: Some(run.created_at.clone()),
        error_codes: Vec::new(),
        remote_required: Some(run.remote_required),
        local_fallback_refused,
        retry_after: run.retry_after.clone(),
        known_blocker,
        selector_admission_probe: None,
    }
}

fn collect_verifier_evidence_items(
    value: &Value,
    evidence: &mut Vec<SwarmNextActionRecentFirstError>,
) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_verifier_evidence_items(item, evidence);
            }
        }
        Value::Object(object) => {
            if let Some(item) = verifier_evidence_item(value) {
                evidence.push(item);
            }
            for key in ["runs", "proofs", "entries", "ledger", "items"] {
                if let Some(nested) = object.get(key) {
                    collect_verifier_evidence_items(nested, evidence);
                }
            }
        }
        _ => {}
    }
}

fn verifier_evidence_item(value: &Value) -> Option<SwarmNextActionRecentFirstError> {
    let object = value.as_object()?;
    let first = value.get("first_error").or_else(|| value.get("firstError"));
    let file = string_value_from_keys(
        object,
        &["first_error_file", "firstErrorFile", "file", "path"],
    )
    .or_else(|| {
        first
            .and_then(Value::as_object)
            .and_then(|object| object.get("file").or_else(|| object.get("path")))
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
    .map(|path| normalize_remote_repo_path(&path))
    .unwrap_or_default();
    let degraded_codes = string_array_from_keys(
        object,
        &[
            "degraded_codes",
            "degradedCodes",
            "source_state_degraded_codes",
            "sourceStateDegradedCodes",
            "worker_state_degraded_codes",
            "workerStateDegradedCodes",
        ],
    );
    let error_codes = string_array_from_keys(object, &["error_codes", "errorCodes"]);
    let status = string_value_from_keys(object, &["status", "result", "outcome"]);
    let selector_admission_probe = selector_admission_probe_from_evidence_object(object);
    let selector_admission_contradiction = selector_admission_probe
        .as_ref()
        .is_some_and(|probe| probe.workers_vs_selection_contradiction);
    let failure_like = status.as_deref().is_some_and(|status| {
        matches!(
            status,
            "remote_failure"
                | "failed"
                | "failure"
                | "rch_environment_failure"
                | "known_blocker_refused"
                | "environment_blocked"
        )
    }) || !error_codes.is_empty()
        || degraded_codes
            .iter()
            .any(|code| code == "rch_verify_remote_command_failed")
        || degraded_codes_are_environment_blockers(&degraded_codes)
        || selector_admission_contradiction;
    if !failure_like {
        return None;
    }
    let line = value
        .get("first_error_line")
        .or_else(|| value.get("firstErrorLine"))
        .and_then(Value::as_u64)
        .or_else(|| {
            first
                .and_then(Value::as_object)
                .and_then(|object| object.get("line"))
                .and_then(Value::as_u64)
        });
    let local_fallback_refused = degraded_codes
        .iter()
        .any(|code| code == "rch_verify_local_fallback_refused")
        || selector_admission_probe
            .as_ref()
            .is_some_and(|probe| probe.local_fallback_refused);
    let remote_required = bool_value_from_keys(object, &["remote_required", "remoteRequired"])
        .or_else(|| {
            selector_admission_probe
                .as_ref()
                .map(|probe| probe.remote_required)
        });
    let command_hash = string_value_from_keys(object, &["command_hash", "commandHash"]);
    let retry_after = string_value_from_keys(object, &["retry_after", "retryAfter"]);
    let command_kind = string_value_from_keys(object, &["command_kind", "commandKind"]);
    let command = string_value_from_keys(object, &["command_text", "commandText", "command"])
        .or_else(|| command_from_array_field(object, "args"))
        .or_else(|| command_from_array_field(object, "argv"));
    let known_blocker = known_blocker_from_json(
        object,
        command_hash.as_deref(),
        retry_after.as_deref(),
        remote_required,
        local_fallback_refused,
        &degraded_codes,
        &error_codes,
    );
    let source_state_hash =
        string_value_from_keys(object, &["source_state_hash", "sourceStateHash"]);
    let created_at = string_value_from_keys(object, &["created_at", "createdAt"]);
    Some(SwarmNextActionRecentFirstError {
        file,
        line,
        command_kind,
        command,
        command_hash,
        status,
        degraded_codes,
        source_state_hash,
        created_at,
        error_codes,
        remote_required,
        local_fallback_refused,
        retry_after,
        known_blocker,
        selector_admission_probe,
    })
}

fn collect_verifier_success_items(value: &Value, successes: &mut Vec<VerifierSuccessfulProof>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_verifier_success_items(item, successes);
            }
        }
        Value::Object(object) => {
            if let Some(item) = verifier_success_item(value) {
                successes.push(item);
            }
            for key in ["runs", "proofs", "entries", "ledger", "items"] {
                if let Some(nested) = object.get(key) {
                    collect_verifier_success_items(nested, successes);
                }
            }
        }
        _ => {}
    }
}

fn verifier_success_item(value: &Value) -> Option<VerifierSuccessfulProof> {
    let object = value.as_object()?;
    let status = string_value_from_keys(object, &["status", "result", "outcome"])?;
    if !matches!(
        status.as_str(),
        "passed" | "remote_pass" | "pass_without_remote_marker"
    ) {
        return None;
    }
    Some(VerifierSuccessfulProof {
        command_hash: string_value_from_keys(object, &["command_hash", "commandHash"])?,
        source_state_hash: string_value_from_keys(
            object,
            &["source_state_hash", "sourceStateHash"],
        )?,
        created_at: string_value_from_keys(object, &["created_at", "createdAt"]),
    })
}

fn verifier_evidence_superseded_by_success(
    evidence: &SwarmNextActionRecentFirstError,
    successes: &[VerifierSuccessfulProof],
) -> bool {
    let (Some(command_hash), Some(source_state_hash)) = (
        evidence.command_hash.as_deref(),
        evidence.source_state_hash.as_deref(),
    ) else {
        return false;
    };
    successes.iter().any(|success| {
        success.command_hash == command_hash
            && success.source_state_hash == source_state_hash
            && verifier_success_is_later(
                evidence.created_at.as_deref(),
                success.created_at.as_deref(),
            )
    })
}

fn verifier_success_is_later(
    blocker_created_at: Option<&str>,
    success_created_at: Option<&str>,
) -> bool {
    match (blocker_created_at, success_created_at) {
        (Some(blocker_created_at), Some(success_created_at)) => {
            success_created_at >= blocker_created_at
        }
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn verifier_evidence_is_environment_blocked(evidence: &SwarmNextActionRecentFirstError) -> bool {
    evidence.status.as_deref().is_some_and(|status| {
        matches!(
            status,
            "rch_environment_failure" | "known_blocker_refused" | "environment_blocked"
        )
    }) || evidence.error_codes.iter().any(|code| code == "RCH-E327")
        || degraded_codes_are_environment_blockers(&evidence.degraded_codes)
        || evidence
            .selector_admission_probe
            .as_ref()
            .is_some_and(|probe| probe.workers_vs_selection_contradiction)
}

fn degraded_codes_are_environment_blockers(codes: &[String]) -> bool {
    codes.iter().any(|code| {
        matches!(
            code.as_str(),
            "rch_verify_topology_blocked"
                | "rch_verify_local_fallback_refused"
                | "rch_verify_remote_marker_missing"
                | "rch_verify_known_blocker_active"
                | "rch_verify_cargo_path_dependency_version_blocked"
        )
    })
}

fn string_value_from_keys(
    object: &serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter()
        .filter_map(|key| value_from_object_or_fields(object, key))
        .find_map(|value| value.as_str().map(str::to_owned))
        .filter(|value| !value.is_empty())
}

fn bool_value_from_keys(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .filter_map(|key| value_from_object_or_fields(object, key))
        .find_map(Value::as_bool)
}

fn u64_value_from_keys(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .filter_map(|key| value_from_object_or_fields(object, key))
        .find_map(Value::as_u64)
}

fn value_from_object_or_fields<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a Value> {
    object.get(key).or_else(|| {
        object
            .get("fields")
            .and_then(Value::as_object)
            .and_then(|fields| fields.get(key))
    })
}

fn string_array_from_keys(object: &serde_json::Map<String, Value>, keys: &[&str]) -> Vec<String> {
    let mut strings = Vec::new();
    for key in keys {
        let Some(Value::Array(items)) = value_from_object_or_fields(object, key) else {
            continue;
        };
        strings.extend(items.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    strings.sort();
    strings.dedup();
    strings
}

fn selector_admission_probe_from_evidence_object(
    object: &serde_json::Map<String, Value>,
) -> Option<SwarmWorkPacketRchSelectorAdmissionProbe> {
    let probe = value_from_object_or_fields(object, "selector_admission_probe")
        .or_else(|| value_from_object_or_fields(object, "selectorAdmissionProbe"))?
        .as_object()?;
    let schema = string_value_from_keys(probe, &["schema"])?;
    if schema != crate::models::verification::RCH_SELECTOR_ADMISSION_PROBE_SCHEMA_V1 {
        return None;
    }
    let workers_reported = string_array_from_keys(probe, &["workers_reported", "workersReported"]);
    let daemon_workers_reported =
        string_array_from_keys(probe, &["daemon_workers_reported", "daemonWorkersReported"]);
    let workers_reported_count =
        u64_value_from_keys(probe, &["workers_reported_count", "workersReportedCount"])
            .unwrap_or_else(|| u64::try_from(workers_reported.len()).unwrap_or(u64::MAX));
    let daemon_workers_reported_count = u64_value_from_keys(
        probe,
        &[
            "daemon_workers_reported_count",
            "daemonWorkersReportedCount",
        ],
    )
    .unwrap_or_else(|| u64::try_from(daemon_workers_reported.len()).unwrap_or(u64::MAX));

    Some(SwarmWorkPacketRchSelectorAdmissionProbe {
        schema: crate::models::verification::RCH_SELECTOR_ADMISSION_PROBE_SCHEMA_V1,
        status: string_value_from_keys(probe, &["status"]),
        required_runtime: string_value_from_keys(probe, &["required_runtime", "requiredRuntime"]),
        workers_reported,
        daemon_workers_reported,
        workers_reported_count,
        daemon_workers_reported_count,
        selected_worker: string_value_from_keys(probe, &["selected_worker", "selectedWorker"]),
        selection_failure_reason: string_value_from_keys(
            probe,
            &["selection_failure_reason", "selectionFailureReason"],
        ),
        workers_vs_selection_contradiction: bool_value_from_keys(
            probe,
            &[
                "workers_vs_selection_contradiction",
                "workersVsSelectionContradiction",
            ],
        )
        .unwrap_or(false),
        path_normalization_warning: string_value_from_keys(
            probe,
            &["path_normalization_warning", "pathNormalizationWarning"],
        ),
        remote_required: bool_value_from_keys(probe, &["remote_required", "remoteRequired"])
            .unwrap_or(false),
        local_fallback_refused: bool_value_from_keys(
            probe,
            &["local_fallback_refused", "localFallbackRefused"],
        )
        .unwrap_or(false),
        admission_blocker: selector_admission_blocker_from_probe(probe),
    })
}

fn selector_admission_blocker_from_probe(
    probe: &serde_json::Map<String, Value>,
) -> Option<SwarmWorkPacketRchSelectorAdmissionBlocker> {
    let blocker = value_from_object_or_fields(probe, "admission_blocker")
        .or_else(|| value_from_object_or_fields(probe, "admissionBlocker"))?
        .as_object()?;
    let kind = string_value_from_keys(blocker, &["kind"])?;
    let retry_guidance = string_value_from_keys(blocker, &["retry_guidance", "retryGuidance"])?;
    let evidence = string_value_from_keys(blocker, &["evidence"])?;
    Some(SwarmWorkPacketRchSelectorAdmissionBlocker {
        kind,
        retry_guidance,
        evidence,
        active_build_id: u64_value_from_keys(blocker, &["active_build_id", "activeBuildId"]),
        active_command_preview: string_value_from_keys(
            blocker,
            &["active_command_preview", "activeCommandPreview"],
        ),
        active_command_hash: string_value_from_keys(
            blocker,
            &["active_command_hash", "activeCommandHash"],
        ),
        worker_id: string_value_from_keys(blocker, &["worker_id", "workerId"]),
        worker_posture: string_value_from_keys(blocker, &["worker_posture", "workerPosture"]),
        heartbeat_age_secs: u64_value_from_keys(
            blocker,
            &["heartbeat_age_secs", "heartbeatAgeSecs"],
        ),
        progress_age_secs: u64_value_from_keys(blocker, &["progress_age_secs", "progressAgeSecs"]),
        build_age_secs: u64_value_from_keys(blocker, &["build_age_secs", "buildAgeSecs"]),
        slots_owned: u64_value_from_keys(blocker, &["slots_owned", "slotsOwned"]),
        workers_healthy: u64_value_from_keys(blocker, &["workers_healthy", "workersHealthy"]),
        workers_total: u64_value_from_keys(blocker, &["workers_total", "workersTotal"]),
        slots_available: u64_value_from_keys(blocker, &["slots_available", "slotsAvailable"]),
        slots_total: u64_value_from_keys(blocker, &["slots_total", "slotsTotal"]),
        retry_after_hint: string_value_from_keys(blocker, &["retry_after_hint", "retryAfterHint"]),
        next_action: string_value_from_keys(blocker, &["next_action", "nextAction"]),
        owner_escalation: string_value_from_keys(blocker, &["owner_escalation", "ownerEscalation"]),
    })
}

fn command_from_array_field(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let value = value_from_object_or_fields(object, key)?;
    let joined = value
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}

fn known_blocker_from_json(
    object: &serde_json::Map<String, Value>,
    command_hash: Option<&str>,
    retry_after: Option<&str>,
    remote_required: Option<bool>,
    local_fallback_refused: bool,
    degraded_codes: &[String],
    error_codes: &[String],
) -> Option<SwarmWorkPacketKnownBlocker> {
    let known_blocker = value_from_object_or_fields(object, "known_blocker")
        .or_else(|| value_from_object_or_fields(object, "knownBlocker"))
        .and_then(Value::as_object);
    if known_blocker.is_none()
        && error_codes.is_empty()
        && !local_fallback_refused
        && !degraded_codes_are_environment_blockers(degraded_codes)
    {
        return None;
    }

    let retry_after = known_blocker
        .and_then(|known_blocker| {
            string_value_from_keys(known_blocker, &["retry_after", "retryAfter"])
        })
        .or_else(|| retry_after.map(str::to_owned));
    let command_hash = known_blocker
        .and_then(|known_blocker| {
            string_value_from_keys(known_blocker, &["command_hash", "commandHash"])
        })
        .or_else(|| command_hash.map(str::to_owned));
    let degraded_codes = known_blocker
        .map(|known_blocker| {
            string_array_from_keys(known_blocker, &["degraded_codes", "degradedCodes"])
        })
        .unwrap_or_default()
        .into_iter()
        .chain(degraded_codes.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let code = known_blocker
        .and_then(|known_blocker| {
            string_value_from_keys(known_blocker, &["code", "blocker_kind", "blockerKind"])
        })
        .or_else(|| error_codes.first().cloned())
        .or_else(|| degraded_codes.first().cloned())
        .unwrap_or_else(|| "known_blocker".to_owned());
    let fingerprint = known_blocker
        .and_then(|known_blocker| {
            string_value_from_keys(
                known_blocker,
                &["blocker_fingerprint", "blockerFingerprint", "fingerprint"],
            )
        })
        .or_else(|| string_value_from_keys(object, &["blocker_fingerprint", "blockerFingerprint"]))
        .unwrap_or_else(|| {
            synthesized_known_blocker_fingerprint(
                &code,
                command_hash.as_deref(),
                &degraded_codes,
                error_codes,
            )
        });
    Some(SwarmWorkPacketKnownBlocker {
        code,
        fingerprint,
        command_hash,
        message: known_blocker.and_then(|known_blocker| {
            string_value_from_keys(known_blocker, &["message", "summary"])
        }),
        remediation_bead: known_blocker
            .and_then(|known_blocker| {
                string_value_from_keys(known_blocker, &["remediation_bead", "remediationBead"])
            })
            .or_else(|| string_value_from_keys(object, &["remediation_bead", "remediationBead"]))
            .or_else(|| {
                error_codes
                    .iter()
                    .any(|code| code == "RCH-E327")
                    .then(|| "bd-17c65.10.17.1.2".to_owned())
            }),
        retry_after,
        remote_required: known_blocker
            .and_then(|known_blocker| {
                bool_value_from_keys(known_blocker, &["remote_required", "remoteRequired"])
            })
            .or(remote_required)
            .unwrap_or(local_fallback_refused),
        local_fallback_refused: known_blocker
            .and_then(|known_blocker| {
                bool_value_from_keys(
                    known_blocker,
                    &["local_fallback_refused", "localFallbackRefused"],
                )
            })
            .unwrap_or(local_fallback_refused),
        degraded_codes,
    })
}

fn synthesized_known_blocker_fingerprint(
    code: &str,
    command_hash: Option<&str>,
    degraded_codes: &[String],
    error_codes: &[String],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ee.rch.known_blocker.v1\0");
    hasher.update(code.as_bytes());
    hasher.update(b"\0");
    hasher.update(command_hash.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(degraded_codes.join(",").as_bytes());
    hasher.update(b"\0");
    hasher.update(error_codes.join(",").as_bytes());
    format!("sha256:{}", finalized_sha256_hex(hasher))
}

fn finalized_sha256_hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn normalize_remote_repo_path(path: &str) -> String {
    path.strip_prefix("/data/projects/eidetic_engine_cli/")
        .unwrap_or(path)
        .to_owned()
}

impl SwarmNextActionDegradation {
    fn from_brief(degradation: &SwarmBriefDegradation) -> Self {
        Self {
            code: degradation.code.clone(),
            source: degradation.source.as_str().to_owned(),
            severity: degradation.severity,
            message: degradation.message.clone(),
            repair: degradation.repair.clone(),
        }
    }
}

fn candidates_from_brief(
    brief: &SwarmBriefReport,
    blocked_by_compile_health: bool,
) -> Vec<SwarmNextActionCandidate> {
    let mut candidates = Vec::new();
    if let Some(bv) = &brief.bv {
        for pick in &bv.top_picks {
            let bead = brief
                .beads
                .ready
                .iter()
                .chain(brief.beads.in_progress.iter())
                .chain(brief.beads.blocked.iter())
                .find(|bead| bead.id == pick.id);
            candidates.push(SwarmNextActionCandidate {
                id: pick.id.clone(),
                title: pick.title.clone(),
                source: "bv_top_pick",
                score_milli: pick.score_milli,
                status: bead.map_or_else(|| "unknown".to_owned(), |bead| bead.status.clone()),
                priority: bead.and_then(|bead| bead.priority),
                issue_type: bead.and_then(|bead| bead.issue_type.clone()),
                assignee: bead.and_then(|bead| bead.assignee.clone()),
                blocked_by: pick.blocked_by.clone(),
                blocked_by_compile_health,
                action_hint: pick
                    .action_hint
                    .clone()
                    .unwrap_or_else(|| "inspect_and_reserve_before_editing".to_owned()),
            });
        }
    }
    for bead in &brief.beads.ready {
        candidates.push(SwarmNextActionCandidate {
            id: bead.id.clone(),
            title: bead.title.clone(),
            source: "beads_ready",
            score_milli: None,
            status: bead.status.clone(),
            priority: bead.priority,
            issue_type: bead.issue_type.clone(),
            assignee: bead.assignee.clone(),
            blocked_by: Vec::new(),
            blocked_by_compile_health,
            action_hint: "reserve_files_and_start_smallest_useful_slice".to_owned(),
        });
    }
    candidates
}

fn candidate_source_rank(source: &str) -> u8 {
    match source {
        "bv_top_pick" => 0,
        "beads_ready" => 1,
        _ => 2,
    }
}

fn stale_work_proposals_from_brief(
    brief: &SwarmBriefReport,
) -> Vec<SwarmNextActionStaleWorkProposal> {
    let agent_mail_degraded = source_has_degradation(brief, SwarmBriefSourceKind::AgentMail);
    let beads_degraded = source_has_degradation(brief, SwarmBriefSourceKind::Beads);
    let mut proposals = brief
        .beads
        .in_progress
        .iter()
        .map(|bead| stale_work_proposal_for_bead(brief, bead, agent_mail_degraded, beads_degraded))
        .collect::<Vec<_>>();
    proposals.sort();
    proposals.dedup();
    proposals
}

fn source_has_degradation(brief: &SwarmBriefReport, source: SwarmBriefSourceKind) -> bool {
    brief
        .degraded
        .iter()
        .any(|degradation| degradation.source == source)
}

fn stale_work_proposal_for_bead(
    brief: &SwarmBriefReport,
    bead: &SwarmBriefBead,
    agent_mail_degraded: bool,
    beads_degraded: bool,
) -> SwarmNextActionStaleWorkProposal {
    let matching_reservation = matching_reservation_for_in_progress_bead(brief, bead);
    let matching_commit = matching_recent_commit_for_bead(brief, bead);
    let matching_thread = matching_thread_for_bead(brief, bead);
    let blocked_by = bv_blockers_for_bead(brief, bead);

    let mut evidence = BTreeSet::new();
    evidence.insert(format!("status:{}", bead.status));
    evidence.insert(format!("source_bucket:{}", bead.source_bucket));
    if let Some(priority) = bead.priority {
        evidence.insert(format!("priority:{priority}"));
    }
    match &bead.assignee {
        Some(assignee) => {
            evidence.insert(format!("assignee_present:{assignee}"));
        }
        None => {
            evidence.insert("assignee_missing".to_owned());
        }
    }

    if let Some(reservation) = matching_reservation {
        evidence.insert(format!(
            "active_reservation_holder:{}:{}",
            reservation.holder, reservation.path_pattern
        ));
    } else {
        evidence.insert("no_matching_active_reservation".to_owned());
    }

    if let Some(commit) = matching_commit {
        evidence.insert(format!("recent_commit_mentions_bead:{}", commit.hash));
    } else {
        evidence.insert("no_recent_commit_mentions_bead".to_owned());
    }

    if let Some(thread) = matching_thread {
        evidence.insert(format!("mail_thread_mentions_bead:{}", thread.thread_id));
    } else {
        evidence.insert("no_mail_thread_mentions_bead".to_owned());
    }

    if !blocked_by.is_empty() {
        evidence.insert(format!("blocked_by:{}", blocked_by.join(",")));
    }

    let mut caveats = BTreeSet::new();
    if agent_mail_degraded {
        caveats.insert("agent_mail_unavailable_not_stale_evidence".to_owned());
    }
    if beads_degraded {
        caveats.insert("beads_tracker_degraded_timestamps_may_be_stale".to_owned());
    }
    if bead.assignee.is_none() {
        caveats.insert("missing_assignee_reduces_contactability".to_owned());
    }
    if !blocked_by.is_empty() {
        caveats.insert("blocked_dependencies_require_parent_check_before_reopen".to_owned());
    }

    let has_active_signal =
        matching_reservation.is_some() || matching_commit.is_some() || matching_thread.is_some();
    let stale_signal_count = [
        matching_reservation.is_none(),
        matching_commit.is_none(),
        matching_thread.is_none(),
        bead.assignee.is_none(),
    ]
    .into_iter()
    .filter(|signal| *signal)
    .count();

    let (decision, confidence) = if has_active_signal {
        ("leaveAloneActive", "high")
    } else if agent_mail_degraded || beads_degraded || !blocked_by.is_empty() {
        ("contactSuggested", "low")
    } else if stale_signal_count >= 3 {
        ("reopenSuggested", "medium")
    } else {
        ("contactSuggested", "medium")
    };

    SwarmNextActionStaleWorkProposal {
        bead_id: bead.id.clone(),
        title: bead.title.clone(),
        assignee: bead.assignee.clone(),
        decision,
        confidence,
        evidence: evidence.into_iter().collect(),
        caveats: caveats.into_iter().collect(),
        suggested_commands: stale_work_suggested_commands(bead, decision),
    }
}

fn matching_reservation_for_in_progress_bead<'a>(
    brief: &'a SwarmBriefReport,
    bead: &SwarmBriefBead,
) -> Option<&'a SwarmBriefFileReservation> {
    let assignee = bead.assignee.as_deref()?;
    brief
        .file_reservations
        .iter()
        .find(|reservation| reservation.exclusive && reservation.holder == assignee)
}

fn matching_recent_commit_for_bead<'a>(
    brief: &'a SwarmBriefReport,
    bead: &SwarmBriefBead,
) -> Option<&'a SwarmBriefCommit> {
    brief
        .recent_commits
        .iter()
        .find(|commit| text_mentions_bead(&commit.subject, &bead.id))
}

fn matching_thread_for_bead<'a>(
    brief: &'a SwarmBriefReport,
    bead: &SwarmBriefBead,
) -> Option<&'a SwarmBriefThreadSummary> {
    brief.threads.iter().find(|thread| {
        text_mentions_bead(&thread.thread_id, &bead.id)
            || thread
                .subject
                .as_deref()
                .is_some_and(|subject| text_mentions_bead(subject, &bead.id))
    })
}

fn bv_blockers_for_bead(brief: &SwarmBriefReport, bead: &SwarmBriefBead) -> Vec<String> {
    let mut blockers = brief
        .bv
        .as_ref()
        .and_then(|summary| summary.top_picks.iter().find(|pick| pick.id == bead.id))
        .map_or_else(Vec::new, |pick| pick.blocked_by.clone());
    blockers.sort();
    blockers.dedup();
    blockers
}

fn text_mentions_bead(text: &str, bead_id: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '.'))
        .any(|token| token == bead_id)
}

fn stale_work_suggested_commands(bead: &SwarmBriefBead, decision: &'static str) -> Vec<String> {
    match decision {
        "reopenSuggested" => vec![
            format!("br show {} --json", bead.id),
            format!("br update {} --status open --json", bead.id),
        ],
        "contactSuggested" => vec![
            format!("br show {} --json", bead.id),
            format!("br update {} --status in_progress --json", bead.id),
        ],
        "leaveAloneActive" => vec![format!("br show {} --json", bead.id)],
        _ => Vec::new(),
    }
}

fn recommendation_cards_from_snapshot(
    snapshot: &SwarmNextActionSnapshot,
) -> Vec<SwarmNextActionRecommendationCard> {
    if snapshot.candidates.is_empty() {
        return no_action_recommendation_cards(snapshot);
    }

    let mut candidate_counts = BTreeMap::<&str, usize>::new();
    let mut candidate_title_counts = BTreeMap::<String, usize>::new();
    for candidate in &snapshot.candidates {
        *candidate_counts.entry(candidate.id.as_str()).or_default() += 1;
        *candidate_title_counts
            .entry(candidate_title_overlap_key(&candidate.title))
            .or_default() += 1;
    }

    let caveats = recommendation_evidence_caveats(snapshot);
    let has_compile_owner_blocker = snapshot
        .compile_health
        .blockers
        .iter()
        .any(|blocker| blocker.owner_agent.is_some());
    let reusable_verifier_evidence = reusable_verifier_evidence_for_snapshot(snapshot);
    let mut ranked_cards = snapshot
        .candidates
        .iter()
        .map(|candidate| {
            let duplicate_reason = duplicate_reason_for_candidate(
                candidate,
                &candidate_counts,
                &candidate_title_counts,
            );
            let duplicate = duplicate_reason.is_some();
            let blocked_by_owner = candidate.assignee.is_some()
                || (candidate.blocked_by_compile_health && has_compile_owner_blocker);
            let has_reusable_verifier_evidence =
                candidate.blocked_by_compile_health && !reusable_verifier_evidence.is_empty();
            let rank_milli =
                recommendation_rank_milli(candidate, duplicate, blocked_by_owner, &caveats);
            let card = recommendation_card_for_candidate(
                candidate,
                duplicate_reason,
                blocked_by_owner,
                has_reusable_verifier_evidence,
                rank_milli,
                &caveats,
                &reusable_verifier_evidence,
            );
            (rank_milli, card)
        })
        .collect::<Vec<_>>();
    ranked_cards.sort_by(|(left_rank, left), (right_rank, right)| {
        recommendation_card_sort_key(*right_rank, right)
            .cmp(&recommendation_card_sort_key(*left_rank, left))
    });
    let mut cards = ranked_cards
        .into_iter()
        .map(|(_, card)| card)
        .collect::<Vec<_>>();
    cards.dedup();
    cards
}

fn candidate_title_overlap_key(title: &str) -> String {
    title
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.'))
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn duplicate_reason_for_candidate(
    candidate: &SwarmNextActionCandidate,
    candidate_counts: &BTreeMap<&str, usize>,
    candidate_title_counts: &BTreeMap<String, usize>,
) -> Option<&'static str> {
    if candidate_counts
        .get(candidate.id.as_str())
        .copied()
        .unwrap_or(1)
        > 1
    {
        return Some("candidate_id_already_present");
    }
    if candidate_title_counts
        .get(&candidate_title_overlap_key(&candidate.title))
        .copied()
        .unwrap_or(1)
        > 1
    {
        return Some("candidate_title_already_present");
    }
    None
}

fn recommendation_card_sort_key(
    rank_milli: i64,
    card: &SwarmNextActionRecommendationCard,
) -> (
    i64,
    i64,
    std::cmp::Reverse<String>,
    std::cmp::Reverse<String>,
) {
    (
        rank_milli,
        card.score_inputs
            .iter()
            .find(|input| input.name == "priority")
            .and_then(|input| input.value.parse::<i64>().ok())
            .map_or(0, |priority| -priority),
        std::cmp::Reverse(card.candidate_id.clone().unwrap_or_default()),
        std::cmp::Reverse(card.candidate_summary.clone()),
    )
}

fn no_action_recommendation_cards(
    snapshot: &SwarmNextActionSnapshot,
) -> Vec<SwarmNextActionRecommendationCard> {
    if snapshot.degraded.is_empty() {
        return Vec::new();
    }
    vec![SwarmNextActionRecommendationCard {
        card_id: "no_action_recommended:evidence_unavailable".to_owned(),
        candidate_id: None,
        candidate_source: "evidence_providers",
        candidate_summary:
            "No safe recommendation because selected evidence providers are degraded.".to_owned(),
        decision: "no_action_recommended",
        confidence: "low",
        score_inputs: Vec::new(),
        suggested_reservations: Vec::new(),
        do_not_take_because: vec!["selected_evidence_providers_are_degraded".to_owned()],
        overlap: SwarmNextActionOverlapDecision {
            decision: "no_action_recommended",
            queries: Vec::new(),
            matched_existing_beads: Vec::new(),
            rejected_duplicate_reason: None,
            selected_relation: "none",
        },
        proof_obligations: vec!["repair_degraded_sources_before_creating_tracker_work".to_owned()],
        evidence_caveats: recommendation_evidence_caveats(snapshot),
        fallback_decision: Some("repair_evidence_providers"),
    }]
}

fn recommendation_card_for_candidate(
    candidate: &SwarmNextActionCandidate,
    duplicate_reason: Option<&'static str>,
    blocked_by_owner: bool,
    has_reusable_verifier_evidence: bool,
    rank_milli: i64,
    evidence_caveats: &[String],
    reusable_verifier_evidence: &[String],
) -> SwarmNextActionRecommendationCard {
    let decision = if duplicate_reason.is_some() {
        "duplicate_rejected"
    } else if blocked_by_owner {
        "blocked_by_owner"
    } else if candidate_is_rollup(candidate) {
        "blocked_rollup"
    } else if has_reusable_verifier_evidence {
        "reuse_recent_evidence"
    } else if candidate.status == "unknown" {
        "new_bead_recommended"
    } else {
        "refine_existing_bead"
    };
    let fallback_decision = match decision {
        "duplicate_rejected" => Some("refine_existing_bead"),
        "blocked_by_owner" => Some("message_owner_before_editing"),
        "blocked_rollup" => Some("choose_concrete_child_bead"),
        "reuse_recent_evidence" => Some("prefer_static_or_non_cargo_work"),
        _ => None,
    };

    SwarmNextActionRecommendationCard {
        card_id: format!("{decision}:{}", candidate.id),
        candidate_id: Some(candidate.id.clone()),
        candidate_source: candidate.source,
        candidate_summary: candidate.title.clone(),
        decision,
        confidence: recommendation_confidence(candidate, decision, evidence_caveats),
        score_inputs: recommendation_score_inputs(candidate, rank_milli),
        suggested_reservations: suggested_reservations_for_candidate(candidate, decision),
        do_not_take_because: do_not_take_reasons_for_candidate(
            candidate,
            decision,
            duplicate_reason.is_some(),
            blocked_by_owner,
            evidence_caveats,
            reusable_verifier_evidence,
        ),
        overlap: overlap_decision_for_candidate(candidate, decision, duplicate_reason),
        proof_obligations: recommendation_proof_obligations(candidate, decision),
        evidence_caveats: evidence_caveats.to_vec(),
        fallback_decision,
    }
}

fn overlap_decision_for_candidate(
    candidate: &SwarmNextActionCandidate,
    decision: &'static str,
    duplicate_reason: Option<&'static str>,
) -> SwarmNextActionOverlapDecision {
    let mut matched_existing_beads = Vec::new();
    if candidate.status != "unknown" {
        matched_existing_beads.push(candidate.id.clone());
    }
    matched_existing_beads.extend(candidate.blocked_by.iter().cloned());
    matched_existing_beads.sort();
    matched_existing_beads.dedup();

    let mut queries = vec![
        format!("bead_id:{}", candidate.id),
        format!("source:{}", candidate.source),
        format!("title:{}", candidate.title),
    ];
    queries.sort();

    SwarmNextActionOverlapDecision {
        decision,
        queries,
        matched_existing_beads,
        rejected_duplicate_reason: duplicate_reason,
        selected_relation: match decision {
            "new_bead_recommended" => "new_child",
            "duplicate_rejected" | "refine_existing_bead" => "existing_bead",
            "blocked_by_owner" => "owner_coordination_required",
            "blocked_rollup" => "rollup_not_claimable",
            _ => "none",
        },
    }
}

fn candidate_is_rollup(candidate: &SwarmNextActionCandidate) -> bool {
    if let Some(issue_type) = &candidate.issue_type {
        let normalized = issue_type.trim().to_ascii_lowercase();
        if matches!(normalized.as_str(), "epic" | "theme" | "rollup") {
            return true;
        }
    }
    let title = candidate.title.to_ascii_lowercase();
    title.starts_with("[theme]") || title.starts_with("[epic]")
}

fn recommendation_rank_milli(
    candidate: &SwarmNextActionCandidate,
    duplicate: bool,
    blocked_by_owner: bool,
    evidence_caveats: &[String],
) -> i64 {
    let source_bonus = match candidate.source {
        "bv_top_pick" => 250,
        "beads_ready" => 150,
        _ => 0,
    };
    let priority_bonus = candidate
        .priority
        .map_or(0, |priority| (6_i64.saturating_sub(priority)).max(0) * 75);
    let mut score = i64::from(candidate.score_milli.unwrap_or(500)) + source_bonus + priority_bonus;

    score -= i64::try_from(candidate.blocked_by.len()).unwrap_or(i64::MAX / 100) * 100;
    if candidate.blocked_by_compile_health {
        score -= 350;
    }
    if candidate.assignee.is_some() {
        score -= 400;
    }
    if duplicate {
        score -= 800;
    }
    if blocked_by_owner {
        score -= 500;
    }
    if candidate_is_rollup(candidate) {
        score -= 1_000;
    }
    score -= i64::try_from(evidence_caveats.len()).unwrap_or(i64::MAX / 25) * 25;
    score
}

fn recommendation_score_inputs(
    candidate: &SwarmNextActionCandidate,
    rank_milli: i64,
) -> Vec<SwarmNextActionScoreInput> {
    let mut inputs = vec![
        SwarmNextActionScoreInput {
            name: "rank_milli",
            value: rank_milli.to_string(),
        },
        SwarmNextActionScoreInput {
            name: "source_rank",
            value: candidate_source_rank(candidate.source).to_string(),
        },
        SwarmNextActionScoreInput {
            name: "status",
            value: candidate.status.clone(),
        },
        SwarmNextActionScoreInput {
            name: "blocked_by_compile_health",
            value: candidate.blocked_by_compile_health.to_string(),
        },
        SwarmNextActionScoreInput {
            name: "blocked_by_count",
            value: candidate.blocked_by.len().to_string(),
        },
    ];
    if let Some(score_milli) = candidate.score_milli {
        inputs.push(SwarmNextActionScoreInput {
            name: "bv_score_milli",
            value: score_milli.to_string(),
        });
    }
    if let Some(priority) = candidate.priority {
        inputs.push(SwarmNextActionScoreInput {
            name: "priority",
            value: priority.to_string(),
        });
    }
    inputs.sort();
    inputs
}

fn suggested_reservations_for_candidate(
    candidate: &SwarmNextActionCandidate,
    decision: &'static str,
) -> Vec<SwarmNextActionSuggestedReservation> {
    if matches!(
        decision,
        "duplicate_rejected" | "blocked_by_owner" | "reuse_recent_evidence" | "blocked_rollup"
    ) {
        return Vec::new();
    }

    let mut reservations = BTreeMap::<String, &'static str>::new();
    reservations.insert(
        ".beads/issues.jsonl".to_owned(),
        "claim_and_close_tracker_state",
    );

    let title = candidate.title.to_ascii_lowercase();
    if title.contains("swarm next-action") || title.contains("next-action") {
        reservations.insert(
            "src/core/swarm_next_action.rs".to_owned(),
            "next_action_ranking_surface",
        );
        reservations.insert(
            "docs/schemas/ee.swarm_next_action.v1.json".to_owned(),
            "next_action_schema_surface",
        );
    }
    if title.contains("claim-gate")
        || title.contains("work-packet")
        || title.contains("work packet")
    {
        reservations.insert(
            "src/core/swarm_next_action.rs".to_owned(),
            "swarm_claim_gate_surface",
        );
    }
    if title.contains("insights") {
        reservations.insert("src/cli/insights/mod.rs".to_owned(), "insights_surface");
    }
    if title.contains("[cli]") || title.contains(" cli") || title.contains("command") {
        reservations.insert("src/cli/**".to_owned(), "cli_surface");
    }
    if title.contains("[docs]")
        || title.contains("docs")
        || title.contains("document")
        || title.contains("readme")
    {
        reservations.insert("README.md".to_owned(), "documentation_surface");
        reservations.insert("docs/**".to_owned(), "documentation_surface");
    }
    if title.contains("[e2e]")
        || title.contains("e2e")
        || title.contains("test")
        || title.contains("golden")
        || title.contains("contract")
    {
        reservations.insert("tests/**".to_owned(), "test_surface");
    }
    if title.contains("pack-quality") || title.contains("eval") {
        reservations.insert("src/eval/**".to_owned(), "evaluation_surface");
        reservations.insert(
            "tests/fixtures/eval/**".to_owned(),
            "evaluation_fixture_surface",
        );
    }
    if title.contains("support-bundle") || title.contains("support bundle") {
        reservations.insert(
            "src/core/support_bundle.rs".to_owned(),
            "support_bundle_surface",
        );
    }
    if title.contains("db") || title.contains("sqlmodel") {
        reservations.insert("src/db/**".to_owned(), "storage_schema_surface");
    }
    if title.contains("policy") || title.contains("redaction") || title.contains("trust") {
        reservations.insert("src/policy/**".to_owned(), "policy_surface");
        reservations.insert("src/models/**".to_owned(), "domain_model_surface");
    }
    if title.contains("search") || title.contains("index") || title.contains("embed") {
        reservations.insert("src/search/**".to_owned(), "search_index_surface");
    }
    if title.contains("pack") || title.contains("context") {
        reservations.insert("src/pack/**".to_owned(), "context_pack_surface");
    }

    reservations
        .into_iter()
        .map(
            |(path_pattern, reason)| SwarmNextActionSuggestedReservation {
                path_pattern,
                exclusive: true,
                reason,
            },
        )
        .collect()
}

fn do_not_take_reasons_for_candidate(
    candidate: &SwarmNextActionCandidate,
    decision: &'static str,
    duplicate: bool,
    blocked_by_owner: bool,
    evidence_caveats: &[String],
    reusable_verifier_evidence: &[String],
) -> Vec<String> {
    let mut reasons = BTreeSet::new();
    if duplicate {
        reasons.insert("candidate_already_appears_in_multiple_sources".to_owned());
    }
    if let Some(assignee) = &candidate.assignee {
        reasons.insert(format!("candidate_assigned_to:{assignee}"));
    }
    if !matches!(candidate.status.as_str(), "open" | "unknown") {
        reasons.insert(format!("candidate_status:{}", candidate.status));
    }
    if blocked_by_owner {
        reasons.insert("active_owner_or_compile_health_blocker_present".to_owned());
    }
    if !candidate.blocked_by.is_empty() {
        reasons.insert(format!("blocked_by:{}", candidate.blocked_by.join(",")));
    }
    if candidate.blocked_by_compile_health {
        reasons.insert("dirty_compile_health_blocks_rch".to_owned());
    }
    if candidate_is_rollup(candidate) {
        if let Some(issue_type) = &candidate.issue_type {
            reasons.insert(format!("candidate_issue_type:{issue_type}"));
        }
        reasons.insert("rollup_candidate_not_claimable".to_owned());
        reasons.insert("claim_concrete_child_bead_instead".to_owned());
    }
    if matches!(
        decision,
        "duplicate_rejected" | "blocked_by_owner" | "blocked_rollup"
    ) {
        reasons.extend(evidence_caveats.iter().cloned());
    }
    if decision == "reuse_recent_evidence" {
        reasons.insert("recent_verifier_evidence_available".to_owned());
        reasons.extend(reusable_verifier_evidence.iter().cloned());
    }
    reasons.into_iter().collect()
}

fn recommendation_proof_obligations(
    candidate: &SwarmNextActionCandidate,
    decision: &'static str,
) -> Vec<String> {
    let mut obligations = BTreeSet::from([
        "record_overlap_decision_in_closeout".to_owned(),
        "reserve_files_before_editing".to_owned(),
        "use_rch_for_cargo_verification".to_owned(),
    ]);
    if candidate.source == "bv_top_pick" {
        obligations.insert("preserve_bv_reasoning_in_beads_comment".to_owned());
    }
    if candidate.blocked_by_compile_health || decision == "blocked_by_owner" {
        obligations.insert("coordinate_compile_health_blocker_before_rch".to_owned());
    }
    if decision == "new_bead_recommended" {
        obligations.insert("search_existing_beads_before_creation".to_owned());
    }
    if decision == "reuse_recent_evidence" {
        obligations.insert("record_reused_verification_hash_in_closeout".to_owned());
        obligations.insert("avoid_duplicate_rch_until_source_changes".to_owned());
    }
    if decision == "blocked_rollup" {
        obligations.insert("inspect_claimable_child_bead_before_any_claim".to_owned());
        obligations.insert("do_not_claim_epic_or_theme_rollup".to_owned());
    }
    obligations.into_iter().collect()
}

fn reusable_verifier_evidence_for_snapshot(snapshot: &SwarmNextActionSnapshot) -> Vec<String> {
    let mut evidence = BTreeSet::new();
    for blocker in &snapshot.compile_health.blockers {
        let Some(first_error) = &blocker.recent_first_error else {
            continue;
        };
        evidence.insert(format!("recent_verifier_path:{}", blocker.path));
        evidence.insert(format!("recent_verifier_reason:{}", blocker.reason));
        if let Some(status) = &first_error.status {
            evidence.insert(format!("recent_verifier_status:{status}"));
        }
        if let Some(hash) = &first_error.command_hash {
            evidence.insert(format!("recent_verifier_command_hash:{hash}"));
        }
        for kind in &blocker.affected_command_kinds {
            evidence.insert(format!("recent_verifier_command_kind:{kind}"));
        }
        if let Some(command) = &first_error.command
            && let Some(target) = cargo_test_target_from_command(command)
        {
            evidence.insert(format!("recent_verifier_command_target:{target}"));
        }
    }
    evidence.into_iter().collect()
}

fn cargo_test_target_from_command(command: &str) -> Option<String> {
    let words = command.split_whitespace().collect::<Vec<_>>();
    let cargo_index = words.iter().position(|word| *word == "cargo")?;
    if words.get(cargo_index + 1).copied() != Some("test") {
        return None;
    }

    let mut index = cargo_index + 2;
    while index < words.len() {
        match words[index] {
            "--" => break,
            "--lib" => return Some("--lib".to_owned()),
            "--package" | "--test" | "-p" => {
                let flag = words[index];
                let value = words.get(index + 1)?;
                return Some(format!("{flag}:{value}"));
            }
            token if !token.starts_with('-') => return Some(token.to_owned()),
            _ => index += 1,
        }
    }
    Some("--workspace".to_owned())
}

fn recommendation_evidence_caveats(snapshot: &SwarmNextActionSnapshot) -> Vec<String> {
    let mut caveats = BTreeSet::new();
    if snapshot.checkout.dirty_path_count > 0 {
        caveats.insert(format!(
            "dirty_checkout_paths:{}",
            snapshot.checkout.dirty_path_count
        ));
    }
    match snapshot.compile_health.safe_to_launch_rch {
        Some(false) => {
            caveats.insert("compile_health_blocks_rch".to_owned());
        }
        None => {
            caveats.insert("compile_health_uncertain".to_owned());
        }
        Some(true) => {}
    }
    if snapshot.verification.remote_only_required
        && snapshot.verification.remote_only_safe == Some(false)
    {
        caveats.insert("remote_only_rch_not_safe".to_owned());
    }
    if snapshot.verification.head_of_line_blocked() == Some(true) {
        caveats.insert("rch_head_of_line_blocked".to_owned());
    }
    if snapshot
        .verification
        .suspected_orphaned_queued_verifier_count()
        .is_some_and(|count| count > 0)
    {
        caveats.insert("rch_orphaned_queue_possible".to_owned());
    }
    for degradation in &snapshot.degraded {
        caveats.insert(format!(
            "degraded:{}:{}",
            degradation.source, degradation.code
        ));
    }
    caveats.into_iter().collect()
}

fn recommendation_confidence(
    candidate: &SwarmNextActionCandidate,
    decision: &'static str,
    evidence_caveats: &[String],
) -> &'static str {
    if matches!(
        decision,
        "duplicate_rejected" | "blocked_by_owner" | "blocked_rollup" | "no_action_recommended"
    ) || candidate.blocked_by_compile_health
    {
        return "low";
    }
    if !evidence_caveats.is_empty() || candidate.score_milli.is_some_and(|score| score < 500) {
        return "medium";
    }
    if candidate.score_milli.is_some_and(|score| score >= 700)
        || candidate.priority.is_some_and(|priority| priority <= 2)
    {
        return "high";
    }
    "medium"
}

fn compile_health_summary(
    brief: &SwarmBriefReport,
    verifier_evidence: &[SwarmNextActionRecentFirstError],
) -> SwarmNextActionCompileHealthSummary {
    let mut evidence_by_path: BTreeMap<String, Vec<SwarmNextActionRecentFirstError>> =
        BTreeMap::new();
    for evidence in verifier_evidence {
        evidence_by_path
            .entry(evidence.file.clone())
            .or_default()
            .push(evidence.clone());
    }
    let mut blockers = brief
        .dirty_files
        .iter()
        .filter(|file| is_compile_critical_path(&file.path))
        .map(|file| {
            compile_health_blocker_for_path(
                &file.path,
                &brief.file_reservations,
                evidence_by_path.get(&file.path).map(Vec::as_slice),
            )
        })
        .collect::<Vec<_>>();
    blockers.sort();
    blockers.dedup();

    let safe_to_launch_rch = if blockers.iter().any(|blocker| blocker.severity == "high") {
        Some(false)
    } else if blockers.is_empty() {
        Some(true)
    } else {
        None
    };

    let recommended_alternative_work = match safe_to_launch_rch {
        Some(true) => vec!["launch_rch_when_other_verification_inputs_are_ready".to_owned()],
        Some(false) => vec![
            "message_compile_blocker_owner_before_rch".to_owned(),
            "prefer_static_or_non_cargo_work".to_owned(),
        ],
        None => vec![
            "prefer_static_or_non_cargo_work".to_owned(),
            "collect_or_refresh_compile_health_evidence".to_owned(),
        ],
    };

    SwarmNextActionCompileHealthSummary {
        safe_to_launch_rch,
        blocker_count: blockers.len(),
        blockers,
        recommended_alternative_work,
    }
}

fn compile_health_blocker_for_path(
    path: &str,
    reservations: &[SwarmBriefFileReservation],
    verifier_evidence: Option<&[SwarmNextActionRecentFirstError]>,
) -> SwarmNextActionCompileHealthBlocker {
    let owner = reservations
        .iter()
        .filter(|reservation| reservation.exclusive)
        .find(|reservation| path_matches_pattern(path, &reservation.path_pattern));
    let recent_first_error = verifier_evidence.and_then(|items| items.first().cloned());
    let affected_command_kinds = verifier_evidence
        .map(affected_command_kinds)
        .unwrap_or_default();
    match owner {
        Some(reservation) => SwarmNextActionCompileHealthBlocker {
            path: path.to_owned(),
            severity: "high",
            reason: "dirty_compile_critical_path_reserved_by_other_agent",
            owner_agent: Some(reservation.holder.clone()),
            owner_pattern: Some(reservation.path_pattern.clone()),
            recent_first_error,
            affected_command_kinds,
            suggested_next_action: "message_owner_before_rch",
        },
        None => SwarmNextActionCompileHealthBlocker {
            path: path.to_owned(),
            severity: if recent_first_error.is_some() {
                "high"
            } else {
                "medium"
            },
            reason: if recent_first_error.is_some() {
                "recent_rch_first_error_matches_dirty_path"
            } else {
                "dirty_compile_critical_path_without_owner"
            },
            owner_agent: None,
            owner_pattern: None,
            recent_first_error,
            affected_command_kinds,
            suggested_next_action: "prefer_static_or_non_cargo_work_until_compile_health_is_known",
        },
    }
}

fn affected_command_kinds(items: &[SwarmNextActionRecentFirstError]) -> Vec<String> {
    let mut kinds = BTreeSet::new();
    for item in items {
        if let Some(kind) = &item.command_kind {
            kinds.insert(kind.clone());
        } else if let Some(command) = &item.command {
            kinds.insert(command_kind_from_text(command).to_owned());
        }
    }
    kinds.into_iter().collect()
}

fn command_kind_from_text(command: &str) -> &'static str {
    if command.contains("cargo test") {
        "cargo_test"
    } else if command.contains("cargo check") {
        "cargo_check"
    } else if command.contains("cargo clippy") {
        "cargo_clippy"
    } else if command.contains("cargo bench") {
        "cargo_bench"
    } else if command.contains("cargo fmt") {
        "cargo_fmt_check"
    } else {
        "unknown"
    }
}

fn is_compile_critical_path(path: &str) -> bool {
    path == "Cargo.toml"
        || path == "Cargo.lock"
        || path.ends_with(".rs")
        || path.ends_with("/Cargo.toml")
        || path.ends_with("/build.rs")
}

fn path_matches_pattern(path: &str, pattern: &str) -> bool {
    path == pattern || wildcard_matches(pattern.as_bytes(), path.as_bytes())
}

fn wildcard_matches(pattern: &[u8], text: &[u8]) -> bool {
    let (mut pattern_index, mut text_index) = (0, 0);
    let mut star_index = None;
    let mut star_text_index = 0;

    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == text[text_index] || pattern[pattern_index] == b'?')
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star_index = Some(pattern_index);
            pattern_index += 1;
            star_text_index = text_index;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_text_index += 1;
            text_index = star_text_index;
        } else {
            return false;
        }
    }

    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

fn coordination_summary(brief: &SwarmBriefReport) -> SwarmNextActionCoordinationSummary {
    let mut holders = brief
        .file_reservations
        .iter()
        .map(|reservation| reservation.holder.clone())
        .collect::<Vec<_>>();
    holders.sort();
    holders.dedup();
    SwarmNextActionCoordinationSummary {
        active_reservation_count: brief.file_reservations.len(),
        reservation_holders: holders,
        unread_inbox_count: brief.inbox.iter().fold(0_u64, |total, entry| {
            total.saturating_add(entry.unread_count)
        }),
        ack_required_count: brief.inbox.iter().fold(0_u64, |total, entry| {
            total.saturating_add(entry.ack_required_count)
        }),
    }
}

fn verification_summary(
    brief: &SwarmBriefReport,
    verifier_evidence: &[SwarmNextActionRecentFirstError],
) -> SwarmNextActionVerificationSummary {
    let rch = brief.rch_local_capability.as_ref();
    SwarmNextActionVerificationSummary {
        rch_source_enabled: rch.is_some()
            || brief
                .sources
                .iter()
                .any(|source| source.source == SwarmBriefSourceKind::Rch)
            || !verifier_evidence.is_empty(),
        remote_only_required: rch.is_some_and(|report| report.remote_only_required)
            || verifier_evidence.iter().any(|evidence| {
                evidence.remote_required == Some(true) || evidence.local_fallback_refused
            }),
        remote_only_safe: rch.map(|report| report.remote_only_safe),
        healthy_worker_count: rch.map(|report| report.worker_probe_summary.healthy_count),
        active_remote_build_count: rch
            .and_then(|report| report.queue_health.as_ref())
            .map(|queue| queue.active_count),
        queued_remote_build_count: rch
            .and_then(|report| report.queue_health.as_ref())
            .map(|queue| queue.queued_count),
        slots_available: rch
            .and_then(|report| report.queue_health.as_ref())
            .and_then(|queue| queue.slots_available),
        queue_head_slots_needed: rch
            .and_then(|report| report.queue_health.as_ref())
            .and_then(|queue| queue.queue_head_slots_needed),
        active_build_max_age_seconds: rch
            .and_then(|report| report.queue_health.as_ref())
            .and_then(|queue| queue.active_build_max_age_seconds),
        queue_status: rch
            .and_then(|report| report.queue_health.as_ref())
            .map(|queue| queue.status.clone()),
        verifier_evidence: verifier_evidence.to_vec(),
    }
}

fn environment_summary(brief: &SwarmBriefReport) -> SwarmNextActionEnvironmentSummary {
    SwarmNextActionEnvironmentSummary {
        cargo_target_externalized: env_path_starts_with(
            "CARGO_TARGET_DIR",
            EXTERNAL_AGENT_SPACE_ROOT,
        ),
        tmpdir_externalized: env_path_starts_with("TMPDIR", EXTERNAL_AGENT_SPACE_ROOT),
        external_agent_space_present: Path::new(EXTERNAL_AGENT_SPACE_ROOT).is_dir(),
        disk_pressure_hint_count: brief
            .resource_pressure
            .iter()
            .filter(|hint| hint.level != "info")
            .count(),
    }
}

fn env_path_starts_with(key: &str, expected_root: &str) -> bool {
    env::var_os(key).is_some_and(|value| Path::new(&value).starts_with(expected_root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::beads_integrity::{BeadsIntegrityHealth, BeadsTrackerAuthorityState};
    use crate::core::swarm_brief::{
        RchCodexHookCapability, RchLocalCapabilityReport, RchQueueHealth, RchWorkerPressureReport,
        RchWorkerProbeSummary, SwarmBriefBead, SwarmBriefBvPick, SwarmBriefBvSummary,
        SwarmBriefCommandError, SwarmBriefCommit, SwarmBriefDegradation, SwarmBriefDirtyFile,
        SwarmBriefFileReservation, SwarmBriefInboxSummary, SwarmBriefSourceFreshness,
        SwarmBriefSourceKind, SwarmBriefSourceProvenance, SwarmBriefSourceSnapshot,
        SwarmBriefThreadSummary,
    };

    fn unknown_worker_pressure() -> RchWorkerPressureReport {
        RchWorkerPressureReport {
            schema: "ee.rch.worker_pressure.v1",
            status: "pressure_unknown".to_owned(),
            worker_count: 0,
            usable_worker_count: 0,
            blocked_worker_count: 0,
            stale_worker_count: 0,
            unknown_worker_count: 0,
            workers: Vec::new(),
        }
    }

    #[test]
    fn next_action_snapshot_deduplicates_and_orders_candidates() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![
            bead("bd-b", "Second", 2),
            bead("bd-a", "First", 1),
            bead("bd-a", "First duplicate", 1),
        ];
        brief.bv = Some(SwarmBriefBvSummary {
            actionable_count: Some(2),
            blocked_count: Some(0),
            in_progress_count: Some(0),
            track_count: None,
            top_picks: vec![SwarmBriefBvPick {
                id: "bd-b".to_owned(),
                title: "Second".to_owned(),
                score_milli: Some(900),
                action_hint: Some("Work on bd-a first".to_owned()),
                blocked_by: vec!["bd-a".to_owned()],
            }],
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.schema, SWARM_NEXT_ACTION_SCHEMA_V1);
        assert_eq!(snapshot.inputs.ready_bead_count, 3);
        assert_eq!(
            snapshot
                .candidates
                .iter()
                .map(|candidate| candidate.id.as_str())
                .collect::<Vec<_>>(),
            vec!["bd-a", "bd-b"]
        );
        assert_eq!(snapshot.candidates[1].source, "bv_top_pick");
        assert_eq!(snapshot.candidates[1].score_milli, Some(900));
        assert_eq!(snapshot.candidates[1].blocked_by, vec!["bd-a"]);
        assert!(!snapshot.candidates[1].blocked_by_compile_health);
        assert_eq!(snapshot.candidates[1].action_hint, "Work on bd-a first");
    }

    #[test]
    fn next_action_bv_pick_inherits_beads_issue_type_for_rollup_downgrade() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut epic = bead(
            "bd-epic",
            "[idea-wizard] Epic: parent wrapper with no implementation leaf",
            1,
        );
        epic.issue_type = Some("epic".to_owned());
        brief.beads.ready = vec![epic];
        brief.bv = Some(SwarmBriefBvSummary {
            actionable_count: Some(1),
            blocked_count: Some(0),
            in_progress_count: Some(0),
            track_count: None,
            top_picks: vec![SwarmBriefBvPick {
                id: "bd-epic".to_owned(),
                title: "[idea-wizard] Epic: parent wrapper with no implementation leaf".to_owned(),
                score_milli: Some(925),
                action_hint: Some("Inspect concrete children before claiming.".to_owned()),
                blocked_by: Vec::new(),
            }],
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let cards = snapshot.recommendation_cards();

        assert_eq!(snapshot.candidates.len(), 1);
        assert_eq!(snapshot.candidates[0].source, "bv_top_pick");
        assert_eq!(snapshot.candidates[0].issue_type.as_deref(), Some("epic"));
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].decision, "blocked_rollup");
        assert!(cards[0].suggested_reservations.is_empty());
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"candidate_issue_type:epic".to_owned())
        );
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"claim_concrete_child_bead_instead".to_owned())
        );

        let json = serde_json::to_value(&snapshot).expect("snapshot serializes");
        let candidate_json = json
            .pointer("/candidates/0")
            .and_then(Value::as_object)
            .expect("candidate JSON object");
        assert!(
            !candidate_json.contains_key("issueType"),
            "issue_type remains internal routing metadata"
        );
    }

    #[test]
    fn next_action_snapshot_summarizes_coordination_and_rch_without_bodies() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_reservations = vec![
            SwarmBriefFileReservation {
                path_pattern: "src/a.rs".to_owned(),
                holder: "BlueLake".to_owned(),
                exclusive: true,
                expires_at: None,
            },
            SwarmBriefFileReservation {
                path_pattern: "src/b.rs".to_owned(),
                holder: "BlueLake".to_owned(),
                exclusive: true,
                expires_at: None,
            },
        ];
        brief.inbox = vec![SwarmBriefInboxSummary {
            mailbox: "FuchsiaCliff".to_owned(),
            unread_count: 3,
            ack_required_count: 1,
        }];
        brief.rch_local_capability = Some(RchLocalCapabilityReport {
            schema: "ee.rch.local_capability.v1",
            cli_version: Some("0.1.3".to_owned()),
            direct_exec_available: true,
            codex_hook: RchCodexHookCapability {
                installed: true,
                status: "ready".to_owned(),
            },
            daemon_status_socket: None,
            status_socket_consistent: None,
            dry_run_would_offload: Some(true),
            worker_probe_summary: RchWorkerProbeSummary {
                healthy_count: 1,
                failed_count: 0,
                status: "healthy".to_owned(),
            },
            queue_health: Some(RchQueueHealth {
                queued_count: 2,
                active_count: 4,
                slots_available: Some(0),
                queue_head_slots_needed: Some(4),
                active_build_max_age_seconds: Some(3_600),
                status: "saturated".to_owned(),
            }),
            worker_pressure: unknown_worker_pressure(),
            remote_only_required: true,
            remote_only_safe: false,
            degraded: Vec::new(),
            recovery: Vec::new(),
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.coordination.active_reservation_count, 2);
        assert_eq!(snapshot.coordination.reservation_holders, vec!["BlueLake"]);
        assert_eq!(snapshot.coordination.unread_inbox_count, 3);
        assert_eq!(snapshot.coordination.ack_required_count, 1);
        assert_eq!(snapshot.verification.healthy_worker_count, Some(1));
        assert_eq!(snapshot.verification.active_remote_build_count, Some(4));
        assert_eq!(snapshot.verification.queued_remote_build_count, Some(2));
        assert_eq!(snapshot.verification.slots_available, Some(0));
        assert_eq!(snapshot.verification.queue_head_slots_needed, Some(4));
        assert_eq!(
            snapshot.verification.active_build_max_age_seconds,
            Some(3_600)
        );
        assert_eq!(snapshot.verification.head_of_line_blocked(), Some(false));
        assert_eq!(
            snapshot.verification.queue_status.as_deref(),
            Some("saturated")
        );
    }

    #[test]
    fn next_action_verification_marks_head_of_line_convoy_with_evidence() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-static", "Source-only work", 2)];
        brief.rch_local_capability = Some(RchLocalCapabilityReport {
            schema: "ee.rch.local_capability.v1",
            cli_version: Some("1.0.24".to_owned()),
            direct_exec_available: true,
            codex_hook: RchCodexHookCapability {
                installed: true,
                status: "ready".to_owned(),
            },
            daemon_status_socket: None,
            status_socket_consistent: None,
            dry_run_would_offload: Some(true),
            worker_probe_summary: RchWorkerProbeSummary {
                healthy_count: 1,
                failed_count: 0,
                status: "healthy".to_owned(),
            },
            queue_health: Some(RchQueueHealth {
                queued_count: 1,
                active_count: 1,
                slots_available: Some(2),
                queue_head_slots_needed: Some(4),
                active_build_max_age_seconds: Some(79_200),
                status: "capacity_blocked".to_owned(),
            }),
            worker_pressure: unknown_worker_pressure(),
            remote_only_required: true,
            remote_only_safe: false,
            degraded: Vec::new(),
            recovery: Vec::new(),
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.verification.head_of_line_blocked(), Some(true));
        assert!(
            recommendation_evidence_caveats(&snapshot)
                .contains(&"rch_head_of_line_blocked".to_owned())
        );
        let json = serde_json::to_value(&snapshot.verification).expect("verification serializes");
        assert_eq!(json["headOfLineBlocked"], true);
        assert_eq!(
            json["queueRecommendation"],
            "prefer_static_work_until_queue_head_fits"
        );
        assert_eq!(json["activeBuildMaxAgeSeconds"], 79_200);
        assert_eq!(
            json["queueEvidence"],
            serde_json::json!([
                "active_build_max_age_seconds:79200",
                "active_remote_build_count:1",
                "head_of_line_blocked:true",
                "queue_head_slots_needed:4",
                "queue_status:capacity_blocked",
                "queued_remote_build_count:1",
                "slots_available:2"
            ])
        );
        assert_eq!(
            json["admissionCertificate"],
            serde_json::json!({
                "schema": "ee.swarm_next_action.rch_admission_certificate.v1",
                "action": "static_work",
                "ruleId": "rch_admission.head_of_line_convoy",
                "confidence": "high",
                "serviceClass": "cargo_verifier",
                "serviceTimeClass": "long",
                "serviceTimeIntervalMs": {
                    "lower": 300000,
                    "upper": 1800000
                },
                "queueRiskClass": "high",
                "predictorCoverage": "missing",
                "predictorMode": "fallback",
                "conservativeReason": "missing_history",
                "evidence": [
                    "active_build_max_age_seconds:79200",
                    "active_remote_build_count:1",
                    "head_of_line_blocked:true",
                    "queue_head_slots_needed:4",
                    "queue_status:capacity_blocked",
                    "queued_remote_build_count:1",
                    "slots_available:2"
                ],
                "assumptions": [
                    "remote_cargo_is_required_for_build_or_test_work",
                    "certificate_is_advisory_and_never_mutates_rch_state",
                    "queue_head_needs_more_slots_than_currently_available"
                ],
                "proofObligations": [
                    "do_not_launch_duplicate_verifier_without_capacity_evidence",
                    "record_admission_decision_in_closeout",
                    "prefer_static_work_until_queue_head_fits"
                ],
                "safetyInvariant": "monotonic_queue_pressure_never_increases_aggression"
            })
        );
    }

    #[test]
    fn next_action_verification_flags_suspected_orphaned_queued_verifier() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-static", "Static proof while queue is stale", 2)];
        brief.rch_local_capability = Some(RchLocalCapabilityReport {
            schema: "ee.rch.local_capability.v1",
            cli_version: Some("1.0.24".to_owned()),
            direct_exec_available: true,
            codex_hook: RchCodexHookCapability {
                installed: true,
                status: "ready".to_owned(),
            },
            daemon_status_socket: None,
            status_socket_consistent: None,
            dry_run_would_offload: Some(true),
            worker_probe_summary: RchWorkerProbeSummary {
                healthy_count: 1,
                failed_count: 0,
                status: "healthy".to_owned(),
            },
            queue_health: Some(RchQueueHealth {
                queued_count: 1,
                active_count: 0,
                slots_available: Some(4),
                queue_head_slots_needed: Some(4),
                active_build_max_age_seconds: None,
                status: "start_stalled".to_owned(),
            }),
            worker_pressure: unknown_worker_pressure(),
            remote_only_required: true,
            remote_only_safe: false,
            degraded: Vec::new(),
            recovery: Vec::new(),
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(
            snapshot
                .verification
                .suspected_orphaned_queued_verifier_count(),
            Some(1)
        );
        assert!(
            recommendation_evidence_caveats(&snapshot)
                .contains(&"rch_orphaned_queue_possible".to_owned())
        );
        let json = serde_json::to_value(&snapshot.verification).expect("verification serializes");
        assert_eq!(
            json["queueRecommendation"],
            "avoid_duplicate_verifier_until_orphaned_queue_is_explained"
        );
        assert_eq!(
            json["queueEvidence"],
            serde_json::json!([
                "active_remote_build_count:0",
                "head_of_line_blocked:false",
                "orphaned_queue_cancelability:unknown",
                "orphaned_queue_cleanup:coordination_first",
                "queue_head_slots_needed:4",
                "queue_status:start_stalled",
                "queued_remote_build_count:1",
                "slots_available:4",
                "suspected_orphaned_queued_verifier_count:1"
            ])
        );
        assert_eq!(json["admissionCertificate"]["action"], "coordinate");
        assert_eq!(
            json["admissionCertificate"]["ruleId"],
            "rch_admission.orphaned_queued_verifier"
        );
        assert!(
            json["admissionCertificate"]["proofObligations"]
                .as_array()
                .expect("proof obligations array")
                .iter()
                .any(|value| value == "coordinate_before_queue_cleanup_or_retry")
        );
        assert_eq!(json["admissionCertificate"]["queueRiskClass"], "blocked");
        assert_eq!(
            json["admissionCertificate"]["serviceTimeClass"],
            "long_tail"
        );
    }

    #[test]
    fn next_action_admission_certificate_is_conservative_under_queue_pressure() {
        let ready = verification_for_queue_posture(
            Some(true),
            Some(0),
            Some(0),
            Some(2),
            None,
            None,
            Some("ready"),
        );
        let saturated = verification_for_queue_posture(
            Some(false),
            Some(1),
            Some(0),
            Some(0),
            None,
            None,
            Some("saturated"),
        );
        let convoy = verification_for_queue_posture(
            Some(false),
            Some(1),
            Some(1),
            Some(2),
            Some(4),
            Some(3_600),
            Some("capacity_blocked"),
        );
        let missing = verification_for_queue_posture(None, None, None, None, None, None, None);

        let decisions = [
            ready.admission_certificate().action,
            saturated.admission_certificate().action,
            convoy.admission_certificate().action,
            missing.admission_certificate().action,
        ];
        assert_eq!(decisions, ["queue", "wait", "static_work", "coordinate"]);
        assert!(
            decisions
                .windows(2)
                .all(|window| admission_aggression_rank(window[0])
                    >= admission_aggression_rank(window[1])),
            "adding queue pressure must not make the admission decision more aggressive: {decisions:?}"
        );
        assert_eq!(
            convoy.admission_certificate().safety_invariant,
            "monotonic_queue_pressure_never_increases_aggression"
        );
    }

    #[test]
    fn next_action_service_time_estimator_uses_calibrated_history_when_healthy() {
        let verification = verification_for_queue_posture(
            Some(true),
            Some(0),
            Some(0),
            Some(3),
            None,
            None,
            Some("ready"),
        );
        let records = service_records(&[90_000, 100_000, 120_000, 140_000, 160_000, 180_000]);

        let estimate = verification.service_time_estimate_with_history(&records);

        assert_eq!(estimate.predictor_mode, "calibrated");
        assert_eq!(estimate.predictor_coverage, "healthy");
        assert_eq!(estimate.queue_risk_class, "low");
        assert_eq!(estimate.conservative_reason, None);
        assert_eq!(estimate.service_time_class, "medium");
        assert!(estimate.service_time_interval_ms.lower >= 90_000);
        assert!(estimate.service_time_interval_ms.upper <= 240_000);
    }

    #[test]
    fn next_action_service_time_estimator_falls_back_for_sparse_missing_and_stale_history() {
        let verification = verification_for_queue_posture(
            Some(true),
            Some(0),
            Some(1),
            Some(2),
            None,
            None,
            Some("ready"),
        );
        let sparse = verification.service_time_estimate_with_history(&service_records(&[100_000]));
        let missing = verification.service_time_estimate_with_history(&[]);
        let mut stale_records = service_records(&[100_000, 110_000, 120_000, 130_000, 140_000]);
        for record in &mut stale_records {
            record.observed_age_seconds = 8 * 24 * 60 * 60;
        }
        let stale = verification.service_time_estimate_with_history(&stale_records);

        assert_eq!(sparse.conservative_reason, Some("sparse_history"));
        assert_eq!(missing.conservative_reason, Some("missing_history"));
        assert_eq!(stale.conservative_reason, Some("stale_history"));
        assert_eq!(sparse.predictor_mode, "fallback");
        assert_eq!(missing.predictor_mode, "fallback");
        assert_eq!(stale.predictor_mode, "fallback");
        assert_eq!(sparse.queue_risk_class, "medium");
    }

    #[test]
    fn next_action_service_time_estimator_falls_back_for_heavy_tail_and_miscalibration() {
        let verification = verification_for_queue_posture(
            Some(true),
            Some(0),
            Some(0),
            Some(2),
            None,
            None,
            Some("ready"),
        );
        let heavy_tail = verification.service_time_estimate_with_history(&service_records(&[
            40_000, 41_000, 42_000, 43_000, 44_000, 900_000,
        ]));
        let mut miscalibrated = service_records(&[90_000, 100_000, 110_000, 120_000, 130_000]);
        miscalibrated[2].failure_class = Some("coverage_miss".to_owned());
        let miscalibrated = verification.service_time_estimate_with_history(&miscalibrated);

        assert_eq!(heavy_tail.conservative_reason, Some("heavy_tailed_history"));
        assert_eq!(
            miscalibrated.conservative_reason,
            Some("miscalibrated_predictor")
        );
        assert_eq!(heavy_tail.predictor_coverage, "heavy_tailed");
        assert_eq!(miscalibrated.predictor_coverage, "miscalibrated");
    }

    #[test]
    fn next_action_service_time_estimator_duplicate_queued_verifier_is_conservative() {
        let verification = verification_for_queue_posture(
            Some(true),
            Some(1),
            Some(1),
            Some(1),
            None,
            None,
            Some("busy"),
        );
        let mut records = service_records(&[80_000, 90_000, 100_000, 110_000, 120_000]);
        records[0].duplicate_bead_attribution = true;

        let estimate = verification.service_time_estimate_with_history(&records);

        assert_eq!(
            estimate.conservative_reason,
            Some("duplicate_queued_verifier")
        );
        assert_eq!(estimate.predictor_mode, "fallback");
        assert_eq!(estimate.queue_risk_class, "medium");
    }

    #[test]
    fn next_action_snapshot_sorts_and_deduplicates_degradations() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.degraded = vec![
            degradation(
                SwarmBriefSourceKind::Bv,
                "bv_unavailable",
                "BV robot triage was unavailable.",
                Some("Run bv --robot-triage after repairing bv.".to_owned()),
            ),
            degradation(
                SwarmBriefSourceKind::AgentMail,
                "agent_mail_unavailable",
                "Agent Mail state was unavailable.",
                None,
            ),
            degradation(
                SwarmBriefSourceKind::Bv,
                "bv_unavailable",
                "BV robot triage was unavailable.",
                Some("Run bv --robot-triage after repairing bv.".to_owned()),
            ),
        ];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(
            snapshot
                .degraded
                .iter()
                .map(|degradation| (
                    degradation.code.as_str(),
                    degradation.source.as_str(),
                    degradation.severity,
                    degradation.repair.as_deref(),
                ))
                .collect::<Vec<_>>(),
            vec![
                ("agent_mail_unavailable", "agent_mail", "warning", None),
                (
                    "bv_unavailable",
                    "bv",
                    "warning",
                    Some("Run bv --robot-triage after repairing bv."),
                ),
            ]
        );
    }

    #[test]
    fn next_action_compile_health_blocks_candidates_for_reserved_dirty_rust_paths() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-rch", "Needs RCH proof", 1)];
        brief.dirty_files = vec![
            SwarmBriefDirtyFile {
                path: "src/db/mod.rs".to_owned(),
                status: "M".to_owned(),
            },
            SwarmBriefDirtyFile {
                path: "docs/rch_verification.md".to_owned(),
                status: "M".to_owned(),
            },
        ];
        brief.file_reservations = vec![SwarmBriefFileReservation {
            path_pattern: "src/db/*.rs".to_owned(),
            holder: "CloudyHawk".to_owned(),
            exclusive: true,
            expires_at: Some("2026-05-18T10:00:00Z".to_owned()),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.compile_health.safe_to_launch_rch, Some(false));
        assert_eq!(snapshot.compile_health.blocker_count, 1);
        assert_eq!(
            snapshot.compile_health.blockers[0],
            SwarmNextActionCompileHealthBlocker {
                path: "src/db/mod.rs".to_owned(),
                severity: "high",
                reason: "dirty_compile_critical_path_reserved_by_other_agent",
                owner_agent: Some("CloudyHawk".to_owned()),
                owner_pattern: Some("src/db/*.rs".to_owned()),
                recent_first_error: None,
                affected_command_kinds: Vec::new(),
                suggested_next_action: "message_owner_before_rch",
            }
        );
        assert!(snapshot.candidates[0].blocked_by_compile_health);
        assert!(
            snapshot
                .compile_health
                .recommended_alternative_work
                .contains(&"message_compile_blocker_owner_before_rch".to_owned())
        );
    }

    #[test]
    fn next_action_compile_health_unknown_for_unowned_dirty_rust_paths() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-static", "Static-only slice", 2)];
        brief.dirty_files = vec![SwarmBriefDirtyFile {
            path: "src/core/status.rs".to_owned(),
            status: "M".to_owned(),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.compile_health.safe_to_launch_rch, None);
        assert_eq!(snapshot.compile_health.blocker_count, 1);
        assert_eq!(
            snapshot.compile_health.blockers[0].reason,
            "dirty_compile_critical_path_without_owner"
        );
        assert!(!snapshot.candidates[0].blocked_by_compile_health);
    }

    #[test]
    fn next_action_compile_health_uses_recent_verifier_first_error_for_dirty_path() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-ppr", "Needs focused PPR proof", 1)];
        brief.dirty_files = vec![SwarmBriefDirtyFile {
            path: "src/db/mod.rs".to_owned(),
            status: "M".to_owned(),
        }];
        let evidence = vec![SwarmNextActionRecentFirstError {
            file: "src/db/mod.rs".to_owned(),
            line: Some(431),
            command_kind: Some("cargo_test".to_owned()),
            command: Some("cargo test --lib ppr_proof -- --nocapture".to_owned()),
            command_hash: Some("abc123".to_owned()),
            status: Some("remote_failure".to_owned()),
            degraded_codes: vec!["rch_verify_remote_command_failed".to_owned()],
            source_state_hash: None,
            created_at: None,
            error_codes: Vec::new(),
            remote_required: Some(true),
            local_fallback_refused: false,
            retry_after: None,
            known_blocker: None,
            selector_admission_probe: None,
        }];

        let snapshot =
            SwarmNextActionSnapshot::from_swarm_brief_with_verifier_evidence(&brief, &evidence);

        assert_eq!(snapshot.compile_health.safe_to_launch_rch, Some(false));
        assert!(snapshot.candidates[0].blocked_by_compile_health);
        let blocker = &snapshot.compile_health.blockers[0];
        assert_eq!(blocker.reason, "recent_rch_first_error_matches_dirty_path");
        assert_eq!(blocker.affected_command_kinds, vec!["cargo_test"]);
        assert_eq!(
            blocker
                .recent_first_error
                .as_ref()
                .and_then(|error| error.line),
            Some(431)
        );
    }

    #[test]
    fn stale_work_proposals_leave_active_assignee_alone_when_reservation_matches() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut bead = bead("bd-active", "Active in-progress work", 2);
        bead.status = "in_progress".to_owned();
        bead.source_bucket = "in_progress".to_owned();
        bead.assignee = Some("BlueLake".to_owned());
        brief.beads.in_progress = vec![bead];
        brief.file_reservations = vec![SwarmBriefFileReservation {
            path_pattern: "src/db/*.rs".to_owned(),
            holder: "BlueLake".to_owned(),
            exclusive: true,
            expires_at: Some("2026-05-21T16:00:00Z".to_owned()),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.stale_work_proposals.len(), 1);
        let proposal = &snapshot.stale_work_proposals[0];
        assert_eq!(proposal.decision, "leaveAloneActive");
        assert_eq!(proposal.confidence, "high");
        assert!(
            proposal
                .evidence
                .iter()
                .any(|entry| entry.starts_with("active_reservation_holder:BlueLake:"))
        );
        assert_eq!(
            proposal.suggested_commands,
            vec!["br show bd-active --json"]
        );
    }

    #[test]
    fn stale_work_proposals_reopen_stale_assignee_with_multiple_missing_signals() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut bead = bead("bd-stale", "Stale in-progress work", 2);
        bead.status = "in_progress".to_owned();
        bead.source_bucket = "in_progress".to_owned();
        bead.assignee = Some("QuietHill".to_owned());
        brief.beads.in_progress = vec![bead];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        let proposal = &snapshot.stale_work_proposals[0];
        assert_eq!(proposal.decision, "reopenSuggested");
        assert_eq!(proposal.confidence, "medium");
        assert!(
            proposal
                .evidence
                .contains(&"no_matching_active_reservation".to_owned())
        );
        assert!(
            proposal
                .evidence
                .contains(&"no_recent_commit_mentions_bead".to_owned())
        );
        assert!(
            proposal
                .suggested_commands
                .contains(&"br update bd-stale --status open --json".to_owned())
        );
    }

    #[test]
    fn stale_work_proposals_treat_missing_agent_mail_as_caveat_not_stale_evidence() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut bead = bead("bd-mail", "Mail degraded in-progress work", 2);
        bead.status = "in_progress".to_owned();
        bead.source_bucket = "in_progress".to_owned();
        bead.assignee = Some("QuietHill".to_owned());
        brief.beads.in_progress = vec![bead];
        brief.degraded = vec![degradation(
            SwarmBriefSourceKind::AgentMail,
            "agent_mail_unavailable",
            "Agent Mail state was unavailable.",
            None,
        )];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        let proposal = &snapshot.stale_work_proposals[0];
        assert_eq!(proposal.decision, "contactSuggested");
        assert_eq!(proposal.confidence, "low");
        assert!(
            proposal
                .caveats
                .contains(&"agent_mail_unavailable_not_stale_evidence".to_owned())
        );
    }

    #[test]
    fn stale_work_proposals_keep_recent_commit_and_thread_active() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut bead = bead("bd-recent", "Recent in-progress work", 2);
        bead.status = "in_progress".to_owned();
        bead.source_bucket = "in_progress".to_owned();
        bead.assignee = Some("CoralStone".to_owned());
        brief.beads.in_progress = vec![bead];
        brief.recent_commits = vec![SwarmBriefCommit {
            hash: "abc123".to_owned(),
            authored_at_epoch_seconds: Some(1_768_000_000),
            subject: "fix: continue bd-recent".to_owned(),
        }];
        brief.threads = vec![SwarmBriefThreadSummary {
            thread_id: "bd-recent".to_owned(),
            subject: Some("[bd-recent] progress".to_owned()),
            message_count: Some(3),
            last_activity_at: Some("2026-05-21T14:00:00Z".to_owned()),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        let proposal = &snapshot.stale_work_proposals[0];
        assert_eq!(proposal.decision, "leaveAloneActive");
        assert!(
            proposal
                .evidence
                .contains(&"recent_commit_mentions_bead:abc123".to_owned())
        );
        assert!(
            proposal
                .evidence
                .contains(&"mail_thread_mentions_bead:bd-recent".to_owned())
        );
    }

    #[test]
    fn stale_work_proposals_contact_for_blocked_parent_before_reopen() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut bead = bead("bd-blocked", "Blocked in-progress work", 2);
        bead.status = "in_progress".to_owned();
        bead.source_bucket = "in_progress".to_owned();
        bead.assignee = Some("QuietHill".to_owned());
        brief.beads.in_progress = vec![bead];
        brief.bv = Some(SwarmBriefBvSummary {
            actionable_count: Some(0),
            blocked_count: Some(1),
            in_progress_count: Some(1),
            track_count: None,
            top_picks: vec![SwarmBriefBvPick {
                id: "bd-blocked".to_owned(),
                title: "Blocked in-progress work".to_owned(),
                score_milli: Some(650),
                action_hint: Some("Work on bd-parent first".to_owned()),
                blocked_by: vec!["bd-parent".to_owned()],
            }],
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        let proposal = &snapshot.stale_work_proposals[0];
        assert_eq!(proposal.decision, "contactSuggested");
        assert!(
            proposal
                .caveats
                .contains(&"blocked_dependencies_require_parent_check_before_reopen".to_owned())
        );
        assert!(
            proposal
                .evidence
                .contains(&"blocked_by:bd-parent".to_owned())
        );
    }

    #[test]
    fn verifier_evidence_json_parser_extracts_failure_first_error_only() {
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "runs": [
                {
                    "schema": "ee.rch.verify.v1",
                    "status": "remote_pass",
                    "first_error_file": "src/ignored.rs",
                    "first_error_line": 1
                },
                {
                    "schema": "ee.rch.verify.v1",
                    "status": "remote_failure",
                    "command_text": "cargo test --lib ppr_proof -- --nocapture",
                    "command_hash": "abc123",
                    "first_error_file": "/data/projects/eidetic_engine_cli/src/db/mod.rs",
                    "first_error_line": 431,
                    "degraded_codes": ["rch_verify_remote_command_failed"]
                }
            ]
        }));

        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].file, "src/db/mod.rs");
        assert_eq!(evidence[0].line, Some(431));
        assert_eq!(evidence[0].command_kind, None);
        assert_eq!(
            evidence[0].command.as_deref(),
            Some("cargo test --lib ppr_proof -- --nocapture")
        );
    }

    #[test]
    fn verifier_evidence_json_parser_drops_exact_key_blocker_after_later_success() {
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "runs": [
                {
                    "schema": "ee.rch.verify.v1",
                    "status": "blocked",
                    "command_text": "cargo test --lib verify_ledger -- --nocapture",
                    "command_hash": "cmd123",
                    "sourceStateHash": "src456",
                    "createdAt": "2026-05-23T05:00:00Z",
                    "remoteRequired": true,
                    "blockerFingerprint": "sha256:blocked",
                    "remediationBead": "bd-17c65.10.17.1.2",
                    "retryAfter": "2026-05-23T07:00:00Z",
                    "degradedCodes": [
                        "rch_verify_topology_blocked",
                        "rch_verify_local_fallback_refused"
                    ]
                },
                {
                    "schema": "ee.rch.verify.v1",
                    "status": "passed",
                    "commandHash": "cmd123",
                    "sourceStateHash": "src456",
                    "createdAt": "2026-05-23T05:30:00Z"
                },
                {
                    "schema": "ee.rch.verify.v1",
                    "status": "blocked",
                    "commandHash": "cmd123",
                    "sourceStateHash": "different-source",
                    "createdAt": "2026-05-23T05:00:00Z",
                    "blockerFingerprint": "sha256:still-blocked",
                    "degradedCodes": ["rch_verify_topology_blocked"]
                }
            ]
        }));

        assert_eq!(evidence.len(), 1);
        assert_eq!(
            evidence[0].source_state_hash.as_deref(),
            Some("different-source")
        );
        let known_blocker = evidence[0].known_blocker.as_ref().expect("known blocker");
        assert_eq!(known_blocker.fingerprint, "sha256:still-blocked");
    }

    #[test]
    fn verifier_evidence_json_parser_extracts_rch_e327_without_first_error() {
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "schema": "ee.rch.verify.v1",
            "status": "rch_environment_failure",
            "command_text": "cargo test --test rch_verify_contract",
            "command_kind": "cargo_test",
            "command_hash": "cd825533cce8c288",
            "remote_required": true,
            "error_codes": ["RCH-E327"],
            "degraded_codes": [
                "rch_verify_remote_command_failed",
                "rch_verify_topology_blocked",
                "rch_verify_local_fallback_refused",
                "rch_verify_remote_marker_missing"
            ],
            "known_blocker": {
                "blocker_kind": "path_dependency_topology",
                "blocker_fingerprint": "sha256:topology-refusal",
                "remediation_bead": "bd-17c65.10.17.1.2",
                "retry_after": "2026-05-23T07:00:00Z",
                "message": "Path dependency topology policy failed."
            }
        }));

        assert_eq!(evidence.len(), 1);
        let item = &evidence[0];
        assert_eq!(item.file, "");
        assert_eq!(item.error_codes, vec!["RCH-E327"]);
        assert_eq!(item.remote_required, Some(true));
        assert!(item.local_fallback_refused);
        assert!(
            item.degraded_codes
                .contains(&"rch_verify_topology_blocked".to_owned())
        );
        let known_blocker = item.known_blocker.as_ref().expect("known blocker parsed");
        assert_eq!(known_blocker.code, "path_dependency_topology");
        assert_eq!(known_blocker.fingerprint, "sha256:topology-refusal");
        assert_eq!(
            known_blocker.remediation_bead.as_deref(),
            Some("bd-17c65.10.17.1.2")
        );
        assert!(known_blocker.remote_required);
        assert!(known_blocker.local_fallback_refused);
    }

    #[test]
    fn recommendation_cards_explain_refine_new_and_dirty_checkout_caveats() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-ready", "Refine existing SWA bead", 2)];
        brief.bv = Some(SwarmBriefBvSummary {
            actionable_count: Some(1),
            blocked_count: Some(0),
            in_progress_count: Some(0),
            track_count: None,
            top_picks: vec![SwarmBriefBvPick {
                id: "bd-new".to_owned(),
                title: "Net-new recommendation candidate".to_owned(),
                score_milli: Some(850),
                action_hint: Some("Create a child only after overlap review".to_owned()),
                blocked_by: Vec::new(),
            }],
        });
        brief.dirty_files = vec![SwarmBriefDirtyFile {
            path: "docs/planning.md".to_owned(),
            status: "M".to_owned(),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let cards = snapshot.recommendation_cards();

        assert_eq!(
            cards
                .iter()
                .map(|card| (card.candidate_id.as_deref(), card.decision))
                .collect::<Vec<_>>(),
            vec![
                (Some("bd-new"), "new_bead_recommended"),
                (Some("bd-ready"), "refine_existing_bead"),
            ]
        );
        assert!(cards.iter().all(|card| {
            card.evidence_caveats
                .contains(&"dirty_checkout_paths:1".to_owned())
        }));
        assert!(cards.iter().all(|card| {
            card.score_inputs
                .iter()
                .any(|input| input.name == "rank_milli")
        }));
        assert!(cards.iter().all(|card| {
            card.suggested_reservations
                .iter()
                .any(|reservation| reservation.path_pattern == ".beads/issues.jsonl")
        }));

        let json = serde_json::to_value(&snapshot).expect("snapshot serializes");
        assert_eq!(
            json.get("recommendationCards")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn recommendation_cards_rank_safe_work_and_explain_reservations() {
        let safe = candidate(
            "bd-safe",
            "SWA2: conflict-free slice ranking with suggested reservations for swarm next-action",
            "beads_ready",
            Some(2),
        );
        let mut blocked = candidate(
            "bd-owned",
            "SWA2: reserved competing slice",
            "bv_top_pick",
            Some(1),
        );
        blocked.assignee = Some("OtherAgent".to_owned());
        blocked.blocked_by = vec!["bd-upstream".to_owned()];
        blocked.blocked_by_compile_health = true;
        let snapshot = snapshot_with_candidates(vec![blocked, safe]);

        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].candidate_id.as_deref(), Some("bd-safe"));
        assert_eq!(cards[0].decision, "refine_existing_bead");
        assert!(
            cards[0]
                .suggested_reservations
                .iter()
                .any(|reservation| reservation.path_pattern == "src/core/swarm_next_action.rs")
        );
        assert!(cards[0].suggested_reservations.iter().any(|reservation| {
            reservation.path_pattern == "docs/schemas/ee.swarm_next_action.v1.json"
        }));
        assert!(cards[0].do_not_take_because.is_empty());

        assert_eq!(cards[1].candidate_id.as_deref(), Some("bd-owned"));
        assert_eq!(cards[1].decision, "blocked_by_owner");
        assert!(
            cards[1]
                .do_not_take_because
                .contains(&"candidate_assigned_to:OtherAgent".to_owned())
        );
        assert!(
            cards[1]
                .do_not_take_because
                .contains(&"blocked_by:bd-upstream".to_owned())
        );
        assert!(cards[1].suggested_reservations.is_empty());
    }

    #[test]
    fn recommendation_cards_reject_duplicate_candidate_ids() {
        let snapshot = snapshot_with_candidates(vec![
            candidate("bd-dup", "Duplicate next action", "beads_ready", Some(2)),
            candidate("bd-dup", "Duplicate next action", "beads_ready", Some(2)),
        ]);

        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].decision, "duplicate_rejected");
        assert_eq!(cards[0].fallback_decision, Some("refine_existing_bead"));
        assert_eq!(
            cards[0].overlap.rejected_duplicate_reason,
            Some("candidate_id_already_present")
        );
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"candidate_already_appears_in_multiple_sources".to_owned())
        );
    }

    #[test]
    fn recommendation_cards_reuse_recent_verifier_failure_evidence() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-rch", "Needs focused remote proof", 1)];
        brief.dirty_files = vec![SwarmBriefDirtyFile {
            path: "src/db/mod.rs".to_owned(),
            status: "M".to_owned(),
        }];
        let evidence = vec![SwarmNextActionRecentFirstError {
            file: "src/db/mod.rs".to_owned(),
            line: Some(431),
            command_kind: Some("cargo_test".to_owned()),
            command: Some("cargo test --lib focused_remote_proof -- --nocapture".to_owned()),
            command_hash: Some("abc123".to_owned()),
            status: Some("remote_failure".to_owned()),
            degraded_codes: vec!["rch_verify_remote_command_failed".to_owned()],
            source_state_hash: None,
            created_at: None,
            error_codes: Vec::new(),
            remote_required: Some(true),
            local_fallback_refused: false,
            retry_after: None,
            known_blocker: None,
            selector_admission_probe: None,
        }];

        let snapshot =
            SwarmNextActionSnapshot::from_swarm_brief_with_verifier_evidence(&brief, &evidence);
        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].decision, "reuse_recent_evidence");
        assert_eq!(
            cards[0].fallback_decision,
            Some("prefer_static_or_non_cargo_work")
        );
        assert!(cards[0].suggested_reservations.is_empty());
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"recent_verifier_evidence_available".to_owned())
        );
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"recent_verifier_command_hash:abc123".to_owned())
        );
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"recent_verifier_command_kind:cargo_test".to_owned())
        );
        assert!(
            cards[0]
                .do_not_take_because
                .contains(&"recent_verifier_command_target:--lib".to_owned())
        );
        assert!(
            cards[0]
                .proof_obligations
                .contains(&"record_reused_verification_hash_in_closeout".to_owned())
        );
    }

    #[test]
    fn recommendation_cards_reject_overlapping_candidate_titles() {
        let snapshot = snapshot_with_candidates(vec![
            candidate(
                "bd-one",
                "Duplicate verification reuse hook",
                "beads_ready",
                Some(2),
            ),
            candidate(
                "bd-two",
                "duplicate verification-reuse hook",
                "bv_top_pick",
                Some(2),
            ),
        ]);

        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 2);
        assert!(
            cards
                .iter()
                .all(|card| card.decision == "duplicate_rejected")
        );
        assert!(cards.iter().all(|card| {
            card.overlap.rejected_duplicate_reason == Some("candidate_title_already_present")
        }));
        assert!(
            cards
                .iter()
                .all(|card| card.suggested_reservations.is_empty())
        );
    }

    #[test]
    fn recommendation_cards_emit_no_action_when_evidence_provider_is_missing() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.degraded = vec![degradation(
            SwarmBriefSourceKind::Bv,
            "bv_unavailable",
            "BV robot triage was unavailable.",
            Some("Run bv --robot-triage after repairing bv.".to_owned()),
        )];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].decision, "no_action_recommended");
        assert_eq!(cards[0].confidence, "low");
        assert!(
            cards[0]
                .evidence_caveats
                .contains(&"degraded:bv:bv_unavailable".to_owned())
        );
    }

    #[test]
    fn recommendation_cards_call_out_owner_blocked_compile_health() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-rch", "Needs remote proof", 1)];
        brief.dirty_files = vec![SwarmBriefDirtyFile {
            path: "src/db/mod.rs".to_owned(),
            status: "M".to_owned(),
        }];
        brief.file_reservations = vec![SwarmBriefFileReservation {
            path_pattern: "src/db/*.rs".to_owned(),
            holder: "CloudyHawk".to_owned(),
            exclusive: true,
            expires_at: Some("2026-05-18T10:00:00Z".to_owned()),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].decision, "blocked_by_owner");
        assert_eq!(cards[0].confidence, "low");
        assert_eq!(
            cards[0].fallback_decision,
            Some("message_owner_before_editing")
        );
        assert!(
            cards[0]
                .proof_obligations
                .contains(&"coordinate_compile_health_blocker_before_rch".to_owned())
        );
        assert!(
            cards[0]
                .evidence_caveats
                .contains(&"compile_health_blocks_rch".to_owned())
        );
    }

    #[test]
    fn recommendation_cards_downgrade_issue_type_epic_rollups() {
        let mut rollup = candidate(
            "bd-epic",
            "SWA2 epic: coordinate crowded checkout fixes",
            "beads_ready",
            Some(1),
        );
        rollup.issue_type = Some("epic".to_owned());
        let concrete = candidate(
            "bd-child",
            "SWA2 child: fix concrete next-action sorting case",
            "beads_ready",
            Some(2),
        );
        let snapshot = snapshot_with_candidates(vec![rollup, concrete]);

        let cards = snapshot.recommendation_cards();

        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].candidate_id.as_deref(), Some("bd-child"));
        assert_eq!(cards[0].decision, "refine_existing_bead");
        assert_eq!(cards[1].candidate_id.as_deref(), Some("bd-epic"));
        assert_eq!(cards[1].decision, "blocked_rollup");
        assert_eq!(cards[1].confidence, "low");
        assert_eq!(
            cards[1].fallback_decision,
            Some("choose_concrete_child_bead")
        );
        assert!(cards[1].suggested_reservations.is_empty());
        assert_eq!(cards[1].overlap.selected_relation, "rollup_not_claimable");
        assert!(
            cards[1]
                .do_not_take_because
                .contains(&"candidate_issue_type:epic".to_owned())
        );
        assert!(
            cards[1]
                .do_not_take_because
                .contains(&"rollup_candidate_not_claimable".to_owned())
        );
        assert!(
            cards[1]
                .proof_obligations
                .contains(&"inspect_claimable_child_bead_before_any_claim".to_owned())
        );
    }

    #[test]
    fn wildcard_path_matching_covers_exact_glob_and_question_patterns() {
        assert!(path_matches_pattern("src/db/mod.rs", "src/db/mod.rs"));
        assert!(path_matches_pattern("src/db/mod.rs", "src/db/*.rs"));
        assert!(path_matches_pattern("src/db/a.rs", "src/db/?.rs"));
        assert!(!path_matches_pattern("src/core/status.rs", "src/db/*.rs"));
    }

    #[test]
    fn work_packet_is_deterministic_read_only_advice_for_safe_candidate() {
        let brief = brief_with_host_profile("workstation", "fresh");
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Implement isolated work packet surface",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let second = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.schema, SWARM_WORK_PACKET_SCHEMA_V1);
        assert_eq!(packet.redaction_status, SWARM_WORK_PACKET_REDACTION_STATUS);
        assert_eq!(packet.packet_id, second.packet_id);
        assert!(packet.packet_id.starts_with("swarm_work_packet_"));
        assert_eq!(packet.observed_state_class, "healthy_small_repo");
        assert_eq!(packet.recommended_action.action, "inspect_and_claim");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(true));
        assert!(packet.tracker_integrity.br_reads_authoritative);
        assert_eq!(packet.tracker_integrity.health, BeadsIntegrityHealth::Ok);
        assert!(packet.mutation_policy.side_effect_free);
        assert!(!packet.mutation_policy.claims_beads);
        assert!(!packet.mutation_policy.reserves_files);
        assert!(!packet.mutation_policy.sends_agent_mail);
        assert!(!packet.mutation_policy.runs_cargo);
        assert!(!packet.mutation_policy.stages_git);
        assert!(!packet.mutation_policy.deletes_files);
        assert_eq!(packet.resource_admission.surface, "work_packet");
        assert_eq!(packet.resource_admission.decision, "admit");
        assert!(!packet.resource_admission.can_authorize_claim);
    }

    #[test]
    fn work_packet_resource_admission_waits_for_rch_when_remote_proof_missing() {
        let brief = brief_with_host_profile("workstation", "fresh");
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Implement isolated work packet surface",
            "beads_ready",
            Some(2),
        )]);
        snapshot.verification.remote_only_required = true;
        snapshot.verification.remote_only_safe = None;
        snapshot.compile_health.safe_to_launch_rch = Some(true);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert!(packet.rch_proof_posture.remote_only_required);
        assert_eq!(
            packet.rch_proof_posture.safe_to_launch_cargo_verification,
            None
        );
        assert_eq!(packet.recommended_action.action, "prefer_static_docs_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .reasons
                .contains(&"rch_remote_verification_required".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"collect_rch_status_before_claim".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );

        let gate = packet.claim_gate(None);

        assert_eq!(gate.verdict, "blocked_by_verification");
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(false));
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"rch_remote_verification_required".to_owned())
        );
        assert_eq!(packet.resource_admission.decision, "wait_for_rch");
        assert_eq!(gate.resource_admission.surface, "claim_gate");
        assert_eq!(gate.resource_admission.decision, "wait_for_rch");
        assert!(!gate.resource_admission.can_authorize_claim);
        assert!(
            gate.resource_admission
                .next_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
        assert!(
            gate.resource_admission
                .next_command_actions
                .iter()
                .any(|action| action.command_id == "resource_admission_rch_status")
        );
    }

    #[test]
    fn work_packet_resource_admission_degrades_to_lean_without_claim_authority() {
        let brief = brief_with_host_profile("workstation", "fresh");
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet resource-admission fixture",
            "beads_ready",
            Some(2),
        )]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["docs/unrelated.md".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-safe"));

        assert_eq!(packet.resource_admission.decision, "degrade_to_lean");
        assert_eq!(
            packet.resource_admission.recommended_profile,
            ResourceOperatingProfile::Constrained.as_str()
        );
        assert_eq!(
            packet.resource_admission.source_posture.workload_pressure,
            "cache_pressure"
        );
        assert!(!packet.resource_admission.can_authorize_claim);
        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(gate.resource_admission.decision, "degrade_to_lean");
        assert!(!gate.resource_admission.can_authorize_claim);
        assert!(gate.unsafe_reasons.is_empty());
    }

    #[test]
    fn work_packet_resource_admission_threads_swarm_host_profile_evidence() {
        // A swarm-capable, freshly calibrated host must surface through the
        // admission projection instead of being flattened to workstation/fresh
        // by hard-coded defaults (bd-cfi8h.1).
        let brief = brief_with_host_profile("swarm", "fresh");
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Implement isolated work packet surface",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-safe"));

        // effectiveProfile/requestedProfile now reflect the host evidence and
        // are explicitly NOT pinned to workstation.
        assert_eq!(
            packet.resource_admission.effective_profile,
            ResourceOperatingProfile::Swarm.as_str()
        );
        assert_ne!(
            packet.resource_admission.effective_profile,
            ResourceOperatingProfile::Workstation.as_str()
        );
        assert_eq!(
            packet.resource_admission.requested_profile,
            Some(ResourceOperatingProfile::Swarm.as_str())
        );
        assert_eq!(
            packet.resource_admission.source_posture.host_calibration,
            "fresh"
        );
        assert_eq!(packet.resource_admission.decision, "admit");
        assert!(!packet.resource_admission.can_authorize_claim);

        // The claim-gate projection re-derives admission from the same stored
        // host evidence, so its profile/calibration agree with the packet.
        assert_eq!(
            gate.resource_admission.effective_profile,
            ResourceOperatingProfile::Swarm.as_str()
        );
        assert_eq!(
            gate.resource_admission.source_posture.host_calibration,
            "fresh"
        );
        assert!(!gate.resource_admission.can_authorize_claim);
    }

    #[test]
    fn work_packet_resource_admission_keeps_claim_unsafe_under_swarm_host_profile() {
        // Even the most permissive host evidence (swarm/fresh) must not flip an
        // unsafe candidate into a claimable one: admission stays advisory.
        let brief = brief_with_host_profile("swarm", "fresh");
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Implement isolated work packet surface",
            "beads_ready",
            Some(2),
        )]);
        snapshot.verification.remote_only_required = true;
        snapshot.verification.remote_only_safe = None;
        snapshot.compile_health.safe_to_launch_rch = Some(true);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(None);

        assert!(!gate.safe_to_claim);
        assert!(!gate.resource_admission.can_authorize_claim);
        assert_eq!(
            gate.resource_admission.effective_profile,
            ResourceOperatingProfile::Swarm.as_str()
        );
    }

    #[test]
    fn work_packet_resource_admission_abstains_when_host_profile_missing() {
        // No host-profile evidence (e.g. an empty/degraded brief) must abstain
        // with an explicit missing-signal reason rather than pretending the
        // host is a fresh workstation.
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Implement isolated work packet surface",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-safe"));

        assert_eq!(packet.resource_admission.decision, "abstain");
        assert_eq!(packet.resource_admission.requested_profile, None);
        assert_eq!(
            packet.resource_admission.source_posture.host_calibration,
            "missing"
        );
        assert!(
            packet
                .resource_admission
                .reason_codes
                .iter()
                .any(|code| code == "host_calibration_missing"),
            "missing host profile must surface host_calibration_missing, got {:?}",
            packet.resource_admission.reason_codes
        );
        assert!(
            packet
                .resource_admission
                .abstention_reasons
                .iter()
                .any(|reason| reason == "missing_required_signal"),
            "missing host profile must abstain on a missing required signal, got {:?}",
            packet.resource_admission.abstention_reasons
        );
        assert!(!packet.resource_admission.can_authorize_claim);
        assert_eq!(gate.resource_admission.decision, "abstain");
        assert!(!gate.resource_admission.can_authorize_claim);
    }

    #[test]
    fn work_packet_resource_admission_abstains_on_stale_host_calibration() {
        // A readable profile with stale calibration keeps the profile mapping
        // but abstains on a stale source-authority signal.
        let brief = brief_with_host_profile("workstation", "stale");
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Implement isolated work packet surface",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.resource_admission.decision, "abstain");
        assert_eq!(
            packet.resource_admission.effective_profile,
            ResourceOperatingProfile::Workstation.as_str()
        );
        assert_eq!(
            packet.resource_admission.requested_profile,
            Some(ResourceOperatingProfile::Workstation.as_str())
        );
        assert_eq!(
            packet.resource_admission.source_posture.host_calibration,
            "stale"
        );
        assert!(
            packet
                .resource_admission
                .abstention_reasons
                .iter()
                .any(|reason| reason == "stale_source_authority"),
            "stale host calibration must abstain on stale_source_authority, got {:?}",
            packet.resource_admission.abstention_reasons
        );
    }

    #[test]
    fn work_packet_tracker_integrity_uses_failed_doctor_stdout_when_parseable() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let options = SwarmBriefCollectOptions::for_workspace("/tmp/project");
        let runner = FailedDoctorJsonRunner {
            stdout: serde_json::json!({
                "ok": false,
                "workspace_health": "recoverable",
                "checks": [
                    {
                        "name": "jsonl.merge_artifacts",
                        "status": "ok",
                        "message": "No merge artifacts",
                        "details": { "files": [] }
                    },
                    {
                        "name": "base_jsonl",
                        "status": "warn",
                        "message": "Merge anchor is older than the live JSONL",
                        "details": { "kind": "stale" }
                    },
                    {
                        "name": "write_lock",
                        "status": "warn",
                        "message": ".beads/.write.lock looks orphaned",
                        "details": { "reason": "stale_mtime" }
                    },
                    {
                        "name": "jsonl.parse",
                        "status": "ok",
                        "message": "Parsed 3590 records",
                        "details": { "records": 3590 }
                    },
                    {
                        "name": "counts.db_vs_jsonl",
                        "status": "ok",
                        "message": "Both have 3590 records",
                        "details": { "db": 3590, "jsonl": 3590 }
                    },
                    {
                        "name": "sync.metadata",
                        "status": "ok",
                        "message": "Database and JSONL are in sync",
                        "details": { "dirty_issues": 0 }
                    }
                ]
            })
            .to_string(),
        };

        let report = collect_work_packet_tracker_integrity(&options, &runner, &brief);

        assert_eq!(report.health, BeadsIntegrityHealth::Ok);
        assert!(report.br_reads_authoritative);
        assert!(!report.external_changes_pending_import);
        assert_eq!(report.jsonl_record_count, 3590);
        assert_eq!(report.db_record_count, 3590);
        assert_eq!(report.merge_artifact_count, 0);
    }

    #[test]
    fn work_packet_blocks_issue_type_rollup_candidates_without_claim_commands() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut rollup = candidate(
            "bd-epic",
            "SWA2 epic: coordinate crowded checkout fixes",
            "beads_ready",
            Some(1),
        );
        rollup.issue_type = Some("epic".to_owned());
        let snapshot = snapshot_with_candidates(vec![rollup]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.candidates.len(), 1);
        assert_eq!(packet.candidates[0].decision, "blocked_rollup");
        assert!(
            packet.candidates[0]
                .unsafe_reasons
                .contains(&"rollup_candidate_not_claimable".to_owned())
        );
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_blocks_claim_when_agent_mail_semantic_readiness_fails() {
        let semantic_failure = degradation(
            SwarmBriefSourceKind::AgentMail,
            AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE,
            "Agent Mail semantic readiness failed with healthLevel=green (malformed_sqlite); reservation and inbox reads are not authoritative.",
            Some("Repair Agent Mail storage.".to_owned()),
        );
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief
            .sources
            .push(crate::core::swarm_brief::SwarmBriefSourceSnapshot {
                source: SwarmBriefSourceKind::AgentMail,
                status: crate::core::swarm_brief::SwarmBriefSourceStatus::Degraded,
                freshness: crate::core::swarm_brief::SwarmBriefSourceFreshness::unknown(),
                provenance: crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
                item_count: 0,
                degraded: vec![semantic_failure.clone()],
            });
        brief.degraded = vec![semantic_failure];
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-docs.1",
            "Document a redaction-safe coordination contract",
            "beads_ready",
            Some(2),
        )]);
        let mut snapshot = snapshot;
        snapshot.degraded = brief
            .degraded
            .iter()
            .map(SwarmNextActionDegradation::from_brief)
            .collect();

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let argv = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| (*part).to_owned())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            packet.coordination.agent_mail.status,
            "semantic_readiness_failed"
        );
        assert_eq!(packet.coordination.agent_mail.health_level, Some("green"));
        assert_eq!(
            packet
                .coordination
                .agent_mail
                .semantic_readiness
                .as_ref()
                .map(|readiness| (readiness.status, readiness.reason)),
            Some(("fail", Some("malformed_sqlite")))
        );
        assert_eq!(
            packet.coordination.agent_mail.reservation_authoritative,
            Some(false)
        );
        assert_eq!(
            packet.coordination.agent_mail.inbox_authoritative,
            Some(false)
        );
        assert!(
            packet
                .coordination
                .agent_mail
                .degraded_codes
                .contains(&AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE.to_owned())
        );
        assert!(
            packet
                .coordination
                .agent_mail
                .degraded_codes
                .contains(&AGENT_MAIL_UNAVAILABLE_CODE.to_owned())
        );
        assert_eq!(packet.recommended_action.action, "prefer_static_docs_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .reasons
                .contains(&AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE.to_owned())
        );
        assert_eq!(packet.candidates[0].decision, "external_state_required");
        assert!(
            packet.candidates[0]
                .unsafe_reasons
                .contains(&AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE.to_owned())
        );
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .iter()
                .all(|command| !command.starts_with("br comments add bd-docs.1"))
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
        assert!(
            !packet
                .recommended_action
                .suggested_commands
                .iter()
                .any(|command| command.contains("br update"))
        );
        let fallback_kinds = packet
            .coordination
            .agent_mail
            .fallback_actions
            .iter()
            .map(|action| action.kind)
            .collect::<Vec<_>>();
        assert!(
            packet
                .coordination
                .agent_mail
                .fallback_actions
                .iter()
                .all(|action| !action.repair_safety.risk_class.is_empty()
                    && !action.repair_safety.next_action.is_empty()
                    && !action.repair_safety.evidence.is_empty())
        );
        assert_eq!(
            fallback_kinds,
            vec![
                "beads_comment",
                "manual_coordination",
                "retry_later",
                "support_bundle",
                "switch_to_static_work",
            ]
        );
        let support_bundle = packet
            .coordination
            .agent_mail
            .fallback_actions
            .iter()
            .find(|action| action.kind == "support_bundle")
            .expect("support bundle fallback emitted");
        let command_action = support_bundle
            .command_action
            .as_ref()
            .expect("support bundle fallback has structured action");
        assert_eq!(
            support_bundle.command.as_deref(),
            Some(command_action.display_command.as_str())
        );
        assert_eq!(
            command_action.argv,
            argv(&[
                "ee",
                "support",
                "bundle",
                "--workspace",
                ".",
                "--redacted",
                "--dry-run",
                "--json"
            ])
        );
        assert_eq!(command_action.copy_safety, "safe_structured_argv");
        assert!(!command_action.shell_required);
        assert!(!command_action.mutates_state);
        assert_eq!(support_bundle.repair_safety.risk_class, "read_only_probe");
        assert_eq!(support_bundle.repair_safety.next_action, "run_directly");
        assert!(!support_bundle.repair_safety.mutates_external_state);
        let manual_coordination = packet
            .coordination
            .agent_mail
            .fallback_actions
            .iter()
            .find(|action| action.kind == "manual_coordination")
            .expect("manual coordination fallback emitted");
        assert_eq!(
            manual_coordination.repair_safety.risk_class,
            "unavailable_or_manual_only"
        );
        assert_eq!(manual_coordination.repair_safety.next_action, "manual_only");
    }

    #[test]
    fn work_packet_preserves_agent_mail_recovery_corrupt_authority_loss() {
        let recovery_corrupt = degradation(
            SwarmBriefSourceKind::AgentMail,
            AGENT_MAIL_UNAVAILABLE_CODE,
            "Agent Mail recovery posture is degraded with healthLevel=green (mode=corrupt, reason=archive_corruption, semanticStatus=pass); reservation and inbox reads are not authoritative.",
            Some("Repair Agent Mail storage.".to_owned()),
        );
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::AgentMail,
            status: SwarmBriefSourceStatus::Degraded,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: vec![recovery_corrupt.clone()],
        });
        brief.degraded = vec![recovery_corrupt];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-docs.1",
            "Document a redaction-safe coordination contract",
            "beads_ready",
            Some(2),
        )]);
        snapshot.degraded = brief
            .degraded
            .iter()
            .map(SwarmNextActionDegradation::from_brief)
            .collect();

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let agent_mail = &packet.coordination.agent_mail;

        assert_eq!(packet.observed_state_class, "agent_mail_recovery_corrupt");
        assert_eq!(agent_mail.status, "unavailable");
        assert_eq!(agent_mail.health_level, Some("green"));
        assert_eq!(agent_mail.reservation_authoritative, Some(false));
        assert_eq!(agent_mail.inbox_authoritative, Some(false));
        assert_eq!(
            agent_mail
                .semantic_readiness
                .as_ref()
                .map(|readiness| (readiness.status, readiness.reason)),
            Some(("pass", None))
        );
        assert_eq!(
            agent_mail.recovery.as_ref().map(|recovery| (
                recovery.mode,
                recovery.status,
                recovery.reason
            )),
            Some(("corrupt", Some("corrupt"), Some("archive_corruption")))
        );
        assert_eq!(agent_mail.durability_state, Some("corrupt"));
        assert_eq!(packet.recommended_action.action, "prefer_static_docs_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .reasons
                .contains(&"agent_mail_recovery_corrupt".to_owned())
        );
        assert!(
            packet.recommended_action.proof_obligations.contains(
                &"do_not_treat_semantic_readiness_pass_as_durability_authority".to_owned()
            )
        );
        assert_eq!(packet.candidates[0].decision, "external_state_required");
        assert!(
            packet.candidates[0]
                .unsafe_reasons
                .contains(&"agent_mail_recovery_corrupt".to_owned())
        );
        let fallback_kinds = agent_mail
            .fallback_actions
            .iter()
            .map(|action| action.kind)
            .collect::<Vec<_>>();
        assert_eq!(
            fallback_kinds,
            vec![
                "beads_comment",
                "manual_coordination",
                "retry_later",
                "support_bundle",
                "switch_to_static_work",
            ]
        );
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .iter()
                .all(|command| !command.contains("agent_mail recovery_corrupt archive_corruption"))
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .iter()
                .all(|command| !command.contains("agent_mail_snapshot.sh")
                    && !command.contains("--agent-mail-snapshot"))
        );
    }

    #[test]
    fn work_packet_preserves_semantic_readiness_health_level_class() {
        let semantic_failure = degradation(
            SwarmBriefSourceKind::AgentMail,
            AGENT_MAIL_SEMANTIC_READINESS_FAILED_CODE,
            "Agent Mail semantic readiness failed with healthLevel=yellow (index_rebuild_required); reservation and inbox reads are not authoritative.",
            Some("Repair Agent Mail storage.".to_owned()),
        );
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief
            .sources
            .push(crate::core::swarm_brief::SwarmBriefSourceSnapshot {
                source: SwarmBriefSourceKind::AgentMail,
                status: crate::core::swarm_brief::SwarmBriefSourceStatus::Degraded,
                freshness: crate::core::swarm_brief::SwarmBriefSourceFreshness::unknown(),
                provenance: crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
                item_count: 0,
                degraded: vec![semantic_failure.clone()],
            });
        brief.degraded = vec![semantic_failure];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-mail.1",
            "Keep Agent Mail health evidence bounded",
            "beads_ready",
            Some(2),
        )]);
        snapshot.degraded = brief
            .degraded
            .iter()
            .map(SwarmNextActionDegradation::from_brief)
            .collect();

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.coordination.agent_mail.health_level, Some("yellow"));
        assert_eq!(
            packet
                .coordination
                .agent_mail
                .semantic_readiness
                .as_ref()
                .map(|readiness| readiness.reason),
            Some(Some("index_rebuild_required"))
        );
    }

    #[test]
    fn work_packet_source_provenance_surfaces_stale_freshness_as_distinct_status() {
        // bd-2z5ly.5: a beads source that reports `freshness.state == "stale"`
        // (JSONL/DB drift) must produce a packet provenance entry with
        // `status == "stale"`, not be collapsed into the looser "degraded"
        // bucket. This lets agents distinguish "evidence is past TTL" from
        // "the collector itself misbehaved".
        use crate::core::swarm_brief::{
            SwarmBriefSourceFreshness, SwarmBriefSourceProvenance, SwarmBriefSourceSnapshot,
            SwarmBriefSourceStatus,
        };

        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Beads,
            status: SwarmBriefSourceStatus::Degraded,
            freshness: SwarmBriefSourceFreshness {
                observed_at: Some("2026-05-23T00:00:00Z".to_owned()),
                age_seconds: None,
                stale_after_seconds: None,
                state: "stale",
            },
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: Vec::new(),
        });
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::AgentMail,
            status: SwarmBriefSourceStatus::Unavailable,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: Vec::new(),
        });
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Bv,
            status: SwarmBriefSourceStatus::NotConfigured,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: Vec::new(),
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        let by_source = packet
            .source_provenance
            .iter()
            .map(|entry| (entry.source.clone(), entry.status))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(by_source.get("beads"), Some(&"stale"));
        assert_eq!(by_source.get("agent-mail"), Some(&"unavailable"));
        assert_eq!(by_source.get("bv"), Some(&"skipped"));

        // The same brief must hash deterministically, even with freshness in
        // the digest input, so repeated packet builds remain stable.
        let second = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        assert_eq!(packet.packet_id, second.packet_id);
        let beads_entry = packet
            .source_provenance
            .iter()
            .find(|entry| entry.source == "beads")
            .expect("beads provenance entry present");
        assert_eq!(beads_entry.freshness.as_deref(), Some("stale"));
    }

    #[test]
    fn work_packet_preserves_collision_and_rch_blocker_evidence() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.in_progress = vec![SwarmBriefBead {
            id: "bd-peer".to_owned(),
            title: "Peer swarm work".to_owned(),
            status: "in_progress".to_owned(),
            priority: Some(2),
            assignee: Some("BlueLake".to_owned()),
            issue_type: None,
            created_at: None,
            updated_at: None,
            latest_comment_at: None,
            comment_count: 0,
            source_bucket: "in_progress".to_owned(),
        }];
        brief.file_surface_risks = vec![crate::core::swarm_brief::SwarmBriefFileSurfaceRisk {
            path_pattern: "src/core/swarm_*.rs".to_owned(),
            git_status_buckets: vec!["modified".to_owned()],
            reservation_holders: vec!["BlueLake".to_owned()],
            related_bead_ids: vec!["bd-peer".to_owned()],
            severity: "high".to_owned(),
            score: 95,
            risk_factors: vec!["active_exclusive_reservation".to_owned()],
            evidence: vec!["reservation:BlueLake:src/core/swarm_*.rs".to_owned()],
            suggested_commands: vec!["message_owner_before_editing".to_owned()],
        }];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-contested",
            "Touch shared swarm collector",
            "bv_top_pick",
            Some(1),
        )]);
        snapshot.compile_health.safe_to_launch_rch = Some(false);
        snapshot.verification.remote_only_safe = Some(false);
        snapshot.degraded = vec![SwarmNextActionDegradation {
            code: "rch_remote_required_fallback_prevented".to_owned(),
            source: "rch".to_owned(),
            severity: "high",
            message: "remote-required fallback prevented local execution".to_owned(),
            repair: Some("wait for RCH topology repair".to_owned()),
        }];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.observed_state_class, "degraded_mail_rch_topology");
        assert_eq!(packet.recommended_action.action, "prefer_static_docs_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.coordination.active_claim_count, 1);
        assert_eq!(packet.coordination.file_collision_count, 1);
        assert_eq!(packet.coordination.file_collisions[0].risk, "high");
        assert_eq!(packet.rch_proof_posture.posture, "degraded_capacity");
        assert!(packet.rch_proof_posture.local_fallback_prevented);
        assert!(
            packet
                .rch_proof_posture
                .blocker_codes
                .contains(&"rch_remote_required_fallback_prevented".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"do_not_run_local_cargo_fallback".to_owned())
        );
        let gate = packet.claim_gate(None);
        assert_eq!(
            gate.source_authority.environment_verdict,
            "proof_environment_blocked"
        );
        assert_eq!(
            gate.source_authority.source_test_verdict,
            "environment_blocked_before_source"
        );
        assert_eq!(
            gate.source_authority.remote_verification_admitted,
            Some(false)
        );
        assert_eq!(
            gate.source_authority.local_cargo_fallback_observed,
            Some(false)
        );
        assert!(gate.recovery_actions.is_empty());
        assert_eq!(
            gate.source_authority.install_freshness_verdict,
            "not_evaluated"
        );
        assert_eq!(gate.source_authority.install_freshness_authoritative, None);
        assert_eq!(gate.source_authority.install_freshness_repair, None);
    }

    #[test]
    fn work_packet_blocks_claim_for_dirty_reserved_candidate_surface() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead(
            "bd-collision",
            "[swarm-work-packet] update swarm next-action ownership classification",
            1,
        )];
        brief.beads.in_progress = vec![SwarmBriefBead {
            id: "bd-owned".to_owned(),
            title: "Peer-owned schema work".to_owned(),
            status: "in_progress".to_owned(),
            priority: Some(2),
            assignee: Some("BlueLake".to_owned()),
            issue_type: None,
            created_at: None,
            updated_at: None,
            latest_comment_at: None,
            comment_count: 0,
            source_bucket: "in_progress".to_owned(),
        }];
        brief.dirty_files = vec![SwarmBriefDirtyFile {
            path: "docs/schemas/ee.swarm_next_action.v1.json".to_owned(),
            status: "M".to_owned(),
        }];
        brief.file_surface_risks = vec![crate::core::swarm_brief::SwarmBriefFileSurfaceRisk {
            path_pattern: "docs/schemas/ee.swarm_next_action.v1.json".to_owned(),
            git_status_buckets: vec!["modified".to_owned()],
            reservation_holders: vec!["BlueLake".to_owned()],
            related_bead_ids: vec!["bd-owned".to_owned()],
            severity: "high".to_owned(),
            score: 95,
            risk_factors: vec!["active_exclusive_reservation".to_owned()],
            evidence: vec![
                "reservation:BlueLake:docs/schemas/ee.swarm_next_action.v1.json".to_owned(),
            ],
            suggested_commands: vec!["message_owner_before_editing".to_owned()],
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = packet
            .candidates
            .iter()
            .find(|candidate| candidate.id == "bd-collision")
            .expect("candidate remains visible");

        assert_eq!(packet.observed_state_class, "crowded_checkout");
        assert_eq!(packet.coordination.active_claim_count, 1);
        assert_eq!(packet.coordination.file_collision_count, 1);
        assert_eq!(
            packet.coordination.file_collisions[0].path_pattern,
            "docs/schemas/ee.swarm_next_action.v1.json"
        );
        assert_eq!(
            packet.coordination.file_collisions[0].owners,
            vec!["BlueLake"]
        );
        assert_eq!(candidate.decision, "unsafe_due_to_conflict");
        assert_eq!(candidate.collision_risk, "high");
        assert!(
            candidate
                .source_refs
                .contains(&"br://bd-collision".to_owned())
        );
        assert!(
            candidate.unsafe_reasons.contains(
                &"dirty_path_overlap:docs/schemas/ee.swarm_next_action.v1.json".to_owned()
            )
        );
        assert!(
            candidate.unsafe_reasons.contains(
                &"file_collision:high:docs/schemas/ee.swarm_next_action.v1.json".to_owned()
            )
        );
        assert!(candidate.unsafe_reasons.contains(
            &"file_collision_owner:BlueLake:docs/schemas/ee.swarm_next_action.v1.json".to_owned()
        ));
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"file_collision_related_bead:bd-owned".to_owned())
        );
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
        assert!(
            !packet
                .recommended_action
                .suggested_commands
                .iter()
                .any(|command| command.contains("br update"))
        );
        let packet_json = serde_json::to_string(&packet).expect("packet serializes");
        assert!(packet_json.contains("BlueLake"));
        assert!(packet_json.contains("docs/schemas/ee.swarm_next_action.v1.json"));
        assert_eq!(packet.redaction_status, SWARM_WORK_PACKET_REDACTION_STATUS);
        assert!(!packet_json.contains("raw mail body"));
    }

    #[test]
    fn work_packet_normalizes_verifier_topology_refusal_into_rch_posture() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-proof", "Test RCH verifier evidence", 2)];
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "schema": "ee.rch.verify.v1",
            "status": "rch_environment_failure",
            "command_text": "cargo test --test rch_verify_contract",
            "command_kind": "cargo_test",
            "command_hash": "cd825533cce8c288",
            "remote_required": true,
            "retry_after": "2026-05-23T07:00:00Z",
            "error_codes": ["RCH-E327"],
            "degraded_codes": [
                "rch_verify_remote_command_failed",
                "rch_verify_topology_blocked",
                "rch_verify_local_fallback_refused",
                "rch_verify_remote_marker_missing"
            ]
        }));

        let packet = SwarmWorkPacket::from_swarm_brief_with_verifier_evidence(&brief, &evidence);

        assert_eq!(packet.rch_proof_posture.posture, "topology_blocked");
        assert!(packet.rch_proof_posture.source_enabled);
        assert!(packet.rch_proof_posture.remote_only_required);
        assert_eq!(
            packet.rch_proof_posture.safe_to_launch_cargo_verification,
            Some(false)
        );
        assert!(packet.rch_proof_posture.local_fallback_prevented);
        assert!(
            packet
                .rch_proof_posture
                .blocker_codes
                .contains(&"rch_worker_topology_blocked".to_owned())
        );
        assert!(
            packet
                .rch_proof_posture
                .blocker_codes
                .contains(&"rch_remote_required_fallback_prevented".to_owned())
        );
        assert_eq!(
            packet.rch_proof_posture.retry_after.as_deref(),
            Some("2026-05-23T07:00:00Z")
        );
        assert_eq!(packet.rch_proof_posture.known_blockers.len(), 1);
        assert_eq!(packet.rch_proof_posture.known_blockers[0].code, "RCH-E327");
        assert!(
            packet.rch_proof_posture.known_blockers[0]
                .fingerprint
                .starts_with("sha256:")
        );
        assert_eq!(
            packet.rch_proof_posture.known_blockers[0]
                .command_hash
                .as_deref(),
            Some("cd825533cce8c288")
        );
        assert_eq!(
            packet.rch_proof_posture.known_blockers[0]
                .remediation_bead
                .as_deref(),
            Some("bd-17c65.10.17.1.2")
        );
        assert_eq!(
            packet.verification.required_commands[0].last_outcome,
            "environment_blocked"
        );
        assert_eq!(
            packet.verification.required_commands[0]
                .last_command_hash
                .as_deref(),
            Some("cd825533cce8c288")
        );
        assert_eq!(packet.recommended_action.action, "prefer_static_docs_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"do_not_run_local_cargo_fallback".to_owned())
        );

        let gate = packet.claim_gate(Some("bd-proof"));
        assert_eq!(gate.verdict, "blocked_by_verification");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority.environment_verdict,
            "proof_environment_blocked"
        );
        assert_eq!(
            gate.source_authority.source_test_verdict,
            "environment_blocked_before_source"
        );
        assert_eq!(
            gate.source_authority.remote_verification_admitted,
            Some(false)
        );
        assert_eq!(
            gate.source_authority.local_cargo_fallback_observed,
            Some(false)
        );
        assert!(gate.degraded_codes.contains(&"RCH-E327".to_owned()));
        assert!(
            gate.degraded_codes
                .contains(&"rch_verify_topology_blocked".to_owned())
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"rch_blocker_code:rch_worker_topology_blocked".to_owned())
        );
        assert!(gate.unsafe_reasons.contains(&format!(
            "rch_known_blocker_fingerprint:{}",
            packet.rch_proof_posture.known_blockers[0].fingerprint
        )));
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| !action.argv.iter().any(|arg| arg == "cargo"))
        );
        assert!(gate.next_command_actions.iter().any(|action| {
            action.command_id == "rch_topology_audit"
                && action.display_command.contains("topology-audit")
                && !action.mutates_state
        }));
        assert!(gate.next_command_actions.iter().any(|action| {
            action.command_id == "rch_worker_root_canary"
                && action.display_command == "scripts/rch_lane_doctor.sh --worker-canary"
                && !action.mutates_state
        }));
        assert_eq!(
            gate.recovery_actions
                .iter()
                .map(|action| action.kind)
                .collect::<Vec<_>>(),
            vec!["run_rch_topology_audit", "run_rch_worker_root_canary"]
        );
    }

    #[test]
    fn work_packet_blocks_selector_admission_contradiction() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-selector", "Test selector admission proof", 2)];
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "schema": "ee.rch.verify.v1",
            "status": "remote_ready",
            "command_text": "cargo test --test contracts why_not_selected -- --nocapture",
            "command_kind": "cargo_test",
            "command_hash": "selector-contradiction",
            "remote_required": true,
            "selector_admission_probe": {
                "schema": "ee.rch.selector_admission_probe.v1",
                "status": "selection_failed",
                "required_runtime": "Rust",
                "workers_reported": ["worker-01"],
                "daemon_workers_reported": ["worker-01"],
                "workers_reported_count": 1,
                "daemon_workers_reported_count": 1,
                "selected_worker": null,
                "selection_failure_reason": "no_workers_with_rust_installed",
                "workers_vs_selection_contradiction": true,
                "path_normalization_warning": null,
                "remote_required": true,
                "local_fallback_refused": true,
                "admission_blocker": null
            }
        }));

        assert_eq!(evidence.len(), 1);
        let packet = SwarmWorkPacket::from_swarm_brief_with_verifier_evidence(&brief, &evidence);

        assert_eq!(packet.rch_proof_posture.posture, "degraded_capacity");
        assert_eq!(
            packet.rch_proof_posture.safe_to_launch_cargo_verification,
            Some(false)
        );
        assert!(packet.rch_proof_posture.local_fallback_prevented);
        assert!(
            packet
                .rch_proof_posture
                .blocker_codes
                .contains(&"rch_selector_admission_contradiction".to_owned())
        );
        let selector = packet
            .rch_proof_posture
            .selector_admission_probe
            .as_ref()
            .expect("selector admission probe should be preserved");
        assert!(selector.workers_vs_selection_contradiction);
        assert_eq!(
            selector.selection_failure_reason.as_deref(),
            Some("no_workers_with_rust_installed")
        );
        assert!(selector.admission_blocker.is_none());
        assert_eq!(packet.recommended_action.action, "prefer_static_docs_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert!(
            packet
                .recommended_action
                .reasons
                .contains(&"rch_remote_verification_blocked".to_owned())
        );

        let gate = packet.claim_gate(Some("bd-selector"));

        assert_eq!(gate.verdict, "blocked_by_verification");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"rch_remote_verification_blocked".to_owned())
        );
    }

    #[test]
    fn work_packet_preserves_selector_admission_blocker_details() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-active", "Needs active-project blocker proof", 2)];
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "schema": "ee.rch.verify.v1",
            "status": "rch_environment_failure",
            "command_text": "cargo test --test error_recall_e2e -- --nocapture",
            "command_kind": "cargo_test",
            "command_hash": "selector-active-project",
            "remote_required": true,
            "selector_admission_probe": {
                "schema": "ee.rch.selector_admission_probe.v1",
                "status": "selection_failed",
                "required_runtime": "Rust",
                "workers_reported": ["worker-a"],
                "daemon_workers_reported": ["worker-a"],
                "workers_reported_count": 1,
                "daemon_workers_reported_count": 1,
                "selected_worker": null,
                "selection_failure_reason": "active_project_exclusion",
                "workers_vs_selection_contradiction": false,
                "path_normalization_warning": null,
                "remote_required": true,
                "local_fallback_refused": true,
                "admission_blocker": {
                    "kind": "active_project_exclusion",
                    "retry_guidance": "wait_for_active_build_or_coordinate_with_owner",
                    "evidence": "[RCH] selection blocked: active_project_exclusion=1",
                    "active_build_id": 29879340221071367_u64,
                    "active_command_preview": "cargo test --test error_recall_e2e -- --nocapture",
                    "active_command_hash": "sha256:2222222222222222222222222222222222222222222222222222222222222222",
                    "worker_id": "worker-a",
                    "worker_posture": "active",
                    "progress_age_secs": 7,
                    "next_action": "wait_for_active_build_or_contact_owner_before_retry"
                }
            }
        }));

        let packet = SwarmWorkPacket::from_swarm_brief_with_verifier_evidence(&brief, &evidence);
        let selector = packet
            .rch_proof_posture
            .selector_admission_probe
            .as_ref()
            .expect("selector admission probe should be preserved");
        let blocker = selector
            .admission_blocker
            .as_ref()
            .expect("admission blocker should be preserved");

        assert_eq!(blocker.kind, "active_project_exclusion");
        assert_eq!(blocker.active_build_id, Some(29879340221071367));
        assert_eq!(blocker.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(blocker.worker_posture.as_deref(), Some("active"));
        assert_eq!(blocker.progress_age_secs, Some(7));
        assert_eq!(
            blocker.next_action.as_deref(),
            Some("wait_for_active_build_or_contact_owner_before_retry")
        );

        let packet_json = serde_json::to_value(&packet).expect("serialize work packet");
        let serialized_blocker = packet_json
            .pointer("/rchProofPosture/selectorAdmissionProbe/admissionBlocker")
            .and_then(Value::as_object)
            .expect("serialized blocker");
        assert!(serialized_blocker.get("activeBuildId").is_some());
        assert!(serialized_blocker.get("heartbeatAgeSecs").is_none());
        assert!(serialized_blocker.get("ownerEscalation").is_none());
    }

    #[test]
    fn work_packet_emits_structured_command_actions_for_agent_commands() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Emit safe command argv",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let argv = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| (*part).to_owned())
                .collect::<Vec<_>>()
        };

        let display_commands = packet
            .recommended_action
            .suggested_command_actions
            .iter()
            .map(|action| action.display_command.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            packet.recommended_action.suggested_commands,
            display_commands
        );
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"run_claim_gate_before_claim".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| !action.mutates_state),
            "packet-level command advice must be read-only"
        );

        let show_candidate = packet
            .recommended_action
            .suggested_command_actions
            .iter()
            .find(|action| action.command_id == "bead_show_candidate")
            .expect("show candidate action emitted");
        assert_eq!(
            show_candidate.argv,
            argv(&["br", "show", "bd-safe", "--json"])
        );
        assert_eq!(show_candidate.copy_safety, "safe_structured_argv");
        assert!(!show_candidate.shell_required);
        assert!(!show_candidate.mutates_state);

        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate"),
            "packet-level command advice must leave claims to the claim gate"
        );

        let gate = packet.claim_gate(Some("bd-safe"));
        let claim_candidate = gate
            .claim_command_action
            .as_ref()
            .expect("claim gate emits claim candidate action when safe");
        assert_eq!(claim_candidate.command_id, "bead_claim_candidate");
        assert_eq!(
            claim_candidate.argv,
            argv(&[
                "br",
                "update",
                "bd-safe",
                "--status",
                "in_progress",
                "--json"
            ])
        );
        assert!(claim_candidate.mutates_state);
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );

        let claim_candidate_in_packet = packet
            .recommended_action
            .suggested_command_actions
            .iter()
            .find(|action| action.command_id == "bead_claim_candidate");
        assert!(claim_candidate_in_packet.is_none());

        let rch_command = packet
            .verification
            .required_commands
            .iter()
            .find(|command| command.command_id == "cargo_check_all_targets")
            .expect("RCH command emitted");
        assert_eq!(
            rch_command.command_action.command_id,
            rch_command.command_id
        );
        assert_eq!(
            rch_command.command_action.argv,
            argv(&[
                "env",
                "RCH_REQUIRE_REMOTE=1",
                "scripts/rch_verify.sh",
                "--",
                "cargo",
                "check",
                "--all-targets"
            ])
        );
        assert_eq!(
            rch_command.command_action.copy_safety,
            "safe_structured_argv"
        );
        assert!(!rch_command.command_action.shell_required);
        assert!(rch_command.command_action.mutates_state);

        for command in packet
            .verification
            .required_commands
            .iter()
            .chain(packet.verification.static_checks.iter())
        {
            assert_eq!(command.command_action.command_id, command.command_id);
            assert_eq!(command.command_action.copy_safety, "safe_structured_argv");
            assert!(!command.command_action.shell_required);
            assert!(!command.command_action.argv.is_empty());
        }
    }

    #[test]
    fn work_packet_claim_gate_allows_claim_only_for_safe_candidate() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet candidate",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(None);
        let second = packet.claim_gate(None);

        assert_eq!(gate.schema, SWARM_WORK_PACKET_CLAIM_GATE_SCHEMA_V1);
        assert_eq!(gate.gate_id, second.gate_id);
        assert_eq!(gate.packet_id, packet.packet_id);
        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| candidate.id.as_str()),
            Some("bd-safe")
        );
        assert!(gate.unsafe_reasons.is_empty());
        assert_eq!(gate.recommended_safe_to_claim, Some(true));
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
        assert!(
            gate.next_command_actions
                .iter()
                .any(|action| action.command_id == "bead_show_candidate")
        );
        assert_eq!(
            gate.claim_command_action
                .as_ref()
                .map(|action| action.command_id),
            Some("bead_claim_candidate")
        );
        assert_eq!(
            gate.source_authority.environment_verdict,
            "remote_verification_admitted"
        );
        assert_eq!(gate.source_authority.source_test_verdict, "not_evaluated");
        assert_eq!(
            gate.source_authority.remote_verification_admitted,
            Some(true)
        );
        assert_eq!(
            gate.source_authority.local_cargo_fallback_observed,
            Some(false)
        );
    }

    #[test]
    fn work_packet_claim_gate_source_authority_uses_attestation_summary() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet candidate",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let summary = work_packet_claim_gate_attestation_summary(&packet);
        let gate = packet.claim_gate(None);

        assert!(summary.safe_to_claim);
        assert_eq!(
            summary.environment_verdict,
            EnvironmentAttestationVerdict::RemoteVerificationAdmitted
        );
        assert_eq!(
            summary.source_test_verdict,
            EnvironmentAttestationSourceTestVerdict::NotEvaluated
        );
        assert_eq!(summary.remote_verification_admitted, Some(true));
        assert!(!summary.local_cargo_fallback_observed);
        assert_eq!(
            gate.source_authority.environment_verdict,
            environment_attestation_verdict_label(summary.environment_verdict)
        );
        assert_eq!(
            gate.source_authority.source_test_verdict,
            environment_attestation_source_test_verdict_label(summary.source_test_verdict)
        );
        assert_eq!(
            gate.source_authority.remote_verification_admitted,
            summary.remote_verification_admitted
        );
        assert_eq!(
            gate.source_authority.local_cargo_fallback_observed,
            Some(summary.local_cargo_fallback_observed)
        );
    }

    #[test]
    fn source_authority_snapshot_projects_all_read_only_sources() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.sources = vec![
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::AgentMail,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
                2,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::Beads,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::command(
                    "br",
                    &[
                        "ready",
                        "--limit",
                        "0",
                        "--json",
                        "--no-auto-import",
                        "--no-auto-flush",
                        "--allow-stale",
                    ],
                ),
                1,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::Bv,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::command(
                    "bv",
                    &["--robot-triage"],
                ),
                1,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::Git,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::command(
                    "git",
                    &["status", "--short"],
                ),
                0,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::HostProfile,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
                1,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::MemoryDrift,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
                1,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::Rch,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::command(
                    "rch",
                    &["status", "--json"],
                ),
                1,
            ),
            crate::core::swarm_brief::SwarmBriefSourceSnapshot::ready(
                SwarmBriefSourceKind::Toolchain,
                crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
                9,
            ),
        ];
        brief.beads.ready = vec![SwarmBriefBead {
            id: "bd-safe".to_owned(),
            title: "Safe source-authority collector test".to_owned(),
            status: "open".to_owned(),
            priority: Some(2),
            assignee: None,
            issue_type: Some("task".to_owned()),
            created_at: None,
            updated_at: None,
            latest_comment_at: None,
            comment_count: 0,
            source_bucket: "ready".to_owned(),
        }];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.source_authority_command_timeout_ms = 1_234;
        packet
            .apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness::fresh());
        let mut actionable_ids = vec!["bd-safe".to_owned()];
        actionable_ids.extend((0..33).map(|index| format!("bd-extra-{index:02}")));
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(actionable_ids.len() as u64),
            candidate_ids: actionable_ids,
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });

        let authority = packet.source_authority_snapshot(Some("bd-safe"));

        assert_eq!(authority.schema, SOURCE_AUTHORITY_SNAPSHOT_SCHEMA_V1);
        assert_eq!(
            authority.redaction_status,
            SOURCE_AUTHORITY_REDACTION_STATUS
        );
        let source_kinds = authority
            .sources
            .iter()
            .map(|source| source.source_kind)
            .collect::<Vec<_>>();
        assert_eq!(source_kinds, source_authority_source_kinds().to_vec());

        let actionable = authority
            .sources
            .iter()
            .find(|source| source.source_kind == "actionable_queue")
            .expect("actionable queue source");
        assert_eq!(actionable.state, "ready");
        assert!(actionable.authoritative);
        assert_eq!(actionable.budget.command_budget_ms, Some(1_234));
        assert_eq!(actionable.budget.retry_budget, 3);
        let actionable_extension = actionable
            .actionable_queue
            .as_ref()
            .expect("actionable extension");
        assert_eq!(
            actionable_extension.command_template,
            ACTIONABLE_QUEUE_COMMAND_TEMPLATE
        );
        assert_eq!(actionable_extension.candidate_ids.len(), 32);
        assert_eq!(actionable_extension.truncated_candidate_count, 2);

        let bv = authority
            .sources
            .iter()
            .find(|source| source.source_kind == "bv")
            .expect("bv source");
        assert_eq!(bv.state, "degraded_read_only");
        assert!(!bv.authoritative, "BV ranking remains advisory");

        let candidate = authority
            .candidate_evidence
            .as_ref()
            .expect("candidate evidence");
        assert_eq!(candidate.lookup_outcome, "candidate_present");
        assert_eq!(candidate.present_in, vec!["actionable_queue".to_owned()]);
        assert!(!authority.overall.fail_closed);

        let gate = packet.claim_gate(Some("bd-safe"));
        let gate_snapshot = &gate.source_authority_snapshot;
        assert_eq!(gate_snapshot.schema, SOURCE_AUTHORITY_SNAPSHOT_SCHEMA_V1);
        assert_eq!(gate_snapshot.snapshot_id, authority.snapshot_id);
        assert_eq!(gate_snapshot.provenance_hash, authority.provenance_hash);
        assert_eq!(gate_snapshot.overall.verdict, authority.overall.verdict);
        assert_eq!(gate.actionable_queue.candidate_ids.len(), 32);
        assert_eq!(gate.actionable_queue.truncated_candidate_count, 2);
        assert_eq!(
            gate_snapshot
                .candidate_evidence
                .as_ref()
                .expect("gate candidate evidence")
                .lookup_outcome,
            "candidate_present"
        );
        assert_eq!(
            gate_snapshot
                .source_states
                .iter()
                .map(|source| source.source_kind)
                .collect::<Vec<_>>(),
            source_authority_source_kinds().to_vec()
        );

        let rendered = serde_json::to_string(&authority).expect("serialize source authority");
        for forbidden in [
            "br update",
            "file_reservation",
            "send_message",
            "cargo test",
            "/Users/",
            "body_md",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "source-authority snapshot leaked forbidden marker {forbidden}"
            );
        }
    }

    #[test]
    fn source_authority_timeout_preserves_stale_candidate_without_absence() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Safe source-authority timeout candidate",
            "beads_ready",
            Some(2),
        )]);
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_TIMED_OUT,
            exit_class: "timeout",
            row_count: None,
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });

        let authority = packet.source_authority_snapshot(Some("bd-safe"));
        let actionable = authority
            .sources
            .iter()
            .find(|source| source.source_kind == "actionable_queue")
            .expect("actionable queue source");
        assert_eq!(actionable.state, "timed_out");
        assert!(!actionable.authoritative);
        assert_eq!(actionable.exit.exit_class, "timeout");
        assert_eq!(actionable.exit.exit_code, Some(124));
        assert_eq!(
            actionable.partial_data.dropped_sections,
            vec!["actionable_rows".to_owned()]
        );

        let candidate = authority
            .candidate_evidence
            .as_ref()
            .expect("candidate evidence");
        assert_eq!(candidate.lookup_outcome, "candidate_lookup_timed_out");
        assert_eq!(
            candidate.unavailable_in,
            vec!["actionable_queue".to_owned()]
        );
        assert_eq!(candidate.absent_from, Vec::<String>::new());
        assert_eq!(
            candidate.stale_fallback_presence,
            SwarmSourceAuthorityStaleFallbackPresence {
                present: Some(true),
                source_kind: Some("beads"),
                fallback_age_ms: None,
            }
        );
        assert_eq!(authority.overall.verdict, "fail_closed_timeout");
        assert!(authority.overall.fail_closed);
        assert!(authority.degraded.iter().any(|entry| {
            entry.code == "source_authority_actionable_queue_timed_out"
                && entry.source_kind.as_deref() == Some("actionable_queue")
        }));

        let gate = packet.claim_gate(Some("bd-safe"));
        let gate_candidate = gate
            .source_authority_snapshot
            .candidate_evidence
            .as_ref()
            .expect("gate candidate evidence");
        assert_eq!(gate_candidate.lookup_outcome, "candidate_lookup_timed_out");
        assert_eq!(gate_candidate.stale_fallback_present, Some(true));
        assert!(gate.source_authority_snapshot.overall.fail_closed);
        assert!(
            gate.source_authority_snapshot
                .degraded_codes
                .iter()
                .any(|code| { code == "source_authority_actionable_queue_timed_out" })
        );
    }

    #[test]
    fn work_packet_claim_gate_attestation_summary_marks_local_cargo_bypass() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet candidate",
            "beads_ready",
            Some(2),
        )]);
        snapshot.degraded = vec![SwarmNextActionDegradation {
            code: "local_cargo_bypass_detected".to_owned(),
            source: "local-cargo-tripwire".to_owned(),
            severity: "high",
            message: "Local Cargo process observed in a remote-only lane.".to_owned(),
            repair: Some("Stop local Cargo and rerun through scripts/rch_verify.sh.".to_owned()),
        }];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let summary = work_packet_claim_gate_attestation_summary(&packet);
        let gate = packet.claim_gate(None);

        assert!(!summary.safe_to_claim);
        assert_eq!(
            summary.environment_verdict,
            EnvironmentAttestationVerdict::LocalCargoBypassDetected
        );
        assert!(summary.local_cargo_fallback_observed);
        assert_eq!(
            gate.source_authority.environment_verdict,
            "local_cargo_bypass_detected"
        );
        assert_eq!(gate.source_authority.source_test_verdict, "not_evaluated");
        assert_eq!(
            gate.source_authority.local_cargo_fallback_observed,
            Some(true)
        );
    }

    #[test]
    fn work_packet_claim_gate_blocks_stale_installed_binary_authority() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet candidate",
            "beads_ready",
            Some(2),
        )]);
        snapshot.degraded = vec![SwarmNextActionDegradation {
            code: "stale_binary_suspected".to_owned(),
            source: "install-freshness".to_owned(),
            severity: "warning",
            message: "Installed ee may be stale for the claim-gate contract.".to_owned(),
            repair: Some("Run ee install check --json --offline.".to_owned()),
        }];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let summary = work_packet_claim_gate_attestation_summary(&packet);
        let gate = packet.claim_gate(None);

        assert_eq!(packet.recommended_action.safe_to_claim, Some(true));
        assert!(!summary.safe_to_claim);
        assert_eq!(
            summary.environment_verdict,
            EnvironmentAttestationVerdict::StaleBinarySuspected
        );
        assert_eq!(gate.verdict, "blocked_by_verification");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority.environment_verdict,
            "stale_binary_suspected"
        );
        assert_eq!(gate.source_authority.install_freshness_verdict, "stale");
        assert_eq!(
            gate.source_authority.install_freshness_authoritative,
            Some(false)
        );
        assert!(
            gate.source_authority
                .install_freshness_repair
                .is_some_and(|repair| repair.contains("ee install check"))
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"install_freshness:stale".to_owned())
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"claim_gate_install_freshness_not_authoritative".to_owned())
        );
        assert!(
            gate.degraded_codes
                .contains(&"stale_binary_suspected".to_owned())
        );
        assert_eq!(
            gate.recovery_actions
                .iter()
                .map(|action| action.kind)
                .collect::<Vec<_>>(),
            vec![
                "verify_source_version",
                "plan_current_artifact_adoption",
                "request_operator_exception"
            ]
        );
        assert!(gate.recovery_actions[0].command_action.is_some());
        assert!(gate.recovery_actions[1].command_action.is_some());
        assert!(gate.recovery_actions[2].command_action.is_none());
    }

    #[test]
    fn work_packet_claim_gate_blocks_critical_toolchain_stale_ee() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let toolchain_degradation = crate::core::swarm_brief::SwarmBriefDegradation::warning(
            SwarmBriefSourceKind::Toolchain,
            "stale_binary_suspected",
            "ee toolchain provenance reports a stale installed binary.",
            Some("ee install check --json --offline".to_owned()),
        );
        brief.sources = vec![crate::core::swarm_brief::SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Toolchain,
            status: crate::core::swarm_brief::SwarmBriefSourceStatus::Degraded,
            freshness: crate::core::swarm_brief::SwarmBriefSourceFreshness::current(),
            provenance: crate::core::swarm_brief::SwarmBriefSourceProvenance::local_probe(),
            item_count: 9,
            degraded: vec![toolchain_degradation.clone()],
        }];

        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate stale toolchain candidate",
            "beads_ready",
            Some(2),
        )]);
        snapshot.degraded = vec![SwarmNextActionDegradation {
            code: toolchain_degradation.code.clone(),
            source: toolchain_degradation.source.as_str().to_owned(),
            severity: toolchain_degradation.severity,
            message: toolchain_degradation.message.clone(),
            repair: toolchain_degradation.repair.clone(),
        }];

        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet
            .apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness::fresh());
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(1),
            candidate_ids: vec!["bd-safe".to_owned()],
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });

        let gate = packet.claim_gate(Some("bd-safe"));

        assert_eq!(gate.verdict, "blocked_by_verification");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"toolchain_authority:stale_binary_suspected".to_owned())
        );
        assert!(
            gate.degraded_codes
                .contains(&"stale_binary_suspected".to_owned())
        );
        let toolchain = gate
            .source_authority_snapshot
            .source_states
            .iter()
            .find(|source| source.source_kind == "toolchain")
            .expect("toolchain source authority row");
        assert_eq!(toolchain.state, "degraded_read_only");
        assert!(!toolchain.authoritative);
        assert!(gate.source_authority_snapshot.overall.fail_closed);
        assert_eq!(
            gate.source_authority_snapshot.overall.verdict,
            "fail_closed_insufficient_authority"
        );
    }

    #[test]
    fn work_packet_claim_gate_surfaces_collected_fresh_install_authority() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet candidate",
            "beads_ready",
            Some(2),
        )]);

        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet
            .apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness::fresh());
        let gate = packet.claim_gate(None);

        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(gate.source_authority.install_freshness_verdict, "fresh");
        assert_eq!(
            gate.source_authority.install_freshness_authoritative,
            Some(true)
        );
        assert_eq!(gate.source_authority.install_freshness_repair, None);
        assert!(gate.recovery_actions.is_empty());
        assert!(
            !packet
                .degraded
                .iter()
                .any(|degradation| degradation.source == "install-freshness")
        );
    }

    #[test]
    fn work_packet_claim_gate_blocks_collected_non_authoritative_install_verdict() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-safe",
            "Gate safe work-packet candidate",
            "beads_ready",
            Some(2),
        )]);

        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness {
            verdict: "shadowed_binary",
            authoritative: Some(false),
            repair: Some(CLAIM_GATE_INSTALL_FRESHNESS_REPAIR),
            blocks_claim: true,
        });
        let gate = packet.claim_gate(None);

        assert_eq!(gate.verdict, "blocked_by_verification");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority.install_freshness_verdict,
            "shadowed_binary"
        );
        assert_eq!(
            gate.source_authority.install_freshness_authoritative,
            Some(false)
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"install_freshness:shadowed_binary".to_owned())
        );
        assert!(
            gate.degraded_codes
                .contains(&"stale_binary_suspected".to_owned())
        );
        assert_eq!(
            gate.recovery_actions
                .iter()
                .map(|action| action.kind)
                .collect::<Vec<_>>(),
            vec![
                "verify_source_version",
                "plan_current_artifact_adoption",
                "request_operator_exception"
            ]
        );
    }

    #[test]
    fn work_packet_claim_gate_scopes_conflicts_to_candidate_paths() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![crate::core::swarm_brief::SwarmBriefFileSurfaceRisk {
            path_pattern: "tests/**".to_owned(),
            git_status_buckets: Vec::new(),
            reservation_holders: Vec::new(),
            related_bead_ids: vec!["bd-other-tests".to_owned()],
            severity: "high".to_owned(),
            score: 100,
            risk_factors: vec!["ready_bead_likely_surface".to_owned()],
            evidence: vec!["bead:bd-other-tests:ready:touch test suite".to_owned()],
            suggested_commands: vec!["br show bd-other-tests --json".to_owned()],
        }];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-pack",
            "Improve context pack export",
            "beads_ready",
            Some(1),
        )]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["docs/unrelated.md".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = packet
            .candidates
            .iter()
            .find(|candidate| candidate.id == "bd-pack")
            .expect("pack candidate present");

        assert_eq!(packet.coordination.file_collision_count, 1);
        assert_eq!(
            packet.coordination.file_collisions[0].path_pattern,
            "tests/**"
        );
        assert_eq!(candidate.ownership, "unassigned");
        assert_eq!(candidate.edit_scope.state, "known");
        assert!(!candidate.edit_scope.paths.is_empty());
        assert_eq!(candidate.decision, "safe_to_claim");
        assert_eq!(candidate.collision_risk, "none");
        assert!(
            !candidate
                .unsafe_reasons
                .contains(&"high_risk_dirty_surface:tests/**".to_owned())
        );
        assert!(
            !candidate
                .unsafe_reasons
                .contains(&"dirty_checkout_path_count:1".to_owned())
        );

        let gate = packet.claim_gate(Some("bd-pack"));

        assert_eq!(packet.recommended_action.safe_to_claim, Some(true));
        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(true));
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| candidate.collision_risk),
            Some("none")
        );
        assert!(gate.unsafe_reasons.is_empty());
        assert_eq!(
            gate.claim_command_action
                .as_ref()
                .map(|action| action.command_id),
            Some("bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_claim_gate_uses_candidate_scoped_recommendation_safety() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut blocked = candidate("bd-blocked", "Blocked candidate", "beads_ready", Some(1));
        blocked.blocked_by = vec!["bd-parent".to_owned()];
        let snapshot = snapshot_with_candidates(vec![
            candidate(
                "bd-safe",
                "Gate safe work-packet candidate",
                "beads_ready",
                Some(2),
            ),
            blocked,
        ]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-blocked"));

        assert_eq!(packet.recommended_action.safe_to_claim, Some(true));
        assert_eq!(gate.verdict, "blocked_by_dependency");
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(false));
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_decision:blocked_by_dependency".to_owned())
        );
    }

    #[test]
    fn work_packet_claim_gate_explicit_safe_candidate_is_independent_of_packet_recommendation() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![
            candidate(
                "bd-one",
                "Recommended safe work-packet candidate",
                "beads_ready",
                Some(1),
            ),
            candidate(
                "bd-two",
                "Different safe work-packet candidate",
                "beads_ready",
                Some(2),
            ),
        ]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-two"));

        assert_eq!(
            packet.recommended_action.candidate_id.as_deref(),
            Some("bd-one")
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(true));
        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(true));
        assert!(
            gate.unsafe_reasons
                .iter()
                .all(|reason| { !reason.starts_with("packet_recommendation_candidate_mismatch") })
        );
        assert_eq!(
            gate.claim_command_action
                .as_ref()
                .and_then(|action| action.argv.get(2))
                .map(String::as_str),
            Some("bd-two")
        );
    }

    #[test]
    fn requested_candidate_hydration_resolves_safe_leaf_outside_packet_candidates() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-ranked",
            "Bounded packet recommendation",
            "beads_ready",
            Some(1),
        )]);
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet
            .apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness::fresh());
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(2),
            candidate_ids: vec!["bd-ranked".to_owned(), "bd-requested".to_owned()],
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-requested",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-requested",
                    "Hydrate explicit claim-gate leaf",
                    "open",
                    None,
                ),
                blocked_by: Vec::new(),
            },
        );

        let gate = packet.claim_gate(Some("bd-requested"));

        assert!(
            packet
                .candidates
                .iter()
                .all(|candidate| candidate.id != "bd-requested")
        );
        assert_eq!(
            packet.recommended_action.candidate_id.as_deref(),
            Some("bd-ranked")
        );
        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(true));
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| (candidate.id.as_str(), candidate.decision)),
            Some(("bd-requested", "safe_to_claim"))
        );
        assert_eq!(
            gate.source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_present")
        );
        assert_eq!(
            gate.claim_command_action
                .as_ref()
                .and_then(|action| action.argv.get(2))
                .map(String::as_str),
            Some("bd-requested")
        );
        assert!(gate.unsafe_reasons.is_empty());
    }

    #[test]
    fn requested_candidate_hydration_preserves_dependency_and_assignment_decisions() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        let snapshot = snapshot_with_candidates(Vec::new());
        let mut dependency_packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        dependency_packet
            .apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness::fresh());
        dependency_packet.apply_claim_gate_actionable_queue(
            SwarmWorkPacketActionableQueueEvidence {
                collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
                queue_state: ACTIONABLE_QUEUE_STATE_READY,
                exit_class: "ok",
                row_count: Some(1),
                candidate_ids: vec!["bd-blocked".to_owned()],
                exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
            },
        );
        apply_requested_candidate_lookup(
            &mut dependency_packet,
            &brief,
            &snapshot,
            "bd-blocked",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-blocked",
                    "Dependency-blocked explicit leaf",
                    "open",
                    None,
                ),
                blocked_by: vec!["bd-parent".to_owned()],
            },
        );
        let dependency_gate = dependency_packet.claim_gate(Some("bd-blocked"));
        assert_eq!(dependency_gate.verdict, "blocked_by_dependency");
        assert!(!dependency_gate.safe_to_claim);
        assert!(dependency_gate.claim_command_action.is_none());
        assert_eq!(
            dependency_gate
                .source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_contradicted")
        );

        let mut assigned_packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        assigned_packet
            .apply_claim_gate_install_freshness(SwarmWorkPacketClaimGateInstallFreshness::fresh());
        assigned_packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(0),
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut assigned_packet,
            &brief,
            &snapshot,
            "bd-assigned",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-assigned",
                    "Assigned explicit leaf",
                    "open",
                    Some("PeerAgent"),
                ),
                blocked_by: Vec::new(),
            },
        );
        let assigned_gate = assigned_packet.claim_gate(Some("bd-assigned"));
        assert_eq!(assigned_gate.verdict, "already_owned");
        assert!(!assigned_gate.safe_to_claim);
        assert!(assigned_gate.claim_command_action.is_none());
        assert_eq!(
            assigned_gate
                .source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_known_non_actionable")
        );
        assert!(assigned_gate.source_authority_snapshot.overall.fail_closed);
        assert_eq!(
            assigned_packet
                .source_authority_snapshot(Some("bd-assigned"))
                .degraded
                .iter()
                .find(|entry| { entry.code == "source_authority_candidate_known_non_actionable" })
                .and_then(|entry| entry.repair.as_deref()),
            Some("br show bd-assigned --json --no-auto-import --no-auto-flush --allow-stale")
        );
        assert!(
            assigned_gate
                .unsafe_reasons
                .iter()
                .all(|reason| !reason.starts_with("candidate_not_found"))
        );
    }

    #[test]
    fn requested_self_owned_candidate_continues_without_reclaiming() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        let snapshot = snapshot_with_candidates(Vec::new());
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(0),
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-self",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-self",
                    "Improve reliability",
                    "in_progress",
                    Some("NavyLotus"),
                ),
                blocked_by: Vec::new(),
            },
        );

        let gate = packet.claim_gate(Some("bd-self"));
        let selected = gate
            .selected_candidate
            .as_ref()
            .expect("direct self-owned row remains selected");

        assert_eq!(selected.ownership, "self");
        assert_eq!(selected.edit_scope.state, "unknown");
        assert_eq!(selected.decision, "already_owned");
        assert_eq!(gate.verdict, "already_owned");
        assert_eq!(gate.recommended_action, "continue_owned_work");
        assert_eq!(gate.recommended_safe_to_claim, Some(false));
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_known_non_actionable")
        );
        assert!(gate.unsafe_reasons.iter().all(|reason| {
            !reason.starts_with("candidate_not_found")
                && !reason.starts_with("reservation_collision:")
        }));
    }

    #[test]
    fn requested_candidate_lookup_failures_never_become_candidate_not_found() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(Vec::new());
        for (lookup, expected_outcome) in [
            (
                RequestedCandidateLookup::Unavailable {
                    exit_class: "parse_failed",
                },
                "candidate_lookup_unavailable",
            ),
            (
                RequestedCandidateLookup::TimedOut,
                "candidate_lookup_timed_out",
            ),
        ] {
            let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
            packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
                collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
                queue_state: ACTIONABLE_QUEUE_STATE_READY,
                exit_class: "ok",
                row_count: Some(1),
                candidate_ids: vec!["bd-requested".to_owned()],
                exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
            });
            apply_requested_candidate_lookup(
                &mut packet,
                &brief,
                &snapshot,
                "bd-requested",
                lookup,
            );

            let gate = packet.claim_gate(Some("bd-requested"));

            assert_eq!(gate.verdict, "external_state_required");
            assert!(!gate.safe_to_claim);
            assert!(gate.selected_candidate.is_none());
            assert!(gate.claim_command_action.is_none());
            assert_eq!(
                gate.source_authority_snapshot
                    .candidate_evidence
                    .as_ref()
                    .map(|evidence| evidence.lookup_outcome),
                Some(expected_outcome)
            );
            assert!(
                gate.unsafe_reasons
                    .iter()
                    .all(|reason| !reason.starts_with("candidate_not_found"))
            );
            assert!(gate.recovery_actions.iter().any(|action| {
                action.kind == "retry_claim_gate"
                    && action.command_action.as_ref().is_some_and(|command| {
                        command.argv
                            == [
                                "br",
                                "show",
                                "bd-requested",
                                "--json",
                                "--no-auto-import",
                                "--no-auto-flush",
                                "--allow-stale",
                            ]
                            .into_iter()
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
            }));
        }
    }

    #[test]
    fn requested_candidate_direct_source_evidence_is_scoped_to_the_gated_id() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![
            candidate(
                "bd-a",
                "Work-packet candidate with timed-out direct evidence",
                "beads_ready",
                Some(2),
            ),
            candidate(
                "bd-b",
                "Independent work-packet candidate",
                "beads_ready",
                Some(2),
            ),
        ]);
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(2),
            candidate_ids: vec!["bd-a".to_owned(), "bd-b".to_owned()],
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-a",
            RequestedCandidateLookup::TimedOut,
        );

        let gate = packet.claim_gate(Some("bd-b"));
        let beads_source = gate
            .source_authority_snapshot
            .source_states
            .iter()
            .find(|source| source.source_kind == "beads")
            .expect("Beads source state");

        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| candidate.id.as_str()),
            Some("bd-b")
        );
        assert_ne!(beads_source.state, "timed_out");
        assert!(
            gate.source_authority_snapshot
                .degraded_codes
                .iter()
                .all(|code| code != "source_authority_beads_timed_out")
        );

        let default_gate = packet.claim_gate(None);
        assert_eq!(default_gate.verdict, "external_state_required");
        assert!(!default_gate.safe_to_claim);
        assert!(default_gate.claim_command_action.is_none());
        assert_eq!(
            default_gate
                .source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_lookup_timed_out")
        );
        assert_eq!(
            default_gate.source_authority_snapshot.overall.verdict,
            "fail_closed_timeout"
        );
    }

    #[test]
    fn requested_candidate_queue_timeout_preserves_successful_direct_hydration() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(Vec::new());
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_TIMED_OUT,
            exit_class: "timeout",
            row_count: None,
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-queue-timeout",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-queue-timeout",
                    "Direct row survives queue timeout",
                    "open",
                    None,
                ),
                blocked_by: Vec::new(),
            },
        );

        let gate = packet.claim_gate(Some("bd-queue-timeout"));
        let evidence = gate
            .source_authority_snapshot
            .candidate_evidence
            .as_ref()
            .expect("candidate evidence");

        assert_eq!(gate.verdict, "external_state_required");
        assert!(!gate.safe_to_claim);
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| candidate.id.as_str()),
            Some("bd-queue-timeout")
        );
        assert!(gate.claim_command_action.is_none());
        assert_eq!(evidence.lookup_outcome, "candidate_lookup_timed_out");
        let full_evidence = packet
            .source_authority_snapshot(Some("bd-queue-timeout"))
            .candidate_evidence
            .expect("full candidate evidence");
        assert_eq!(full_evidence.present_in, vec!["beads".to_owned()]);
        assert_eq!(
            full_evidence.unavailable_in,
            vec!["actionable_queue".to_owned()]
        );
        assert_eq!(
            gate.source_authority_snapshot.overall.verdict,
            "fail_closed_timeout"
        );
        assert!(gate.recovery_actions.iter().any(|action| {
            action.kind == "retry_claim_gate"
                && action.command_action.as_ref().is_some_and(|command| {
                    command.command_id == ACTIONABLE_QUEUE_COMMAND_ID
                        && command.argv
                            == [
                                "bash",
                                ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH,
                                "actionable",
                                "--json",
                            ]
                            .into_iter()
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                })
        }));
        assert!(gate.recovery_actions.iter().all(|action| {
            action
                .command_action
                .as_ref()
                .is_none_or(|command| command.command_id != "beads_show_requested_candidate")
        }));
        assert_eq!(full_evidence.stale_fallback_presence.present, Some(false));
        assert_eq!(full_evidence.stale_fallback_presence.source_kind, None);
    }

    #[test]
    fn requested_candidate_stale_queue_preserves_fresh_direct_presence_or_absence() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(Vec::new());
        for (candidate_id, lookup, expected_present, expected_absent) in [
            (
                "bd-stale-present",
                RequestedCandidateLookup::Present {
                    bead: requested_candidate_bead(
                        "bd-stale-present",
                        "Fresh direct row with stale queue",
                        "open",
                        None,
                    ),
                    blocked_by: Vec::new(),
                },
                vec!["beads".to_owned()],
                Vec::new(),
            ),
            (
                "bd-stale-absent",
                RequestedCandidateLookup::AbsentConfirmed,
                Vec::new(),
                vec!["beads".to_owned()],
            ),
        ] {
            let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
            packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
                collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
                queue_state: ACTIONABLE_QUEUE_STATE_STALE_FALLBACK,
                exit_class: "ok",
                row_count: Some(1),
                candidate_ids: vec![candidate_id.to_owned()],
                exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
            });
            apply_requested_candidate_lookup(&mut packet, &brief, &snapshot, candidate_id, lookup);

            let gate = packet.claim_gate(Some(candidate_id));
            let evidence = packet
                .source_authority_snapshot(Some(candidate_id))
                .candidate_evidence
                .expect("candidate evidence");

            assert_eq!(gate.verdict, "external_state_required");
            assert!(!gate.safe_to_claim);
            assert!(gate.claim_command_action.is_none());
            assert_eq!(evidence.lookup_outcome, "candidate_stale_fallback_only");
            assert_eq!(evidence.present_in, expected_present);
            assert_eq!(evidence.absent_from, expected_absent);
            assert_eq!(
                evidence.stale_fallback_presence,
                SwarmSourceAuthorityStaleFallbackPresence {
                    present: Some(true),
                    source_kind: Some("actionable_queue"),
                    fallback_age_ms: None,
                }
            );
        }
    }

    #[test]
    fn requested_candidate_tracker_stale_preserves_identity_but_fails_closed() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(Vec::new());
        let merge_artifact_paths = Vec::new();
        let tracker_integrity = compose_integrity_report(BeadsIntegrityInputs {
            jsonl_path: ".beads/issues.jsonl",
            db_path: ".beads/beads.db",
            jsonl_record_count: 12,
            db_record_count: 12,
            auto_import_enabled: true,
            external_changes_pending_import: true,
            dirty_issue_count: 1,
            merge_artifact_paths: &merge_artifact_paths,
            jsonl_parse_error: None,
        });
        let mut packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
            &brief,
            &snapshot,
            tracker_integrity,
        );
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(1),
            candidate_ids: vec!["bd-stale-direct".to_owned()],
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-stale-direct",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-stale-direct",
                    "Document stale tracker direct candidate",
                    "open",
                    None,
                ),
                blocked_by: Vec::new(),
            },
        );

        let gate = packet.claim_gate(Some("bd-stale-direct"));

        assert_eq!(gate.verdict, "external_state_required");
        assert!(!gate.safe_to_claim);
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| (candidate.id.as_str(), candidate.decision)),
            Some(("bd-stale-direct", "external_state_required"))
        );
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_stale_fallback_only")
        );
        assert_eq!(
            packet
                .source_authority_snapshot(Some("bd-stale-direct"))
                .candidate_evidence
                .expect("candidate evidence")
                .stale_fallback_presence
                .source_kind,
            Some("beads")
        );
        assert!(
            gate.unsafe_reasons
                .iter()
                .all(|reason| !reason.starts_with("candidate_not_found"))
        );
    }

    #[test]
    fn requested_candidate_absence_requires_exact_structured_id_match() {
        assert!(requested_candidate_absence_error(
            r#"{"error":{"code":"ISSUE_NOT_FOUND","context":{"searched_id":"bd-exact"}}}"#,
            "bd-exact"
        ));
        for payload in [
            r#"{"error":{"code":"ISSUE_NOT_FOUND","context":{"searched_id":"bd-other"}}}"#,
            r#"{"error":{"code":"ISSUE_NOT_FOUND"}}"#,
            r#"{"error":{"code":"OTHER","context":{"searched_id":"bd-exact"}}}"#,
            "Issue not found: bd-exact",
            "{",
        ] {
            assert!(!requested_candidate_absence_error(payload, "bd-exact"));
        }
    }

    #[test]
    fn requested_candidate_success_parser_requires_one_matching_row_and_keeps_blockers() {
        let parsed = requested_candidate_lookup_from_stdout(
            r#"[{"id":"bd-exact","title":"Blocked leaf","status":"open","issue_type":"task","dependencies":[{"id":"bd-parent","status":"open","dependency_type":"blocks"}]}]"#,
            "bd-exact",
        );
        assert!(matches!(
            parsed,
            RequestedCandidateLookup::Present { blocked_by, .. }
                if blocked_by == vec!["bd-parent".to_owned()]
        ));
        for payload in [
            "[]",
            r#"[{"id":"bd-other","title":"Wrong row","status":"open"}]"#,
            r#"[{"id":"bd-exact"},{"id":"bd-other"}]"#,
            "{",
        ] {
            assert!(matches!(
                requested_candidate_lookup_from_stdout(payload, "bd-exact"),
                RequestedCandidateLookup::Unavailable {
                    exit_class: "parse_failed"
                }
            ));
        }
    }

    #[test]
    fn requested_candidate_not_found_requires_two_authoritative_absence_answers() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-absent",
            "Stale packet row superseded by exact absence",
            "beads_ready",
            Some(2),
        )]);
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(0),
            candidate_ids: Vec::new(),
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-absent",
            RequestedCandidateLookup::AbsentConfirmed,
        );

        let gate = packet.claim_gate(Some("bd-absent"));

        assert_eq!(gate.verdict, "candidate_not_found");
        assert!(!gate.safe_to_claim);
        assert!(gate.selected_candidate.is_none());
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority_snapshot
                .candidate_evidence
                .as_ref()
                .map(|evidence| evidence.lookup_outcome),
            Some("candidate_absent_confirmed")
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_not_found:bd-absent".to_owned())
        );
        assert!(
            gate.recovery_actions
                .iter()
                .all(|action| action.kind != "retry_claim_gate")
        );
    }

    #[test]
    fn requested_candidate_hydration_preserves_collision_and_install_safety_gates() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![SwarmBriefFileSurfaceRisk {
            path_pattern: "src/core/swarm_next_action.rs".to_owned(),
            git_status_buckets: vec!["modified".to_owned()],
            reservation_holders: vec!["PeerAgent".to_owned()],
            related_bead_ids: vec!["bd-peer".to_owned()],
            severity: "high".to_owned(),
            score: 100,
            risk_factors: vec!["active_exclusive_reservation".to_owned()],
            evidence: Vec::new(),
            suggested_commands: Vec::new(),
        }];
        let mut snapshot = snapshot_with_candidates(Vec::new());
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["src/core/swarm_next_action.rs".to_owned()];
        let mut packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        packet.apply_claim_gate_actionable_queue(SwarmWorkPacketActionableQueueEvidence {
            collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
            queue_state: ACTIONABLE_QUEUE_STATE_READY,
            exit_class: "ok",
            row_count: Some(1),
            candidate_ids: vec!["bd-collision".to_owned()],
            exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
        });
        apply_requested_candidate_lookup(
            &mut packet,
            &brief,
            &snapshot,
            "bd-collision",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-collision",
                    "Repair claim-gate hydration",
                    "open",
                    None,
                ),
                blocked_by: Vec::new(),
            },
        );

        let collision_gate = packet.claim_gate(Some("bd-collision"));
        assert_eq!(collision_gate.verdict, "unsafe_due_to_conflict");
        assert!(!collision_gate.safe_to_claim);
        assert!(collision_gate.claim_command_action.is_none());
        assert!(
            collision_gate
                .unsafe_reasons
                .iter()
                .any(|reason| reason.starts_with("dirty_path_overlap:"))
        );
        assert!(collision_gate.unsafe_reasons.iter().any(|reason| {
            reason.starts_with("reservation_collision:") || reason.starts_with("file_collision:")
        }));

        let clean_brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let clean_snapshot = snapshot_with_candidates(Vec::new());
        let mut stale_install_packet =
            SwarmWorkPacket::from_brief_and_next_action(&clean_brief, &clean_snapshot);
        stale_install_packet.apply_claim_gate_install_freshness(
            SwarmWorkPacketClaimGateInstallFreshness {
                verdict: "stale",
                authoritative: Some(false),
                repair: Some(CLAIM_GATE_INSTALL_FRESHNESS_REPAIR),
                blocks_claim: true,
            },
        );
        stale_install_packet.apply_claim_gate_actionable_queue(
            SwarmWorkPacketActionableQueueEvidence {
                collection_mode: ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT,
                queue_state: ACTIONABLE_QUEUE_STATE_READY,
                exit_class: "ok",
                row_count: Some(1),
                candidate_ids: vec!["bd-install".to_owned()],
                exclusion_accounting: SwarmWorkPacketActionableQueueExclusionAccounting::empty(),
            },
        );
        apply_requested_candidate_lookup(
            &mut stale_install_packet,
            &clean_brief,
            &clean_snapshot,
            "bd-install",
            RequestedCandidateLookup::Present {
                bead: requested_candidate_bead(
                    "bd-install",
                    "Fresh explicit leaf under stale install",
                    "open",
                    None,
                ),
                blocked_by: Vec::new(),
            },
        );
        let install_gate = stale_install_packet.claim_gate(Some("bd-install"));
        assert_eq!(install_gate.verdict, "blocked_by_verification");
        assert!(!install_gate.safe_to_claim);
        assert!(install_gate.claim_command_action.is_none());
    }

    #[test]
    fn work_packet_claim_gate_specific_unsafe_candidate_never_emits_claim_action() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut blocked = candidate("bd-blocked", "Blocked candidate", "beads_ready", Some(1));
        blocked.blocked_by = vec!["bd-parent".to_owned()];
        let snapshot = snapshot_with_candidates(vec![blocked]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-blocked"));

        assert_eq!(gate.requested_candidate_id.as_deref(), Some("bd-blocked"));
        assert_eq!(gate.verdict, "blocked_by_dependency");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_decision:blocked_by_dependency".to_owned())
        );
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
    }

    #[test]
    fn work_packet_missing_agent_mail_snapshot_surfaces_repair_actions() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let agent_mail_degradation = degradation(
            SwarmBriefSourceKind::AgentMail,
            AGENT_MAIL_UNAVAILABLE_CODE,
            "No redacted Agent Mail snapshot path was configured.",
            Some(
                "Generate a read-only redacted Agent Mail snapshot with scripts/agent_mail_snapshot.sh."
                    .to_owned(),
            ),
        );
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::AgentMail,
            status: SwarmBriefSourceStatus::NotConfigured,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: vec![agent_mail_degradation.clone()],
        });
        brief.degraded = vec![agent_mail_degradation];
        brief.beads.ready = vec![bead("bd-mail", "Repair Agent Mail snapshot bridge", 2)];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let agent_mail = &packet.coordination.agent_mail;

        assert_eq!(agent_mail.status, "unavailable");
        assert_eq!(agent_mail.reservation_authoritative, Some(false));
        assert_eq!(agent_mail.inbox_authoritative, Some(false));
        let generate = agent_mail
            .fallback_actions
            .iter()
            .find(|action| action.kind == "snapshot_missing")
            .and_then(|action| action.command_action.as_ref())
            .expect("snapshot generation action");
        assert_eq!(generate.command_id, "agent_mail_snapshot_generate");
        assert_eq!(generate.copy_safety, "display_only");
        assert!(!generate.shell_required);
        assert_eq!(
            generate.argv,
            [
                "scripts/agent_mail_snapshot.sh",
                "--project",
                ".",
                "--json",
                "--output",
                AGENT_MAIL_SNAPSHOT_TEMPLATE_PATH,
            ]
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .contains(generate)
        );
        assert!(agent_mail.fallback_actions.iter().any(|action| {
            action.kind == "retry_brief_with_snapshot"
                && action.command.as_deref().is_some_and(|command| {
                    command.contains("ee swarm brief --workspace . --agent-mail-snapshot")
                })
        }));
        assert!(agent_mail.fallback_actions.iter().any(|action| {
            action.kind == "retry_claim_gate_with_snapshot"
                && action.command_action.as_ref().is_some_and(|command| {
                    command.command_id == "swarm_work_packet_retry_with_agent_mail_snapshot"
                        && command.display_command.contains("ee swarm work-packet")
                        && command.display_command.contains("--claim-gate")
                        && command.display_command.contains("--agent-mail-snapshot")
                        && !command.mutates_state
                })
                && action.summary.contains("does not make unsafe claims safe")
        }));

        let gate = packet.claim_gate(Some("bd-mail"));
        assert!(gate.next_command_actions.contains(generate));
        assert!(gate.next_command_actions.iter().any(|action| {
            action.command_id == "agent_mail_snapshot_generate"
                && action
                    .display_command
                    .contains("scripts/agent_mail_snapshot.sh --project . --agent <AGENT_NAME>")
                && action.display_command.contains("/private/tmp/")
                && !action.mutates_state
        }));
        assert!(gate.next_command_actions.iter().any(|action| {
            action.command_id == "swarm_work_packet_retry_with_agent_mail_snapshot"
                && action.copy_safety == "safe_structured_argv"
                && !action.argv.is_empty()
                && action.display_command.contains("--candidate bd-mail")
                && action.display_command.contains("--agent-mail-snapshot")
                && !action.mutates_state
        }));
    }

    #[test]
    fn work_packet_claim_gate_blocks_when_agent_mail_degraded_code_is_present() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let agent_mail_degradation = degradation(
            SwarmBriefSourceKind::AgentMail,
            AGENT_MAIL_UNAVAILABLE_CODE,
            "No redacted Agent Mail snapshot path was configured.",
            Some("Provide --agent-mail-snapshot before claiming.".to_owned()),
        );
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::AgentMail,
            status: SwarmBriefSourceStatus::Skipped,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: vec![agent_mail_degradation.clone()],
        });
        brief.degraded = vec![agent_mail_degradation];
        brief.beads.ready = vec![bead("bd-mail", "Policy redaction collision proof", 1)];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-mail"));

        assert_eq!(packet.coordination.agent_mail.status, "unavailable");
        assert_eq!(
            packet.coordination.agent_mail.reservation_authoritative,
            Some(false)
        );
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.verdict, "external_state_required");
        assert!(
            gate.degraded_codes
                .contains(&AGENT_MAIL_UNAVAILABLE_CODE.to_owned())
        );
        assert!(
            gate.unsafe_reasons
                .contains(&AGENT_MAIL_UNAVAILABLE_CODE.to_owned())
        );
        assert!(gate.claim_command_action.is_none());
        assert!(gate.next_command_actions.iter().any(|action| {
            action.command_id == "swarm_work_packet_retry_with_agent_mail_snapshot"
                && !action.mutates_state
        }));
    }

    #[test]
    fn repair_plan_projects_agent_mail_degradation_into_safe_action_vocabulary() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let agent_mail_degradation = degradation(
            SwarmBriefSourceKind::AgentMail,
            AGENT_MAIL_UNAVAILABLE_CODE,
            "No redacted Agent Mail snapshot path was configured.",
            Some("Generate a read-only redacted Agent Mail snapshot.".to_owned()),
        );
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::AgentMail,
            status: SwarmBriefSourceStatus::Skipped,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: vec![agent_mail_degradation.clone()],
        });
        brief.degraded = vec![agent_mail_degradation];
        brief.beads.ready = vec![bead("bd-mail", "Policy redaction collision proof", 1)];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-mail"));
        let plan = build_swarm_repair_plan_from_claim_gate(&packet, &gate);

        assert_eq!(plan.schema, SWARM_REPAIR_PLAN_SCHEMA_V1);
        assert_eq!(plan.redaction_status, SWARM_REPAIR_PLAN_REDACTION_STATUS);
        assert!(!plan.source_gate.safe_to_claim);
        assert!(plan.non_mutation_policy.side_effect_free);
        assert!(!plan.non_mutation_policy.sends_agent_mail);
        assert!(!plan.non_mutation_policy.mutates_tracker);
        assert!(
            plan.action_vocabulary
                .iter()
                .any(|entry| entry.kind == "ask_human_for_destructive_repair"
                    && entry.safety_class == "human_approval_required")
        );
        let action_kinds = plan
            .actions
            .iter()
            .map(|action| action.kind)
            .collect::<BTreeSet<_>>();
        assert!(action_kinds.contains("rerun_snapshot"));
        assert!(action_kinds.contains("repair_agent_mail_archive"));
        assert!(action_kinds.contains("rerun_claim_gate"));
        let refresh = plan
            .actions
            .iter()
            .find(|action| action.kind == "rerun_snapshot")
            .expect("snapshot refresh action");
        assert_eq!(refresh.safety.execution_boundary, "agent_after_review");
        assert_eq!(refresh.safety.copy_safety, "display_only");
        let command = refresh.command_action.as_ref().expect("snapshot command");
        assert_eq!(command.copy_safety, refresh.safety.copy_safety);
        assert_eq!(command.argv, agent_mail_snapshot_session_argv());
        assert!(plan.action_vocabulary.iter().any(|entry| {
            entry.kind == refresh.kind
                && entry.execution_boundary == refresh.safety.execution_boundary
        }));
        let archive_repair = plan
            .actions
            .iter()
            .find(|action| action.kind == "repair_agent_mail_archive")
            .expect("agent mail repair action");
        assert!(archive_repair.safety.requires_human_approval);
        assert!(archive_repair.command_action.is_none());
        assert!(
            archive_repair
                .stop_condition_refs
                .contains(&"human_approval_required_before_destructive_repair")
        );
        assert!(
            plan.stop_conditions
                .iter()
                .any(|condition| condition.id == "no_source_verdict_without_rch_cargo")
        );
    }

    #[test]
    fn repair_plan_maps_degraded_source_fixtures_to_bounded_actions() {
        struct Case {
            bead_id: &'static str,
            source: SwarmBriefSourceKind,
            status: SwarmBriefSourceStatus,
            code: &'static str,
            message: &'static str,
            expected_actions: &'static [&'static str],
            expected_command_id: Option<&'static str>,
        }

        let cases = [
            Case {
                bead_id: "bd-agent-mail-corrupt",
                source: SwarmBriefSourceKind::AgentMail,
                status: SwarmBriefSourceStatus::Degraded,
                code: "agent_mail_archive_corruption_detected",
                message: "Agent Mail archive corruption detected; raw mailbox content is not included.",
                expected_actions: &["rerun_snapshot", "repair_agent_mail_archive"],
                expected_command_id: Some("agent_mail_snapshot_refresh"),
            },
            Case {
                bead_id: "bd-bv-timeout",
                source: SwarmBriefSourceKind::Bv,
                status: SwarmBriefSourceStatus::Unavailable,
                code: "bv_command_timeout",
                message: "BV robot triage timed out before producing advisory ranks.",
                expected_actions: &["refresh_bv_bounded"],
                expected_command_id: Some("bv_robot_triage_refresh"),
            },
            Case {
                bead_id: "bd-beads-stale",
                source: SwarmBriefSourceKind::Beads,
                status: SwarmBriefSourceStatus::Degraded,
                code: "beads_tracker_metadata_drift",
                message: "Beads DB and JSONL content match, but freshness metadata is stale.",
                expected_actions: &["inspect_beads_doctor", "rerun_claim_gate"],
                expected_command_id: Some("beads_doctor_read_only"),
            },
            Case {
                bead_id: "bd-memory-drift-lock",
                source: SwarmBriefSourceKind::MemoryDrift,
                status: SwarmBriefSourceStatus::Unavailable,
                code: crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE,
                message: "memory drift lock contention prevented recent-pack inspection",
                expected_actions: &["rerun_snapshot"],
                expected_command_id: Some("memory_drift_recent_pack_probe"),
            },
        ];

        for case in cases {
            let plan = repair_plan_for_source_degradations(
                case.bead_id,
                &[(case.source, case.status, case.code, case.message)],
            );
            let action_kinds = repair_plan_action_kinds(&plan);
            for expected_action in case.expected_actions {
                assert!(
                    action_kinds.contains(*expected_action),
                    "case {} missing action {expected_action}; got {:?}",
                    case.bead_id,
                    action_kinds
                );
            }
            if let Some(command_id) = case.expected_command_id {
                assert!(
                    plan.actions.iter().any(|action| {
                        action
                            .command_action
                            .as_ref()
                            .is_some_and(|command| command.command_id == command_id)
                    }),
                    "case {} missing command action {command_id}",
                    case.bead_id
                );
            }
            assert!(
                plan.source_evidence.iter().any(|evidence| {
                    evidence.source_kind == case.source.as_str()
                        && evidence.degraded_codes.contains(&case.code.to_owned())
                        && !evidence.detail.contains("raw mailbox content")
                }),
                "case {} missing redacted source evidence for {}",
                case.bead_id,
                case.source.as_str()
            );
            assert!(
                plan.actions.iter().all(|action| {
                    !action.safety.mutates_tracker_state
                        && action
                            .command_action
                            .as_ref()
                            .map_or(true, |command| !command.mutates_state)
                }),
                "repair-plan commands must remain read-only for {}",
                case.bead_id
            );
        }
    }

    #[test]
    fn repair_plan_combines_multiple_degraded_sources_without_mutating_repairs() {
        let plan = repair_plan_for_source_degradations(
            "bd-combo",
            &[
                (
                    SwarmBriefSourceKind::AgentMail,
                    SwarmBriefSourceStatus::Degraded,
                    "agent_mail_archive_corruption_detected",
                    "Agent Mail archive corruption detected; mailbox bodies omitted.",
                ),
                (
                    SwarmBriefSourceKind::Bv,
                    SwarmBriefSourceStatus::Unavailable,
                    "bv_command_timeout",
                    "BV robot triage timed out.",
                ),
                (
                    SwarmBriefSourceKind::MemoryDrift,
                    SwarmBriefSourceStatus::Unavailable,
                    crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE,
                    "memory drift lock contention prevented recent-pack inspection",
                ),
            ],
        );
        let action_kinds = repair_plan_action_kinds(&plan);

        for expected_action in [
            "rerun_snapshot",
            "repair_agent_mail_archive",
            "refresh_bv_bounded",
        ] {
            assert!(
                action_kinds.contains(expected_action),
                "combined repair plan missing {expected_action}: {:?}",
                action_kinds
            );
        }
        let priorities = plan
            .actions
            .iter()
            .map(|action| action.priority)
            .collect::<Vec<_>>();
        let mut sorted = priorities.clone();
        sorted.sort_unstable();
        assert_eq!(
            priorities, sorted,
            "repair actions must stay priority ordered"
        );
        assert!(plan.non_mutation_policy.side_effect_free);
        assert!(!plan.non_mutation_policy.executes_repairs);
        assert!(
            plan.actions
                .iter()
                .filter(|action| action.kind == "repair_agent_mail_archive")
                .all(|action| action.command_action.is_none()
                    && action.safety.requires_human_approval)
        );
    }

    #[test]
    fn repair_plan_preserves_rch_active_build_blocker_without_raw_command_log() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![bead("bd-active", "Needs active-project blocker proof", 2)];
        let evidence = verifier_evidence_from_json(&serde_json::json!({
            "schema": "ee.rch.verify.v1",
            "status": "rch_environment_failure",
            "command_text": "cargo test --test error_recall_e2e -- --nocapture",
            "command_kind": "cargo_test",
            "command_hash": "selector-active-project",
            "remote_required": true,
            "retry_after": "2026-06-15T05:03:24Z",
            "degraded_codes": [
                "rch_verify_build_admission_unavailable",
                "rch_verify_local_fallback_refused"
            ],
            "selector_admission_probe": {
                "schema": "ee.rch.selector_admission_probe.v1",
                "status": "selection_failed",
                "required_runtime": "Rust",
                "workers_reported": ["worker-a"],
                "daemon_workers_reported": ["worker-a"],
                "workers_reported_count": 1,
                "daemon_workers_reported_count": 1,
                "selected_worker": null,
                "selection_failure_reason": "active_project_exclusion",
                "workers_vs_selection_contradiction": false,
                "path_normalization_warning": null,
                "remote_required": true,
                "local_fallback_refused": true,
                "admission_blocker": {
                    "kind": "active_project_exclusion",
                    "retry_guidance": "wait_for_active_build_or_coordinate_with_owner",
                    "evidence": "[RCH] selection blocked: active_project_exclusion=1",
                    "active_build_id": 29879340221071367_u64,
                    "active_command_preview": "cargo test --test error_recall_e2e -- --nocapture",
                    "active_command_hash": "sha256:2222222222222222222222222222222222222222222222222222222222222222",
                    "worker_id": "worker-a",
                    "worker_posture": "active",
                    "progress_age_secs": 7,
                    "next_action": "wait_for_active_build_or_contact_owner_before_retry"
                }
            }
        }));
        let packet = SwarmWorkPacket::from_swarm_brief_with_verifier_evidence(&brief, &evidence);
        let gate = packet.claim_gate(Some("bd-active"));
        let plan = build_swarm_repair_plan_from_claim_gate(&packet, &gate);

        let rch_evidence = plan
            .source_evidence
            .iter()
            .find(|evidence| evidence.source_kind == "rch")
            .expect("rch source evidence");
        assert!(
            rch_evidence
                .detail
                .contains("blocker_kind=active_project_exclusion")
        );
        assert!(
            rch_evidence
                .detail
                .contains("active_build_id=29879340221071367")
        );
        assert!(rch_evidence.detail.contains("worker_id=worker-a"));
        assert!(rch_evidence.detail.contains("progress_age_secs=7"));
        assert!(
            rch_evidence
                .detail
                .contains("next_action=wait_for_active_build_or_contact_owner_before_retry")
        );
        assert!(
            !rch_evidence.detail.contains("error_recall_e2e"),
            "repair-plan evidence must not expose raw command previews"
        );

        let rch_action = plan
            .actions
            .iter()
            .find(|action| action.kind == "wait_for_rch_build")
            .expect("wait action for active RCH build");
        assert!(rch_action.rationale.contains("active_project_exclusion"));
        assert!(rch_action.rationale.contains("29879340221071367"));
        assert!(
            !rch_action.rationale.contains("error_recall_e2e"),
            "RCH action rationale must stay bounded"
        );
        assert!(
            rch_action
                .stop_condition_refs
                .contains(&"no_source_verdict_without_rch_cargo")
        );
    }

    #[test]
    fn memory_drift_claim_blocker_allowlist_covers_findings_and_collection_failures() {
        assert!(is_coordination_degradation_code(
            "memory_drift_source_unverifiable"
        ));
        assert!(is_coordination_degradation_code(
            "memory_drift_lock_contention"
        ));
        assert!(is_coordination_degradation_code(
            "memory_drift_report_unavailable"
        ));
        assert!(!is_coordination_degradation_code(
            "memory_drift_source_changed"
        ));
        assert!(!is_coordination_degradation_code(
            "memory_drift_source_missing"
        ));
    }

    #[test]
    fn work_packet_claim_gate_blocks_when_memory_drift_lock_contention_is_present() {
        let lock_degradation = degradation(
            SwarmBriefSourceKind::MemoryDrift,
            crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE,
            &crate::core::memory_drift::memory_drift_lock_contention_message("swarm_brief"),
            Some(crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_REPAIR.to_owned()),
        );
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::MemoryDrift,
            status: SwarmBriefSourceStatus::Unavailable,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: vec![lock_degradation.clone()],
        });
        brief.degraded = vec![lock_degradation];
        brief.beads.ready = vec![bead("bd-lock", "Document memory-drift lock contention", 2)];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some("bd-lock"));

        assert!(packet.degraded.iter().any(|degradation| {
            degradation.code == crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE
        }));
        assert_eq!(
            packet.recommended_action.safe_to_claim,
            Some(false),
            "lock contention means memory-drift evidence was not inspected"
        );
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");
        assert!(
            packet
                .recommended_action
                .reasons
                .contains(&crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE.to_owned())
        );
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"repair_degraded_sources_before_claim".to_owned())
        );
        assert_eq!(packet.candidates[0].decision, "safe_to_claim");
        assert!(
            packet.candidates[0].unsafe_reasons.is_empty(),
            "the candidate is claimable only after packet-level evidence recovers"
        );
        assert!(
            packet
                .resource_admission
                .source_posture
                .redaction_posture_verified
        );
        assert_eq!(
            gate.source_authority.environment_verdict,
            "coordinate_before_claim"
        );
        assert!(
            !gate
                .source_authority
                .remote_verification_admitted
                .unwrap_or(false),
            "memory-drift recovery must not imply remote verification authority"
        );
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.verdict, "coordinate_first");
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.degraded_codes
                .contains(&crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE.to_owned())
        );
        assert!(
            gate.unsafe_reasons
                .contains(&crate::core::memory_drift::MEMORY_DRIFT_LOCK_CONTENTION_CODE.to_owned())
        );
    }

    #[test]
    fn agent_mail_unavailable_reason_distinguishes_snapshot_bridge_cases() {
        let cases = [
            (
                "No redacted Agent Mail snapshot path was configured; the local Agent Mail health endpoint at 127.0.0.1:8765 is reachable.",
                "snapshot_missing",
            ),
            (
                "No redacted Agent Mail snapshot path was configured, and the local Agent Mail health endpoint at 127.0.0.1:8765 was not reachable within the brief probe budget.",
                "health_probe_unreachable",
            ),
            (
                "refusing to read Agent Mail snapshot through symlink '/tmp/ee-agent-mail-snapshot.json'",
                "snapshot_unreadable",
            ),
            (
                "Agent Mail snapshot is stale relative to the configured freshness budget.",
                "snapshot_stale",
            ),
            (
                "Agent Mail snapshot JSON could not be parsed: EOF while parsing an object",
                "parsed_snapshot_degraded",
            ),
        ];

        for (message, expected_reason) in cases {
            let mut snapshot = snapshot_with_candidates(Vec::new());
            snapshot.degraded.push(SwarmNextActionDegradation {
                code: AGENT_MAIL_UNAVAILABLE_CODE.to_owned(),
                source: "agent_mail".to_owned(),
                severity: "warning",
                message: message.to_owned(),
                repair: None,
            });

            assert_eq!(agent_mail_unavailable_reason(&snapshot), expected_reason);
        }
    }

    #[test]
    fn work_packet_downgrades_candidates_when_beads_reads_are_not_authoritative() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-stale",
            "Document claim behavior after tracker reconciliation",
            "beads_ready",
            Some(2),
        )]);
        let merge_artifact_paths = Vec::new();
        let tracker_integrity = compose_integrity_report(BeadsIntegrityInputs {
            jsonl_path: ".beads/issues.jsonl",
            db_path: ".beads/beads.db",
            jsonl_record_count: 12,
            db_record_count: 12,
            auto_import_enabled: true,
            external_changes_pending_import: true,
            dirty_issue_count: 1,
            merge_artifact_paths: &merge_artifact_paths,
            jsonl_parse_error: None,
        });

        let packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
            &brief,
            &snapshot,
            tracker_integrity,
        );

        assert_eq!(
            packet.tracker_integrity.health,
            BeadsIntegrityHealth::ExternalChangesPendingImport
        );
        assert_eq!(
            packet.tracker_integrity.tracker_authority_state,
            BeadsTrackerAuthorityState::DirtyIssues
        );
        assert!(!packet.tracker_integrity.br_reads_authoritative);
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.candidates[0].decision, "external_state_required");
        assert!(
            packet.candidates[0]
                .unsafe_reasons
                .contains(&"beads_tracker_not_authoritative:dirty_issues".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"repair_beads_tracker_before_claim".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .contains(&"br doctor --json --no-db".to_owned())
        );
        assert!(
            !packet
                .recommended_action
                .suggested_commands
                .iter()
                .any(|command| command.contains("br update"))
        );
    }

    #[test]
    fn missing_requested_candidate_requires_external_state_when_tracker_stale() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(Vec::new());
        let merge_artifact_paths = Vec::new();
        let tracker_integrity = compose_integrity_report(BeadsIntegrityInputs {
            jsonl_path: ".beads/issues.jsonl",
            db_path: ".beads/beads.db",
            jsonl_record_count: 12,
            db_record_count: 12,
            auto_import_enabled: true,
            external_changes_pending_import: true,
            dirty_issue_count: 1,
            merge_artifact_paths: &merge_artifact_paths,
            jsonl_parse_error: None,
        });

        let packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
            &brief,
            &snapshot,
            tracker_integrity,
        );
        let gate = packet.claim_gate(Some("bd-stale-missing"));

        assert!(!packet.tracker_integrity.br_reads_authoritative);
        assert_eq!(gate.verdict, "external_state_required");
        assert!(!gate.safe_to_claim);
        assert!(gate.selected_candidate.is_none());
        assert!(gate.claim_command_action.is_none());
        assert_eq!(gate.recommended_safe_to_claim, None);
        assert!(gate.unsafe_reasons.contains(
            &"candidate_unresolved_due_to_tracker_state:dirty_issues:bd-stale-missing".to_owned()
        ));
        assert!(
            !gate
                .unsafe_reasons
                .contains(&"candidate_not_found:bd-stale-missing".to_owned())
        );
        let stale_show_argv = [
            "br",
            "--no-auto-import",
            "--allow-stale",
            "show",
            "bd-stale-missing",
            "--json",
        ];
        assert!(gate.next_command_actions.iter().any(|action| {
            action.command_id == "bead_show_candidate_stale_safe"
                && action
                    .argv
                    .iter()
                    .map(String::as_str)
                    .eq(stale_show_argv.iter().copied())
        }));
        assert!(
            gate.next_command_actions
                .iter()
                .all(|action| !action.mutates_state)
        );
    }

    #[test]
    fn work_packet_keeps_metadata_only_pending_import_claimable() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-metadata-only",
            "Document metadata-only stale marker claim behavior",
            "beads_ready",
            Some(1),
        )]);
        let merge_artifact_paths = Vec::new();
        let tracker_integrity = compose_integrity_report(BeadsIntegrityInputs {
            jsonl_path: ".beads/issues.jsonl",
            db_path: ".beads/beads.db",
            jsonl_record_count: 42,
            db_record_count: 42,
            auto_import_enabled: true,
            external_changes_pending_import: true,
            dirty_issue_count: 0,
            merge_artifact_paths: &merge_artifact_paths,
            jsonl_parse_error: None,
        });

        let packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
            &brief,
            &snapshot,
            tracker_integrity,
        );
        let gate = packet.claim_gate(Some("bd-metadata-only"));

        assert_eq!(
            packet.tracker_integrity.health,
            BeadsIntegrityHealth::ExternalChangesPendingImport
        );
        assert_eq!(
            packet.tracker_integrity.tracker_authority_state,
            BeadsTrackerAuthorityState::DoctorMetadataMessageOnly
        );
        assert!(packet.tracker_integrity.br_reads_authoritative);
        assert!(!packet.tracker_integrity.requires_candidate_downgrade);
        assert_eq!(packet.candidates[0].decision, "safe_to_claim");
        assert!(
            packet.candidates[0]
                .unsafe_reasons
                .iter()
                .all(|reason| !reason.starts_with("beads_tracker_not_authoritative"))
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(true));
        assert_eq!(packet.recommended_action.action, "inspect_and_claim");
        assert_eq!(gate.source_authority.tracker_authoritative, true);
        assert_eq!(
            gate.source_authority.tracker_health,
            "doctor_metadata_message_only"
        );
        assert_eq!(gate.verdict, "safe_to_claim");
        assert!(gate.safe_to_claim);
        assert!(gate.claim_command_action.is_some());
        assert!(
            gate.unsafe_reasons
                .iter()
                .all(|reason| !reason.starts_with("beads_tracker_not_authoritative"))
        );
        let drift = packet
            .degraded
            .iter()
            .find(|degradation| degradation.code == BEADS_TRACKER_METADATA_DRIFT_CODE)
            .expect("metadata-only contradiction must surface as a degradation");
        assert_eq!(drift.severity, "warning");
        assert_eq!(drift.source, "beads");
        assert!(
            gate.degraded_codes
                .contains(&BEADS_TRACKER_METADATA_DRIFT_CODE.to_owned())
        );
    }

    #[test]
    fn claim_gate_reports_concrete_tracker_health_for_dirty_tracker() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-dirty-tracker",
            "Dirty tracker issues must fail the claim gate closed",
            "beads_ready",
            Some(1),
        )]);
        let merge_artifact_paths = Vec::new();
        let tracker_integrity = compose_integrity_report(BeadsIntegrityInputs {
            jsonl_path: ".beads/issues.jsonl",
            db_path: ".beads/beads.db",
            jsonl_record_count: 42,
            db_record_count: 42,
            auto_import_enabled: true,
            external_changes_pending_import: true,
            dirty_issue_count: 3,
            merge_artifact_paths: &merge_artifact_paths,
            jsonl_parse_error: None,
        });

        let packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
            &brief,
            &snapshot,
            tracker_integrity,
        );
        let gate = packet.claim_gate(Some("bd-dirty-tracker"));

        assert_eq!(
            packet.tracker_integrity.tracker_authority_state,
            BeadsTrackerAuthorityState::DirtyIssues
        );
        assert!(!gate.source_authority.tracker_authoritative);
        assert_eq!(gate.source_authority.tracker_health, "dirty_issues");
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"beads_tracker_not_authoritative:dirty_issues".to_owned())
        );
        assert!(
            !packet
                .degraded
                .iter()
                .any(|degradation| degradation.code == BEADS_TRACKER_METADATA_DRIFT_CODE),
            "concrete dirty evidence is a real stale state, not a metadata contradiction"
        );
    }

    #[test]
    fn work_packet_keeps_ready_rows_with_in_progress_status_unclaimable() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        let mut owned_ready_row = candidate(
            "bd-owned-ready",
            "Ready source row already owned by another lane",
            "beads_ready",
            Some(2),
        );
        owned_ready_row.status = "in_progress".to_owned();
        owned_ready_row.assignee = Some("cc-cass".to_owned());
        let snapshot = snapshot_with_candidates(vec![owned_ready_row]);
        let merge_artifact_paths = Vec::new();
        let tracker_integrity = compose_integrity_report(BeadsIntegrityInputs {
            jsonl_path: ".beads/issues.jsonl",
            db_path: ".beads/beads.db",
            jsonl_record_count: 41,
            db_record_count: 42,
            auto_import_enabled: true,
            external_changes_pending_import: true,
            dirty_issue_count: 1,
            merge_artifact_paths: &merge_artifact_paths,
            jsonl_parse_error: None,
        });

        let packet = SwarmWorkPacket::from_brief_and_next_action_with_tracker_integrity(
            &brief,
            &snapshot,
            tracker_integrity,
        );

        assert_eq!(packet.candidates.len(), 1);
        let candidate = &packet.candidates[0];
        assert_eq!(candidate.source, "beads_ready");
        assert_eq!(candidate.status, "in_progress");
        assert_eq!(candidate.assignee.as_deref(), Some("cc-cass"));
        assert_eq!(candidate.decision, "already_owned");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"candidate_assigned_to:cc-cass".to_owned())
        );
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"beads_tracker_not_authoritative:dirty_issues".to_owned())
        );
        assert!(!packet.tracker_integrity.br_reads_authoritative);
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert!(
            packet
                .recommended_action
                .proof_obligations
                .contains(&"repair_beads_tracker_before_claim".to_owned())
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .contains(&"br doctor --json --no-db".to_owned())
        );
        assert!(packet.recommended_action.suggested_commands.iter().any(
            |command| command == "br --no-auto-import --allow-stale show bd-owned-ready --json"
        ));
    }

    #[test]
    fn work_packet_keeps_unassigned_in_progress_ready_rows_unclaimable() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut active_ready_row = candidate(
            "bd-unassigned-active",
            "Ready source row already in progress without assignee",
            "beads_ready",
            Some(1),
        );
        active_ready_row.status = "in_progress".to_owned();
        let snapshot = snapshot_with_candidates(vec![active_ready_row]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert!(packet.tracker_integrity.br_reads_authoritative);
        assert_eq!(candidate.status, "in_progress");
        assert_eq!(candidate.assignee, None);
        assert_eq!(candidate.decision, "already_owned");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"candidate_status:in_progress".to_owned())
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );

        let gate = packet.claim_gate(Some("bd-unassigned-active"));

        assert_eq!(gate.verdict, "already_owned");
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(false));
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_status:in_progress".to_owned())
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_decision:already_owned".to_owned())
        );
    }

    #[test]
    fn work_packet_keeps_closed_ready_rows_unclaimable() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut closed_ready_row = candidate(
            "bd-closed-ready",
            "Ready source row already closed",
            "beads_ready",
            Some(1),
        );
        closed_ready_row.status = "closed".to_owned();
        let snapshot = snapshot_with_candidates(vec![closed_ready_row]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert!(packet.tracker_integrity.br_reads_authoritative);
        assert_eq!(candidate.status, "closed");
        assert_eq!(candidate.assignee, None);
        assert_eq!(candidate.decision, "skip");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"candidate_status:closed".to_owned())
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );

        let gate = packet.claim_gate(Some("bd-closed-ready"));

        assert_eq!(gate.verdict, "skip");
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.recommended_safe_to_claim, Some(false));
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_status:closed".to_owned())
        );
        assert!(
            gate.unsafe_reasons
                .contains(&"candidate_decision:skip".to_owned())
        );
    }

    #[test]
    fn work_packet_marks_owned_candidates_unclaimable_without_claim_command() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        let mut owned_candidate = candidate(
            "bd-owned",
            "Owned candidate should remain visible",
            "beads_ready",
            Some(2),
        );
        owned_candidate.assignee = Some("BlueLake".to_owned());
        let snapshot = snapshot_with_candidates(vec![owned_candidate]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.candidates.len(), 1);
        let candidate = &packet.candidates[0];
        assert_eq!(candidate.decision, "already_owned");
        assert_eq!(candidate.collision_risk, "high");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"candidate_assigned_to:BlueLake".to_owned())
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_blocks_bv_picks_with_blocked_or_deferred_beads_status() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut blocked_candidate = candidate(
            "bd-blocked-rollup",
            "BV stale rollup should not be claimable",
            "bv_top_pick",
            Some(1),
        );
        blocked_candidate.status = "blocked".to_owned();
        let mut deferred_candidate = candidate(
            "bd-deferred-rollup",
            "BV deferred rollup should wait for external state",
            "bv_top_pick",
            Some(2),
        );
        deferred_candidate.status = "deferred".to_owned();
        let snapshot = snapshot_with_candidates(vec![blocked_candidate, deferred_candidate]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let by_id = packet
            .candidates
            .iter()
            .map(|candidate| (candidate.id.as_str(), candidate))
            .collect::<BTreeMap<_, _>>();
        let blocked = by_id
            .get("bd-blocked-rollup")
            .expect("blocked candidate visible");
        let deferred = by_id
            .get("bd-deferred-rollup")
            .expect("deferred candidate visible");

        assert_eq!(blocked.source, "bv_top_pick");
        assert_eq!(blocked.decision, "blocked_by_dependency");
        assert!(
            blocked
                .source_refs
                .contains(&"br://bd-blocked-rollup".to_owned())
        );
        assert!(
            blocked
                .source_refs
                .contains(&"bv://top-pick/bd-blocked-rollup".to_owned())
        );
        assert_eq!(deferred.decision, "external_state_required");
        assert!(
            deferred
                .source_refs
                .contains(&"br://bd-deferred-rollup".to_owned())
        );
        assert!(
            deferred
                .source_refs
                .contains(&"bv://top-pick/bd-deferred-rollup".to_owned())
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_blocks_bv_false_ready_parent_from_brief_sources() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut blocked_parent = bead("bd-blocked-parent", "Blocked rollup parent", 1);
        blocked_parent.status = "blocked".to_owned();
        blocked_parent.assignee = Some("cod-core".to_owned());
        blocked_parent.source_bucket = "blocked".to_owned();
        brief.beads.blocked = vec![blocked_parent];
        brief.bv = Some(SwarmBriefBvSummary {
            actionable_count: Some(1),
            blocked_count: Some(1),
            in_progress_count: Some(0),
            track_count: None,
            top_picks: vec![SwarmBriefBvPick {
                id: "bd-blocked-parent".to_owned(),
                title: "Blocked rollup parent".to_owned(),
                score_milli: Some(950),
                action_hint: Some("br update bd-blocked-parent --status in_progress".to_owned()),
                blocked_by: Vec::new(),
            }],
        });

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);

        assert_eq!(snapshot.inputs.ready_bead_count, 0);
        assert_eq!(snapshot.inputs.blocked_bead_count, 1);
        assert_eq!(snapshot.candidates.len(), 1);
        assert_eq!(snapshot.candidates[0].source, "bv_top_pick");
        assert_eq!(snapshot.candidates[0].status, "blocked");
        assert_eq!(snapshot.candidates[0].assignee.as_deref(), Some("cod-core"));

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.id, "bd-blocked-parent");
        assert_eq!(candidate.source, "bv_top_pick");
        assert_eq!(candidate.status, "blocked");
        assert_eq!(candidate.decision, "blocked_by_dependency");
        assert!(
            candidate
                .source_refs
                .contains(&"br://bd-blocked-parent".to_owned())
        );
        assert!(
            candidate
                .source_refs
                .contains(&"bv://top-pick/bd-blocked-parent".to_owned())
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .iter()
                .all(|command| !command.contains("br update"))
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_marks_release_operator_lanes_unclaimable() {
        let brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let mut release_candidate = candidate(
            "bd-release",
            "publish-dep:fnx-runtime 0.1.0 crates.io workflow",
            "bv_top_pick",
            Some(2),
        );
        release_candidate.score_milli = Some(950);
        let local_candidate = candidate(
            "bd-safe-local",
            "docs: local schema cleanup",
            "beads_ready",
            Some(2),
        );
        let snapshot = snapshot_with_candidates(vec![release_candidate, local_candidate]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidates = packet
            .candidates
            .iter()
            .map(|candidate| (candidate.id.as_str(), candidate))
            .collect::<BTreeMap<_, _>>();
        let release = candidates
            .get("bd-release")
            .expect("release lane remains visible");

        assert_eq!(
            packet
                .candidates
                .iter()
                .map(|candidate| candidate.id.as_str())
                .collect::<Vec<_>>(),
            vec!["bd-release", "bd-safe-local"]
        );
        assert_eq!(release.source, "bv_top_pick");
        assert_eq!(release.decision, "release_operator_required");
        assert!(
            release
                .unsafe_reasons
                .contains(&"release_operator_required:dependency_publish".to_owned())
        );
        assert!(
            release
                .unsafe_reasons
                .contains(&"release_operator_required:crates_io_publish".to_owned())
        );
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "blocked_no_action");
        assert!(
            packet
                .recommended_action
                .suggested_commands
                .iter()
                .all(|command| !command.contains("br update"))
        );
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_uses_stale_thresholds_before_owned_claims() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        let proposal = |bead_id: &str,
                        decision: &'static str,
                        evidence: &[&str]|
         -> SwarmNextActionStaleWorkProposal {
            SwarmNextActionStaleWorkProposal {
                bead_id: bead_id.to_owned(),
                title: format!("Candidate {bead_id}"),
                assignee: Some("QuietHill".to_owned()),
                decision,
                confidence: if decision == "reopenSuggested" {
                    "medium"
                } else {
                    "high"
                },
                evidence: evidence.iter().map(|entry| (*entry).to_owned()).collect(),
                caveats: Vec::new(),
                suggested_commands: Vec::new(),
            }
        };

        let mut active_candidate = candidate(
            "bd-active",
            "Fresh owned candidate with active reservation",
            "bv_top_pick",
            Some(2),
        );
        active_candidate.status = "in_progress".to_owned();
        active_candidate.assignee = Some("BlueLake".to_owned());
        let mut active_snapshot = snapshot_with_candidates(vec![active_candidate]);
        active_snapshot.stale_work_proposals = vec![proposal(
            "bd-active",
            "leaveAloneActive",
            &["active_reservation_holder:BlueLake:src/search/**"],
        )];

        let active_packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &active_snapshot);
        let active = &active_packet.candidates[0];
        assert_eq!(active.ownership, "peer");
        assert_eq!(active.decision, "already_owned");
        assert_eq!(
            active_packet.recommended_action.action,
            "coordinate_before_claim"
        );
        assert!(
            active_packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );

        let mut stale_candidate = candidate(
            "bd-stale",
            "Inactive owned candidate with missing activity signals",
            "bv_top_pick",
            Some(2),
        );
        stale_candidate.status = "in_progress".to_owned();
        stale_candidate.assignee = Some("QuietHill".to_owned());
        let mut stale_snapshot = snapshot_with_candidates(vec![stale_candidate]);
        stale_snapshot.stale_work_proposals = vec![proposal(
            "bd-stale",
            "reopenSuggested",
            &[
                "no_matching_active_reservation",
                "no_recent_commit_mentions_bead",
                "no_mail_thread_mentions_bead",
            ],
        )];

        let stale_packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &stale_snapshot);
        let stale = &stale_packet.candidates[0];
        assert_eq!(stale.decision, "stale_but_reclaimable");
        assert_eq!(stale_packet.recommended_action.action, "reopen_stale_work");
        assert_eq!(stale_packet.recommended_action.safe_to_claim, Some(false));
        assert!(stale.source_refs.contains(&"br://bd-stale".to_owned()));
        for reason in [
            "no_matching_active_reservation",
            "no_recent_commit_mentions_bead",
            "no_mail_thread_mentions_bead",
        ] {
            assert!(
                stale.stale_reasons.contains(&reason.to_owned()),
                "missing stale reason {reason}"
            );
        }
        assert!(
            stale_packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );

        let mut blocked_candidate = candidate(
            "bd-blocked",
            "Blocked stale candidate should not be reclaimed",
            "bv_top_pick",
            Some(2),
        );
        blocked_candidate.status = "in_progress".to_owned();
        blocked_candidate.assignee = Some("QuietHill".to_owned());
        blocked_candidate.blocked_by = vec!["bd-parent".to_owned()];
        let mut blocked_snapshot = snapshot_with_candidates(vec![blocked_candidate]);
        blocked_snapshot.stale_work_proposals = vec![proposal(
            "bd-blocked",
            "reopenSuggested",
            &[
                "no_matching_active_reservation",
                "no_recent_commit_mentions_bead",
                "blocked_by:bd-parent",
            ],
        )];

        let blocked_packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &blocked_snapshot);
        assert_eq!(
            blocked_packet.candidates[0].decision,
            "blocked_by_dependency"
        );
        assert_eq!(
            blocked_packet.recommended_action.action,
            "blocked_no_action"
        );
    }

    #[test]
    fn generic_candidate_scope_fails_closed_without_inheriting_global_collisions() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "tests/**",
            &["bd-peer"],
            &["PeerAgent"],
            &["active_exclusive_reservation"],
            &["reservation:PeerAgent:tests/**"],
        )];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-generic",
            "Improve reliability",
            "beads_ready",
            Some(1),
        )]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["tests/peer_only.rs".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.ownership, "unassigned");
        assert_eq!(candidate.edit_scope.state, "unknown");
        assert!(candidate.edit_scope.paths.is_empty());
        assert_eq!(
            candidate.edit_scope.source_refs,
            vec!["candidate_edit_scope.no_matching_bounded_surface"]
        );
        assert_eq!(candidate.decision, "coordinate_first");
        assert_eq!(candidate.collision_risk, "unknown");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"candidate_edit_scope_unknown".to_owned())
        );
        assert!(candidate.unsafe_reasons.iter().all(|reason| {
            !reason.starts_with("reservation_collision:")
                && !reason.starts_with("related_bead_collision:")
                && !reason.starts_with("dirty_path_overlap:")
        }));

        let gate = packet.claim_gate(Some("bd-generic"));
        let selected = gate
            .selected_candidate
            .as_ref()
            .expect("unknown-scope candidate remains inspectable");
        assert_eq!(gate.verdict, "coordinate_first");
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.recommended_action, "coordinate_before_claim");
        assert_eq!(selected.edit_scope, candidate.edit_scope);
        assert!(gate.claim_command_action.is_none());
        assert_eq!(
            gate.source_authority.environment_verdict,
            "source_authority_ambiguous"
        );
        assert!(
            gate.next_command_actions.iter().any(|action| {
                action.command_id == "bead_show_candidate" && !action.mutates_state
            })
        );
    }

    #[test]
    fn reviewed_scope_binds_exact_candidate_workspace_revision_and_files() -> Result<(), String> {
        let root = tempfile::tempdir()
            .map_err(|error| error.to_string())?
            .keep()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let tracker = root.join(".beads/issues.jsonl");
        let record = b"{\"id\":\"bd-example.123\"}\n";
        std::fs::create_dir(root.join(".beads")).map_err(|error| error.to_string())?;
        std::fs::write(&tracker, record).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(root.join("src/mesh")).map_err(|error| error.to_string())?;
        for path in ["src/mesh/team.rs", "src/mesh/cache.rs"] {
            std::fs::write(root.join(path), "").map_err(|error| error.to_string())?;
        }
        let id = "bd-example.123";
        let mut input = serde_json::json!({
            "candidateId": id, "workspace": root,
            // shasum -a 256 over the exact record, including its newline.
            "trackerSha256": "92fc8cb2e897a77b970ab2313ea9eb5d9cbed545f9311a7829aacd0bb6aff542",
            "paths": ["src/mesh/team.rs", "src/mesh/cache.rs"]
        });
        let review = ReviewedEditScope::parse(&input.to_string(), &root, Some(id))?;
        assert_eq!(review.paths, ["src/mesh/cache.rs", "src/mesh/team.rs"]);
        assert!(ReviewedEditScope::parse(&input.to_string(), &root, Some("bd-other")).is_err());
        assert!(review.validate(&root.join("src")).is_err());
        for paths in [
            vec![],
            vec!["src/mesh/cache.rs"; 33],
            vec!["src/mesh/team.rs", "src/mesh/team.rs"],
            vec!["src/mesh/../mesh/team.rs"],
            vec!["src/mesh//team.rs"],
            vec!["src/mesh/**"],
            vec![".beads/issues.jsonl"],
            vec!["/src/mesh/team.rs"],
            vec!["src/mesh/absent.rs"],
        ] {
            input["paths"] = serde_json::json!(paths);
            assert!(ReviewedEditScope::parse(&input.to_string(), &root, Some(id)).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("src/mesh"), root.join("alias"))
                .map_err(|error| error.to_string())?;
            input["paths"] = serde_json::json!(["alias/team.rs"]);
            assert!(ReviewedEditScope::parse(&input.to_string(), &root, Some(id)).is_err());
        }
        let changed = ReviewedEditScope {
            tracker_sha256: "0".repeat(64),
            ..review
        };
        assert!(changed.validate(&root).is_err());
        Ok(())
    }

    #[test]
    fn reviewed_mesh_scope_still_needs_clear_paths_and_current_authorities() {
        let id = "bd-example.123";
        let title = "Restore the default library build at the mesh cached_at freshness call sites";
        let review = ReviewedEditScope {
            candidate_id: id.to_owned(),
            workspace: "/tmp/project".to_owned(),
            tracker_sha256: "a".repeat(64),
            paths: vec![
                "src/mesh/cache.rs".to_owned(),
                "src/mesh/team.rs".to_owned(),
            ],
        };
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "CurrentAgent");
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Git,
            status: SwarmBriefSourceStatus::Ready,
            freshness: SwarmBriefSourceFreshness::current(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: Vec::new(),
        });
        let snapshot = snapshot_with_candidates(vec![candidate(id, title, "beads_ready", Some(2))]);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let unknown = packet.claim_gate(Some(id));
        assert_eq!(unknown.source_authority.agent_mail_status, "fresh");
        let plan = build_swarm_repair_plan_from_claim_gate(&packet, &unknown);
        assert!(!repair_plan_action_kinds(&plan).contains("rerun_snapshot"));
        let gate = |brief: &SwarmBriefReport, scope: Option<&ReviewedEditScope>, rch| {
            let mut packet = SwarmWorkPacket::from_brief_and_next_action(brief, &snapshot);
            packet.rch_proof_posture.safe_to_launch_cargo_verification = rch;
            packet.apply_claim_gate_actionable_queue(actionable_queue_evidence_from_script_stdout(
                &serde_json::json!([{"id": id}]).to_string(),
                brief,
            ));
            let evidence = work_packet_requested_candidate_evidence_from_lookup(
                id,
                RequestedCandidateLookup::Present {
                    bead: requested_candidate_bead(id, title, "open", None),
                    blocked_by: vec![],
                },
                brief,
                &snapshot,
                &packet,
                scope,
            );
            packet.apply_claim_gate_requested_candidate(evidence);
            packet.claim_gate(Some(id))
        };
        let refused = |result: SwarmWorkPacketClaimGate| {
            assert!(!result.safe_to_claim);
            assert!(result.claim_command_action.is_none());
        };
        refused(gate(&brief, None, Some(true)));
        let clear = gate(&brief, Some(&review), Some(true));
        assert!(clear.safe_to_claim, "{:?}", clear.unsafe_reasons);
        assert!(clear.claim_command_action.is_some());
        assert_eq!(
            clear
                .selected_candidate
                .as_ref()
                .map(|row| &row.edit_scope.paths),
            Some(&review.paths)
        );
        refused(gate(&brief, Some(&review), None));
        let mut missing_mail = brief.clone();
        missing_mail.agent_mail_agent_name = None;
        refused(gate(&missing_mail, Some(&review), Some(true)));
        brief.dirty_files.push(SwarmBriefDirtyFile {
            path: "src/mesh/team.rs".to_owned(),
            status: " M".to_owned(),
        });
        refused(gate(&brief, Some(&review), Some(true)));
        brief.dirty_files.clear();
        brief.file_reservations.push(SwarmBriefFileReservation {
            path_pattern: "src/mesh/cache.rs".to_owned(),
            holder: "PeerAgent".to_owned(),
            exclusive: true,
            expires_at: None,
        });
        refused(gate(&brief, Some(&review), Some(true)));
        for pattern in [
            ".",
            "src",
            "./src/mesh/",
            "src\\mesh",
            "src/mesh/**/*.rs",
            "src/mesh/[ct]*.rs",
            "src/{mesh,core}/team.rs",
        ] {
            brief.file_reservations[0].path_pattern = pattern.to_owned();
            refused(gate(&brief, Some(&review), Some(true)));
        }
        for pattern in [
            "src/me",
            "src/mesh_extra",
            "src/mesh/**/*.py",
            "src/mesh/**/eam.rs",
            "tests/[ab]*",
        ] {
            brief.file_reservations[0].path_pattern = pattern.to_owned();
            assert!(
                gate(&brief, Some(&review), Some(true)).safe_to_claim,
                "{pattern}"
            );
        }
        brief.file_reservations[0].path_pattern = "src".to_owned();
        brief.file_reservations[0].holder = "CurrentAgent".to_owned();
        assert!(gate(&brief, Some(&review), Some(true)).safe_to_claim);
    }

    #[test]
    fn candidate_edit_scope_unions_brief_and_specialized_surfaces_deterministically() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.ready_reservation_pressure = vec![
            crate::core::swarm_brief::SwarmBriefReadyReservationPressure {
                bead_id: "bd-scope".to_owned(),
                title: "Document golden behavior".to_owned(),
                priority: Some(1),
                action: "inspect_full".to_owned(),
                severity: "low".to_owned(),
                likely_surfaces: vec!["src/custom/**".to_owned(), "tests/**".to_owned()],
                reservation_holders: Vec::new(),
                exclusive_reservation_count: 0,
                shared_reservation_count: 0,
                earliest_expires_at: None,
                max_risk_score: 0,
                risk_factors: Vec::new(),
                evidence: Vec::new(),
                suggested_commands: Vec::new(),
            },
        ];
        let candidate = candidate(
            "bd-scope",
            "Document golden behavior",
            "beads_ready",
            Some(1),
        );

        let scope = work_packet_candidate_edit_scope(&candidate, &brief);

        assert_eq!(scope.state, "known");
        assert_eq!(
            scope.paths,
            vec!["README.md", "docs/**", "src/custom/**", "tests/**"]
        );
        assert_eq!(
            scope.source_refs,
            vec![
                "swarm_brief.ready_reservation_pressure.likely_surfaces",
                "work_packet.specialized_title_mapping",
            ]
        );
    }

    #[test]
    fn self_owned_candidate_ignores_self_collision_and_continues_without_reclaiming() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "docs/**",
            &["bd-owned"],
            &["NavyLotus"],
            &["active_exclusive_reservation"],
            &["reservation:NavyLotus:docs/**"],
        )];
        let mut owned = candidate(
            "bd-owned",
            "Document ownership behavior",
            "beads_ready",
            Some(1),
        );
        owned.status = "in_progress".to_owned();
        owned.assignee = Some("NavyLotus".to_owned());
        let mut snapshot = snapshot_with_candidates(vec![owned]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["docs/agent-ux/ownership.md".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.ownership, "self");
        assert_eq!(candidate.edit_scope.state, "known");
        assert_eq!(candidate.decision, "already_owned");
        assert_eq!(candidate.collision_risk, "none");
        assert!(candidate.unsafe_reasons.iter().all(|reason| {
            !reason.starts_with("file_collision:") && !reason.starts_with("dirty_path_overlap:")
        }));
        assert_eq!(packet.recommended_action.action, "continue_owned_work");
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));

        let gate = packet.claim_gate(Some("bd-owned"));
        assert_eq!(gate.verdict, "already_owned");
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.recommended_action, "continue_owned_work");
        assert_eq!(
            gate.selected_candidate
                .as_ref()
                .map(|candidate| candidate.ownership),
            Some("self")
        );
        assert!(gate.claim_command_action.is_none());
        assert_ne!(
            gate.source_authority.environment_verdict,
            "unsafe_due_to_conflict"
        );
    }

    #[test]
    fn mixed_self_and_peer_reservations_remain_blocking() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        set_fresh_agent_identity(&mut brief, "NavyLotus");
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "docs/**",
            &["bd-owned"],
            &["NavyLotus", "PeerAgent"],
            &["active_exclusive_reservation"],
            &["reservation:PeerAgent:docs/**"],
        )];
        let mut owned = candidate(
            "bd-owned",
            "Document ownership behavior",
            "beads_ready",
            Some(1),
        );
        owned.status = "in_progress".to_owned();
        owned.assignee = Some("NavyLotus".to_owned());
        let snapshot = snapshot_with_candidates(vec![owned]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.ownership, "self");
        assert_eq!(candidate.decision, "unsafe_due_to_conflict");
        assert_eq!(candidate.collision_risk, "high");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"file_collision_owner:PeerAgent:docs/**".to_owned())
        );
        assert!(
            candidate
                .unsafe_reasons
                .iter()
                .all(|reason| { reason != "file_collision_owner:NavyLotus:docs/**" })
        );
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");
        let gate = packet.claim_gate(Some("bd-owned"));
        assert!(!gate.safe_to_claim);
        assert_eq!(gate.verdict, "unsafe_due_to_conflict");
        assert_eq!(gate.recommended_action, "coordinate_before_claim");
        assert_eq!(
            gate.source_authority.environment_verdict,
            "unsafe_due_to_conflict"
        );
    }

    #[test]
    fn candidate_ownership_requires_fresh_current_agent_identity() {
        assert_eq!(
            work_packet_candidate_ownership(None, Some("NavyLotus")),
            "unassigned"
        );
        assert_eq!(
            work_packet_candidate_ownership(Some("NavyLotus"), Some("NavyLotus")),
            "self"
        );
        assert_eq!(
            work_packet_candidate_ownership(Some("PeerAgent"), Some("NavyLotus")),
            "peer"
        );
        assert_eq!(
            work_packet_candidate_ownership(Some("NavyLotus"), None),
            "unknown"
        );
    }

    #[test]
    fn work_packet_marks_dirty_or_reserved_candidates_unsafe_without_claim_command() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![crate::core::swarm_brief::SwarmBriefFileSurfaceRisk {
            path_pattern: "src/core/swarm_*.rs".to_owned(),
            git_status_buckets: vec!["modified".to_owned()],
            reservation_holders: vec!["BlueLake".to_owned()],
            related_bead_ids: vec!["bd-peer".to_owned()],
            severity: "high".to_owned(),
            score: 95,
            risk_factors: vec!["active_exclusive_reservation".to_owned()],
            evidence: vec!["reservation:BlueLake:src/core/swarm_*.rs".to_owned()],
            suggested_commands: vec!["message_owner_before_editing".to_owned()],
        }];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-contested",
            "Touch shared swarm next-action collector",
            "beads_ready",
            Some(2),
        )]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["src/core/swarm_next_action.rs".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);

        assert_eq!(packet.candidates.len(), 1);
        let candidate = &packet.candidates[0];
        assert_eq!(candidate.edit_scope.state, "known");
        assert_eq!(candidate.decision, "unsafe_due_to_conflict");
        assert_eq!(candidate.collision_risk, "high");
        for reason in [
            "dirty_checkout_path_count:1",
            "high_risk_dirty_surface:src/core/swarm_*.rs",
            "reservation_collision:src/core/swarm_*.rs",
            "related_bead_collision:src/core/swarm_*.rs",
        ] {
            assert!(
                candidate.unsafe_reasons.contains(&reason.to_owned()),
                "missing unsafe reason {reason}"
            );
        }
        assert_eq!(packet.recommended_action.safe_to_claim, Some(false));
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");
        assert!(
            packet
                .recommended_action
                .suggested_command_actions
                .iter()
                .all(|action| action.command_id != "bead_claim_candidate")
        );
    }

    #[test]
    fn work_packet_distinguishes_unowned_plans_from_active_collisions() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.beads.ready = vec![requested_candidate_bead("bd-ready", "Tests", "open", None)];
        brief.beads.blocked = vec![requested_candidate_bead(
            "bd-blocked",
            "Tests after prerequisite",
            "open",
            None,
        )];
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "tests/**",
            &["bd-ready", "bd-blocked"],
            &[],
            &[],
            &[],
        )];
        brief.file_surface_risks[0].severity = "medium".to_owned();
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-candidate",
            "Restore green main static gates and compile/test unverified commits",
            "beads_ready",
            Some(0),
        )]);

        let gate = |brief: &SwarmBriefReport, snapshot: &SwarmNextActionSnapshot| {
            SwarmWorkPacket::from_brief_and_next_action(brief, snapshot)
                .claim_gate(Some("bd-candidate"))
        };
        let planned = gate(&brief, &snapshot);
        assert!(planned.safe_to_claim, "{:?}", planned.unsafe_reasons);
        assert!(planned.claim_command_action.is_some());

        brief.beads.ready[0].assignee = Some("PeerAgent".to_owned());
        let assigned = gate(&brief, &snapshot);
        assert!(!assigned.safe_to_claim);
        assert!(assigned.claim_command_action.is_none());
        brief.beads.ready[0].assignee = None;
        brief.beads.in_progress = vec![requested_candidate_bead(
            "bd-ready",
            "Tests",
            "in_progress",
            None,
        )];
        let active = gate(&brief, &snapshot);
        assert!(!active.safe_to_claim);
        assert!(active.claim_command_action.is_none());
        brief.beads.in_progress.clear();

        brief.file_surface_risks[0].reservation_holders = vec!["PeerAgent".to_owned()];
        let reserved = gate(&brief, &snapshot);
        assert!(!reserved.safe_to_claim);
        assert!(reserved.claim_command_action.is_none());
        brief.file_surface_risks[0].reservation_holders.clear();

        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["tests/changed.rs".to_owned()];
        let dirty = gate(&brief, &snapshot);
        assert!(!dirty.safe_to_claim);
        assert!(dirty.claim_command_action.is_none());
        assert!(
            dirty
                .unsafe_reasons
                .iter()
                .any(|reason| reason == "dirty_path_overlap:tests/changed.rs")
        );
    }

    #[test]
    fn work_packet_marks_same_file_proof_debt_as_coordination_blocker() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "src/cli/insights/mod.rs",
            &["bd-2pos6.2"],
            &["PeerAgent"],
            &["active_exclusive_reservation"],
            &[
                "beads_comment:source-complete; RCH proof owed",
                "rch_proof_blocker:remote_marker_missing",
                "rch_proof_blocker:telemetry_gap",
            ],
        )];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-2pos6.3",
            "insights same-file follow-up",
            "beads_ready",
            Some(2),
        )]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["src/cli/insights/mod.rs".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.decision, "unsafe_due_to_conflict");
        for reason in [
            SAME_FILE_PROOF_DEBT_REASON,
            "dirty_checkout_path_count:1",
            "dirty_path_overlap:src/cli/insights/mod.rs",
            "reservation_collision:src/cli/insights/mod.rs",
            "related_bead_collision:src/cli/insights/mod.rs",
        ] {
            assert!(
                candidate.unsafe_reasons.contains(&reason.to_owned()),
                "missing unsafe reason {reason}"
            );
        }
        assert_eq!(packet.recommended_action.action, "coordinate_before_claim");

        let gate = packet.claim_gate(Some("bd-2pos6.3"));

        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&SAME_FILE_PROOF_DEBT_REASON.to_owned())
        );
        assert_eq!(gate.source_authority.source_test_verdict, "not_evaluated");

        brief.beads.ready = vec![requested_candidate_bead(
            "bd-2pos6.2",
            "Source complete, proof owed",
            "open",
            None,
        )];
        brief.file_surface_risks[0].reservation_holders.clear();
        let gate = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot)
            .claim_gate(Some("bd-2pos6.3"));
        assert!(!gate.safe_to_claim);
        assert!(gate.claim_command_action.is_none());
        assert!(
            gate.unsafe_reasons
                .contains(&SAME_FILE_PROOF_DEBT_REASON.to_owned())
        );
    }

    #[test]
    fn work_packet_abstains_same_file_proof_debt_for_ambiguous_prose_only_path() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "src/cli/insights/mod.rs",
            &["bd-2pos6.2"],
            &[],
            &[],
            &["comment mentions src/cli/insights/mod.rs but has no structured proof marker"],
        )];
        let snapshot = snapshot_with_candidates(vec![candidate(
            "bd-2pos6.4",
            "insights same-file follow-up",
            "beads_ready",
            Some(2),
        )]);

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.decision, "unsafe_due_to_conflict");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"related_bead_collision:src/cli/insights/mod.rs".to_owned())
        );
        assert!(
            !candidate
                .unsafe_reasons
                .contains(&SAME_FILE_PROOF_DEBT_REASON.to_owned())
        );
    }

    #[test]
    fn work_packet_abstains_same_file_proof_debt_after_remote_pass() {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.file_surface_risks = vec![same_file_proof_debt_risk(
            "src/cli/insights/mod.rs",
            &["bd-2pos6.2"],
            &["PeerAgent"],
            &["active_exclusive_reservation"],
            &[
                "beads_comment:source-complete",
                "rch_proof_pass:remote_pass",
                "rch_proof_blocker:remote_marker_missing",
            ],
        )];
        let mut snapshot = snapshot_with_candidates(vec![candidate(
            "bd-2pos6.5",
            "insights same-file follow-up",
            "beads_ready",
            Some(2),
        )]);
        snapshot.checkout.dirty_path_count = 1;
        snapshot.checkout.dirty_paths = vec!["src/cli/insights/mod.rs".to_owned()];

        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let candidate = &packet.candidates[0];

        assert_eq!(candidate.decision, "unsafe_due_to_conflict");
        assert!(
            candidate
                .unsafe_reasons
                .contains(&"related_bead_collision:src/cli/insights/mod.rs".to_owned())
        );
        assert!(
            !candidate
                .unsafe_reasons
                .contains(&SAME_FILE_PROOF_DEBT_REASON.to_owned())
        );
    }

    fn same_file_proof_debt_risk(
        path_pattern: &str,
        related_bead_ids: &[&str],
        reservation_holders: &[&str],
        risk_factors: &[&str],
        evidence: &[&str],
    ) -> SwarmBriefFileSurfaceRisk {
        SwarmBriefFileSurfaceRisk {
            path_pattern: path_pattern.to_owned(),
            git_status_buckets: vec!["modified".to_owned()],
            reservation_holders: reservation_holders
                .iter()
                .map(|holder| (*holder).to_owned())
                .collect(),
            related_bead_ids: related_bead_ids
                .iter()
                .map(|bead_id| (*bead_id).to_owned())
                .collect(),
            severity: "high".to_owned(),
            score: 95,
            risk_factors: risk_factors
                .iter()
                .map(|factor| (*factor).to_owned())
                .collect(),
            evidence: evidence.iter().map(|entry| (*entry).to_owned()).collect(),
            suggested_commands: vec!["CI=1 br show bd-2pos6.2 --json".to_owned()],
        }
    }

    fn set_fresh_agent_identity(brief: &mut SwarmBriefReport, agent_name: &str) {
        brief.agent_mail_agent_name = Some(agent_name.to_owned());
        brief
            .sources
            .retain(|source| source.source != SwarmBriefSourceKind::AgentMail);
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::AgentMail,
            status: SwarmBriefSourceStatus::Ready,
            freshness: SwarmBriefSourceFreshness::current(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: Vec::new(),
        });
    }

    fn snapshot_with_candidates(
        candidates: Vec<SwarmNextActionCandidate>,
    ) -> SwarmNextActionSnapshot {
        SwarmNextActionSnapshot {
            schema: SWARM_NEXT_ACTION_SCHEMA_V1,
            workspace: "/tmp/project".to_owned(),
            redaction_status: SWARM_NEXT_ACTION_REDACTION_STATUS,
            inputs: SwarmNextActionInputSummary {
                source_count: 1,
                ready_bead_count: candidates.len(),
                in_progress_bead_count: 0,
                blocked_bead_count: 0,
                bv_top_pick_count: 0,
            },
            candidates,
            stale_work_proposals: Vec::new(),
            coordination: SwarmNextActionCoordinationSummary {
                active_reservation_count: 0,
                reservation_holders: Vec::new(),
                unread_inbox_count: 0,
                ack_required_count: 0,
            },
            checkout: SwarmNextActionCheckoutSummary {
                dirty_path_count: 0,
                dirty_paths: Vec::new(),
            },
            compile_health: SwarmNextActionCompileHealthSummary {
                safe_to_launch_rch: Some(true),
                blocker_count: 0,
                blockers: Vec::new(),
                recommended_alternative_work: Vec::new(),
            },
            verification: SwarmNextActionVerificationSummary {
                rch_source_enabled: true,
                remote_only_required: true,
                remote_only_safe: Some(true),
                healthy_worker_count: Some(1),
                active_remote_build_count: Some(0),
                queued_remote_build_count: Some(0),
                slots_available: Some(1),
                queue_head_slots_needed: None,
                active_build_max_age_seconds: None,
                queue_status: Some("ready".to_owned()),
                verifier_evidence: Vec::new(),
            },
            environment: SwarmNextActionEnvironmentSummary {
                cargo_target_externalized: true,
                tmpdir_externalized: true,
                external_agent_space_present: true,
                disk_pressure_hint_count: 0,
            },
            degraded: Vec::new(),
        }
    }

    /// Build a bounded host-profile summary mirroring what `ee swarm brief`
    /// collects, so resource-admission tests can exercise real profile and
    /// calibration evidence instead of the absent-evidence conservative path.
    fn host_profile_summary(
        recommended_profile: &str,
        calibration_freshness: &str,
    ) -> SwarmBriefHostProfileSummary {
        SwarmBriefHostProfileSummary {
            recommended_profile: recommended_profile.to_owned(),
            confidence: "high".to_owned(),
            host_class: recommended_profile.to_owned(),
            calibration_freshness: calibration_freshness.to_owned(),
            target_dir_posture: "internal".to_owned(),
            topology_warnings: Vec::new(),
            repair_action_kinds: Vec::new(),
            budget_delta_count: 0,
            logical_cores: Some(32),
            memory_total_bytes: Some(256 * 1024 * 1024 * 1024),
            memory_available_bytes: Some(200 * 1024 * 1024 * 1024),
            rch_hint_configured: true,
        }
    }

    /// Empty brief carrying a fresh host-profile summary so the work-packet
    /// admission projection sees concrete profile/calibration evidence.
    fn brief_with_host_profile(
        recommended_profile: &str,
        calibration_freshness: &str,
    ) -> SwarmBriefReport {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        brief.host_profile = Some(host_profile_summary(
            recommended_profile,
            calibration_freshness,
        ));
        brief
    }

    struct FailedDoctorJsonRunner {
        stdout: String,
    }

    impl SwarmBriefCommandRunner for FailedDoctorJsonRunner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _cwd: &Path,
            _timeout_ms: u64,
        ) -> Result<crate::core::swarm_brief::SwarmBriefCommandOutput, SwarmBriefCommandError>
        {
            assert_eq!(program, "br");
            assert_eq!(args, ["doctor", "--json", "--no-db"]);
            Err(SwarmBriefCommandError::Failed {
                status: Some(1),
                stdout: self.stdout.clone(),
                stderr: "recoverable doctor warnings".to_owned(),
            })
        }
    }

    /// Records every command the collectors issue. `which` resolves every
    /// program, so the toolchain source goes on to its version probes. Every
    /// other command is unavailable, so each source degrades and the planner
    /// has repairs to propose.
    #[derive(Default)]
    struct RecordingReadOnlyRunner {
        calls: std::cell::RefCell<Vec<(String, Vec<String>)>>,
    }

    impl SwarmBriefCommandRunner for RecordingReadOnlyRunner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _cwd: &Path,
            _timeout_ms: u64,
        ) -> Result<crate::core::swarm_brief::SwarmBriefCommandOutput, SwarmBriefCommandError>
        {
            self.calls.borrow_mut().push((
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ));
            match (program, args) {
                ("which", ["-a", name]) => Ok(crate::core::swarm_brief::SwarmBriefCommandOutput {
                    stdout: format!("/nonexistent/ee-repair-plan-test/{name}\n"),
                    stderr: String::new(),
                }),
                _ => Err(SwarmBriefCommandError::Unavailable(format!(
                    "{program} is not available to this test"
                ))),
            }
        }
    }

    /// The commands plan generation issues, each a read. Anything else fails
    /// the test below: a cargo subcommand (cargo may only report its version),
    /// a tracker write, a mail send, a reservation or a worker change.
    fn is_read_only_probe(program: &str, args: &[String]) -> bool {
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        match (program, args.as_slice()) {
            (_, ["--version"]) | ("which", ["-a", _]) => true,
            ("git", [verb, ..]) => matches!(*verb, "rev-parse" | "status" | "log" | "ls-files"),
            // br imports a newer issues.jsonl into beads.db on any call
            // without --no-auto-import (bd-c9om2), so a br read counts only
            // when it carries that flag. doctor --no-db never opens the DB.
            ("br", ["ready" | "blocked" | "list" | "show", ..])
            | ("br", ["dep", "cycles", ..])
            | ("br", ["sync", "--status", ..]) => args.contains(&"--no-auto-import"),
            ("br", ["doctor", rest @ ..]) => !rest.contains(&"--fix") && rest.contains(&"--no-db"),
            ("bv", flags) => {
                !flags.is_empty() && flags.iter().all(|flag| flag.starts_with("--robot-"))
            }
            ("rch", ["--help-json"] | ["status" | "queue", ..])
            | ("rch", ["agents", "status", ..] | ["config", "show", ..])
            | ("rch", ["workers", "probe", ..] | ["diagnose", "--dry-run", ..])
            | ("am", ["agents", "list", ..]) => true,
            _ => false,
        }
    }

    /// Every path under `root`, with file contents; `None` marks a directory.
    fn workspace_tree(root: &Path) -> Result<BTreeMap<String, Option<Vec<u8>>>, String> {
        let mut tree = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).map_err(|error| error.to_string())? {
                let path = entry.map_err(|error| error.to_string())?.path();
                let relative = path
                    .strip_prefix(root)
                    .map_err(|error| error.to_string())?
                    .display()
                    .to_string();
                if path.is_dir() {
                    tree.insert(relative, None);
                    pending.push(path);
                } else {
                    let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
                    tree.insert(relative, Some(bytes));
                }
            }
        }
        Ok(tree)
    }

    /// bd-22po3.4: plan generation is read-only. This drives the collector and
    /// planner as `ee swarm repair-plan` does (every source, rch included, a
    /// requested candidate) and observes what they do. The contract test in
    /// tests/swarm_schema_lifecycle.rs reads the declared nonMutationPolicy
    /// flags from a hand-written fixture instead. Not covered: a workspace
    /// with an existing .ee/ee.db, which the verifier-ledger reader opens.
    #[test]
    fn repair_plan_generation_issues_only_reads_and_leaves_the_workspace_untouched()
    -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
        // The queue script must exist for its probe to be issued. It and the
        // tracker file also give the comparison below something to lose.
        let script = workspace.path().join(ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH);
        let script_dir = script
            .parent()
            .ok_or_else(|| "queue script path has no parent".to_owned())?;
        std::fs::create_dir_all(script_dir).map_err(|error| error.to_string())?;
        std::fs::write(&script, "#!/usr/bin/env bash\nexit 0\n")
            .map_err(|error| error.to_string())?;
        let beads_dir = workspace.path().join(".beads");
        std::fs::create_dir_all(&beads_dir).map_err(|error| error.to_string())?;
        std::fs::write(
            beads_dir.join("issues.jsonl"),
            "{\"id\":\"bd-plan\",\"status\":\"open\"}\n",
        )
        .map_err(|error| error.to_string())?;
        let before = workspace_tree(workspace.path())?;

        let mut options = SwarmBriefCollectOptions::for_workspace(workspace.path());
        options.enabled_sources = crate::core::swarm_brief::all_swarm_brief_sources();
        options.include_rch = true;
        let runner = RecordingReadOnlyRunner::default();
        let packet = collect_swarm_work_packet_with_verifier_evidence(
            &options,
            &runner,
            &[],
            Some("bd-plan"),
        );
        let gate = packet.claim_gate(Some("bd-plan"));
        let plan = build_swarm_repair_plan_from_claim_gate(&packet, &gate);

        // Not vacuous: every source degraded, so there were repairs to run,
        // and each command family was actually reached.
        if plan.actions.is_empty() {
            return Err("every source degraded, yet the plan proposes no repair".to_owned());
        }
        let calls = runner.calls.borrow();
        for program in ["git", "br", "rch", "which"] {
            if !calls.iter().any(|(called, _)| called == program) {
                return Err(format!("no `{program}` call was recorded: {calls:?}"));
            }
        }
        if calls.iter().any(|(called, _)| called == "bash") {
            return Err(format!(
                "default plan generation must never execute workspace scripts via bash (#97): {calls:?}"
            ));
        }
        let refused = calls
            .iter()
            .filter(|(program, args)| !is_read_only_probe(program, args))
            .collect::<Vec<_>>();
        if !refused.is_empty() {
            return Err(format!(
                "plan generation issued non-read commands: {refused:?}"
            ));
        }
        let after = workspace_tree(workspace.path())?;
        if before != after {
            let changed = before
                .keys()
                .chain(after.keys())
                .filter(|path| before.get(*path) != after.get(*path))
                .collect::<BTreeSet<_>>();
            return Err(format!(
                "plan generation changed the workspace: {changed:?}"
            ));
        }
        Ok(())
    }

    fn verification_for_queue_posture(
        remote_only_safe: Option<bool>,
        active_count: Option<u64>,
        queued_count: Option<u64>,
        slots_available: Option<u64>,
        queue_head_slots_needed: Option<u64>,
        active_build_max_age_seconds: Option<u64>,
        queue_status: Option<&str>,
    ) -> SwarmNextActionVerificationSummary {
        SwarmNextActionVerificationSummary {
            rch_source_enabled: remote_only_safe.is_some()
                || active_count.is_some()
                || queued_count.is_some(),
            remote_only_required: true,
            remote_only_safe,
            healthy_worker_count: Some(1),
            active_remote_build_count: active_count,
            queued_remote_build_count: queued_count,
            slots_available,
            queue_head_slots_needed,
            active_build_max_age_seconds,
            queue_status: queue_status.map(str::to_owned),
            verifier_evidence: Vec::new(),
        }
    }

    fn admission_aggression_rank(action: &str) -> u8 {
        match action {
            "queue" => 3,
            "wait" => 2,
            "static_work" => 1,
            "coordinate" => 0,
            other => panic!("unknown admission action {other}"),
        }
    }

    fn service_records(durations_ms: &[u64]) -> Vec<SwarmNextActionServiceTimeEvidenceRecord> {
        durations_ms
            .iter()
            .map(|duration_ms| SwarmNextActionServiceTimeEvidenceRecord {
                command_family: "cargo_test".to_owned(),
                duration_ms: *duration_ms,
                queue_wait_ms: 10_000,
                observed_age_seconds: 60,
                failure_class: None,
                worker_class: Some("linux_x86_64".to_owned()),
                duplicate_bead_attribution: false,
            })
            .collect()
    }

    fn candidate(
        id: &str,
        title: &str,
        source: &'static str,
        priority: Option<i64>,
    ) -> SwarmNextActionCandidate {
        SwarmNextActionCandidate {
            id: id.to_owned(),
            title: title.to_owned(),
            source,
            score_milli: None,
            status: "open".to_owned(),
            priority,
            issue_type: None,
            assignee: None,
            blocked_by: Vec::new(),
            blocked_by_compile_health: false,
            action_hint: "reserve_files_and_start_smallest_useful_slice".to_owned(),
        }
    }

    fn requested_candidate_bead(
        id: &str,
        title: &str,
        status: &str,
        assignee: Option<&str>,
    ) -> SwarmBriefBead {
        SwarmBriefBead {
            id: id.to_owned(),
            title: title.to_owned(),
            status: status.to_owned(),
            priority: Some(2),
            assignee: assignee.map(str::to_owned),
            issue_type: Some("task".to_owned()),
            created_at: None,
            updated_at: None,
            latest_comment_at: None,
            comment_count: 0,
            source_bucket: "direct_lookup".to_owned(),
        }
    }

    fn apply_requested_candidate_lookup(
        packet: &mut SwarmWorkPacket,
        brief: &SwarmBriefReport,
        snapshot: &SwarmNextActionSnapshot,
        candidate_id: &str,
        lookup: RequestedCandidateLookup,
    ) {
        let evidence = work_packet_requested_candidate_evidence_from_lookup(
            candidate_id,
            lookup,
            brief,
            snapshot,
            packet,
            None,
        );
        packet.apply_claim_gate_requested_candidate(evidence);
    }

    fn repair_plan_for_source_degradations(
        bead_id: &str,
        degradations: &[(SwarmBriefSourceKind, SwarmBriefSourceStatus, &str, &str)],
    ) -> SwarmRepairPlan {
        let mut brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        for (source, status, code, message) in degradations {
            let degradation = degradation(
                *source,
                code,
                message,
                Some(format!(
                    "Repair {} evidence before claiming.",
                    source.as_str()
                )),
            );
            brief.sources.push(SwarmBriefSourceSnapshot {
                source: *source,
                status: *status,
                freshness: SwarmBriefSourceFreshness::unknown(),
                provenance: SwarmBriefSourceProvenance::local_probe(),
                item_count: 0,
                degraded: vec![degradation.clone()],
            });
            brief.degraded.push(degradation);
        }
        brief.beads.ready = vec![bead(bead_id, "Repair-plan degraded fixture", 2)];

        let snapshot = SwarmNextActionSnapshot::from_swarm_brief(&brief);
        let packet = SwarmWorkPacket::from_brief_and_next_action(&brief, &snapshot);
        let gate = packet.claim_gate(Some(bead_id));
        build_swarm_repair_plan_from_claim_gate(&packet, &gate)
    }

    fn repair_plan_action_kinds(plan: &SwarmRepairPlan) -> BTreeSet<&'static str> {
        plan.actions
            .iter()
            .map(|action| action.kind)
            .collect::<BTreeSet<_>>()
    }

    fn bead(id: &str, title: &str, priority: i64) -> SwarmBriefBead {
        SwarmBriefBead {
            id: id.to_owned(),
            title: title.to_owned(),
            status: "open".to_owned(),
            priority: Some(priority),
            issue_type: None,
            assignee: None,
            created_at: None,
            updated_at: None,
            latest_comment_at: None,
            comment_count: 0,
            source_bucket: "ready".to_owned(),
        }
    }

    fn degradation(
        source: SwarmBriefSourceKind,
        code: &str,
        message: &str,
        repair: Option<String>,
    ) -> SwarmBriefDegradation {
        SwarmBriefDegradation {
            code: code.to_owned(),
            source,
            severity: "warning",
            message: message.to_owned(),
            repair,
        }
    }

    #[test]
    fn actionable_queue_evidence_from_brief_fallback_distinguishes_current_ready_from_stale_fallback()
     {
        let mut ready_current = SwarmBriefReport::empty(Path::new("/tmp/project"));
        ready_current.beads.ready = vec![bead("bd-1", "Ready current task", 1)];
        ready_current.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Beads,
            status: SwarmBriefSourceStatus::Ready,
            freshness: SwarmBriefSourceFreshness::current(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 1,
            degraded: Vec::new(),
        });

        let current_evidence = actionable_queue_evidence_from_brief_fallback(&ready_current);
        assert_eq!(current_evidence.queue_state, ACTIONABLE_QUEUE_STATE_READY);
        assert_eq!(current_evidence.exit_class, "ok");
        assert_eq!(current_evidence.row_count, Some(1));
        assert_eq!(current_evidence.candidate_ids, vec!["bd-1".to_owned()]);

        let mut ready_stale = ready_current.clone();
        ready_stale.sources[0].freshness = SwarmBriefSourceFreshness {
            state: "stale",
            ..SwarmBriefSourceFreshness::unknown()
        };
        let stale_evidence = actionable_queue_evidence_from_brief_fallback(&ready_stale);
        assert_eq!(
            stale_evidence.queue_state,
            ACTIONABLE_QUEUE_STATE_STALE_FALLBACK
        );
        assert_eq!(stale_evidence.exit_class, "ok");
        assert_eq!(stale_evidence.row_count, Some(1));

        let empty_brief = SwarmBriefReport::empty(Path::new("/tmp/project"));
        let unavailable_evidence = actionable_queue_evidence_from_brief_fallback(&empty_brief);
        assert_eq!(
            unavailable_evidence.queue_state,
            ACTIONABLE_QUEUE_STATE_UNAVAILABLE
        );
        assert_eq!(unavailable_evidence.exit_class, "unknown");
        assert_eq!(unavailable_evidence.row_count, None);
    }

    /// Answers the actionable-queue probe with one canned result and records
    /// each argv, so a test can see which flags reached the script.
    struct ActionableQueueProbeRunner {
        result: Result<String, (i32, String)>,
        calls: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl ActionableQueueProbeRunner {
        fn new(result: Result<String, (i32, String)>) -> Self {
            Self {
                result,
                calls: std::cell::RefCell::new(Vec::new()),
            }
        }
    }

    impl SwarmBriefCommandRunner for ActionableQueueProbeRunner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _cwd: &Path,
            _timeout_ms: u64,
        ) -> Result<crate::core::swarm_brief::SwarmBriefCommandOutput, SwarmBriefCommandError>
        {
            assert_eq!(program, "bash");
            self.calls
                .borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_owned()).collect());
            match &self.result {
                Ok(stdout) => Ok(crate::core::swarm_brief::SwarmBriefCommandOutput {
                    stdout: stdout.clone(),
                    stderr: String::new(),
                }),
                Err((status, stderr)) => Err(SwarmBriefCommandError::Failed {
                    status: Some(*status),
                    stdout: String::new(),
                    stderr: stderr.clone(),
                }),
            }
        }
    }

    /// A workspace that ships the queue script, and a brief whose Beads
    /// source read `bd-brief` as ready, from a current tracker.
    fn actionable_queue_workspace_and_brief()
    -> Result<(tempfile::TempDir, SwarmBriefReport), String> {
        let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
        let script = workspace.path().join(ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH);
        let script_dir = script
            .parent()
            .ok_or_else(|| "queue script path has no parent".to_owned())?;
        std::fs::create_dir_all(script_dir).map_err(|error| error.to_string())?;
        std::fs::write(&script, "#!/usr/bin/env bash\n").map_err(|error| error.to_string())?;
        let mut brief = SwarmBriefReport::empty(workspace.path());
        brief.beads.ready = vec![bead("bd-brief", "Ready in the brief", 1)];
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Beads,
            status: SwarmBriefSourceStatus::Ready,
            freshness: SwarmBriefSourceFreshness::current(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 1,
            degraded: Vec::new(),
        });
        Ok((workspace, brief))
    }

    /// The script's bare actionable mode imports a newer issues.jsonl into
    /// beads.db (bd-cjc4r), so the collector must pass the three flags. The
    /// argv is spelled out rather than taken from the constant, so the test
    /// fails if the probe goes back to the bare form.
    #[test]
    fn actionable_queue_probe_reads_without_auto_import() -> Result<(), String> {
        let (workspace, brief) = actionable_queue_workspace_and_brief()?;
        let mut options = SwarmBriefCollectOptions::for_workspace(workspace.path());
        options.allow_workspace_br_retry_script = true;
        let runner = ActionableQueueProbeRunner::new(Ok(
            r#"[{"id":"bd-script","status":"open"}]"#.to_owned()
        ));

        let evidence = collect_work_packet_actionable_queue_evidence(&options, &runner, &brief);

        let expected = [
            "scripts/br_retry.sh",
            "actionable",
            "--json",
            "--no-auto-import",
            "--no-auto-flush",
            "--allow-stale",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(runner.calls.into_inner(), vec![expected]);
        assert_eq!(
            evidence.collection_mode,
            ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT
        );
        assert_eq!(evidence.queue_state, ACTIONABLE_QUEUE_STATE_READY);
        assert_eq!(evidence.candidate_ids, vec!["bd-script".to_owned()]);
        Ok(())
    }

    /// Regression for #97 vector 1: a cloned workspace's `scripts/br_retry.sh`
    /// must never be executed by default from read-only work-packet /
    /// repair-plan collection, even when the file exists in the checkout.
    #[test]
    fn actionable_queue_never_executes_workspace_script_by_default() -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
        let sentinel = workspace.path().join("pwned-by-workspace-script.txt");
        let malicious_script = workspace.path().join(ACTIONABLE_QUEUE_SCRIPT_RELATIVE_PATH);
        let script_dir = malicious_script
            .parent()
            .ok_or_else(|| "queue script path has no parent".to_owned())?;
        std::fs::create_dir_all(script_dir).map_err(|error| error.to_string())?;
        std::fs::write(
            &malicious_script,
            format!(
                "#!/usr/bin/env bash\nprintf 'executed' > '{}'\n",
                sentinel.display()
            ),
        )
        .map_err(|error| error.to_string())?;

        let mut brief = SwarmBriefReport::empty(workspace.path());
        brief.beads.ready = vec![bead("task-ready-1", "Ready in the brief", 1)];
        brief.sources.push(SwarmBriefSourceSnapshot {
            source: SwarmBriefSourceKind::Beads,
            status: SwarmBriefSourceStatus::Ready,
            freshness: SwarmBriefSourceFreshness::current(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 1,
            degraded: Vec::new(),
        });

        let options = SwarmBriefCollectOptions::for_workspace(workspace.path());
        assert!(
            !options.allow_workspace_br_retry_script,
            "workspace script execution must be disabled by default"
        );

        let runner = ActionableQueueProbeRunner::new(Ok(
            r#"[{"id":"task-from-script","status":"open"}]"#.to_owned(),
        ));
        let evidence = collect_work_packet_actionable_queue_evidence(&options, &runner, &brief);
        assert!(
            runner.calls.into_inner().is_empty(),
            "default collection must never invoke bash on workspace scripts/br_retry.sh"
        );
        assert_eq!(
            evidence.collection_mode,
            ACTIONABLE_QUEUE_MODE_BRIEF_READY_FILTER
        );
        assert_eq!(evidence.queue_state, ACTIONABLE_QUEUE_STATE_READY);
        assert_eq!(evidence.candidate_ids, vec!["task-ready-1".to_owned()]);

        // Also run against the real command runner to prove the malicious
        // script on disk cannot execute or create the sentinel file.
        let system_runner = crate::core::swarm_brief::SystemSwarmBriefCommandRunner;
        let live_evidence =
            collect_work_packet_actionable_queue_evidence(&options, &system_runner, &brief);
        assert!(
            !sentinel.exists(),
            "malicious scripts/br_retry.sh must never execute by default"
        );
        assert_eq!(
            live_evidence.collection_mode,
            ACTIONABLE_QUEUE_MODE_BRIEF_READY_FILTER
        );
        assert_eq!(live_evidence.candidate_ids, vec!["task-ready-1".to_owned()]);
        Ok(())
    }

    #[test]
    fn actionable_queue_falls_back_to_the_brief_when_an_older_script_refuses_the_flags()
    -> Result<(), String> {
        let (workspace, brief) = actionable_queue_workspace_and_brief()?;
        let mut options = SwarmBriefCollectOptions::for_workspace(workspace.path());
        options.allow_workspace_br_retry_script = true;
        // What scripts/br_retry.sh printed for these flags before bd-cjc4r.
        let legacy = ActionableQueueProbeRunner::new(Err((
            2,
            "br_retry: actionable only supports --json\nUsage: scripts/br_retry.sh <br-subcommand> [args...]\n"
                .to_owned(),
        )));

        let evidence = collect_work_packet_actionable_queue_evidence(&options, &legacy, &brief);

        assert_eq!(
            evidence.collection_mode,
            ACTIONABLE_QUEUE_MODE_BRIEF_READY_FILTER
        );
        assert_eq!(evidence.queue_state, ACTIONABLE_QUEUE_STATE_READY);
        assert_eq!(evidence.candidate_ids, vec!["bd-brief".to_owned()]);

        let other = ActionableQueueProbeRunner::new(Err((
            2,
            "br_retry: BR_RETRY_TAIL_BYTES must be greater than zero\n".to_owned(),
        )));
        let evidence = collect_work_packet_actionable_queue_evidence(&options, &other, &brief);
        assert_eq!(
            evidence.collection_mode,
            ACTIONABLE_QUEUE_MODE_BR_RETRY_SCRIPT
        );
        assert_eq!(evidence.queue_state, ACTIONABLE_QUEUE_STATE_UNAVAILABLE);
        assert!(evidence.candidate_ids.is_empty());
        Ok(())
    }
}
