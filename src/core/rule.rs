//! Procedural rule creation service (EE-086).
//!
//! `ee rule add` writes to the dedicated procedural rule tables added in
//! EE-084. It keeps direct rule management separate from generic memory
//! capture while preserving the same workspace, audit, dry-run, and index
//! queue conventions used by `ee remember`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, Serializer};

use crate::core::curate::source_admission;
use crate::core::degraded_aggregation::{
    AggregatedDegradation, DegradationAggregationInput, aggregate_degraded_entries,
};
use crate::curate::{CandidateSource, CandidateType, specificity_score};
#[cfg(test)]
use crate::db::CreateWorkspaceInput;
use crate::db::{
    CreateAuditInput, CreateCurationCandidateInput, CreateProceduralRuleInput,
    CreateSearchIndexJobInput, DbConnection, SearchIndexJobType, StoredMemory,
    StoredProceduralRule, UpdateProceduralRuleInput, UpdateProceduralRuleLifecycleInput,
    audit_actions, generate_audit_id,
};
use crate::models::{
    CandidateId, DomainError, MemoryContent, MemoryId, RuleId, RuleLifecycleEvidence,
    RuleLifecycleTransition, RuleLifecycleTrigger, RuleMaturity, RuleScope, Tag, TrustClass,
    UnitScore,
};
use crate::policy::import_auth::{
    ArtifactContext, AuthenticatedHeader, ImportAuthOutcome, PLAYBOOK_ARTIFACT_FAMILY,
    PLAYBOOK_RECORD_ENCODING_V1, RecordsRootBuilder, STORE_KEY_NAMESPACE_V1, authenticate_artifact,
    canonical_record_hash, verify_artifact,
};
use crate::policy::store_auth::{MacDomain, StoreAuthError, StoreAuthRoot, workspace_keys_dir};
use crate::search::normalize_rule_scope_pattern;

/// Stable schema for `ee rule add` response data.
pub const RULE_ADD_SCHEMA_V1: &str = "ee.rule.add.v1";
/// Stable schema for `ee rule list` response data.
pub const RULE_LIST_SCHEMA_V1: &str = "ee.rule.list.v1";
/// Stable schema for `ee rule show` response data.
pub const RULE_SHOW_SCHEMA_V1: &str = "ee.rule.show.v1";
/// Stable schema for `ee rule mark` response data.
pub const RULE_MARK_SCHEMA_V1: &str = "ee.rule.mark.v1";
/// Stable schema for `ee rule protect` response data.
pub const RULE_PROTECT_SCHEMA_V1: &str = "ee.rule.protect.v1";
/// Stable schema for `ee rule update` response data.
pub const RULE_UPDATE_SCHEMA_V1: &str = "ee.rule.update.v1";
/// Stable schema for `ee playbook extract` response data.
pub const PLAYBOOK_EXTRACT_SCHEMA_V1: &str = "ee.playbook.extract.v1";
/// Stable schema for `ee playbook list` response data.
pub const PLAYBOOK_LIST_SCHEMA_V1: &str = "ee.playbook.list.v1";
/// Stable schema for `ee playbook export` response data.
pub const PLAYBOOK_EXPORT_SCHEMA_V1: &str = "ee.playbook.export.v1";
/// Stable schema for `ee playbook import` response data.
pub const PLAYBOOK_IMPORT_SCHEMA_V1: &str = "ee.playbook.import.v1";
/// Stable portable playbook document schema.
pub const PLAYBOOK_PORTABLE_SCHEMA_V1: &str = "ee.playbook.portable.v1";

const MAX_RULE_CONTENT_BYTES: usize = 8192;
const MAX_RULE_LIST_LIMIT: u32 = 1000;
const MAX_PLAYBOOK_EXTRACT_LIMIT: u32 = 1000;
const PLAYBOOK_MIN_EVIDENCE: usize = 3;
const MAX_PLAYBOOK_SOURCE_BYTES: usize = 64 * 1024;
const MAX_PLAYBOOK_LESSONS_PER_MEMORY: usize = 16;

/// Options for creating a procedural rule through `ee rule add`.
#[derive(Clone, Debug)]
pub struct RuleAddOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Rule body.
    pub content: &'a str,
    /// Rule scope.
    pub scope: &'a str,
    /// Optional scope pattern for directory/file-pattern rules.
    pub scope_pattern: Option<&'a str>,
    /// Initial maturity.
    pub maturity: &'a str,
    /// Optional explicit confidence score.
    pub confidence: Option<f32>,
    /// Initial utility score.
    pub utility: f32,
    /// Initial importance score.
    pub importance: f32,
    /// Trust class.
    pub trust_class: &'a str,
    /// Protect the rule against automatic harmful-feedback inversion.
    pub protected: bool,
    /// Tags, allowing repeated flags and comma-separated values.
    pub tags: &'a [String],
    /// Source memory IDs used as explicit evidence.
    pub source_memory_ids: &'a [String],
    /// Validate and render the write without mutating storage.
    pub dry_run: bool,
    /// Optional audit actor.
    pub actor: Option<&'a str>,
}

/// Options for listing procedural rules through `ee rule list`.
#[derive(Clone, Debug)]
pub struct RuleListOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Optional maturity filter.
    pub maturity: Option<&'a str>,
    /// Optional scope filter.
    pub scope: Option<&'a str>,
    /// Optional tag filter.
    pub tag: Option<&'a str>,
    /// Include tombstoned rules.
    pub include_tombstoned: bool,
    /// Maximum number of rules to return.
    pub limit: u32,
    /// Number of filtered rules to skip.
    pub offset: u32,
}

/// Options for showing one procedural rule through `ee rule show`.
#[derive(Clone, Debug)]
pub struct RuleShowOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Rule ID to retrieve.
    pub rule_id: &'a str,
    /// Include tombstoned rules.
    pub include_tombstoned: bool,
}

/// Lifecycle evidence for `ee rule mark`.
#[derive(Clone, Debug, Default)]
pub struct RuleMarkEvidenceOptions<'a> {
    pub helpful_outcomes: u32,
    pub harmful_outcomes: u32,
    pub distinct_harmful_sources: u32,
    pub manual_curation_approved: bool,
    pub intervening_helpful_from_harmful_sources: bool,
    pub validation_passes: u32,
    pub validation_contradictions: u32,
    pub review_approved: bool,
    pub superseding_rule_id: Option<&'a str>,
}

/// Options for recording lifecycle evidence with `ee rule mark`.
#[derive(Clone, Debug)]
pub struct RuleMarkOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Rule ID to mark.
    pub rule_id: &'a str,
    /// Lifecycle trigger.
    pub trigger: &'a str,
    /// Evidence counters and flags used by the lifecycle evaluator.
    pub evidence: RuleMarkEvidenceOptions<'a>,
    /// Validate and render the lifecycle plan without mutating storage.
    pub dry_run: bool,
    /// Optional audit actor.
    pub actor: Option<&'a str>,
}

/// Options for toggling a procedural rule's protected marker.
#[derive(Clone, Debug)]
pub struct RuleProtectOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Rule ID to protect or unprotect.
    pub rule_id: &'a str,
    /// Desired protected state. `false` implements `--unprotect`.
    pub protected: bool,
    /// Validate and render the write without mutating storage.
    pub dry_run: bool,
    /// Optional audit actor.
    pub actor: Option<&'a str>,
}

/// Options for updating mutable procedural rule metadata.
#[derive(Clone, Debug)]
pub struct RuleUpdateOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Rule ID to update.
    pub rule_id: &'a str,
    /// Replacement content, if supplied.
    pub content: Option<&'a str>,
    /// Replacement scope, if supplied.
    pub scope: Option<&'a str>,
    /// Replacement scope pattern, if supplied.
    pub scope_pattern: Option<&'a str>,
    /// Clear the existing scope pattern.
    pub clear_scope_pattern: bool,
    /// Replacement trust class, if supplied.
    pub trust_class: Option<&'a str>,
    /// Replacement confidence, if supplied.
    pub confidence: Option<f32>,
    /// Replacement utility, if supplied.
    pub utility: Option<f32>,
    /// Replacement importance, if supplied.
    pub importance: Option<f32>,
    /// Desired protected state, if supplied.
    pub protected: Option<bool>,
    /// Replacement tag set, if supplied.
    pub tags: Option<&'a [String]>,
    /// Clear the tag set.
    pub clear_tags: bool,
    /// Replacement source-memory evidence set, if supplied.
    pub source_memory_ids: Option<&'a [String]>,
    /// Clear the source-memory evidence set.
    pub clear_source_memory_ids: bool,
    /// Validate and render the update without mutating storage.
    pub dry_run: bool,
    /// Optional audit actor.
    pub actor: Option<&'a str>,
}

/// Options for extracting rule candidates from repeated semantic memories.
#[derive(Clone, Debug)]
pub struct PlaybookExtractOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Optional lower bound for memory created_at timestamps.
    pub since: Option<&'a str>,
    /// Maximum number of semantic memories to scan.
    pub limit: u32,
    /// Preview candidate creation without mutating storage.
    pub dry_run: bool,
    /// Optional audit actor.
    pub actor: Option<&'a str>,
}

/// Options for listing portable playbook rules through `ee playbook list`.
#[derive(Clone, Debug)]
pub struct PlaybookListOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Include tombstoned rules.
    pub include_tombstoned: bool,
    /// Maximum number of rules to return.
    pub limit: u32,
    /// Number of filtered rules to skip.
    pub offset: u32,
}

/// Options for exporting portable playbook rules through `ee playbook export`.
#[derive(Clone, Debug)]
pub struct PlaybookExportOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Destination playbook JSON file.
    pub output_path: &'a Path,
    /// Include tombstoned rules.
    pub include_tombstoned: bool,
    /// Maximum number of rules to export.
    pub limit: u32,
    /// Preview the export without writing the side-path artifact.
    pub dry_run: bool,
}

/// Options for importing portable playbook rules through `ee playbook import`.
#[derive(Clone, Debug)]
pub struct PlaybookImportOptions<'a> {
    /// Workspace root selected by the CLI.
    pub workspace_path: &'a Path,
    /// Optional database path. Defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<&'a Path>,
    /// Source playbook JSON file.
    pub source_path: &'a Path,
    /// Preview the import without writing rules, audit rows, or index jobs.
    pub dry_run: bool,
    /// Optional audit actor.
    pub actor: Option<&'a str>,
}

/// Result of creating or previewing a procedural rule.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleAddReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub status: String,
    pub rule_id: String,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub content: String,
    pub scope: String,
    pub scope_pattern: Option<String>,
    pub maturity: String,
    pub lifecycle: RuleAddLifecycle,
    pub trust_class: String,
    pub protected: bool,
    pub confidence: f32,
    pub utility: f32,
    pub importance: f32,
    pub tags: Vec<String>,
    pub source_memory_ids: Vec<String>,
    pub evidence: RuleAddEvidence,
    pub dry_run: bool,
    pub persisted: bool,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub index_status: String,
    pub redaction_status: String,
    #[serde(serialize_with = "serialize_rule_add_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl RuleAddReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"rule add","status":"serialization_failed"}}"#,
                RULE_ADD_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = if self.dry_run {
            format!(
                "DRY RUN: Would add procedural rule ({})\n  Content: {}\n  Evidence: {}\n",
                self.maturity, self.content, self.evidence.status
            )
        } else {
            format!(
                "Added procedural rule: {}\n  ID: {}\n  Audit: {}\n  Index job: {}\n",
                self.content,
                self.rule_id,
                self.audit_id.as_deref().unwrap_or("none"),
                self.index_job_id.as_deref().unwrap_or("none")
            )
        };
        append_rule_degradations_human(&mut output, &self.degraded);
        output
    }

    /// Compact TOON-like summary.
    #[must_use]
    pub fn toon_summary(&self) -> String {
        format!(
            "RULE_ADD|status={}|id={}|maturity={}|evidence={}|persisted={}",
            self.status, self.rule_id, self.maturity, self.evidence.status, self.persisted
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleAddLifecycle {
    pub initial_maturity: String,
    pub is_active: bool,
    pub is_terminal: bool,
    pub next_action: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleAddEvidence {
    pub status: String,
    pub source_memory_count: usize,
    pub verified: bool,
    pub requirement: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleAddDegradation {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub repair: String,
}

fn serialize_rule_add_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("rule_add", degraded).serialize(serializer)
}

fn serialize_rule_list_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("rule_list", degraded).serialize(serializer)
}

fn serialize_rule_show_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("rule_show", degraded).serialize(serializer)
}

fn serialize_rule_mark_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("rule_mark", degraded).serialize(serializer)
}

fn serialize_rule_protect_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("rule_protect", degraded).serialize(serializer)
}

fn serialize_rule_update_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("rule_update", degraded).serialize(serializer)
}

fn serialize_playbook_extract_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("playbook_extract", degraded).serialize(serializer)
}

fn serialize_playbook_list_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("playbook_list", degraded).serialize(serializer)
}

fn serialize_playbook_export_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("playbook_export", degraded).serialize(serializer)
}

fn serialize_playbook_import_degradations<S>(
    degraded: &[RuleAddDegradation],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    aggregate_rule_degradations("playbook_import", degraded).serialize(serializer)
}

fn aggregate_rule_degradations(
    source: &'static str,
    degraded: &[RuleAddDegradation],
) -> Vec<AggregatedDegradation> {
    aggregate_degraded_entries(degraded.iter().map(|entry| {
        DegradationAggregationInput::new(
            source,
            entry.code.clone(),
            entry.severity.clone(),
            entry.message.clone(),
            entry.repair.clone(),
        )
    }))
}

fn append_rule_degradations_human(output: &mut String, degraded: &[RuleAddDegradation]) {
    if degraded.is_empty() {
        return;
    }
    output.push_str("  Degraded:\n");
    for entry in degraded {
        output.push_str(&format!(
            "    - {}: {} Repair: {}\n",
            entry.code, entry.message, entry.repair
        ));
    }
}

/// Result of listing procedural rules.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleListReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub total_count: usize,
    pub returned_count: usize,
    pub limit: u32,
    pub offset: u32,
    pub truncated: bool,
    pub filter: RuleListFilter,
    pub rules: Vec<RuleSummary>,
    #[serde(serialize_with = "serialize_rule_list_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl RuleListReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"rule list","status":"serialization_failed"}}"#,
                RULE_LIST_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = format!("Procedural rules ({} total", self.total_count);
        if self.truncated {
            output.push_str(", showing batch");
        }
        output.push_str(")\n\n");
        if self.rules.is_empty() {
            output.push_str("  No procedural rules found.\n");
            return output;
        }
        for rule in &self.rules {
            output.push_str(&format!(
                "  {} [{}] confidence={:.2}\n",
                rule.id, rule.maturity, rule.confidence
            ));
            output.push_str(&format!("    {}\n", rule.content));
            output.push_str(&format!(
                "    scope={}, tags={}, evidence={}\n\n",
                rule.scope,
                rule.tags.len(),
                rule.evidence.source_memory_count
            ));
        }
        if let Some(first) = self.rules.first() {
            output.push_str(&format!("Next:\n  ee rule show {}\n", first.id));
        }
        output
    }
}

/// Result of showing one procedural rule.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleShowReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub found: bool,
    pub rule: RuleDetails,
    #[serde(serialize_with = "serialize_rule_show_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl RuleShowReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"rule show","status":"serialization_failed"}}"#,
                RULE_SHOW_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let rule = &self.rule;
        let mut output = format!("Procedural rule: {}\n\n", rule.id);
        output.push_str(&format!("  Maturity: {}\n", rule.maturity));
        output.push_str(&format!("  Scope: {}", rule.scope));
        if let Some(pattern) = &rule.scope_pattern {
            output.push_str(&format!(" ({pattern})"));
        }
        output.push('\n');
        output.push_str(&format!("  Content:\n    {}\n", rule.content));
        output.push_str(&format!(
            "  Scores: confidence={:.2}, utility={:.2}, importance={:.2}\n",
            rule.confidence, rule.utility, rule.importance
        ));
        output.push_str(&format!("  Trust: {}\n", rule.trust_class));
        output.push_str(&format!("  Protected: {}\n", rule.protected));
        output.push_str(&format!(
            "  Feedback: +{} / -{}\n",
            rule.positive_feedback_count, rule.negative_feedback_count
        ));
        output.push_str(&format!(
            "  Validation: passes={} contradictions={}\n",
            rule.validation_passes, rule.validation_contradictions
        ));
        if !rule.tags.is_empty() {
            output.push_str(&format!("  Tags: {}\n", rule.tags.join(", ")));
        }
        if !rule.source_memory_ids.is_empty() {
            output.push_str(&format!(
                "  Source memories: {}\n",
                rule.source_memory_ids.join(", ")
            ));
        }
        output.push_str(&format!("  Created: {}\n", rule.created_at));
        output.push_str(&format!("  Updated: {}\n", rule.updated_at));
        if let Some(ts) = &rule.tombstoned_at {
            output.push_str(&format!("  Tombstoned: {ts}\n"));
        }
        output
    }
}

/// Result of recording lifecycle evidence for one procedural rule.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMarkReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub status: String,
    pub rule_id: String,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub dry_run: bool,
    pub persisted: bool,
    pub changed: bool,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub index_status: String,
    pub transition: RuleMarkTransition,
    pub evidence: RuleMarkEvidenceReport,
    pub previous_rule: RuleDetails,
    pub rule: RuleDetails,
    #[serde(serialize_with = "serialize_rule_mark_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl RuleMarkReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"rule mark","status":"serialization_failed"}}"#,
                RULE_MARK_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let prefix = if self.dry_run { "DRY RUN: " } else { "" };
        let mut output = format!(
            "{prefix}rule mark {status}\n  ID: {id}\n  Trigger: {trigger}\n  Maturity: {from} -> {to}\n  Changed: {changed}\n  Audit: {audit}\n",
            status = self.status,
            id = self.rule_id,
            trigger = self.transition.trigger,
            from = self.transition.prior_maturity,
            to = self.transition.next_maturity,
            changed = self.changed,
            audit = self.audit_id.as_deref().unwrap_or("none"),
        );
        append_rule_degradations_human(&mut output, &self.degraded);
        output
    }

    /// Compact TOON-like summary.
    #[must_use]
    pub fn toon_summary(&self) -> String {
        format!(
            "RULE_MARK|status={}|id={}|trigger={}|action={}|from={}|to={}|changed={}",
            self.status,
            self.rule_id,
            self.transition.trigger,
            self.transition.action,
            self.transition.prior_maturity,
            self.transition.next_maturity,
            self.changed
        )
    }
}

/// Stable lifecycle transition data emitted by `ee rule mark`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMarkTransition {
    pub trigger: String,
    pub action: String,
    pub prior_maturity: String,
    pub next_maturity: String,
    pub allowed: bool,
    pub requires_curation: bool,
    pub audit_required: bool,
    pub confidence_delta: f64,
    pub utility_delta: f64,
    pub reason: String,
}

/// Stable lifecycle evidence data emitted by `ee rule mark`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMarkEvidenceReport {
    pub helpful_outcomes: u32,
    pub harmful_outcomes: u32,
    pub distinct_harmful_sources: u32,
    pub protected_rule: bool,
    pub manual_curation_approved: bool,
    pub intervening_helpful_from_harmful_sources: bool,
    pub validation_passes: u32,
    pub validation_contradictions: u32,
    pub review_approved: bool,
    pub superseding_rule_id: Option<String>,
}

/// Result of protecting or unprotecting one procedural rule.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleProtectReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub status: String,
    pub rule_id: String,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub protected: bool,
    pub previous_protected: bool,
    pub changed: bool,
    pub dry_run: bool,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    #[serde(serialize_with = "serialize_rule_protect_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

/// Result of updating one procedural rule.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleUpdateReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub status: String,
    pub rule_id: String,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub dry_run: bool,
    pub persisted: bool,
    pub changed: bool,
    pub changed_fields: Vec<String>,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub index_status: String,
    pub previous_rule: RuleDetails,
    pub rule: RuleDetails,
    #[serde(serialize_with = "serialize_rule_update_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl RuleUpdateReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"rule update","status":"serialization_failed"}}"#,
                RULE_UPDATE_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let prefix = if self.dry_run { "DRY RUN: " } else { "" };
        let fields = if self.changed_fields.is_empty() {
            "none".to_owned()
        } else {
            self.changed_fields.join(", ")
        };
        let mut output = format!(
            "{prefix}rule update {status}\n  ID: {id}\n  Changed: {changed}\n  Fields: {fields}\n  Audit: {audit}\n",
            status = self.status,
            id = self.rule_id,
            changed = self.changed,
            audit = self.audit_id.as_deref().unwrap_or("none"),
        );
        append_rule_degradations_human(&mut output, &self.degraded);
        output
    }

    /// Compact TOON-like summary.
    #[must_use]
    pub fn toon_summary(&self) -> String {
        format!(
            "RULE_UPDATE|status={}|id={}|changed={}|fields={}",
            self.status,
            self.rule_id,
            self.changed,
            self.changed_fields.join(",")
        )
    }
}

/// Result of extracting playbook rule candidates.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookExtractReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub since: Option<String>,
    pub scanned_memory_count: usize,
    pub candidate_count: usize,
    pub persisted_count: usize,
    pub duplicate_count: usize,
    pub dry_run: bool,
    pub durable_mutation: bool,
    pub candidates: Vec<PlaybookRuleCandidate>,
    #[serde(serialize_with = "serialize_playbook_extract_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
    pub next_action: String,
}

impl PlaybookExtractReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"playbook extract","status":"serialization_failed"}}"#,
                PLAYBOOK_EXTRACT_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mode = if self.dry_run { "DRY RUN" } else { "EXTRACTED" };
        let mut output = format!(
            "{mode}: playbook rule candidates ({} created, {} duplicates, {} memories scanned)\n",
            self.persisted_count, self.duplicate_count, self.scanned_memory_count
        );
        for candidate in &self.candidates {
            output.push_str(&format!(
                "  {} confidence={:.2} evidence={}\n",
                candidate.candidate_id.as_deref().unwrap_or("<dry-run>"),
                candidate.confidence,
                candidate.source_memory_ids.len()
            ));
            output.push_str(&format!("    {}\n", candidate.proposed_content));
        }
        output.push_str("\nNext:\n  ");
        output.push_str(&self.next_action);
        output.push('\n');
        output
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookRuleCandidate {
    pub candidate_id: Option<String>,
    pub candidate_type: String,
    pub target_memory_id: String,
    pub proposed_content: String,
    /// A command cited by the lesson, or empty for a prose-only directive.
    pub command_pattern: String,
    pub specificity_score: f32,
    pub confidence: f32,
    pub reason: String,
    pub source_memory_ids: Vec<String>,
    pub persisted: bool,
    pub duplicate: bool,
    pub audit_id: Option<String>,
}

/// Portable rule row used by playbook list/export/import.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookPortableRule {
    pub source_rule_id: Option<String>,
    pub content: String,
    pub maturity: String,
    pub scope: String,
    pub scope_pattern: Option<String>,
    pub trust_class: String,
    pub protected: bool,
    pub confidence: f32,
    pub utility: f32,
    pub importance: f32,
    pub tags: Vec<String>,
    pub source_memory_ids: Vec<String>,
    pub source_memory_count: usize,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Portable playbook artifact written by `ee playbook export`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookPortableDocument {
    pub schema: String,
    pub exported_at: String,
    pub ee_version: String,
    pub workspace_id: String,
    pub workspace_path: String,
    pub rule_count: usize,
    pub rules: Vec<PlaybookPortableRule>,
    /// Store-local authentication block (ADR 0086 TC-D14). Present only when
    /// the exporting store MAC'd the rules' records root; import caps
    /// privileged rules at `agent_validated` when the artifact cannot prove
    /// the required local authority. `peer_human_attested` is always capped
    /// because a playbook MAC does not prove signed active-member admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<AuthenticatedHeader>,
}

/// Result of listing playbook-portable rules.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookListReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub total_count: usize,
    pub returned_count: usize,
    pub limit: u32,
    pub offset: u32,
    pub truncated: bool,
    pub rules: Vec<PlaybookPortableRule>,
    #[serde(serialize_with = "serialize_playbook_list_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl PlaybookListReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"playbook list","status":"serialization_failed"}}"#,
                PLAYBOOK_LIST_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = format!("Playbook rules ({} total)\n", self.total_count);
        for rule in &self.rules {
            output.push_str(&format!(
                "  {} [{}] tags={}\n",
                rule.source_rule_id.as_deref().unwrap_or("<portable>"),
                rule.maturity,
                rule.tags.len()
            ));
            output.push_str(&format!("    {}\n", truncate_rule_content(&rule.content).0));
        }
        output
    }
}

/// Result of exporting playbook-portable rules.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookExportReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub status: String,
    pub dry_run: bool,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub output_path: String,
    pub artifact_hash: String,
    pub total_count: usize,
    pub exported_count: usize,
    pub truncated: bool,
    pub no_overwrite: bool,
    pub redaction_status: String,
    pub document: PlaybookPortableDocument,
    #[serde(serialize_with = "serialize_playbook_export_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl PlaybookExportReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"playbook export","status":"serialization_failed"}}"#,
                PLAYBOOK_EXPORT_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let prefix = if self.dry_run { "DRY RUN: " } else { "" };
        format!(
            "{prefix}playbook export {status}: {count} rules\n  path: {path}\n  hash: {hash}\n",
            status = self.status,
            count = self.exported_count,
            path = self.output_path,
            hash = self.artifact_hash,
        )
    }
}

/// Per-rule import decision.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookImportDecision {
    pub source_rule_id: Option<String>,
    pub content_hash: String,
    pub status: String,
    pub imported_rule_id: Option<String>,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub issue_codes: Vec<String>,
}

/// Result of importing playbook-portable rules.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookImportReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub status: String,
    pub dry_run: bool,
    pub workspace_id: String,
    pub workspace_path: String,
    pub database_path: String,
    pub source_path: String,
    pub source_hash: String,
    pub source_schema: String,
    pub source_rule_count: usize,
    pub imported_count: usize,
    pub duplicate_count: usize,
    pub skipped_count: usize,
    pub downgraded_count: usize,
    pub durable_mutation: bool,
    pub decisions: Vec<PlaybookImportDecision>,
    #[serde(serialize_with = "serialize_playbook_import_degradations")]
    pub degraded: Vec<RuleAddDegradation>,
}

impl PlaybookImportReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"playbook import","status":"serialization_failed"}}"#,
                PLAYBOOK_IMPORT_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let prefix = if self.dry_run { "DRY RUN: " } else { "" };
        let mut output = format!(
            "{prefix}playbook import {}: imported={}, duplicates={}, skipped={}\n  source: {}\n",
            self.status,
            self.imported_count,
            self.duplicate_count,
            self.skipped_count,
            self.source_path
        );
        append_rule_degradations_human(&mut output, &self.degraded);
        output
    }
}

impl RuleProtectReport {
    /// Serialize response data without the outer response envelope.
    #[must_use]
    pub fn data_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(
                r#"{{"schema":"{}","command":"rule protect","status":"serialization_failed"}}"#,
                RULE_PROTECT_SCHEMA_V1
            )
        })
    }

    /// Human-readable summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let verb = if self.protected {
            "Protected"
        } else {
            "Unprotected"
        };
        let mut output = if self.dry_run {
            format!(
                "DRY RUN: Would set procedural rule protection\n  ID: {}\n  Protected: {}\n",
                self.rule_id, self.protected
            )
        } else {
            format!(
                "{verb} procedural rule\n  ID: {}\n  Changed: {}\n  Audit: {}\n  Index job: {}\n",
                self.rule_id,
                self.changed,
                self.audit_id.as_deref().unwrap_or("none"),
                self.index_job_id.as_deref().unwrap_or("none")
            )
        };
        append_rule_degradations_human(&mut output, &self.degraded);
        output
    }

    /// Compact TOON-like summary.
    #[must_use]
    pub fn toon_summary(&self) -> String {
        format!(
            "RULE_PROTECT|status={}|id={}|protected={}|changed={}",
            self.status, self.rule_id, self.protected, self.changed
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleListFilter {
    pub maturity: Option<String>,
    pub scope: Option<String>,
    pub tag: Option<String>,
    pub include_tombstoned: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleSummary {
    pub id: String,
    /// Rule body text. May be truncated for list views — when truncated,
    /// `content_truncated` is `true` and the value ends with "...".
    pub content: String,
    /// True if `content` was truncated for the list view.
    pub content_truncated: bool,
    pub maturity: String,
    pub lifecycle: RuleLifecycle,
    pub scope: String,
    pub scope_pattern: Option<String>,
    pub trust_class: String,
    pub protected: bool,
    pub confidence: f32,
    pub utility: f32,
    pub importance: f32,
    pub evidence: RuleEvidence,
    pub tags: Vec<String>,
    pub is_tombstoned: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleDetails {
    pub id: String,
    pub workspace_id: String,
    pub content: String,
    pub confidence: f32,
    pub utility: f32,
    pub importance: f32,
    pub trust_class: String,
    pub scope: String,
    pub scope_pattern: Option<String>,
    pub maturity: String,
    pub protected: bool,
    pub lifecycle: RuleLifecycle,
    pub positive_feedback_count: u32,
    pub negative_feedback_count: u32,
    pub validation_passes: u32,
    pub validation_contradictions: u32,
    pub last_applied_at: Option<String>,
    pub last_validated_at: Option<String>,
    pub superseded_by: Option<String>,
    pub source_memory_ids: Vec<String>,
    pub tags: Vec<String>,
    pub evidence: RuleEvidence,
    pub created_at: String,
    pub updated_at: String,
    pub tombstoned_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleLifecycle {
    pub maturity: String,
    pub is_active: bool,
    pub is_terminal: bool,
    pub next_action: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleEvidence {
    pub status: String,
    pub source_memory_count: usize,
    pub verified: bool,
    pub requirement: String,
}

#[derive(Clone, Debug)]
struct PreparedRuleAdd {
    rule_id: RuleId,
    workspace_id: String,
    workspace_path: PathBuf,
    database_path: PathBuf,
    content: String,
    scope: RuleScope,
    scope_pattern: Option<String>,
    maturity: RuleMaturity,
    trust_class: TrustClass,
    confidence: f32,
    utility: f32,
    importance: f32,
    tags: Vec<String>,
    source_memory_ids: Vec<String>,
    protected: bool,
    actor: Option<String>,
}

#[derive(Clone, Debug)]
struct PreparedRuleRead {
    workspace_id: String,
    workspace_path: PathBuf,
    database_path: PathBuf,
}

#[derive(Clone, Debug)]
struct PreparedRuleUpdate {
    input: UpdateProceduralRuleInput,
    changed_fields: Vec<String>,
    next_detail: RuleDetails,
}

enum RuleWriteError {
    Domain(DomainError),
    Storage(crate::db::DbError),
}

impl From<crate::db::DbError> for RuleWriteError {
    fn from(error: crate::db::DbError) -> Self {
        Self::Storage(error)
    }
}

impl RuleWriteError {
    fn into_domain_error(self) -> DomainError {
        match self {
            Self::Domain(error) => error,
            Self::Storage(error) => DomainError::Storage {
                message: format!("Failed to complete procedural rule transaction: {error}"),
                repair: Some("ee doctor".to_owned()),
            },
        }
    }
}

/// Post-commit derived-index convergence shared by every durable rule
/// mutation (bd-index-auto-freshness-m5kwf). `index_status` becomes
/// `indexed` only when the coalesced drain reports every job literally
/// `completed`; any other outcome keeps the durable job retryable, keeps the
/// prior truthful `queued` status, and appends the cataloged
/// `rule_index_publish_failed` degradation with an exact-source repair.
fn apply_rule_index_convergence(
    connection: &DbConnection,
    workspace_id: &str,
    workspace_path: &Path,
    database_path: Option<&Path>,
    rule_id: &str,
    index_status: &mut String,
    degraded: &mut Vec<RuleAddDegradation>,
) {
    let index_dir = crate::core::config_surface::resolve_workspace_index_dir(
        workspace_path,
        database_path,
        None,
    )
    .unwrap_or_else(|_| {
        crate::config::workspace::resolve_store_index_dir(workspace_path, database_path, None)
    });
    let failure = match crate::core::index::process_pending_index_jobs_coalesced(
        connection,
        workspace_id,
        &index_dir,
        None,
    ) {
        Ok(job_reports) => {
            let non_completed = job_reports
                .iter()
                .find(|job_report| job_report.outcome != "completed")
                .map(|job_report| {
                    job_report
                        .error
                        .clone()
                        .unwrap_or_else(|| format!("index job outcome was {}", job_report.outcome))
                });
            if non_completed.is_none() {
                let status =
                    crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                        workspace_path: workspace_path.to_path_buf(),
                        database_path: database_path.map(Path::to_path_buf),
                        index_dir: None,
                    });
                match status {
                    Ok(status)
                        if status.health == crate::core::index::IndexHealth::Ready
                            && status.db_generation.is_some()
                            && status.db_generation == status.index_generation =>
                    {
                        *index_status = "indexed".to_owned();
                        return;
                    }
                    Ok(status) => format!(
                        "post-drain index status was {:?} (database generation {:?}, index generation {:?})",
                        status.health, status.db_generation, status.index_generation
                    ),
                    Err(error) => format!("post-drain index status could not be verified: {error}"),
                }
            } else {
                non_completed.unwrap_or_else(|| "index job did not complete".to_owned())
            }
        }
        Err(error) => error.to_string(),
    };
    degraded.push(RuleAddDegradation {
        code: "rule_index_publish_failed".to_owned(),
        severity: "medium".to_owned(),
        message: format!(
            "Rule {rule_id} mutation was committed, but automatic publication of durable search-index work did not complete: {failure}. Search may omit the current rule state until the durable job is retried."
        ),
        repair: rule_index_repair_command(workspace_path, database_path),
    });
}

/// Exact-source repair command for a failed rule index publication.
fn rule_index_repair_command(workspace_path: &Path, database_path: Option<&Path>) -> String {
    let workspace = rule_shell_quote_command_arg(workspace_path.to_string_lossy().as_ref());
    match database_path {
        Some(database_path) => {
            let database = rule_shell_quote_command_arg(database_path.to_string_lossy().as_ref());
            format!("ee index rebuild --workspace {workspace} --database {database}")
        }
        None => format!("ee index rebuild --workspace {workspace}"),
    }
}

fn rule_shell_quote_command_arg(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    if value.bytes().all(|byte| {
        matches!(
            byte,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'_'
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b'@'
                | b'+'
                | b'='
        )
    }) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Add a procedural rule or preview the write.
pub fn add_rule(options: &RuleAddOptions<'_>) -> Result<RuleAddReport, DomainError> {
    let mut prepared = prepare_rule_add(options)?;
    if options.dry_run {
        return Ok(rule_add_report(
            &prepared, "dry_run", false, None, None, false,
        ));
    }

    ensure_database_parent_exists(&prepared.database_path)?;
    let connection =
        DbConnection::open_file(&prepared.database_path).map_err(|error| DomainError::Storage {
            message: format!("Failed to open database: {error}"),
            repair: Some("ee doctor".to_string()),
        })?;
    connection.migrate().map_err(|error| DomainError::Storage {
        message: format!("Failed to migrate database: {error}"),
        repair: Some("ee doctor".to_string()),
    })?;
    let mut report = connection
        .with_transaction_error(|| {
            prepared.workspace_id = crate::core::workspace::ensure_bound_workspace(
                &connection,
                &prepared.workspace_id,
                &[&prepared.workspace_path, options.workspace_path],
            )
            .map_err(RuleWriteError::Domain)?;
            // Source bytes and their disclosure authority share the writer
            // fence with the new derived rule, audit, and publication job.
            verify_source_memories(
                &connection,
                &prepared.workspace_id,
                &prepared.source_memory_ids,
            )
            .map_err(RuleWriteError::Domain)?;
            insert_prepared_rule(&connection, &prepared).map_err(RuleWriteError::Storage)
        })
        .map_err(RuleWriteError::into_domain_error)?;
    apply_rule_index_convergence(
        &connection,
        &prepared.workspace_id,
        &prepared.workspace_path,
        options.database_path,
        &report.rule_id,
        &mut report.index_status,
        &mut report.degraded,
    );
    Ok(report)
}

/// Insert the rule, audit and durable publication job under the caller's
/// transaction. A playbook batch uses the same write contract as `rule add`,
/// then converges the derived index once after the whole batch commits.
fn insert_prepared_rule(
    connection: &DbConnection,
    prepared: &PreparedRuleAdd,
) -> crate::db::Result<RuleAddReport> {
    let rule_id = prepared.rule_id.to_string();
    let audit_id = generate_audit_id();
    let index_job_id = generate_search_index_job_id();
    let input = CreateProceduralRuleInput {
        workspace_id: prepared.workspace_id.clone(),
        content: prepared.content.clone(),
        confidence: prepared.confidence,
        utility: prepared.utility,
        importance: prepared.importance,
        trust_class: prepared.trust_class.as_str().to_owned(),
        scope: prepared.scope.as_str().to_owned(),
        scope_pattern: prepared.scope_pattern.clone(),
        maturity: prepared.maturity.as_str().to_owned(),
        protected: prepared.protected,
        source_memory_ids: prepared.source_memory_ids.clone(),
        tags: prepared.tags.clone(),
    };
    connection.insert_procedural_rule(&rule_id, &input)?;
    connection.insert_audit(
        &audit_id,
        &CreateAuditInput {
            workspace_id: Some(input.workspace_id.clone()),
            actor: prepared
                .actor
                .clone()
                .or_else(|| Some("ee rule add".to_owned())),
            action: audit_actions::RULE_CREATE.to_owned(),
            target_type: Some("rule".to_owned()),
            target_id: Some(rule_id.clone()),
            details: Some(rule_add_audit_details(&rule_id, &input)),
        },
    )?;
    connection.insert_search_index_job(
        &index_job_id,
        &CreateSearchIndexJobInput {
            workspace_id: prepared.workspace_id.clone(),
            job_type: SearchIndexJobType::SingleDocument,
            document_source: Some("rule".to_owned()),
            document_id: Some(rule_id),
            documents_total: 1,
        },
    )?;
    Ok(rule_add_report(
        prepared,
        "stored",
        true,
        Some(audit_id),
        Some(index_job_id),
        true,
    ))
}

/// List procedural rules for the selected workspace.
pub fn list_rules(options: &RuleListOptions<'_>) -> Result<RuleListReport, DomainError> {
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee rule list --help"),
    )?;
    let maturity = parse_optional_maturity(options.maturity)?;
    let scope = parse_optional_scope(options.scope)?;
    let tag = parse_optional_tag(options.tag)?;
    validate_list_window(options.limit)?;

    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
    let stored = connection
        .list_procedural_rules(
            &prepared.workspace_id,
            maturity.as_deref(),
            scope.as_deref(),
            options.include_tombstoned,
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list procedural rules: {error}"),
            repair: Some("ee doctor".to_owned()),
        })?;

    let mut details = Vec::with_capacity(stored.len());
    for rule in stored {
        let detail = load_rule_details(&connection, rule)?;
        if tag
            .as_ref()
            .is_none_or(|required| detail.tags.iter().any(|value| value == required))
        {
            details.push(detail);
        }
    }

    let total_count = details.len();
    let offset = usize::try_from(options.offset).map_err(|_| {
        rule_read_usage_error(
            "rule list offset is too large".to_owned(),
            "ee rule list --help",
        )
    })?;
    let limit = usize::try_from(options.limit).map_err(|_| {
        rule_read_usage_error(
            "rule list limit is too large".to_owned(),
            "ee rule list --help",
        )
    })?;
    let rules = details
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(rule_summary_from_details)
        .collect::<Vec<_>>();
    let returned_count = rules.len();
    let truncated = offset.saturating_add(returned_count) < total_count;

    Ok(RuleListReport {
        schema: RULE_LIST_SCHEMA_V1,
        command: "rule list",
        version: env!("CARGO_PKG_VERSION"),
        workspace_id: prepared.workspace_id,
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        total_count,
        returned_count,
        limit: options.limit,
        offset: options.offset,
        truncated,
        filter: RuleListFilter {
            maturity,
            scope,
            tag,
            include_tombstoned: options.include_tombstoned,
        },
        rules,
        degraded: Vec::new(),
    })
}

/// Show one procedural rule in the selected workspace.
pub fn show_rule(options: &RuleShowOptions<'_>) -> Result<RuleShowReport, DomainError> {
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee rule show --help"),
    )?;
    let rule_id = RuleId::from_str(options.rule_id)
        .map_err(|error| {
            rule_read_usage_error(format!("invalid rule ID: {error}"), "ee rule show --help")
        })?
        .to_string();
    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
    let Some(rule) =
        connection
            .get_procedural_rule(&rule_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to query procedural rule: {error}"),
                repair: Some("ee doctor".to_owned()),
            })?
    else {
        return Err(rule_not_found(&rule_id));
    };
    if rule.workspace_id != prepared.workspace_id {
        return Err(rule_not_found(&rule_id));
    }
    if rule.tombstoned_at.is_some() && !options.include_tombstoned {
        return Err(rule_not_found(&rule_id));
    }
    let detail = load_rule_details(&connection, rule)?;

    Ok(RuleShowReport {
        schema: RULE_SHOW_SCHEMA_V1,
        command: "rule show",
        version: env!("CARGO_PKG_VERSION"),
        workspace_id: prepared.workspace_id,
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        found: true,
        rule: detail,
        degraded: Vec::new(),
    })
}

/// Protect or unprotect one procedural rule.
pub fn protect_rule(options: &RuleProtectOptions<'_>) -> Result<RuleProtectReport, DomainError> {
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee rule protect --help"),
    )?;
    let rule_id = RuleId::from_str(options.rule_id)
        .map_err(|error| {
            rule_read_usage_error(
                format!("invalid rule ID: {error}"),
                "ee rule protect --help",
            )
        })?
        .to_string();
    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
    let Some(rule) =
        connection
            .get_procedural_rule(&rule_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to query procedural rule: {error}"),
                repair: Some("ee doctor".to_owned()),
            })?
    else {
        return Err(rule_not_found(&rule_id));
    };
    if rule.workspace_id != prepared.workspace_id || rule.tombstoned_at.is_some() {
        return Err(rule_not_found(&rule_id));
    }

    let previous_protected = rule.protected;
    let changed = previous_protected != options.protected;
    if options.dry_run {
        return Ok(rule_protect_report(
            &prepared,
            &rule_id,
            options.protected,
            previous_protected,
            changed,
            true,
            None,
            None,
        ));
    }

    if !changed {
        return Ok(rule_protect_report(
            &prepared,
            &rule_id,
            options.protected,
            previous_protected,
            false,
            false,
            None,
            None,
        ));
    }

    let audit_id = generate_audit_id();
    let index_job_id = generate_search_index_job_id();
    let details = rule_protect_audit_details(&rule_id, previous_protected, options.protected);
    connection
        .with_transaction(|| {
            connection.update_procedural_rule_protected(
                &rule_id,
                &prepared.workspace_id,
                options.protected,
            )?;
            connection.insert_audit(
                &audit_id,
                &CreateAuditInput {
                    workspace_id: Some(prepared.workspace_id.clone()),
                    actor: options
                        .actor
                        .map(str::to_owned)
                        .or_else(|| Some("ee rule protect".to_owned())),
                    action: audit_actions::RULE_PROTECT.to_owned(),
                    target_type: Some("rule".to_owned()),
                    target_id: Some(rule_id.clone()),
                    details: Some(details.clone()),
                },
            )?;
            connection.insert_search_index_job(
                &index_job_id,
                &CreateSearchIndexJobInput {
                    workspace_id: prepared.workspace_id.clone(),
                    job_type: SearchIndexJobType::SingleDocument,
                    document_source: Some("rule".to_owned()),
                    document_id: Some(rule_id.clone()),
                    documents_total: 1,
                },
            )
        })
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to update procedural rule protection: {error}"),
            repair: Some("ee doctor".to_owned()),
        })?;

    let mut report = rule_protect_report(
        &prepared,
        &rule_id,
        options.protected,
        previous_protected,
        changed,
        false,
        Some(audit_id),
        Some(index_job_id),
    );
    if report.index_job_id.is_some() {
        let mut index_status = "queued".to_owned();
        apply_rule_index_convergence(
            &connection,
            &prepared.workspace_id,
            &prepared.workspace_path,
            options.database_path,
            &rule_id,
            &mut index_status,
            &mut report.degraded,
        );
    }
    Ok(report)
}

/// Record lifecycle evidence for one procedural rule.
pub fn mark_rule(options: &RuleMarkOptions<'_>) -> Result<RuleMarkReport, DomainError> {
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee rule mark --help"),
    )?;
    let rule_id = parse_rule_id_for_command(options.rule_id, "ee rule mark --help")?;
    let trigger = RuleLifecycleTrigger::from_str(options.trigger)
        .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule mark --help"))?;
    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
    let mark = || mark_rule_in_snapshot(&connection, &prepared, &rule_id, trigger, options);
    let mut report = if options.dry_run {
        source_admission::with_snapshot(&connection, mark)?
    } else {
        connection
            .with_transaction_error(|| mark().map_err(RuleWriteError::Domain))
            .map_err(RuleWriteError::into_domain_error)?
    };
    if report.index_job_id.is_some() {
        apply_rule_index_convergence(
            &connection,
            &prepared.workspace_id,
            &prepared.workspace_path,
            options.database_path,
            &rule_id,
            &mut report.index_status,
            &mut report.degraded,
        );
    }
    Ok(report)
}

/// Lifecycle admission and the resulting audit/job share one source view.
/// Mutation holds the writer fence before reading the rule, its protection,
/// its evidence, and its replacement, so a concurrent mark cannot be lost or
/// authorize a transition from stale state.
fn mark_rule_in_snapshot(
    connection: &DbConnection,
    prepared: &PreparedRuleRead,
    rule_id: &str,
    trigger: RuleLifecycleTrigger,
    options: &RuleMarkOptions<'_>,
) -> Result<RuleMarkReport, DomainError> {
    if trigger != RuleLifecycleTrigger::Supersede && options.evidence.superseding_rule_id.is_some()
    {
        return Err(rule_read_usage_error(
            "a superseding replacement is only valid for the supersede trigger".to_owned(),
            "ee rule mark --help",
        ));
    }
    let stored = load_active_rule(connection, &prepared.workspace_id, rule_id)?;
    if stored.superseded_by.is_some() && trigger != RuleLifecycleTrigger::Supersede {
        return Err(DomainError::PolicyDenied {
            message: "Superseded rules require an explicit supersession transition.".to_owned(),
            repair: Some(format!("ee rule show {rule_id} --json")),
        });
    }
    let previous_detail = load_rule_details(connection, stored.clone())?;
    let maturity =
        RuleMaturity::from_str(&stored.maturity).map_err(|error| DomainError::Storage {
            message: format!("Stored procedural rule has invalid maturity: {error}"),
            repair: Some(format!("ee rule show {rule_id} --json")),
        })?;
    let evidence =
        build_rule_lifecycle_evidence(connection, &prepared.workspace_id, &stored, options)?;
    let transition = maturity.evaluate_lifecycle_transition(trigger, &evidence);
    if !transition.allowed {
        return Err(DomainError::PolicyDenied {
            message: format!("Rule lifecycle transition rejected: {}", transition.reason),
            repair: Some(format!(
                "Use `ee rule show {rule_id} --json` and supply the required lifecycle evidence."
            )),
        });
    }
    if transition.next_maturity == RuleMaturity::Validated && maturity != RuleMaturity::Validated {
        if previous_detail.source_memory_ids.is_empty() {
            return Err(rule_read_usage_error(
                "validated rules require at least one source-memory evidence ID".to_owned(),
                "ee rule update --help",
            ));
        }
        verify_source_memories(
            connection,
            &prepared.workspace_id,
            &previous_detail.source_memory_ids,
        )?;
    }

    let marked_at = Utc::now().to_rfc3339();
    let next_confidence = apply_score_delta(stored.confidence, transition.confidence_delta);
    let next_utility = apply_score_delta(stored.utility, transition.utility_delta);
    let next_maturity = transition.next_maturity.as_str().to_owned();
    let next_superseded_by = evidence
        .superseding_rule_id
        .clone()
        .or_else(|| stored.superseded_by.clone());
    let positive_feedback_delta = positive_feedback_delta(trigger, &evidence);
    let negative_feedback_delta = negative_feedback_delta(trigger, &evidence);
    let validation_passes_delta = validation_passes_delta(trigger, &evidence);
    let validation_contradictions_delta = validation_contradictions_delta(trigger, &evidence);
    let last_validated_at = last_validated_marker(trigger, &marked_at);
    let changed = stored.maturity != next_maturity
        || score_changed(stored.confidence, next_confidence)
        || score_changed(stored.utility, next_utility)
        || stored.superseded_by != next_superseded_by
        || positive_feedback_delta > 0
        || negative_feedback_delta > 0
        || validation_passes_delta > 0
        || validation_contradictions_delta > 0
        || last_validated_at.is_some();

    let dry_rule = apply_mark_to_detail(
        previous_detail.clone(),
        ApplyMarkToDetail {
            transition: &transition,
            confidence: next_confidence,
            utility: next_utility,
            superseded_by: next_superseded_by.clone(),
            positive_feedback_delta,
            negative_feedback_delta,
            validation_passes_delta,
            validation_contradictions_delta,
            last_validated_at: last_validated_at.clone(),
            updated_at: &marked_at,
        },
    );
    if validation_passes_delta > 0 || validation_contradictions_delta > 0 {
        tracing::info!(
            target: "ee::rule::validation_bump",
            rule_id = %rule_id,
            trigger = %trigger,
            dry_run = options.dry_run,
            validation_passes_before = previous_detail.validation_passes,
            validation_passes_delta,
            validation_passes_after = dry_rule.validation_passes,
            validation_contradictions_before = previous_detail.validation_contradictions,
            validation_contradictions_delta,
            validation_contradictions_after = dry_rule.validation_contradictions,
            "rule validation counters bumped"
        );
    }
    if options.dry_run {
        return Ok(rule_mark_report(RuleMarkReportInput {
            prepared,
            rule_id,
            dry_run: true,
            persisted: false,
            changed,
            audit_id: None,
            index_job_id: None,
            transition: &transition,
            evidence: &evidence,
            previous_rule: previous_detail,
            rule: dry_rule,
        }));
    }

    let audit_id = generate_audit_id();
    let index_job_id = if changed {
        Some(generate_search_index_job_id())
    } else {
        None
    };
    let lifecycle_input = UpdateProceduralRuleLifecycleInput {
        workspace_id: prepared.workspace_id.clone(),
        maturity: next_maturity,
        confidence: next_confidence,
        utility: next_utility,
        positive_feedback_delta,
        negative_feedback_delta,
        validation_passes_delta,
        validation_contradictions_delta,
        last_validated_at: last_validated_at.clone(),
        superseded_by: next_superseded_by,
        updated_at: marked_at,
    };
    let audit_details = rule_mark_audit_details(
        rule_id,
        &transition,
        &evidence,
        changed,
        &previous_detail,
        &dry_rule,
    );

    (|| -> Result<(), RuleWriteError> {
        if changed && !connection.update_procedural_rule_lifecycle(rule_id, &lifecycle_input)? {
            return Err(RuleWriteError::Domain(rule_not_found(rule_id)));
        }
        connection.insert_audit(
            &audit_id,
            &CreateAuditInput {
                workspace_id: Some(prepared.workspace_id.clone()),
                actor: options
                    .actor
                    .map(str::to_owned)
                    .or_else(|| Some("ee rule mark".to_owned())),
                action: audit_actions::RULE_MARK.to_owned(),
                target_type: Some("rule".to_owned()),
                target_id: Some(rule_id.to_owned()),
                details: Some(audit_details.clone()),
            },
        )?;
        if let Some(index_job_id) = &index_job_id {
            connection.insert_search_index_job(
                index_job_id,
                &CreateSearchIndexJobInput {
                    workspace_id: prepared.workspace_id.clone(),
                    job_type: SearchIndexJobType::SingleDocument,
                    document_source: Some("rule".to_owned()),
                    document_id: Some(rule_id.to_owned()),
                    documents_total: 1,
                },
            )?;
        }
        Ok(())
    })()
    .map_err(RuleWriteError::into_domain_error)?;

    let updated = load_active_rule(connection, &prepared.workspace_id, rule_id)?;
    let updated_detail = load_rule_details(connection, updated)?;
    Ok(rule_mark_report(RuleMarkReportInput {
        prepared,
        rule_id,
        dry_run: false,
        persisted: true,
        changed,
        audit_id: Some(audit_id),
        index_job_id,
        transition: &transition,
        evidence: &evidence,
        previous_rule: previous_detail,
        rule: updated_detail,
    }))
}

/// Update mutable metadata for one procedural rule.
pub fn update_rule(options: &RuleUpdateOptions<'_>) -> Result<RuleUpdateReport, DomainError> {
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee rule update --help"),
    )?;
    validate_rule_update_request(options)?;
    let rule_id = parse_rule_id_for_command(options.rule_id, "ee rule update --help")?;
    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
    let update = || update_rule_in_snapshot(&connection, &prepared, &rule_id, options);
    let mut report = if options.dry_run {
        source_admission::with_snapshot(&connection, update)?
    } else {
        connection
            .with_transaction_error(|| update().map_err(RuleWriteError::Domain))
            .map_err(RuleWriteError::into_domain_error)?
    };
    if report.index_job_id.is_some() {
        apply_rule_index_convergence(
            &connection,
            &prepared.workspace_id,
            &prepared.workspace_path,
            options.database_path,
            &rule_id,
            &mut report.index_status,
            &mut report.degraded,
        );
    }
    Ok(report)
}

/// The caller owns the source snapshot through preview or the writer fence
/// through mutation. A source withdrawal cannot race the evidence check.
fn update_rule_in_snapshot(
    connection: &DbConnection,
    prepared: &PreparedRuleRead,
    rule_id: &str,
    options: &RuleUpdateOptions<'_>,
) -> Result<RuleUpdateReport, DomainError> {
    let stored = load_active_rule(connection, &prepared.workspace_id, rule_id)?;
    let previous_detail = load_rule_details(connection, stored)?;
    let prepared_update = prepare_rule_update(connection, prepared, &previous_detail, options)?;
    let changed = !prepared_update.changed_fields.is_empty();

    if options.dry_run {
        return Ok(rule_update_report(RuleUpdateReportInput {
            prepared,
            rule_id,
            dry_run: true,
            persisted: false,
            changed,
            changed_fields: prepared_update.changed_fields,
            audit_id: None,
            index_job_id: None,
            previous_rule: previous_detail,
            rule: prepared_update.next_detail,
        }));
    }

    if !changed {
        return Ok(rule_update_report(RuleUpdateReportInput {
            prepared,
            rule_id,
            dry_run: false,
            persisted: false,
            changed: false,
            changed_fields: Vec::new(),
            audit_id: None,
            index_job_id: None,
            previous_rule: previous_detail.clone(),
            rule: previous_detail,
        }));
    }

    let audit_id = generate_audit_id();
    let index_job_id = generate_search_index_job_id();
    let audit_details = rule_update_audit_details(
        rule_id,
        &prepared_update.changed_fields,
        &previous_detail,
        &prepared_update.next_detail,
    );
    (|| -> Result<(), RuleWriteError> {
        if !connection.update_procedural_rule_metadata(rule_id, &prepared_update.input)? {
            return Err(RuleWriteError::Domain(rule_not_found(rule_id)));
        }
        connection.insert_audit(
            &audit_id,
            &CreateAuditInput {
                workspace_id: Some(prepared.workspace_id.clone()),
                actor: options
                    .actor
                    .map(str::to_owned)
                    .or_else(|| Some("ee rule update".to_owned())),
                action: audit_actions::RULE_UPDATE.to_owned(),
                target_type: Some("rule".to_owned()),
                target_id: Some(rule_id.to_owned()),
                details: Some(audit_details.clone()),
            },
        )?;
        connection.insert_search_index_job(
            &index_job_id,
            &CreateSearchIndexJobInput {
                workspace_id: prepared.workspace_id.clone(),
                job_type: SearchIndexJobType::SingleDocument,
                document_source: Some("rule".to_owned()),
                document_id: Some(rule_id.to_owned()),
                documents_total: 1,
            },
        )?;
        Ok(())
    })()
    .map_err(RuleWriteError::into_domain_error)?;

    let updated = load_active_rule(connection, &prepared.workspace_id, rule_id)?;
    let updated_detail = load_rule_details(connection, updated)?;
    Ok(rule_update_report(RuleUpdateReportInput {
        prepared,
        rule_id,
        dry_run: false,
        persisted: true,
        changed: true,
        changed_fields: prepared_update.changed_fields,
        audit_id: Some(audit_id),
        index_job_id: Some(index_job_id),
        previous_rule: previous_detail,
        rule: updated_detail,
    }))
}

/// Extract procedural-rule curation candidates from repeated semantic memories.
pub fn extract_playbook_candidates(
    options: &PlaybookExtractOptions<'_>,
) -> Result<PlaybookExtractReport, DomainError> {
    validate_playbook_limit(options.limit)?;
    let since = parse_playbook_since(options.since)?;
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee playbook extract --workspace . --json"),
    )?;

    let connection = open_existing_database(&prepared.database_path)?;
    if options.dry_run {
        return source_admission::with_snapshot(&connection, || {
            bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
            extract_playbook_candidates_in_snapshot(&connection, &prepared, options, since)
        });
    }
    connection.migrate().map_err(|error| DomainError::Storage {
        message: format!("Failed to migrate database: {error}"),
        repair: Some("ee doctor".to_owned()),
    })?;
    connection
        .with_transaction_error(|| {
            prepared.workspace_id = crate::core::workspace::ensure_bound_workspace(
                &connection,
                &prepared.workspace_id,
                &[&prepared.workspace_path, options.workspace_path],
            )
            .map_err(RuleWriteError::Domain)?;
            extract_playbook_candidates_in_snapshot(&connection, &prepared, options, since)
                .map_err(RuleWriteError::Domain)
        })
        .map_err(RuleWriteError::into_domain_error)
}

fn extract_playbook_candidates_in_snapshot(
    connection: &DbConnection,
    prepared: &PreparedRuleRead,
    options: &PlaybookExtractOptions<'_>,
    since: Option<DateTime<Utc>>,
) -> Result<PlaybookExtractReport, DomainError> {
    let mut memories = connection
        .list_memories(&prepared.workspace_id, Some("semantic"), false)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to scan semantic memories: {error}"),
            repair: Some("ee memory list --level semantic --json".to_owned()),
        })?;
    memories.retain(|memory| memory_is_after_since(memory, since.as_ref()));
    memories.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    let limit = usize::try_from(options.limit).map_err(|_| {
        rule_read_usage_error(
            "playbook extract --limit is too large".to_owned(),
            "ee playbook extract --help",
        )
    })?;
    memories.truncate(limit);

    let scanned_memory_count = memories.len();
    let memory_ids: Vec<_> = memories.iter().map(|memory| memory.id.as_str()).collect();
    let withheld =
        source_admission::withheld_memory_ids(connection, &prepared.workspace_id, &memory_ids)
            .map_err(|issue| DomainError::Storage {
                message: format!("{}: {}", issue.code, issue.message),
                repair: Some(issue.repair),
            })?;
    // Withheld text must neither enter a proposal nor cast a vote toward a
    // public lesson's corroboration threshold. Authority IO is batch-bounded.
    let groups = group_playbook_memories(
        memories
            .into_iter()
            .filter(|memory| !withheld.contains(&memory.id))
            .collect(),
    );
    let existing_contents = existing_rule_candidate_contents(connection, &prepared.workspace_id)?;

    let mut candidates = Vec::new();
    let mut persisted_count = 0_usize;
    let mut duplicate_count = 0_usize;
    let actor = options
        .actor
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("ee playbook extract");

    for group in groups
        .into_values()
        .filter(|group| group.source_memory_ids.len() >= PLAYBOOK_MIN_EVIDENCE)
    {
        let source_memory_ids = group.source_memory_ids;
        let target_memory_id = source_memory_ids.first().cloned().ok_or_else(|| {
            rule_read_usage_error(
                "playbook group had no evidence".to_owned(),
                "ee playbook extract --help",
            )
        })?;
        let proposed_content = group.proposed_content;
        let normalized = normalize_rule_text(&proposed_content);
        let duplicate = existing_contents.contains(&normalized);
        let specificity = specificity_score(&proposed_content).score;
        let confidence = playbook_candidate_confidence(source_memory_ids.len(), specificity);
        let reason = format!(
            "playbook extract observed {} semantic memories repeating the directive: {}",
            source_memory_ids.len(),
            proposed_content
        );
        let mut candidate_id = None;
        let mut audit_id = None;
        let mut persisted = false;

        if duplicate {
            duplicate_count += 1;
        } else if !options.dry_run {
            let new_candidate_id = generate_curation_candidate_id();
            let new_audit_id = generate_audit_id();
            let source_id = source_memory_ids.join(",");
            let input = CreateCurationCandidateInput {
                workspace_id: prepared.workspace_id.clone(),
                candidate_type: CandidateType::Rule.as_str().to_owned(),
                target_memory_id: Some(target_memory_id.clone()),
                proposed_content: Some(proposed_content.clone()),
                proposed_confidence: Some(confidence),
                proposed_trust_class: None,
                source_type: CandidateSource::RuleEngine.as_str().to_owned(),
                source_id: Some(source_id),
                reason: reason.clone(),
                confidence,
                status: Some("pending".to_owned()),
                created_at: None,
                ttl_expires_at: None,
                derivation_source_refs_json: None,
                derivation_metadata_json: None,
            };
            let details = playbook_candidate_audit_details(
                &new_candidate_id,
                &group.command_pattern,
                &source_memory_ids,
                &proposed_content,
                confidence,
            );
            (|| {
                connection.insert_curation_candidate(&new_candidate_id, &input)?;
                connection.insert_audit(
                    &new_audit_id,
                    &CreateAuditInput {
                        workspace_id: Some(prepared.workspace_id.clone()),
                        actor: Some(actor.to_owned()),
                        action: audit_actions::CURATION_CANDIDATE_CREATE.to_owned(),
                        target_type: Some("curation_candidate".to_owned()),
                        target_id: Some(new_candidate_id.clone()),
                        details: Some(details.clone()),
                    },
                )
            })()
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to persist playbook candidate: {error}"),
                repair: Some("ee curate candidates --type rule --json".to_owned()),
            })?;
            candidate_id = Some(new_candidate_id);
            audit_id = Some(new_audit_id);
            persisted = true;
            persisted_count += 1;
        }

        candidates.push(PlaybookRuleCandidate {
            candidate_id,
            candidate_type: CandidateType::Rule.as_str().to_owned(),
            target_memory_id,
            proposed_content,
            command_pattern: group.command_pattern,
            specificity_score: specificity,
            confidence,
            reason,
            source_memory_ids,
            persisted,
            duplicate,
            audit_id,
        });
    }

    candidates.sort_by(|left, right| {
        left.duplicate
            .cmp(&right.duplicate)
            .then_with(|| {
                right
                    .source_memory_ids
                    .len()
                    .cmp(&left.source_memory_ids.len())
            })
            .then_with(|| left.command_pattern.cmp(&right.command_pattern))
            .then_with(|| left.proposed_content.cmp(&right.proposed_content))
    });

    let next_action = if persisted_count > 0 {
        "ee curate candidates --type rule --json".to_owned()
    } else if options.dry_run && !candidates.is_empty() {
        "ee playbook extract --workspace . --json".to_owned()
    } else {
        "no action required".to_owned()
    };

    Ok(PlaybookExtractReport {
        schema: PLAYBOOK_EXTRACT_SCHEMA_V1,
        command: "playbook extract",
        version: env!("CARGO_PKG_VERSION"),
        workspace_id: prepared.workspace_id.clone(),
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        since: since.map(|timestamp| timestamp.to_rfc3339()),
        scanned_memory_count,
        candidate_count: candidates.len(),
        persisted_count,
        duplicate_count,
        dry_run: options.dry_run,
        durable_mutation: persisted_count > 0,
        candidates,
        degraded: Vec::new(),
        next_action,
    })
}

/// List procedural rules in the portable playbook shape.
pub fn list_playbook_rules(
    options: &PlaybookListOptions<'_>,
) -> Result<PlaybookListReport, DomainError> {
    validate_list_window(options.limit)?;
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee playbook list --help"),
    )?;
    let snapshot = load_playbook_snapshot(
        &mut prepared,
        options.workspace_path,
        options.include_tombstoned,
        options.limit,
        options.offset,
    )?;

    Ok(PlaybookListReport {
        schema: PLAYBOOK_LIST_SCHEMA_V1,
        command: "playbook list",
        version: env!("CARGO_PKG_VERSION"),
        workspace_id: prepared.workspace_id,
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        total_count: snapshot.total_count,
        returned_count: snapshot.rules.len(),
        limit: options.limit,
        offset: options.offset,
        truncated: snapshot.truncated,
        rules: snapshot.rules,
        degraded: Vec::new(),
    })
}

/// Export procedural rules as a portable, local playbook artifact.
pub fn export_playbook(
    options: &PlaybookExportOptions<'_>,
) -> Result<PlaybookExportReport, DomainError> {
    validate_list_window(options.limit)?;
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee playbook export --help"),
    )?;
    let snapshot = load_playbook_snapshot(
        &mut prepared,
        options.workspace_path,
        options.include_tombstoned,
        options.limit,
        0,
    )?;
    let exported_at = Utc::now().to_rfc3339();

    // TC-D14: MAC the rules' records root under the playbook subkey so
    // `ee playbook import` can honor human_explicit only for artifacts this
    // store actually produced. A store-auth fault degrades the export (high)
    // and the document ships unauthenticated instead of blocking.
    let mut degraded = Vec::new();
    let records_root = playbook_records_root(&snapshot.rules)?;
    let authentication =
        match StoreAuthRoot::open_or_create(workspace_keys_dir(&prepared.workspace_path)) {
            Ok(root) => match authenticate_artifact(
                &root,
                MacDomain::PlaybookImportRecordsRoot,
                &playbook_artifact_context(&prepared.workspace_id),
                &records_root.finalize(),
                records_root.count(),
            ) {
                Ok(header) => Some(header),
                Err(error) => {
                    degraded.push(store_auth_degradation(&error));
                    None
                }
            },
            Err(error) => {
                degraded.push(store_auth_degradation(&error));
                None
            }
        };

    let document = PlaybookPortableDocument {
        schema: PLAYBOOK_PORTABLE_SCHEMA_V1.to_owned(),
        exported_at,
        ee_version: env!("CARGO_PKG_VERSION").to_owned(),
        workspace_id: prepared.workspace_id.clone(),
        workspace_path: prepared.workspace_path.display().to_string(),
        rule_count: snapshot.rules.len(),
        rules: snapshot.rules,
        authentication,
    };
    let bytes = serde_json::to_vec_pretty(&document).map_err(|error| DomainError::Storage {
        message: format!("failed to serialize playbook export: {error}"),
        repair: Some("inspect rule content and retry".to_owned()),
    })?;
    let artifact_hash = hash_bytes(&bytes);
    if !options.dry_run {
        write_side_path_no_overwrite(options.output_path, &bytes)?;
    }

    Ok(PlaybookExportReport {
        schema: PLAYBOOK_EXPORT_SCHEMA_V1,
        command: "playbook export",
        version: env!("CARGO_PKG_VERSION"),
        status: if options.dry_run {
            "dry_run".to_owned()
        } else {
            "exported".to_owned()
        },
        dry_run: options.dry_run,
        workspace_id: prepared.workspace_id,
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        output_path: options.output_path.display().to_string(),
        artifact_hash,
        total_count: snapshot.total_count,
        exported_count: document.rule_count,
        truncated: snapshot.truncated,
        no_overwrite: true,
        redaction_status: "metadata_and_rule_text_only_no_memory_content".to_owned(),
        document,
        degraded,
    })
}

/// Ordered records root over the rules' compact serde_json serialization —
/// the encoding both exporter and importer reproduce from the shared struct.
fn playbook_records_root(
    rules: &[PlaybookPortableRule],
) -> Result<RecordsRootBuilder, DomainError> {
    let mut builder = RecordsRootBuilder::new();
    for rule in rules {
        let bytes = serde_json::to_vec(rule).map_err(|error| DomainError::Storage {
            message: format!("failed to serialize playbook rule for authentication: {error}"),
            repair: Some("inspect rule content and retry".to_owned()),
        })?;
        builder.push(
            rule.source_rule_id.as_deref().unwrap_or(""),
            &canonical_record_hash(&bytes),
        );
    }
    Ok(builder)
}

fn playbook_artifact_context(workspace_id: &str) -> ArtifactContext<'_> {
    ArtifactContext {
        artifact_family: PLAYBOOK_ARTIFACT_FAMILY,
        record_encoding_version: PLAYBOOK_RECORD_ENCODING_V1,
        source_key_namespace: STORE_KEY_NAMESPACE_V1,
        workspace_scope: workspace_id,
    }
}

fn store_auth_degradation(error: &StoreAuthError) -> RuleAddDegradation {
    RuleAddDegradation {
        code: error.degraded_code().to_owned(),
        severity: "high".to_owned(),
        message: error.message(),
        repair: error.repair(),
    }
}

/// Whether a playbook artifact authenticates under this store's playbook
/// subkey for trust-preserving import (ADR 0086 TC-D14).
enum PlaybookAuthState {
    Authenticated,
    Unauthenticated { reason: String },
    StoreUnavailable { error: StoreAuthError },
}

fn playbook_auth_state(
    document: &PlaybookPortableDocument,
    workspace_path: &Path,
    workspace_id: &str,
) -> Result<PlaybookAuthState, DomainError> {
    let Some(authentication) = document.authentication.as_ref() else {
        return Ok(PlaybookAuthState::Unauthenticated {
            reason: "the playbook carries no store-local authentication block".to_owned(),
        });
    };
    let root = match StoreAuthRoot::open(workspace_keys_dir(workspace_path)) {
        Ok(root) => root,
        Err(error) => return Ok(PlaybookAuthState::StoreUnavailable { error }),
    };
    let records_root = playbook_records_root(&document.rules)?;
    let state = match verify_artifact(
        &root,
        MacDomain::PlaybookImportRecordsRoot,
        &playbook_artifact_context(workspace_id),
        authentication,
        &records_root.finalize(),
        records_root.count(),
    ) {
        Ok(ImportAuthOutcome::Authenticated { .. }) => PlaybookAuthState::Authenticated,
        Ok(outcome) => PlaybookAuthState::Unauthenticated {
            reason: format!("the playbook authentication block does not verify ({outcome:?})"),
        },
        Err(error) => PlaybookAuthState::StoreUnavailable { error },
    };
    Ok(state)
}

/// Import a portable playbook artifact into procedural rules.
pub fn import_playbook(
    options: &PlaybookImportOptions<'_>,
) -> Result<PlaybookImportReport, DomainError> {
    let mut prepared = prepare_rule_read(
        options.workspace_path,
        options.database_path,
        Some("ee playbook import --help"),
    )?;
    let bytes = read_side_path_no_symlinks(options.source_path)?;
    let source_hash = hash_bytes(&bytes);
    let document: PlaybookPortableDocument =
        serde_json::from_slice(&bytes).map_err(|error| DomainError::Import {
            message: format!("malformed playbook JSON: {error}"),
            repair: Some(
                "use `ee playbook export --out playbook.json --json` to create a supported file"
                    .to_owned(),
            ),
        })?;
    validate_playbook_document(&document)?;
    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, &mut prepared, options.workspace_path)?;
    let auth_state =
        playbook_auth_state(&document, &prepared.workspace_path, &prepared.workspace_id)?;
    let actor = options
        .actor
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("ee playbook import");

    let plan = if options.dry_run {
        prepare_playbook_import_candidates(&connection, &document, &auth_state, &prepared, actor)?
    } else {
        // Deduplication and writes share one writer-fenced snapshot. A second
        // importer cannot admit the same rules between the check and commit.
        connection
            .with_transaction_error(|| {
                let plan = prepare_playbook_import_candidates(
                    &connection,
                    &document,
                    &auth_state,
                    &prepared,
                    actor,
                )
                .map_err(PlaybookImportError::Invalid)?;
                persist_playbook_import_plan(
                    &connection,
                    &mut prepared,
                    options.workspace_path,
                    plan,
                )
            })
            .map_err(PlaybookImportError::into_domain_error)?
    };
    let PlaybookImportPlan {
        mut decisions,
        downgraded_count,
        ..
    } = plan;
    let imported_count = decisions
        .iter()
        .filter(|decision| decision.status == "imported")
        .count();
    let duplicate_count = decisions
        .iter()
        .filter(|decision| decision.status == "duplicate")
        .count();
    let skipped_count = decisions
        .iter()
        .filter(|decision| decision.status == "skipped")
        .count();
    let mut degraded = Vec::new();
    if let Some(rule_id) = decisions
        .iter()
        .find_map(|decision| decision.imported_rule_id.as_deref())
    {
        let mut index_status = "queued".to_owned();
        apply_rule_index_convergence(
            &connection,
            &prepared.workspace_id,
            &prepared.workspace_path,
            Some(&prepared.database_path),
            rule_id,
            &mut index_status,
            &mut degraded,
        );
        if index_status != "indexed" {
            for decision in &mut decisions {
                if decision.status == "imported" {
                    decision
                        .issue_codes
                        .push("rule_index_publish_failed".to_owned());
                }
            }
        }
    }

    let would_import_count = decisions
        .iter()
        .filter(|decision| decision.status == "would_import")
        .count();
    let status = if options.dry_run {
        "dry_run"
    } else if imported_count > 0 {
        "imported"
    } else if duplicate_count > 0 && skipped_count == 0 {
        "duplicates_only"
    } else {
        "no_changes"
    };

    // Surface WHY human_explicit rules were capped (TC-D14): a store fault is
    // a high degradation of this response; a merely-unauthenticated artifact
    // degrades only when it actually cost a rule its trust class.
    let trust_was_capped = decisions.iter().any(|decision| {
        decision.issue_codes.iter().any(|code| {
            code == "playbook_trust_capped_unauthenticated"
                || code == crate::policy::store_auth::MESH_STORE_AUTHENTICATION_UNAVAILABLE_CODE
        })
    });
    if trust_was_capped {
        match &auth_state {
            PlaybookAuthState::Authenticated => {}
            PlaybookAuthState::StoreUnavailable { error } => {
                degraded.push(store_auth_degradation(error));
            }
            PlaybookAuthState::Unauthenticated { reason } => {
                degraded.push(RuleAddDegradation {
                    code: "playbook_trust_capped_unauthenticated".to_owned(),
                    severity: "warning".to_owned(),
                    message: format!(
                        "human_explicit playbook rules were capped at agent_validated: {reason}"
                    ),
                    repair: "Re-export the playbook from this workspace (ee playbook export) so \
                             it carries a valid store-local MAC, or accept the capped trust class."
                        .to_owned(),
                });
            }
        }
    }

    Ok(PlaybookImportReport {
        schema: PLAYBOOK_IMPORT_SCHEMA_V1,
        command: "playbook import",
        version: env!("CARGO_PKG_VERSION"),
        status: status.to_owned(),
        dry_run: options.dry_run,
        workspace_id: prepared.workspace_id,
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        source_path: redact_rule_public_source_ref(&options.source_path.display().to_string()),
        source_hash,
        source_schema: document.schema,
        source_rule_count: document.rules.len(),
        imported_count: if options.dry_run {
            would_import_count
        } else {
            imported_count
        },
        duplicate_count,
        skipped_count,
        downgraded_count,
        durable_mutation: !options.dry_run && imported_count > 0,
        decisions,
        degraded,
    })
}

#[derive(Clone, Debug)]
struct PlaybookSnapshot {
    total_count: usize,
    truncated: bool,
    rules: Vec<PlaybookPortableRule>,
}

fn load_playbook_snapshot(
    prepared: &mut PreparedRuleRead,
    caller_path: &Path,
    include_tombstoned: bool,
    limit: u32,
    offset: u32,
) -> Result<PlaybookSnapshot, DomainError> {
    validate_list_window(limit)?;
    let connection = open_existing_database(&prepared.database_path)?;
    bind_prepared_rule_read(&connection, prepared, caller_path)?;
    let stored = connection
        .list_procedural_rules(&prepared.workspace_id, None, None, include_tombstoned)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list playbook rules: {error}"),
            repair: Some("ee rule list --json".to_owned()),
        })?;
    let mut rules = Vec::with_capacity(stored.len());
    for rule in stored {
        rules.push(playbook_rule_from_details(load_rule_details(
            &connection,
            rule,
        )?));
    }
    rules.sort_by(|left, right| {
        left.maturity
            .cmp(&right.maturity)
            .then_with(|| left.content.cmp(&right.content))
            .then_with(|| left.source_rule_id.cmp(&right.source_rule_id))
    });

    let total_count = rules.len();
    let offset = usize::try_from(offset).map_err(|_| {
        rule_read_usage_error(
            "playbook list offset is too large".to_owned(),
            "ee playbook list --help",
        )
    })?;
    let limit = usize::try_from(limit).map_err(|_| {
        rule_read_usage_error(
            "playbook list limit is too large".to_owned(),
            "ee playbook list --help",
        )
    })?;
    let rules = rules
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>();
    let truncated = offset.saturating_add(rules.len()) < total_count;
    Ok(PlaybookSnapshot {
        total_count,
        truncated,
        rules,
    })
}

fn playbook_rule_from_details(rule: RuleDetails) -> PlaybookPortableRule {
    PlaybookPortableRule {
        source_rule_id: Some(rule.id),
        content: rule.content,
        maturity: rule.maturity,
        scope: rule.scope,
        scope_pattern: rule.scope_pattern,
        trust_class: rule.trust_class,
        protected: rule.protected,
        confidence: rule.confidence,
        utility: rule.utility,
        importance: rule.importance,
        tags: rule.tags,
        source_memory_count: rule.source_memory_ids.len(),
        source_memory_ids: rule.source_memory_ids,
        created_at: Some(rule.created_at),
        updated_at: Some(rule.updated_at),
    }
}

fn portable_import_maturity(
    rule: &PlaybookPortableRule,
    issue_codes: &mut Vec<String>,
) -> Option<&'static str> {
    let parsed = RuleMaturity::from_str(&rule.maturity).ok()?;
    if parsed.is_terminal() {
        issue_codes.push("terminal_maturity_not_imported".to_owned());
        return None;
    }
    if parsed == RuleMaturity::Validated {
        issue_codes.push("validated_rule_imported_as_candidate".to_owned());
        return Some(RuleMaturity::Candidate.as_str());
    }
    Some(parsed.as_str())
}

fn portable_import_trust_class(
    declared: TrustClass,
    auth_state: &PlaybookAuthState,
    issue_codes: &mut Vec<String>,
) -> TrustClass {
    if declared == TrustClass::PeerHumanAttested {
        issue_codes.push("playbook_peer_human_attested_capped".to_owned());
        return TrustClass::AgentValidated;
    }

    if declared == TrustClass::HumanExplicit
        && !matches!(auth_state, PlaybookAuthState::Authenticated)
    {
        issue_codes.push(match auth_state {
            PlaybookAuthState::StoreUnavailable { .. } => {
                crate::policy::store_auth::MESH_STORE_AUTHENTICATION_UNAVAILABLE_CODE.to_owned()
            }
            PlaybookAuthState::Authenticated | PlaybookAuthState::Unauthenticated { .. } => {
                "playbook_trust_capped_unauthenticated".to_owned()
            }
        });
        return TrustClass::AgentValidated;
    }

    declared
}

fn validate_playbook_document(document: &PlaybookPortableDocument) -> Result<(), DomainError> {
    if document.schema != PLAYBOOK_PORTABLE_SCHEMA_V1 {
        return Err(DomainError::Import {
            message: format!("unsupported playbook schema `{}`", document.schema),
            repair: Some(format!("expected schema `{PLAYBOOK_PORTABLE_SCHEMA_V1}`")),
        });
    }
    if document.rule_count != document.rules.len() {
        return Err(DomainError::Import {
            message: format!(
                "playbook rule_count {} does not match {} rule row(s)",
                document.rule_count,
                document.rules.len()
            ),
            repair: Some(
                "recreate the playbook with `ee playbook export --out playbook.json --json`"
                    .to_owned(),
            ),
        });
    }
    Ok(())
}

struct PlaybookImportPlan {
    decisions: Vec<PlaybookImportDecision>,
    rules: Vec<(usize, PreparedRuleAdd)>,
    downgraded_count: usize,
}

enum PlaybookImportError {
    Invalid(DomainError),
    Storage(crate::db::DbError),
}

impl From<crate::db::DbError> for PlaybookImportError {
    fn from(error: crate::db::DbError) -> Self {
        Self::Storage(error)
    }
}

impl PlaybookImportError {
    fn into_domain_error(self) -> DomainError {
        match self {
            Self::Invalid(error) => error,
            Self::Storage(error) => DomainError::Storage {
                message: format!("Failed to store playbook rules: {error}"),
                repair: Some("ee doctor".to_owned()),
            },
        }
    }
}

fn prepare_playbook_import_candidates(
    connection: &DbConnection,
    document: &PlaybookPortableDocument,
    auth_state: &PlaybookAuthState,
    prepared: &PreparedRuleRead,
    actor: &str,
) -> Result<PlaybookImportPlan, DomainError> {
    // The import's identity set is the complete destination population, not
    // the first display page from `playbook list`.
    let mut seen_contents = connection
        .list_procedural_rules(&prepared.workspace_id, None, None, true)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to inspect existing playbook rules: {error}"),
            repair: Some("ee rule list --json".to_owned()),
        })?
        .into_iter()
        .map(|rule| normalize_rule_text(&rule.content))
        .collect::<BTreeSet<_>>();
    let mut plan = PlaybookImportPlan {
        decisions: Vec::with_capacity(document.rules.len()),
        rules: Vec::new(),
        downgraded_count: 0,
    };
    for rule in &document.rules {
        // Apply trust policy to the same normalized class that will be stored.
        // Validate even duplicate rows so aliases cannot bypass the trust cap
        // and malformed classes cannot hide behind an existing instruction.
        let declared_trust_class =
            TrustClass::from_str(&rule.trust_class).map_err(|error| DomainError::Import {
                message: format!(
                    "playbook rule {} has invalid trust class: {error}",
                    rule.source_rule_id.as_deref().unwrap_or("<portable>"),
                ),
                repair: Some("correct the rule trust class or re-export the playbook".to_owned()),
            })?;
        let normalized = normalize_rule_text(&rule.content);
        let mut decision = PlaybookImportDecision {
            source_rule_id: rule.source_rule_id.clone(),
            content_hash: hash_str(&rule.content),
            status: "would_import".to_owned(),
            imported_rule_id: None,
            audit_id: None,
            index_job_id: None,
            issue_codes: Vec::new(),
        };
        if seen_contents.contains(&normalized) {
            decision.status = "duplicate".to_owned();
            plan.decisions.push(decision);
            continue;
        }

        let Some(maturity) = portable_import_maturity(rule, &mut decision.issue_codes) else {
            decision.status = "skipped".to_owned();
            plan.decisions.push(decision);
            continue;
        };
        if decision
            .issue_codes
            .iter()
            .any(|code| code == "validated_rule_imported_as_candidate")
        {
            plan.downgraded_count += 1;
        }
        let effective_trust_class = portable_import_trust_class(
            declared_trust_class,
            auth_state,
            &mut decision.issue_codes,
        );
        if effective_trust_class != declared_trust_class {
            plan.downgraded_count += 1;
        }
        let mut candidate = prepare_rule_add(&RuleAddOptions {
            workspace_path: &prepared.workspace_path,
            database_path: Some(&prepared.database_path),
            content: &rule.content,
            scope: &rule.scope,
            scope_pattern: rule.scope_pattern.as_deref(),
            maturity,
            confidence: Some(rule.confidence),
            utility: rule.utility,
            importance: rule.importance,
            trust_class: effective_trust_class.as_str(),
            protected: rule.protected,
            tags: &rule.tags,
            source_memory_ids: &[],
            dry_run: true,
            actor: Some(actor),
        })
        .map_err(|error| DomainError::Import {
            message: format!(
                "playbook rule {} is invalid: {}",
                rule.source_rule_id.as_deref().unwrap_or("<portable>"),
                error.message()
            ),
            repair: Some(
                "fix the playbook source or recreate it with `ee playbook export --out playbook.json --json`"
                    .to_owned(),
            ),
        })?;
        candidate.workspace_id.clone_from(&prepared.workspace_id);
        plan.rules.push((plan.decisions.len(), candidate));
        plan.decisions.push(decision);
        seen_contents.insert(normalized);
    }
    Ok(plan)
}

/// The caller owns the transaction across the complete plan. In particular,
/// a later rule, audit or queue failure must not leave a committed prefix.
fn persist_playbook_import_plan(
    connection: &DbConnection,
    prepared: &mut PreparedRuleRead,
    caller_path: &Path,
    mut plan: PlaybookImportPlan,
) -> Result<PlaybookImportPlan, PlaybookImportError> {
    // Validation is complete before a missing workspace can be registered.
    // Keep this row in the same transaction as every rule, audit and job so
    // a later storage failure rolls back the entire imported destination.
    if !plan.rules.is_empty() {
        prepared.workspace_id = crate::core::workspace::ensure_bound_workspace(
            connection,
            &prepared.workspace_id,
            &[prepared.workspace_path.as_path(), caller_path],
        )
        .map_err(PlaybookImportError::Invalid)?;
        for (_, rule) in &mut plan.rules {
            rule.workspace_id.clone_from(&prepared.workspace_id);
        }
    }
    for (decision_index, rule) in &plan.rules {
        let report = insert_prepared_rule(connection, rule)?;
        let decision = &mut plan.decisions[*decision_index];
        decision.status = "imported".to_owned();
        decision.imported_rule_id = Some(report.rule_id);
        decision.audit_id = report.audit_id;
        decision.index_job_id = report.index_job_id;
    }
    Ok(plan)
}

fn write_side_path_no_overwrite(path: &Path, bytes: &[u8]) -> Result<(), DomainError> {
    if let Some(symlink_path) = first_existing_symlink_component(path)? {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "playbook export path '{}' traverses symbolic link '{}'",
                path.display(),
                symlink_path.display()
            ),
            repair: Some("choose a real, non-symlink --out path".to_owned()),
        });
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| DomainError::Storage {
            message: format!(
                "failed to create playbook export directory '{}': {error}",
                parent.display()
            ),
            repair: Some("choose a writable --out path".to_owned()),
        })?;
    }
    if let Some(symlink_path) = first_existing_symlink_component(path)? {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "playbook export path '{}' traverses symbolic link '{}'",
                path.display(),
                symlink_path.display()
            ),
            repair: Some("choose a real, non-symlink --out path".to_owned()),
        });
    }
    ensure_playbook_export_final_path_is_creatable(path)?;

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| DomainError::Storage {
            message: format!(
                "failed to create playbook export '{}': {error}",
                path.display()
            ),
            repair: Some(
                "choose a new --out path; ee never overwrites existing playbook exports".to_owned(),
            ),
        })?;
    file.write_all(bytes)
        .map_err(|error| DomainError::Storage {
            message: format!(
                "failed to write playbook export '{}': {error}",
                path.display()
            ),
            repair: Some("inspect the partial side-path artifact before retrying".to_owned()),
        })?;
    file.write_all(b"\n")
        .map_err(|error| DomainError::Storage {
            message: format!(
                "failed to finish playbook export '{}': {error}",
                path.display()
            ),
            repair: Some("inspect the partial side-path artifact before retrying".to_owned()),
        })?;
    file.sync_all().map_err(|error| DomainError::Storage {
        message: format!(
            "failed to sync playbook export '{}': {error}",
            path.display()
        ),
        repair: Some("inspect disk health and retry".to_owned()),
    })
}

fn ensure_playbook_export_final_path_is_creatable(path: &Path) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Err(DomainError::Storage {
            message: format!(
                "failed to create playbook export '{}': file already exists",
                path.display()
            ),
            repair: Some(
                "choose a new --out path; ee never overwrites existing playbook exports".to_owned(),
            ),
        }),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "refusing to create playbook export '{}' because it is not a regular file",
                path.display()
            ),
            repair: Some("choose a new regular --out file path".to_owned()),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "failed to inspect playbook export path '{}' before create: {error}",
                path.display()
            ),
            repair: Some("choose a writable --out path".to_owned()),
        }),
    }
}

fn read_side_path_no_symlinks(path: &Path) -> Result<Vec<u8>, DomainError> {
    if let Some(symlink_path) = first_existing_symlink_component(path)? {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "playbook import source path '{}' traverses symbolic link '{}'",
                path.display(),
                symlink_path.display()
            ),
            repair: Some("choose a real, non-symlink playbook source path".to_owned()),
        });
    }

    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(DomainError::Import {
                message: format!(
                    "playbook import source path '{}' is not a regular file",
                    path.display()
                ),
                repair: Some("choose a regular playbook JSON file".to_owned()),
            });
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) => {}
        Err(error) => {
            return Err(DomainError::Import {
                message: format!(
                    "failed to inspect playbook source '{}': {error}",
                    path.display()
                ),
                repair: Some("choose a readable playbook JSON file".to_owned()),
            });
        }
    }

    read_playbook_source_file_no_follow(path).map_err(|error| DomainError::Import {
        message: format!(
            "failed to read playbook source '{}': {error}",
            path.display()
        ),
        repair: Some("choose a readable playbook JSON file".to_owned()),
    })
}

/// Maximum size of a portable playbook JSON source accepted by
/// `ee playbook import`. Portable playbook documents carry rule text,
/// hashes, maturity tags, and per-rule metadata; in practice they are
/// KB-sized. The 16 MiB cap leaves ample headroom for a multi-thousand-
/// rule playbook while bounding worst-case allocation. Matches the
/// `MAX_LAB_FILE_BYTES` cap in `src/core/lab.rs` and the handoff capsule
/// cap in `src/core/handoff.rs` (6d8d00e5).
/// RENAMED from `MAX_PLAYBOOK_SOURCE_BYTES`, which already existed at the top
/// of this module as `usize = 64 * 1024` — a cap on in-memory content for
/// lesson extraction, not on a file read. Two module-level consts of the same
/// name is E0428, so the lib did not compile; the duplicate also produced two
/// E0308s where this name resolved to the `usize` definition. The sibling cap
/// this doc comment cites, `MAX_LAB_FILE_BYTES`, supplies the convention.
const MAX_PLAYBOOK_SOURCE_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn read_playbook_source_file_no_follow(path: &Path) -> std::io::Result<Vec<u8>> {
    // Bounded read with `take(CAP + 1)`. The caller
    // (`read_side_path_no_symlinks`) only checks symlink components and
    // `is_file()` — no size pre-check — so this read is the sole
    // defense against a `--source` path pointing at (or a peer planting)
    // a multi-GiB file. The prior unbounded `read_to_end` would grow
    // its `Vec<u8>` on demand and OOM the process before
    // `serde_json::from_slice` could reject the body. The bounded read
    // pins peak allocation to CAP + 1 bytes; the post-read length check
    // distinguishes "exactly at cap" (accepted) from "above cap"
    // (rejected as `InvalidData`). Same defense-in-depth pattern as
    // `read_lab_file_to_string_no_follow` in `src/core/lab.rs`,
    // `read_handoff_regular_file_no_symlinks` in `src/core/handoff.rs`
    // (6d8d00e5), `read_preflight_rules_file_no_follow` in
    // `src/core/preflight_guard.rs` (7f56d89b), and
    // `read_claim_file_bytes_no_follow` in `src/core/claims.rs`.
    let file = open_playbook_source_file_for_read(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_PLAYBOOK_SOURCE_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PLAYBOOK_SOURCE_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "playbook source `{}` exceeds the {MAX_PLAYBOOK_SOURCE_FILE_BYTES}-byte cap",
                path.display()
            ),
        ));
    }
    Ok(bytes)
}

fn open_playbook_source_file_for_read(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    configure_playbook_source_read_options(&mut options);
    options.open(path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_playbook_source_read_options(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_playbook_source_read_options(_options: &mut OpenOptions) {}

fn first_existing_symlink_component(path: &Path) -> Result<Option<PathBuf>, DomainError> {
    super::path_safety::first_existing_symlink_component(path).map_err(|error| {
        DomainError::Storage {
            message: format!(
                "failed to inspect playbook path '{}' for symlink safety: {error}",
                path.display()
            ),
            repair: Some(
                "inspect filesystem permissions or choose another playbook path".to_owned(),
            ),
        }
    })
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

fn hash_str(value: &str) -> String {
    hash_bytes(value.as_bytes())
}

#[derive(Clone, Debug)]
struct PlaybookMemoryGroup {
    command_pattern: String,
    proposed_content: String,
    source_memory_ids: Vec<String>,
}

fn group_playbook_memories(memories: Vec<StoredMemory>) -> BTreeMap<String, PlaybookMemoryGroup> {
    let mut groups = BTreeMap::new();
    for memory in memories {
        // A memory gets one vote per complete directive, even when it repeats
        // that lesson. Opposite directions or different qualifiers never
        // borrow corroboration merely because they mention the same command.
        for (proposed_content, command_pattern) in extract_playbook_lessons(&memory.content) {
            let entry =
                groups
                    .entry(proposed_content.clone())
                    .or_insert_with(|| PlaybookMemoryGroup {
                        command_pattern,
                        proposed_content,
                        source_memory_ids: Vec::new(),
                    });
            entry.source_memory_ids.push(memory.id.clone());
        }
    }
    groups
}

/// Extract bounded source directives without inventing polarity or scope.
/// Keys retain case, command arguments, conditions, and exceptions verbatim;
/// labels and Markdown presentation are the only discarded source material.
fn extract_playbook_lessons(content: &str) -> BTreeMap<String, String> {
    let mut lessons = BTreeMap::new();
    if content.len() > MAX_PLAYBOOK_SOURCE_BYTES {
        return lessons;
    }
    // Sentence-local directives can depend on neighboring context such as
    // "This applies only in CI." Retain the whole paragraph or list item.
    // The shared parser flushes at skipped Markdown and blank lines; its
    // line ranges and opening-list markers preserve those block boundaries.
    let mut blocks = Vec::<(usize, String, bool)>::new();
    for sentence in crate::core::agentsmd::markdown_prose_sentences(content, None, false) {
        let statement = playbook_lesson_statement(&sentence.text);
        let command_pattern = extract_command_pattern(statement).unwrap_or_default();
        let is_directive = statement.chars().count() >= 12
            && !statement.ends_with('?')
            && (is_explicit_playbook_directive(statement)
                || playbook_command_is_recommended(statement, &command_pattern));
        if let Some((end_line, block, has_directive)) = blocks.last_mut()
            && !sentence.opens_list_item
            && sentence.start_line <= end_line.saturating_add(1)
        {
            block.push(' ');
            block.push_str(&sentence.text);
            *end_line = sentence.end_line;
            *has_directive |= is_directive;
        } else {
            blocks.push((sentence.end_line, sentence.text, is_directive));
        }
    }
    for (_, block, has_directive) in blocks {
        let statement = playbook_lesson_statement(&block);
        if !has_directive || statement.len() > MAX_RULE_CONTENT_BYTES {
            continue;
        }
        let command_pattern = extract_command_pattern(statement).unwrap_or_default();
        lessons
            .entry(statement.to_owned())
            .or_insert(command_pattern);
        if lessons.len() == MAX_PLAYBOOK_LESSONS_PER_MEMORY {
            break;
        }
    }
    lessons
}

fn playbook_lesson_statement(sentence: &str) -> &str {
    let statement = sentence.trim();
    let Some((label, remainder)) = statement.split_once(':') else {
        return statement;
    };
    let label = label.trim().to_ascii_lowercase();
    let named_label = matches!(
        label.as_str(),
        "lesson"
            | "lesson learned"
            | "lessons learned"
            | "release lesson"
            | "rule"
            | "rule of thumb"
            | "takeaway"
            | "key takeaway"
            | "convention"
            | "note to self"
    );
    let numbered_label = ["lesson ", "release lesson "].iter().any(|prefix| {
        label.strip_prefix(*prefix).is_some_and(|number| {
            !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit())
        })
    });
    if named_label || numbered_label {
        remainder.trim()
    } else {
        statement
    }
}

fn playbook_context_prefix(lower: &str) -> bool {
    [
        "if ", "when ", "before ", "after ", "for ", "in ", "unless ", "during ", "on ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn is_explicit_playbook_directive(statement: &str) -> bool {
    let lower = statement.to_ascii_lowercase();
    let clause = if playbook_context_prefix(&lower) {
        lower
            .split_once(',')
            .map_or(lower.as_str(), |(_, clause)| clause.trim_start())
    } else {
        lower.as_str()
    };
    [
        "always ",
        "never ",
        "prefer ",
        "avoid ",
        "make sure ",
        "do not ",
        "don't ",
        "don’t ",
        "must ",
        "should ",
    ]
    .iter()
    .any(|cue| clause.starts_with(cue))
}

fn playbook_command_is_recommended(statement: &str, command_pattern: &str) -> bool {
    if command_pattern.is_empty() {
        return false;
    }
    let lower = statement.to_ascii_lowercase();
    let Some(command_start) = lower.find(&command_pattern.to_ascii_lowercase()) else {
        return false;
    };
    let prefix = lower[..command_start]
        .trim()
        .trim_end_matches('`')
        .trim_end();
    let action = if playbook_context_prefix(prefix) {
        prefix
            .rsplit_once(',')
            .map_or(prefix, |(_, clause)| clause.trim_start())
    } else {
        prefix
    };
    if !matches!(
        action,
        "run" | "run the" | "execute" | "execute the" | "invoke" | "use"
    ) {
        return false;
    }
    let suffix = lower[command_start + command_pattern.len()..]
        .trim_start_matches('`')
        .trim_start();
    ![
        "failed", "crashed", "panicked", "errored", "returned", "was",
    ]
    .iter()
    .any(|verb| {
        suffix
            .strip_prefix(verb)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

fn extract_command_pattern(content: &str) -> Option<String> {
    // Prefer the whole quoted invocation to a known command nested inside it
    // (for example, `rch exec -- cargo test` must retain its execution wrapper).
    let mut in_backticks = false;
    let mut span = String::new();
    for ch in content.chars() {
        if ch == '`' {
            if in_backticks {
                let command = span.trim();
                if looks_like_command(command) {
                    return Some(command.to_owned());
                }
                span.clear();
                in_backticks = false;
            } else {
                in_backticks = true;
            }
            continue;
        }
        if in_backticks {
            span.push(ch);
        }
    }

    let lower = content.to_ascii_lowercase();
    const KNOWN_COMMAND_PATTERNS: &[(&str, &str)] = &[
        (
            "cargo clippy --all-targets -- -d warnings",
            "cargo clippy --all-targets -- -D warnings",
        ),
        ("cargo fmt --check", "cargo fmt --check"),
        ("cargo check --all-targets", "cargo check --all-targets"),
        ("cargo test", "cargo test"),
        ("bv --robot-triage", "bv --robot-triage"),
        ("bv --robot-next", "bv --robot-next"),
        ("br ready --json", "br ready --json"),
        ("br sync --flush-only", "br sync --flush-only"),
        ("ubs", "ubs"),
    ];
    for (lower_pattern, original_pattern) in KNOWN_COMMAND_PATTERNS {
        if lower.match_indices(*lower_pattern).any(|(start, matched)| {
            let is_word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-';
            !lower[..start].chars().next_back().is_some_and(is_word)
                && !lower[start + matched.len()..]
                    .chars()
                    .next()
                    .is_some_and(is_word)
        }) {
            return Some((*original_pattern).to_owned());
        }
    }
    None
}

fn looks_like_command(value: &str) -> bool {
    let value = value.trim();
    const COMMAND_PREFIXES: &[&str] = &[
        "cargo ", "ee ", "git ", "gh ", "br ", "bv ", "cass ", "rch ", "ubs ",
    ];
    value == "ubs"
        || COMMAND_PREFIXES
            .iter()
            .any(|prefix| value.starts_with(prefix))
}

fn playbook_candidate_confidence(source_memory_count: usize, specificity: f32) -> f32 {
    let evidence_score = (source_memory_count as f32 * 0.06).min(0.30);
    (0.45 + evidence_score + (specificity * 0.20)).min(0.90)
}

fn existing_rule_candidate_contents(
    connection: &DbConnection,
    workspace_id: &str,
) -> Result<BTreeSet<String>, DomainError> {
    let mut contents = BTreeSet::new();
    let candidates = connection
        .list_curation_candidates(workspace_id, Some(CandidateType::Rule.as_str()), None, None)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list existing rule candidates: {error}"),
            repair: Some("ee curate candidates --type rule --json".to_owned()),
        })?;
    for candidate in candidates {
        if let Some(content) = candidate.proposed_content {
            contents.insert(normalize_rule_text(&content));
        }
    }

    let rules = connection
        .list_procedural_rules(workspace_id, None, None, false)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list existing procedural rules: {error}"),
            repair: Some("ee rule list --json".to_owned()),
        })?;
    for rule in rules {
        contents.insert(normalize_rule_text(&rule.content));
    }
    Ok(contents)
}

fn normalize_rule_text(content: &str) -> String {
    content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn parse_playbook_since(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, DomainError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            DateTime::parse_from_rfc3339(value)
                .map(|timestamp| timestamp.with_timezone(&Utc))
                .map_err(|error| {
                    rule_read_usage_error(
                        format!("invalid --since timestamp `{value}`: {error}"),
                        "ee playbook extract --help",
                    )
                })
        })
        .transpose()
}

fn memory_is_after_since(memory: &StoredMemory, since: Option<&DateTime<Utc>>) -> bool {
    let Some(since) = since else {
        return true;
    };
    DateTime::parse_from_rfc3339(&memory.created_at)
        .map(|created_at| created_at.with_timezone(&Utc) >= *since)
        .unwrap_or(true)
}

fn validate_playbook_limit(limit: u32) -> Result<(), DomainError> {
    if limit == 0 {
        return Err(rule_read_usage_error(
            "playbook extract --limit must be greater than zero".to_owned(),
            "ee playbook extract --help",
        ));
    }
    if limit > MAX_PLAYBOOK_EXTRACT_LIMIT {
        return Err(rule_read_usage_error(
            format!("playbook extract --limit must be <= {MAX_PLAYBOOK_EXTRACT_LIMIT}"),
            "ee playbook extract --help",
        ));
    }
    Ok(())
}

fn generate_curation_candidate_id() -> String {
    let candidate = CandidateId::from_uuid(uuid::Uuid::now_v7()).to_string();
    format!("curate_{}", candidate.trim_start_matches("cand_"))
}

fn playbook_candidate_audit_details(
    candidate_id: &str,
    command_pattern: &str,
    source_memory_ids: &[String],
    proposed_content: &str,
    confidence: f32,
) -> String {
    serde_json::json!({
        "schema": "ee.audit.playbook_candidate_create.v1",
        "command": "ee playbook extract",
        "candidateId": candidate_id,
        "candidateType": CandidateType::Rule.as_str(),
        "commandPattern": command_pattern,
        "sourceMemoryIds": source_memory_ids,
        "sourceMemoryCount": source_memory_ids.len(),
        "proposedContent": proposed_content,
        "confidence": confidence,
    })
    .to_string()
}

fn bind_prepared_rule_read(
    connection: &DbConnection,
    prepared: &mut PreparedRuleRead,
    caller_path: &Path,
) -> Result<(), DomainError> {
    prepared.workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        connection,
        &prepared.workspace_id,
        &[prepared.workspace_path.as_path(), caller_path],
    )?;
    Ok(())
}

fn prepare_rule_read(
    workspace_path: &Path,
    database_path: Option<&Path>,
    repair: Option<&str>,
) -> Result<PreparedRuleRead, DomainError> {
    let workspace_path =
        resolve_workspace_path(workspace_path, false).map_err(|error| match error {
            DomainError::Configuration { message, .. } => DomainError::Configuration {
                message,
                repair: repair.map(str::to_owned),
            },
            other => other,
        })?;
    let database_path = crate::core::config_surface::resolve_workspace_database_path_or_domain(
        &workspace_path,
        database_path,
    )?;
    Ok(PreparedRuleRead {
        workspace_id: stable_workspace_id(&workspace_path),
        workspace_path,
        database_path,
    })
}

fn open_existing_database(database_path: &Path) -> Result<DbConnection, DomainError> {
    if !database_path.exists() {
        return Err(crate::core::storeless_workspace_error(database_path));
    }
    DbConnection::open_file(database_path).map_err(|error| DomainError::Storage {
        message: format!("Failed to open database: {error}"),
        repair: Some("ee doctor".to_owned()),
    })
}

fn parse_optional_maturity(raw: Option<&str>) -> Result<Option<String>, DomainError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            RuleMaturity::from_str(value)
                .map(|maturity| maturity.as_str().to_owned())
                .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule list --help"))
        })
        .transpose()
}

fn parse_optional_scope(raw: Option<&str>) -> Result<Option<String>, DomainError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            RuleScope::from_str(value)
                .map(|scope| scope.as_str().to_owned())
                .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule list --help"))
        })
        .transpose()
}

fn parse_optional_tag(raw: Option<&str>) -> Result<Option<String>, DomainError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            Tag::parse(value)
                .map(|tag| tag.to_string())
                .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule list --help"))
        })
        .transpose()
}

fn validate_list_window(limit: u32) -> Result<(), DomainError> {
    if limit == 0 {
        return Err(rule_read_usage_error(
            "rule list --limit must be greater than zero".to_owned(),
            "ee rule list --help",
        ));
    }
    if limit > MAX_RULE_LIST_LIMIT {
        return Err(rule_read_usage_error(
            format!("rule list --limit must be <= {MAX_RULE_LIST_LIMIT}"),
            "ee rule list --help",
        ));
    }
    Ok(())
}

fn load_rule_details(
    connection: &DbConnection,
    stored: StoredProceduralRule,
) -> Result<RuleDetails, DomainError> {
    let tags = connection
        .get_rule_tags(&stored.id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to query rule tags: {error}"),
            repair: Some("ee doctor".to_owned()),
        })?;
    let source_memory_ids = connection
        .get_rule_source_memory_ids(&stored.id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to query rule source memories: {error}"),
            repair: Some("ee doctor".to_owned()),
        })?;
    let lifecycle = rule_lifecycle(&stored.maturity, source_memory_ids.len());
    let evidence = rule_evidence(&stored.maturity, source_memory_ids.len());

    Ok(RuleDetails {
        id: stored.id,
        workspace_id: stored.workspace_id,
        content: stored.content,
        confidence: stored.confidence,
        utility: stored.utility,
        importance: stored.importance,
        trust_class: stored.trust_class,
        scope: stored.scope,
        scope_pattern: stored.scope_pattern,
        maturity: stored.maturity,
        protected: stored.protected,
        lifecycle,
        positive_feedback_count: stored.positive_feedback_count,
        negative_feedback_count: stored.negative_feedback_count,
        validation_passes: stored.validation_passes,
        validation_contradictions: stored.validation_contradictions,
        last_applied_at: stored.last_applied_at,
        last_validated_at: stored.last_validated_at,
        superseded_by: stored.superseded_by,
        source_memory_ids,
        tags,
        evidence,
        created_at: stored.created_at,
        updated_at: stored.updated_at,
        tombstoned_at: stored.tombstoned_at,
    })
}

fn rule_summary_from_details(details: RuleDetails) -> RuleSummary {
    let (content, content_truncated) = truncate_rule_content(&details.content);
    RuleSummary {
        id: details.id,
        content,
        content_truncated,
        maturity: details.maturity,
        lifecycle: details.lifecycle,
        scope: details.scope,
        scope_pattern: details.scope_pattern,
        trust_class: details.trust_class,
        protected: details.protected,
        confidence: details.confidence,
        utility: details.utility,
        importance: details.importance,
        evidence: details.evidence,
        tags: details.tags,
        is_tombstoned: details.tombstoned_at.is_some(),
        created_at: details.created_at,
        updated_at: details.updated_at,
    }
}

fn rule_lifecycle(maturity: &str, source_memory_count: usize) -> RuleLifecycle {
    let parsed = RuleMaturity::from_str(maturity).ok();
    RuleLifecycle {
        maturity: maturity.to_owned(),
        is_active: parsed.is_some_and(RuleMaturity::is_active),
        is_terminal: parsed.is_some_and(RuleMaturity::is_terminal),
        next_action: rule_next_action(parsed, source_memory_count),
    }
}

fn rule_next_action(maturity: Option<RuleMaturity>, source_memory_count: usize) -> String {
    match maturity {
        Some(RuleMaturity::Draft) => "promote to candidate when evidence exists".to_owned(),
        Some(RuleMaturity::Candidate) if source_memory_count == 0 => {
            "attach source memory evidence before validation".to_owned()
        }
        Some(RuleMaturity::Candidate) => "record outcomes or validate evidence".to_owned(),
        Some(RuleMaturity::Validated) => "monitor feedback and decay signals".to_owned(),
        Some(RuleMaturity::Deprecated) => {
            "keep for history; avoid selecting for new context".to_owned()
        }
        Some(RuleMaturity::Superseded) => {
            "follow superseded_by replacement when present".to_owned()
        }
        None => "repair malformed rule maturity".to_owned(),
    }
}

fn rule_evidence(maturity: &str, source_memory_count: usize) -> RuleEvidence {
    let verified = maturity == RuleMaturity::Validated.as_str() && source_memory_count > 0;
    let status = match (source_memory_count, verified) {
        (0, _) => "missing",
        (_, true) => "verified",
        _ => "attached",
    };
    RuleEvidence {
        status: status.to_owned(),
        source_memory_count,
        verified,
        requirement: "validated rules require at least one source memory".to_owned(),
    }
}

fn truncate_rule_content(content: &str) -> (String, bool) {
    let mut chars = content.chars();
    let preview = chars.by_ref().take(80).collect::<String>();
    if chars.next().is_some() {
        (format!("{preview}..."), true)
    } else {
        (preview, false)
    }
}

fn rule_not_found(rule_id: &str) -> DomainError {
    DomainError::NotFound {
        resource: "procedural rule".to_owned(),
        id: rule_id.to_owned(),
        repair: Some("ee rule list --json".to_owned()),
    }
}

fn parse_rule_id_for_command(raw: &str, repair: &str) -> Result<String, DomainError> {
    RuleId::from_str(raw)
        .map(|rule_id| rule_id.to_string())
        .map_err(|error| rule_read_usage_error(format!("invalid rule ID: {error}"), repair))
}

fn load_active_rule(
    connection: &DbConnection,
    workspace_id: &str,
    rule_id: &str,
) -> Result<StoredProceduralRule, DomainError> {
    let Some(rule) =
        connection
            .get_procedural_rule(rule_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to query procedural rule: {error}"),
                repair: Some("ee doctor".to_owned()),
            })?
    else {
        return Err(rule_not_found(rule_id));
    };
    if rule.workspace_id != workspace_id || rule.tombstoned_at.is_some() {
        return Err(rule_not_found(rule_id));
    }
    Ok(rule)
}

fn build_rule_lifecycle_evidence(
    connection: &DbConnection,
    workspace_id: &str,
    stored: &StoredProceduralRule,
    options: &RuleMarkOptions<'_>,
) -> Result<RuleLifecycleEvidence, DomainError> {
    let mut evidence = RuleLifecycleEvidence::new()
        .with_helpful_outcomes(options.evidence.helpful_outcomes)
        .with_harmful_outcomes(
            options.evidence.harmful_outcomes,
            options.evidence.distinct_harmful_sources,
        )
        .with_protected_rule(stored.protected)
        .with_manual_curation_approved(options.evidence.manual_curation_approved)
        .with_intervening_helpful_from_harmful_sources(
            options.evidence.intervening_helpful_from_harmful_sources,
        )
        .with_validation_passes(options.evidence.validation_passes)
        .with_validation_contradictions(options.evidence.validation_contradictions)
        .with_review_approved(options.evidence.review_approved);

    if let Some(raw_superseding_rule_id) = options.evidence.superseding_rule_id {
        let superseding_rule_id =
            parse_rule_id_for_command(raw_superseding_rule_id, "ee rule mark --help")?;
        if superseding_rule_id == stored.id {
            return Err(rule_read_usage_error(
                "a rule cannot supersede itself".to_owned(),
                "ee rule mark --help",
            ));
        }
        let superseding = load_active_rule(connection, workspace_id, &superseding_rule_id)?;
        let replacement_maturity =
            RuleMaturity::from_str(&superseding.maturity).map_err(|error| {
                DomainError::Storage {
                    message: format!("Superseding procedural rule has invalid maturity: {error}"),
                    repair: Some(format!("ee rule show {superseding_rule_id} --json")),
                }
            })?;
        if replacement_maturity.is_terminal() || superseding.superseded_by.is_some() {
            return Err(rule_read_usage_error(
                "the superseding replacement must be a current, non-terminal rule".to_owned(),
                "ee rule mark --help",
            ));
        }
        evidence = evidence.with_superseding_rule(superseding_rule_id);
    }

    Ok(evidence)
}

fn positive_feedback_delta(trigger: RuleLifecycleTrigger, evidence: &RuleLifecycleEvidence) -> u32 {
    match trigger {
        RuleLifecycleTrigger::OutcomeHelpful => evidence.helpful_outcomes.max(1),
        RuleLifecycleTrigger::ReviewApproved => u32::from(evidence.review_approved).max(1),
        _ => 0,
    }
}

fn negative_feedback_delta(trigger: RuleLifecycleTrigger, evidence: &RuleLifecycleEvidence) -> u32 {
    match trigger {
        RuleLifecycleTrigger::OutcomeHarmful => evidence.harmful_outcomes.max(1),
        _ => 0,
    }
}

fn validation_passes_delta(trigger: RuleLifecycleTrigger, evidence: &RuleLifecycleEvidence) -> u32 {
    match trigger {
        RuleLifecycleTrigger::ValidationPassed => evidence.validation_passes.max(1),
        _ => 0,
    }
}

fn validation_contradictions_delta(
    trigger: RuleLifecycleTrigger,
    evidence: &RuleLifecycleEvidence,
) -> u32 {
    match trigger {
        RuleLifecycleTrigger::ValidationContradicted => evidence.validation_contradictions.max(1),
        _ => 0,
    }
}

fn last_validated_marker(trigger: RuleLifecycleTrigger, timestamp: &str) -> Option<String> {
    matches!(
        trigger,
        RuleLifecycleTrigger::ValidationPassed
            | RuleLifecycleTrigger::ValidationContradicted
            | RuleLifecycleTrigger::ReviewApproved
    )
    .then(|| timestamp.to_owned())
}

fn apply_score_delta(score: f32, delta: f64) -> f32 {
    let adjusted = f64::from(score) + delta;
    adjusted.clamp(0.0, 1.0) as f32
}

fn score_changed(previous: f32, next: f32) -> bool {
    (previous - next).abs() > f32::EPSILON
}

struct ApplyMarkToDetail<'a> {
    transition: &'a RuleLifecycleTransition,
    confidence: f32,
    utility: f32,
    superseded_by: Option<String>,
    positive_feedback_delta: u32,
    negative_feedback_delta: u32,
    validation_passes_delta: u32,
    validation_contradictions_delta: u32,
    last_validated_at: Option<String>,
    updated_at: &'a str,
}

fn apply_mark_to_detail(mut detail: RuleDetails, input: ApplyMarkToDetail<'_>) -> RuleDetails {
    detail.maturity = input.transition.next_maturity.as_str().to_owned();
    detail.confidence = input.confidence;
    detail.utility = input.utility;
    detail.lifecycle = rule_lifecycle(&detail.maturity, detail.source_memory_ids.len());
    detail.evidence = rule_evidence(&detail.maturity, detail.source_memory_ids.len());
    detail.positive_feedback_count = detail
        .positive_feedback_count
        .saturating_add(input.positive_feedback_delta);
    detail.negative_feedback_count = detail
        .negative_feedback_count
        .saturating_add(input.negative_feedback_delta);
    detail.validation_passes = detail
        .validation_passes
        .saturating_add(input.validation_passes_delta);
    detail.validation_contradictions = detail
        .validation_contradictions
        .saturating_add(input.validation_contradictions_delta);
    if input.last_validated_at.is_some() {
        detail.last_validated_at = input.last_validated_at;
    }
    detail.superseded_by = input.superseded_by;
    detail.updated_at = input.updated_at.to_owned();
    detail
}

fn transition_report(transition: &RuleLifecycleTransition) -> RuleMarkTransition {
    RuleMarkTransition {
        trigger: transition.trigger.as_str().to_owned(),
        action: transition.action.as_str().to_owned(),
        prior_maturity: transition.prior_maturity.as_str().to_owned(),
        next_maturity: transition.next_maturity.as_str().to_owned(),
        allowed: transition.allowed,
        requires_curation: transition.requires_curation,
        audit_required: transition.audit_required,
        confidence_delta: transition.confidence_delta,
        utility_delta: transition.utility_delta,
        reason: transition.reason.clone(),
    }
}

fn lifecycle_evidence_report(evidence: &RuleLifecycleEvidence) -> RuleMarkEvidenceReport {
    RuleMarkEvidenceReport {
        helpful_outcomes: evidence.helpful_outcomes,
        harmful_outcomes: evidence.harmful_outcomes,
        distinct_harmful_sources: evidence.distinct_harmful_sources,
        protected_rule: evidence.protected_rule,
        manual_curation_approved: evidence.manual_curation_approved,
        intervening_helpful_from_harmful_sources: evidence.intervening_helpful_from_harmful_sources,
        validation_passes: evidence.validation_passes,
        validation_contradictions: evidence.validation_contradictions,
        review_approved: evidence.review_approved,
        superseding_rule_id: evidence.superseding_rule_id.clone(),
    }
}

struct RuleMarkReportInput<'a> {
    prepared: &'a PreparedRuleRead,
    rule_id: &'a str,
    dry_run: bool,
    persisted: bool,
    changed: bool,
    audit_id: Option<String>,
    index_job_id: Option<String>,
    transition: &'a RuleLifecycleTransition,
    evidence: &'a RuleLifecycleEvidence,
    previous_rule: RuleDetails,
    rule: RuleDetails,
}

fn rule_mark_report(input: RuleMarkReportInput<'_>) -> RuleMarkReport {
    let status = if input.dry_run {
        if input.changed {
            "would_mark"
        } else {
            "unchanged"
        }
    } else if input.changed {
        "marked"
    } else {
        "recorded"
    };
    let index_status = if input.index_job_id.is_some() {
        "queued"
    } else if input.dry_run {
        "dry_run_not_queued"
    } else {
        "not_queued_no_indexable_change"
    };
    RuleMarkReport {
        schema: RULE_MARK_SCHEMA_V1,
        command: "rule mark",
        version: env!("CARGO_PKG_VERSION"),
        status: status.to_owned(),
        rule_id: input.rule_id.to_owned(),
        workspace_id: input.prepared.workspace_id.clone(),
        workspace_path: input.prepared.workspace_path.display().to_string(),
        database_path: input.prepared.database_path.display().to_string(),
        dry_run: input.dry_run,
        persisted: input.persisted,
        changed: input.changed,
        audit_id: input.audit_id,
        index_job_id: input.index_job_id,
        index_status: index_status.to_owned(),
        transition: transition_report(input.transition),
        evidence: lifecycle_evidence_report(input.evidence),
        previous_rule: input.previous_rule,
        rule: input.rule,
        degraded: Vec::new(),
    }
}

fn validate_rule_update_request(options: &RuleUpdateOptions<'_>) -> Result<(), DomainError> {
    if options.clear_scope_pattern && options.scope_pattern.is_some() {
        return Err(rule_read_usage_error(
            "`--scope-pattern` and `--clear-scope-pattern` cannot be used together".to_owned(),
            "ee rule update --help",
        ));
    }
    if options.protected.is_none()
        && options.content.is_none()
        && options.scope.is_none()
        && options.scope_pattern.is_none()
        && !options.clear_scope_pattern
        && options.trust_class.is_none()
        && options.confidence.is_none()
        && options.utility.is_none()
        && options.importance.is_none()
        && options.tags.is_none()
        && !options.clear_tags
        && options.source_memory_ids.is_none()
        && !options.clear_source_memory_ids
    {
        return Err(rule_read_usage_error(
            "rule update requires at least one field to update".to_owned(),
            "ee rule update --help",
        ));
    }
    if options.tags.is_some() && options.clear_tags {
        return Err(rule_read_usage_error(
            "`--tag` and `--clear-tags` cannot be used together".to_owned(),
            "ee rule update --help",
        ));
    }
    if options.source_memory_ids.is_some() && options.clear_source_memory_ids {
        return Err(rule_read_usage_error(
            "`--source-memory` and `--clear-source-memories` cannot be used together".to_owned(),
            "ee rule update --help",
        ));
    }
    Ok(())
}

fn prepare_rule_update(
    connection: &DbConnection,
    prepared: &PreparedRuleRead,
    previous: &RuleDetails,
    options: &RuleUpdateOptions<'_>,
) -> Result<PreparedRuleUpdate, DomainError> {
    let content = match options.content {
        Some(raw) => {
            let content = MemoryContent::parse(raw)
                .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule update --help"))?
                .as_str()
                .to_owned();
            if content.len() > MAX_RULE_CONTENT_BYTES {
                return Err(rule_read_usage_error(
                    format!(
                        "rule content is too large: {} bytes > {} bytes",
                        content.len(),
                        MAX_RULE_CONTENT_BYTES
                    ),
                    "ee rule update --help",
                ));
            }
            validate_rule_policy(&content)?;
            content
        }
        None => previous.content.clone(),
    };
    let scope = options
        .scope
        .map(RuleScope::from_str)
        .transpose()
        .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule update --help"))?
        .unwrap_or_else(|| RuleScope::from_str(&previous.scope).unwrap_or(RuleScope::Workspace));
    let candidate_scope_pattern = if options.clear_scope_pattern {
        None
    } else if let Some(pattern) = options.scope_pattern {
        Some(pattern.to_owned())
    } else if options.scope.is_some() && !scope.requires_pattern() {
        None
    } else {
        previous.scope_pattern.clone()
    };
    let scope_pattern = prepare_scope_pattern(
        &prepared.workspace_path,
        scope,
        candidate_scope_pattern.as_deref(),
        "ee rule update --help",
    )?;
    let requested_trust_class = options
        .trust_class
        .map(TrustClass::from_str)
        .transpose()
        .map_err(|error| rule_read_usage_error(error.to_string(), "ee rule update --help"))?;
    if requested_trust_class == Some(TrustClass::PeerHumanAttested) {
        return Err(rule_read_usage_error(
            "peer_human_attested can be assigned only by the signed active-member admission path"
                .to_owned(),
            "ee team sync --help",
        ));
    }
    if previous.trust_class == TrustClass::PeerHumanAttested.as_str()
        && requested_trust_class.is_none()
    {
        // Recovery can preserve a noncanonical spelling of the same scope.
        // Invalid prior applicability cannot authorize a local semantic edit.
        let same_applicability =
            RuleScope::from_str(&previous.scope)
                .ok()
                .is_some_and(|previous_scope| {
                    previous_scope == scope
                        && normalize_rule_scope_pattern(
                            &prepared.workspace_path,
                            previous_scope,
                            previous.scope_pattern.as_deref(),
                        )
                        .is_ok_and(|previous_pattern| previous_pattern == scope_pattern)
                });
        if content != previous.content || !same_applicability {
            return Err(rule_read_usage_error(
                "updating peer_human_attested rule content or applicability requires an explicit lower --trust-class because local semantic changes cannot retain the signed member attestation"
                    .to_owned(),
                "ee rule update --help",
            ));
        }
    }
    let trust_class = requested_trust_class.map_or_else(
        || previous.trust_class.clone(),
        |value| value.as_str().to_owned(),
    );
    let confidence = parse_update_score(options.confidence, previous.confidence, "confidence")?;
    let utility = parse_update_score(options.utility, previous.utility, "utility")?;
    let importance = parse_update_score(options.importance, previous.importance, "importance")?;
    let protected = options.protected.unwrap_or(previous.protected);
    let tags = if options.clear_tags {
        Some(Vec::new())
    } else {
        options.tags.map(parse_tags).transpose()?
    };
    let source_memory_ids = if options.clear_source_memory_ids {
        Some(Vec::new())
    } else {
        options
            .source_memory_ids
            .map(parse_source_memory_ids)
            .transpose()?
    };
    let effective_source_memory_ids = source_memory_ids
        .as_ref()
        .unwrap_or(&previous.source_memory_ids);
    if previous.maturity == RuleMaturity::Validated.as_str()
        && effective_source_memory_ids.is_empty()
    {
        return Err(rule_read_usage_error(
            "validated rules require at least one source-memory evidence ID".to_owned(),
            "ee rule update --help",
        ));
    }
    if source_memory_ids.is_some()
        || content != previous.content
        || previous.scope != scope.as_str()
        || scope_pattern != previous.scope_pattern
    {
        // Existing derived rules remain independent of a later source hold,
        // but changed instructions, applicability, or evidence are a new use.
        verify_source_memories(
            connection,
            &prepared.workspace_id,
            effective_source_memory_ids,
        )?;
    }

    let mut changed_fields = Vec::new();
    push_changed(&mut changed_fields, "content", previous.content != content);
    push_changed(
        &mut changed_fields,
        "scope",
        previous.scope != scope.as_str(),
    );
    push_changed(
        &mut changed_fields,
        "scopePattern",
        previous.scope_pattern != scope_pattern,
    );
    push_changed(
        &mut changed_fields,
        "trustClass",
        previous.trust_class != trust_class,
    );
    push_changed(
        &mut changed_fields,
        "confidence",
        score_changed(previous.confidence, confidence),
    );
    push_changed(
        &mut changed_fields,
        "utility",
        score_changed(previous.utility, utility),
    );
    push_changed(
        &mut changed_fields,
        "importance",
        score_changed(previous.importance, importance),
    );
    push_changed(
        &mut changed_fields,
        "protected",
        previous.protected != protected,
    );
    if let Some(tags) = &tags {
        push_changed(&mut changed_fields, "tags", previous.tags != *tags);
    }
    if let Some(source_memory_ids) = &source_memory_ids {
        push_changed(
            &mut changed_fields,
            "sourceMemoryIds",
            previous.source_memory_ids != *source_memory_ids,
        );
    }

    let updated_at = if changed_fields.is_empty() {
        previous.updated_at.clone()
    } else {
        Utc::now().to_rfc3339()
    };
    let mut next_detail = previous.clone();
    next_detail.content = content.clone();
    next_detail.scope = scope.as_str().to_owned();
    next_detail.scope_pattern = scope_pattern.clone();
    next_detail.trust_class = trust_class.clone();
    next_detail.confidence = confidence;
    next_detail.utility = utility;
    next_detail.importance = importance;
    next_detail.protected = protected;
    if let Some(tags) = &tags {
        next_detail.tags = tags.clone();
    }
    if let Some(source_memory_ids) = &source_memory_ids {
        next_detail.source_memory_ids = source_memory_ids.clone();
        next_detail.evidence = rule_evidence(&next_detail.maturity, source_memory_ids.len());
        next_detail.lifecycle = rule_lifecycle(&next_detail.maturity, source_memory_ids.len());
    }
    next_detail.updated_at = updated_at.clone();

    Ok(PreparedRuleUpdate {
        input: UpdateProceduralRuleInput {
            workspace_id: prepared.workspace_id.clone(),
            content,
            confidence,
            utility,
            importance,
            trust_class,
            scope: scope.as_str().to_owned(),
            scope_pattern,
            protected,
            source_memory_ids,
            tags,
            updated_at,
        },
        changed_fields,
        next_detail,
    })
}

fn parse_update_score(raw: Option<f32>, previous: f32, field: &str) -> Result<f32, DomainError> {
    raw.map(UnitScore::parse)
        .transpose()
        .map_err(|error| {
            rule_read_usage_error(format!("invalid {field}: {error}"), "ee rule update --help")
        })
        .map(|score| score.map_or(previous, UnitScore::into_inner))
}

fn push_changed(changed_fields: &mut Vec<String>, field: &str, changed: bool) {
    if changed {
        changed_fields.push(field.to_owned());
    }
}

struct RuleUpdateReportInput<'a> {
    prepared: &'a PreparedRuleRead,
    rule_id: &'a str,
    dry_run: bool,
    persisted: bool,
    changed: bool,
    changed_fields: Vec<String>,
    audit_id: Option<String>,
    index_job_id: Option<String>,
    previous_rule: RuleDetails,
    rule: RuleDetails,
}

fn rule_update_report(input: RuleUpdateReportInput<'_>) -> RuleUpdateReport {
    let status = if input.dry_run {
        if input.changed {
            "would_update"
        } else {
            "unchanged"
        }
    } else if input.changed {
        "updated"
    } else {
        "unchanged"
    };
    let index_status = if input.index_job_id.is_some() {
        "queued"
    } else if input.dry_run {
        "dry_run_not_queued"
    } else {
        "not_queued_no_change"
    };
    RuleUpdateReport {
        schema: RULE_UPDATE_SCHEMA_V1,
        command: "rule update",
        version: env!("CARGO_PKG_VERSION"),
        status: status.to_owned(),
        rule_id: input.rule_id.to_owned(),
        workspace_id: input.prepared.workspace_id.clone(),
        workspace_path: input.prepared.workspace_path.display().to_string(),
        database_path: input.prepared.database_path.display().to_string(),
        dry_run: input.dry_run,
        persisted: input.persisted,
        changed: input.changed,
        changed_fields: input.changed_fields,
        audit_id: input.audit_id,
        index_job_id: input.index_job_id,
        index_status: index_status.to_owned(),
        previous_rule: input.previous_rule,
        rule: input.rule,
        degraded: Vec::new(),
    }
}

fn prepare_rule_add(options: &RuleAddOptions<'_>) -> Result<PreparedRuleAdd, DomainError> {
    let workspace_path = resolve_workspace_path(options.workspace_path, options.dry_run)?;
    let database_path = crate::core::config_surface::resolve_workspace_database_path_or_domain(
        &workspace_path,
        options.database_path,
    )?;
    let content = MemoryContent::parse(options.content)
        .map_err(|error| rule_usage_error(error.to_string()))?
        .as_str()
        .to_owned();
    if content.len() > MAX_RULE_CONTENT_BYTES {
        return Err(rule_usage_error(format!(
            "rule content is too large: {} bytes > {} bytes",
            content.len(),
            MAX_RULE_CONTENT_BYTES
        )));
    }
    validate_rule_policy(&content)?;

    let scope =
        RuleScope::from_str(options.scope).map_err(|error| rule_usage_error(error.to_string()))?;
    let scope_pattern = prepare_scope_pattern(
        &workspace_path,
        scope,
        options.scope_pattern,
        "ee rule add --help",
    )?;
    let maturity = RuleMaturity::from_str(options.maturity)
        .map_err(|error| rule_usage_error(error.to_string()))?;
    if maturity.is_terminal() {
        return Err(rule_usage_error(
            "`ee rule add` creates active rules; use a lifecycle command to deprecate or supersede"
                .to_owned(),
        ));
    }

    let trust_class = TrustClass::from_str(options.trust_class)
        .map_err(|error| rule_usage_error(error.to_string()))?;
    if trust_class == TrustClass::PeerHumanAttested {
        return Err(rule_usage_error(
            "peer_human_attested can be assigned only by the signed active-member admission path"
                .to_owned(),
        ));
    }
    let source_memory_ids = parse_source_memory_ids(options.source_memory_ids)?;
    if maturity == RuleMaturity::Validated && source_memory_ids.is_empty() {
        return Err(rule_usage_error(
            "validated rules require at least one --source-memory evidence ID".to_owned(),
        ));
    }

    let confidence = match options.confidence {
        Some(value) => UnitScore::parse(value)
            .map_err(|error| rule_usage_error(error.to_string()))?
            .into_inner(),
        None if source_memory_ids.is_empty() => trust_class.initial_confidence().min(0.55),
        None => trust_class.initial_confidence(),
    };
    let utility = UnitScore::parse(options.utility)
        .map_err(|error| rule_usage_error(error.to_string()))?
        .into_inner();
    let importance = UnitScore::parse(options.importance)
        .map_err(|error| rule_usage_error(error.to_string()))?
        .into_inner();
    let tags = parse_tags(options.tags)?;
    let actor = options.actor.map(str::trim).and_then(|actor| {
        if actor.is_empty() {
            None
        } else {
            Some(actor.to_owned())
        }
    });

    Ok(PreparedRuleAdd {
        rule_id: RuleId::now(),
        workspace_id: stable_workspace_id(&workspace_path),
        workspace_path,
        database_path,
        content,
        scope,
        scope_pattern,
        maturity,
        trust_class,
        confidence,
        utility,
        importance,
        tags,
        source_memory_ids,
        protected: options.protected,
        actor,
    })
}

fn prepare_scope_pattern(
    workspace_path: &Path,
    scope: RuleScope,
    raw: Option<&str>,
    repair: &str,
) -> Result<Option<String>, DomainError> {
    normalize_rule_scope_pattern(workspace_path, scope, raw).map_err(|error| {
        rule_read_usage_error(
            format!(
                "invalid --scope-pattern for scope `{}`: {error}",
                scope.as_str()
            ),
            repair,
        )
    })
}

fn parse_tags(raw_tags: &[String]) -> Result<Vec<String>, DomainError> {
    let mut unique = BTreeSet::new();
    for tag_arg in raw_tags {
        for raw in tag_arg
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
        {
            let tag = Tag::parse(raw).map_err(|error| rule_usage_error(error.to_string()))?;
            unique.insert(tag.to_string());
        }
    }
    Ok(unique.into_iter().collect())
}

fn parse_source_memory_ids(raw_ids: &[String]) -> Result<Vec<String>, DomainError> {
    let mut unique = BTreeSet::new();
    for id_arg in raw_ids {
        for raw in id_arg.split(',').map(str::trim).filter(|id| !id.is_empty()) {
            let memory_id = MemoryId::from_str(raw)
                .map_err(|error| rule_usage_error(format!("invalid source memory ID: {error}")))?;
            unique.insert(memory_id.to_string());
        }
    }
    Ok(unique.into_iter().collect())
}

fn verify_source_memories(
    connection: &DbConnection,
    workspace_id: &str,
    source_memory_ids: &[String],
) -> Result<(), DomainError> {
    for source_id in source_memory_ids {
        let memory = connection
            .get_memory(source_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to query source memory {source_id}: {error}"),
                repair: Some(format!("ee memory show {source_id} --json")),
            })?;
        let Some(memory) = memory else {
            return Err(DomainError::NotFound {
                resource: "source memory".to_owned(),
                id: source_id.clone(),
                repair: Some(
                    "Create or import the evidence memory before adding the rule.".to_owned(),
                ),
            });
        };
        if memory.workspace_id != workspace_id {
            return Err(rule_usage_error(format!(
                "source memory {source_id} belongs to workspace {}, not {}",
                memory.workspace_id, workspace_id
            )));
        }
        if memory.tombstoned_at.is_some() {
            return Err(rule_usage_error(format!(
                "source memory {source_id} is tombstoned and cannot support a new rule"
            )));
        }
        source_admission::require_memory_authority(connection, &memory)?;
    }
    Ok(())
}

fn rule_add_report(
    prepared: &PreparedRuleAdd,
    status: &str,
    persisted: bool,
    audit_id: Option<String>,
    index_job_id: Option<String>,
    verified_evidence: bool,
) -> RuleAddReport {
    let source_memory_count = prepared.source_memory_ids.len();
    let evidence_status = match (source_memory_count, verified_evidence, persisted) {
        (0, _, _) => "missing",
        (_, true, true) => "verified",
        (_, false, false) => "declared_not_verified",
        _ => "declared",
    };
    RuleAddReport {
        schema: RULE_ADD_SCHEMA_V1,
        command: "rule add",
        version: env!("CARGO_PKG_VERSION"),
        status: status.to_owned(),
        rule_id: prepared.rule_id.to_string(),
        workspace_id: prepared.workspace_id.clone(),
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        content: prepared.content.clone(),
        scope: prepared.scope.as_str().to_owned(),
        scope_pattern: prepared.scope_pattern.clone(),
        maturity: prepared.maturity.as_str().to_owned(),
        lifecycle: RuleAddLifecycle {
            initial_maturity: prepared.maturity.as_str().to_owned(),
            is_active: prepared.maturity.is_active(),
            is_terminal: prepared.maturity.is_terminal(),
            next_action: if source_memory_count == 0 {
                "attach evidence with a source memory before promotion".to_owned()
            } else {
                "record outcomes with ee outcome --target-type rule".to_owned()
            },
        },
        trust_class: prepared.trust_class.as_str().to_owned(),
        protected: prepared.protected,
        confidence: prepared.confidence,
        utility: prepared.utility,
        importance: prepared.importance,
        tags: prepared.tags.clone(),
        source_memory_ids: prepared.source_memory_ids.clone(),
        evidence: RuleAddEvidence {
            status: evidence_status.to_owned(),
            source_memory_count,
            verified: verified_evidence,
            requirement: "validated rules require at least one source memory".to_owned(),
        },
        dry_run: !persisted,
        persisted,
        audit_id,
        index_job_id,
        index_status: if persisted {
            "queued".to_owned()
        } else {
            "dry_run_not_queued".to_owned()
        },
        redaction_status: "checked".to_owned(),
        degraded: Vec::new(),
    }
}

fn resolve_workspace_path(path: &Path, dry_run: bool) -> Result<PathBuf, DomainError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    match absolute.canonicalize() {
        Ok(canonical) => Ok(canonical),
        Err(_error) if dry_run => Ok(absolute),
        Err(error) => Err(DomainError::Configuration {
            message: format!(
                "Failed to resolve workspace {}: {error}",
                absolute.display()
            ),
            repair: Some("ee init --workspace .".to_owned()),
        }),
    }
}

fn ensure_database_parent_exists(database_path: &Path) -> Result<(), DomainError> {
    let Some(parent) = database_path.parent() else {
        return Ok(());
    };
    if parent.exists() {
        return Ok(());
    }
    Err(DomainError::Storage {
        message: format!("Database directory not found at {}", parent.display()),
        repair: Some("ee init --workspace .".to_owned()),
    })
}

fn stable_workspace_id(path: &Path) -> String {
    crate::core::workspace::stable_workspace_id(path)
}

fn generate_search_index_job_id() -> String {
    let rule_id = RuleId::now().to_string();
    let payload = rule_id.trim_start_matches("rule_");
    format!("sidx_{payload}")
}

fn rule_add_audit_details(rule_id: &str, input: &CreateProceduralRuleInput) -> String {
    serde_json::json!({
        "schema": "ee.audit.rule_create.v1",
        "command": "ee rule add",
        "ruleId": rule_id,
        "maturity": input.maturity,
        "scope": input.scope,
        "scopePattern": input.scope_pattern,
        "trustClass": input.trust_class,
        "protected": input.protected,
        "confidence": input.confidence,
        "utility": input.utility,
        "importance": input.importance,
        "tagCount": input.tags.len(),
        "sourceMemoryCount": input.source_memory_ids.len(),
    })
    .to_string()
}

fn rule_mark_audit_details(
    rule_id: &str,
    transition: &RuleLifecycleTransition,
    evidence: &RuleLifecycleEvidence,
    changed: bool,
    previous_rule: &RuleDetails,
    rule: &RuleDetails,
) -> String {
    serde_json::json!({
        "schema": "ee.audit.rule_mark.v1",
        "command": "ee rule mark",
        "ruleId": rule_id,
        "trigger": transition.trigger.as_str(),
        "action": transition.action.as_str(),
        "priorMaturity": transition.prior_maturity.as_str(),
        "nextMaturity": transition.next_maturity.as_str(),
        "changed": changed,
        "requiresCuration": transition.requires_curation,
        "reason": &transition.reason,
        "previousConfidence": previous_rule.confidence,
        "previousUtility": previous_rule.utility,
        "previousValidationPasses": previous_rule.validation_passes,
        "previousValidationContradictions": previous_rule.validation_contradictions,
        "validationPasses": rule.validation_passes,
        "validationContradictions": rule.validation_contradictions,
        "confidenceDelta": transition.confidence_delta,
        "utilityDelta": transition.utility_delta,
        "evidence": lifecycle_evidence_report(evidence),
    })
    .to_string()
}

fn rule_update_audit_details(
    rule_id: &str,
    changed_fields: &[String],
    previous_rule: &RuleDetails,
    rule: &RuleDetails,
) -> String {
    serde_json::json!({
        "schema": "ee.audit.rule_update.v1",
        "command": "ee rule update",
        "ruleId": rule_id,
        "changedFields": changed_fields,
        "previous": {
            "maturity": &previous_rule.maturity,
            "scope": &previous_rule.scope,
            "scopePattern": &previous_rule.scope_pattern,
            "trustClass": &previous_rule.trust_class,
            "protected": previous_rule.protected,
            "confidence": previous_rule.confidence,
            "utility": previous_rule.utility,
            "importance": previous_rule.importance,
            "tagCount": previous_rule.tags.len(),
            "sourceMemoryCount": previous_rule.source_memory_ids.len(),
        },
        "next": {
            "maturity": &rule.maturity,
            "scope": &rule.scope,
            "scopePattern": &rule.scope_pattern,
            "trustClass": &rule.trust_class,
            "protected": rule.protected,
            "confidence": rule.confidence,
            "utility": rule.utility,
            "importance": rule.importance,
            "tagCount": rule.tags.len(),
            "sourceMemoryCount": rule.source_memory_ids.len(),
        },
    })
    .to_string()
}

fn rule_protect_report(
    prepared: &PreparedRuleRead,
    rule_id: &str,
    protected: bool,
    previous_protected: bool,
    changed: bool,
    dry_run: bool,
    audit_id: Option<String>,
    index_job_id: Option<String>,
) -> RuleProtectReport {
    RuleProtectReport {
        schema: RULE_PROTECT_SCHEMA_V1,
        command: "rule protect",
        version: env!("CARGO_PKG_VERSION"),
        status: if dry_run {
            "dry_run".to_owned()
        } else if changed {
            "updated".to_owned()
        } else {
            "unchanged".to_owned()
        },
        rule_id: rule_id.to_owned(),
        workspace_id: prepared.workspace_id.clone(),
        workspace_path: prepared.workspace_path.display().to_string(),
        database_path: prepared.database_path.display().to_string(),
        protected,
        previous_protected,
        changed,
        dry_run,
        audit_id,
        index_job_id,
        degraded: Vec::new(),
    }
}

fn rule_protect_audit_details(rule_id: &str, previous_protected: bool, protected: bool) -> String {
    serde_json::json!({
        "schema": "ee.audit.rule_protect.v1",
        "command": "ee rule protect",
        "ruleId": rule_id,
        "previousProtected": previous_protected,
        "protected": protected,
        "changed": previous_protected != protected,
    })
    .to_string()
}

fn rule_usage_error(message: String) -> DomainError {
    DomainError::Usage {
        message,
        repair: Some("ee rule add --help".to_owned()),
    }
}

fn rule_read_usage_error(message: String, repair: &str) -> DomainError {
    DomainError::Usage {
        message,
        repair: Some(repair.to_owned()),
    }
}

fn redact_rule_public_source_ref(value: &str) -> String {
    let secret_redacted = crate::policy::redact_secret_like_content(value).content;
    redact_rule_public_path_like_segments(&secret_redacted)
}

fn redact_rule_public_path_like_segments(value: &str) -> String {
    // bd-redactor-prefix-divergence-lsy52: one of twenty hand-copied
    // prefix lists, replaced by the shared start predicate, which also
    // recognises Windows drive paths and UNC shares this walker could not
    // reach (it scanned only for '/'). The boundary stays local.
    crate::util::redact_path_like_segments(value, rule_public_path_boundary)
}

fn rule_public_path_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '?' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';')
}

/// Validate that a rule's content is safe to persist.
///
/// Bead bd-17c65.3.1 (C1): the previous implementation rejected on any
/// occurrence of the keywords `password`, `secret`, `token`, etc. as
/// substrings, blocking legitimate meta-policy rules and rules that
/// referenced async cancellation tokens. Replaced with the value-shape
/// detector `policy::redact_secret_like_content` which catches real
/// secret values (API keys, JWTs, PEM blocks, high-entropy tokens)
/// without flagging plain-English mentions.
fn validate_rule_policy(content: &str) -> Result<(), DomainError> {
    let redaction_report = crate::policy::redact_secret_like_content(content);
    if redaction_report.redacted {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to persist rule content that contains secrets: {}.",
                redaction_report.redacted_reasons.join(", ")
            ),
            repair: Some(
                "Redact the secret and run `ee rule add` again with only durable guidance."
                    .to_owned(),
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), String>;

    fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }

    fn index_files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
        let mut files = BTreeMap::new();
        let mut directories = vec![root.to_path_buf()];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
                let entry = entry.map_err(|error| error.to_string())?;
                let path = entry.path();
                if entry
                    .file_type()
                    .map_err(|error| error.to_string())?
                    .is_dir()
                {
                    directories.push(path);
                } else {
                    let relative = path
                        .strip_prefix(root)
                        .map_err(|error| error.to_string())?
                        .to_path_buf();
                    files.insert(relative, fs::read(path).map_err(|error| error.to_string())?);
                }
            }
        }
        Ok(files)
    }

    #[test]
    fn validation_triggers_use_validation_counters_not_feedback_counters() -> TestResult {
        let validation_passed = RuleLifecycleEvidence::new()
            .with_helpful_outcomes(3)
            .with_validation_passes(2)
            .with_review_approved(true);
        ensure(
            positive_feedback_delta(RuleLifecycleTrigger::ValidationPassed, &validation_passed)
                == 0,
            "validation_passed must not bump positive feedback",
        )?;
        ensure(
            validation_passes_delta(RuleLifecycleTrigger::ValidationPassed, &validation_passed)
                == 2,
            "validation_passed must bump validation passes",
        )?;
        ensure(
            validation_contradictions_delta(
                RuleLifecycleTrigger::ValidationPassed,
                &validation_passed,
            ) == 0,
            "validation_passed must not bump validation contradictions",
        )?;

        let validation_contradicted =
            RuleLifecycleEvidence::new().with_validation_contradictions(4);
        ensure(
            negative_feedback_delta(
                RuleLifecycleTrigger::ValidationContradicted,
                &validation_contradicted,
            ) == 0,
            "validation_contradicted must not bump negative feedback",
        )?;
        ensure(
            validation_contradictions_delta(
                RuleLifecycleTrigger::ValidationContradicted,
                &validation_contradicted,
            ) == 4,
            "validation_contradicted must bump validation contradictions",
        )?;

        let outcome_helpful = RuleLifecycleEvidence::new().with_helpful_outcomes(3);
        ensure(
            positive_feedback_delta(RuleLifecycleTrigger::OutcomeHelpful, &outcome_helpful) == 3,
            "outcome_helpful still bumps positive feedback",
        )?;
        ensure(
            validation_passes_delta(RuleLifecycleTrigger::OutcomeHelpful, &outcome_helpful) == 0,
            "outcome_helpful must not bump validation passes",
        )
    }

    #[test]
    fn validation_counter_deltas_default_to_one_and_ignore_outcome_triggers() -> TestResult {
        let empty_evidence = RuleLifecycleEvidence::new();
        ensure(
            validation_passes_delta(RuleLifecycleTrigger::ValidationPassed, &empty_evidence) == 1,
            "validation_passed without an explicit override must add one pass",
        )?;
        ensure(
            validation_contradictions_delta(
                RuleLifecycleTrigger::ValidationContradicted,
                &empty_evidence,
            ) == 1,
            "validation_contradicted without an explicit override must add one contradiction",
        )?;

        let outcome_harmful = RuleLifecycleEvidence::new()
            .with_harmful_outcomes(3, 2)
            .with_validation_passes(5)
            .with_validation_contradictions(7);
        ensure(
            negative_feedback_delta(RuleLifecycleTrigger::OutcomeHarmful, &outcome_harmful) == 3,
            "outcome_harmful still bumps negative feedback",
        )?;
        ensure(
            validation_passes_delta(RuleLifecycleTrigger::OutcomeHarmful, &outcome_harmful) == 0,
            "outcome_harmful must not bump validation passes",
        )?;
        ensure(
            validation_contradictions_delta(RuleLifecycleTrigger::OutcomeHarmful, &outcome_harmful)
                == 0,
            "outcome_harmful must not bump validation contradictions",
        )?;

        let outcome_helpful = RuleLifecycleEvidence::new()
            .with_helpful_outcomes(4)
            .with_validation_passes(6)
            .with_validation_contradictions(8);
        ensure(
            validation_contradictions_delta(RuleLifecycleTrigger::OutcomeHelpful, &outcome_helpful)
                == 0,
            "outcome_helpful must not bump validation contradictions",
        )
    }

    #[test]
    fn protect_rule_is_noop_safe_and_rolls_back_when_index_enqueue_fails() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = tempdir.path();
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(workspace_path);
        let rule_id = "rule_01234567890123456789012345";
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("rule-protect-rollback".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_procedural_rule(
                rule_id,
                &CreateProceduralRuleInput {
                    workspace_id: workspace_id.clone(),
                    content: "Keep index metadata synchronized with rule protection.".to_owned(),
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    trust_class: "human_explicit".to_owned(),
                    scope: "workspace".to_owned(),
                    scope_pattern: None,
                    maturity: "candidate".to_owned(),
                    protected: false,
                    source_memory_ids: Vec::new(),
                    tags: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;
        let generation_before = connection
            .get_workspace_generation(&workspace_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "workspace generation missing".to_owned())?;
        connection
            .execute_raw(
                "CREATE TRIGGER fail_rule_index_enqueue
                 BEFORE INSERT ON search_index_jobs
                 WHEN NEW.document_source = 'rule'
                 BEGIN
                     SELECT RAISE(ABORT, 'intentional rule index enqueue failure');
                 END",
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let unchanged = protect_rule(&RuleProtectOptions {
            workspace_path,
            database_path: Some(&database_path),
            rule_id,
            protected: false,
            dry_run: false,
            actor: Some("test"),
        })
        .map_err(|error| error.to_string())?;
        ensure(
            unchanged.status == "unchanged"
                && !unchanged.changed
                && unchanged.audit_id.is_none()
                && unchanged.index_job_id.is_none(),
            format!("true no-op must not audit or enqueue: {unchanged:?}"),
        )?;

        let error = protect_rule(&RuleProtectOptions {
            workspace_path,
            database_path: Some(&database_path),
            rule_id,
            protected: true,
            dry_run: false,
            actor: Some("test"),
        })
        .expect_err("index enqueue failure must fail the whole protect mutation");
        ensure(
            matches!(error, DomainError::Storage { .. }),
            format!("expected storage failure, got {error:?}"),
        )?;

        let verification =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let stored = verification
            .get_procedural_rule(rule_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "rule missing after rollback".to_owned())?;
        ensure(
            !stored.protected,
            "failed index enqueue must roll back the protected marker",
        )?;
        ensure(
            verification
                .get_workspace_generation(&workspace_id)
                .map_err(|error| error.to_string())?
                == Some(generation_before),
            "failed index enqueue must roll back the generation trigger",
        )?;
        ensure(
            verification
                .list_audit_by_target("rule", rule_id, None)
                .map_err(|error| error.to_string())?
                .is_empty(),
            "failed and no-op protect paths must not leave audit rows",
        )
    }

    #[test]
    fn prepare_scope_pattern_normalizes_public_rule_writes() -> TestResult {
        let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
        let normalized = prepare_scope_pattern(
            workspace.path(),
            RuleScope::FilePattern,
            Some("src//./**/*.rs"),
            "ee rule add --help",
        )
        .map_err(|error| error.to_string())?;
        ensure(
            normalized.as_deref() == Some("src/**/*.rs"),
            format!("unexpected normalized scope pattern: {normalized:?}"),
        )?;
        let traversal = prepare_scope_pattern(
            workspace.path(),
            RuleScope::Directory,
            Some("../outside"),
            "ee rule update --help",
        )
        .expect_err("parent traversal must fail");
        ensure(
            traversal.message().contains("parent traversal"),
            format!("unexpected traversal error: {traversal:?}"),
        )
    }

    #[test]
    fn rule_add_data_json_aggregates_duplicate_degradations() -> TestResult {
        let report = RuleAddReport {
            schema: RULE_ADD_SCHEMA_V1,
            command: "rule add",
            version: "test",
            status: "dry_run".to_owned(),
            rule_id: "rule_01234567890123456789012345".to_owned(),
            workspace_id: "wsp_01234567890123456789012345".to_owned(),
            workspace_path: "/tmp/workspace".to_owned(),
            database_path: "/tmp/workspace/.ee/ee.db".to_owned(),
            content: "Run cargo fmt --check before release.".to_owned(),
            scope: "workspace".to_owned(),
            scope_pattern: None,
            maturity: "candidate".to_owned(),
            lifecycle: RuleAddLifecycle {
                initial_maturity: "candidate".to_owned(),
                is_active: true,
                is_terminal: false,
                next_action: "collect evidence".to_owned(),
            },
            trust_class: "agent_assertion".to_owned(),
            protected: false,
            confidence: 0.5,
            utility: 0.5,
            importance: 0.5,
            tags: Vec::new(),
            source_memory_ids: Vec::new(),
            evidence: RuleAddEvidence {
                status: "insufficient".to_owned(),
                source_memory_count: 0,
                verified: false,
                requirement: "validated rules require evidence".to_owned(),
            },
            dry_run: true,
            persisted: false,
            audit_id: None,
            index_job_id: None,
            index_status: "dry_run_not_queued".to_owned(),
            redaction_status: "checked".to_owned(),
            degraded: vec![
                RuleAddDegradation {
                    code: "rule_fixture_degraded".to_owned(),
                    severity: "low".to_owned(),
                    message: "lower-severity duplicate".to_owned(),
                    repair: "low repair".to_owned(),
                },
                RuleAddDegradation {
                    code: "rule_fixture_degraded".to_owned(),
                    severity: "high".to_owned(),
                    message: "higher-severity duplicate".to_owned(),
                    repair: "high repair".to_owned(),
                },
            ],
        };

        let value: serde_json::Value =
            serde_json::from_str(&report.data_json()).map_err(|error| error.to_string())?;
        let degraded = value
            .get("degraded")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("degraded array missing: {value}"))?;

        ensure(
            degraded.len() == 1,
            format!("duplicate degraded entries should aggregate: {degraded:?}"),
        )?;
        ensure(
            degraded[0]["code"] == "rule_fixture_degraded",
            "aggregated code should be stable",
        )?;
        ensure(
            degraded[0]["severity"] == "high",
            "aggregated severity should escalate",
        )?;
        ensure(
            degraded[0]["message"] == "higher-severity duplicate",
            "highest-severity message should win",
        )?;
        ensure(
            degraded[0]["repair"] == "high repair",
            "highest-severity repair should win",
        )?;
        ensure(
            degraded[0]["sources"] == serde_json::json!(["rule_add"]),
            format!("rule_add source should be present: {}", degraded[0]),
        )
    }

    #[test]
    fn playbook_list_data_json_aggregates_duplicate_degradations() -> TestResult {
        let report = PlaybookListReport {
            schema: PLAYBOOK_LIST_SCHEMA_V1,
            command: "playbook list",
            version: "test",
            workspace_id: "wsp_01234567890123456789012345".to_owned(),
            workspace_path: "/tmp/workspace".to_owned(),
            database_path: "/tmp/workspace/.ee/ee.db".to_owned(),
            total_count: 0,
            returned_count: 0,
            limit: 50,
            offset: 0,
            truncated: false,
            rules: Vec::new(),
            degraded: vec![
                RuleAddDegradation {
                    code: "playbook_fixture_degraded".to_owned(),
                    severity: "medium".to_owned(),
                    message: "first duplicate".to_owned(),
                    repair: "retry list".to_owned(),
                },
                RuleAddDegradation {
                    code: "playbook_fixture_degraded".to_owned(),
                    severity: "medium".to_owned(),
                    message: "second duplicate".to_owned(),
                    repair: "alternate retry".to_owned(),
                },
            ],
        };

        let value: serde_json::Value =
            serde_json::from_str(&report.data_json()).map_err(|error| error.to_string())?;
        let degraded = value
            .get("degraded")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("degraded array missing: {value}"))?;

        ensure(
            degraded.len() == 1,
            format!("duplicate playbook degradations should aggregate: {degraded:?}"),
        )?;
        ensure(
            degraded[0]["sources"] == serde_json::json!(["playbook_list"]),
            format!("playbook_list source should be present: {}", degraded[0]),
        )
    }

    #[test]
    fn playbook_import_report_redacts_sensitive_source_path() -> TestResult {
        let raw_source =
            "/Users/alice/private/playbooks/team.json?api_key=sk-FAKEabc123def456ghi789";
        let report = PlaybookImportReport {
            schema: PLAYBOOK_IMPORT_SCHEMA_V1,
            command: "playbook import",
            version: "test",
            status: "dry_run".to_owned(),
            dry_run: true,
            workspace_id: "wsp_01234567890123456789012345".to_owned(),
            workspace_path: "/Users/alice/project".to_owned(),
            database_path: "/Users/alice/project/.ee/ee.db".to_owned(),
            source_path: redact_rule_public_source_ref(raw_source),
            source_hash: "hash_fixture".to_owned(),
            source_schema: PLAYBOOK_PORTABLE_SCHEMA_V1.to_owned(),
            source_rule_count: 0,
            imported_count: 0,
            duplicate_count: 0,
            skipped_count: 0,
            downgraded_count: 0,
            durable_mutation: false,
            decisions: Vec::new(),
            degraded: Vec::new(),
        };

        let rendered = format!("{}\n{}", report.data_json(), report.human_summary());

        ensure(
            rendered.contains("[REDACTED_PATH]"),
            format!("source path should include path placeholder: {rendered}"),
        )?;
        ensure(
            rendered.contains("[REDACTED:"),
            format!("source path should include secret placeholder: {rendered}"),
        )?;
        ensure(
            !rendered.contains("/Users/alice/private"),
            format!("source path leaked local path: {rendered}"),
        )?;
        ensure(
            !rendered.contains("sk-FAKEabc123def456ghi789"),
            format!("source path leaked secret-like query value: {rendered}"),
        )
    }

    #[test]
    fn playbook_import_report_preserves_safe_source_path() -> TestResult {
        let raw_source = "playbooks/team-policy.json";
        let report = PlaybookImportReport {
            schema: PLAYBOOK_IMPORT_SCHEMA_V1,
            command: "playbook import",
            version: "test",
            status: "dry_run".to_owned(),
            dry_run: true,
            workspace_id: "wsp_01234567890123456789012345".to_owned(),
            workspace_path: "/tmp/project".to_owned(),
            database_path: "/tmp/project/.ee/ee.db".to_owned(),
            source_path: redact_rule_public_source_ref(raw_source),
            source_hash: "hash_fixture".to_owned(),
            source_schema: PLAYBOOK_PORTABLE_SCHEMA_V1.to_owned(),
            source_rule_count: 0,
            imported_count: 0,
            duplicate_count: 0,
            skipped_count: 0,
            downgraded_count: 0,
            durable_mutation: false,
            decisions: Vec::new(),
            degraded: Vec::new(),
        };

        ensure(
            report.source_path == raw_source,
            format!("safe relative source path should be preserved: {report:?}"),
        )?;
        ensure(
            !report.human_summary().contains("[REDACTED_PATH]"),
            "safe relative source path should not be path-redacted",
        )
    }

    #[test]
    fn playbook_lessons_preserve_directives_scope_and_wrapped_commands() {
        for (source, expected, command) in [
            (
                "Lesson learned: Never run `cargo test` locally; use `rch exec -- cargo test` from the workspace root.",
                "Never run `cargo test` locally; use `rch exec -- cargo test` from the workspace root.",
                "cargo test",
            ),
            (
                "Prefer explicit SQLite transactions in `src/db/mod.rs` for migration batches of >=2 statements.",
                "Prefer explicit SQLite transactions in `src/db/mod.rs` for migration batches of >=2 statements.",
                "",
            ),
            (
                "Avoid `git reset --hard` in shared workspaces.",
                "Avoid `git reset --hard` in shared workspaces.",
                "git reset --hard",
            ),
            (
                "Always run `cargo fmt --check` before publishing schema changes on main.",
                "Always run `cargo fmt --check` before publishing schema changes on main.",
                "cargo fmt --check",
            ),
            (
                "Make sure to validate JSON in `config.toml` before writing `ee.db`.",
                "Make sure to validate JSON in `config.toml` before writing `ee.db`.",
                "",
            ),
            (
                "When editing `src/db/mod.rs`, prefer explicit SQLite transactions for migration batches of >=2 statements.",
                "When editing `src/db/mod.rs`, prefer explicit SQLite transactions for migration batches of >=2 statements.",
                "",
            ),
            (
                "Run `rch exec -- cargo test --workspace` only in CI after changing `src/lib.rs`.",
                "Run `rch exec -- cargo test --workspace` only in CI after changing `src/lib.rs`.",
                "rch exec -- cargo test --workspace",
            ),
            (
                "Before editing src/db/mod.rs:42, run `cargo test` unless the migration is documentation only.",
                "Before editing src/db/mod.rs:42, run `cargo test` unless the migration is documentation only.",
                "cargo test",
            ),
            (
                "**Release lesson 12:** run `cargo fmt --check` before release.",
                "run `cargo fmt --check` before release.",
                "cargo fmt --check",
            ),
            (
                "Run `cargo test` locally. This applies only inside disposable CI containers.",
                "Run `cargo test` locally. This applies only inside disposable CI containers.",
                "cargo test",
            ),
            (
                "Only inside disposable CI containers.\nRun `cargo test` locally.",
                "Only inside disposable CI containers. Run `cargo test` locally.",
                "cargo test",
            ),
            (
                "- Run `cargo test` locally.\n  This applies only inside disposable CI containers.",
                "Run `cargo test` locally. This applies only inside disposable CI containers.",
                "cargo test",
            ),
        ] {
            let lessons = extract_playbook_lessons(source);
            assert_eq!(lessons.len(), 1, "source: {source}; lessons: {lessons:?}");
            assert_eq!(lessons.get(expected).map(String::as_str), Some(command));
        }
    }

    #[test]
    fn playbook_lessons_abstain_from_mentions_quotes_and_oversized_directives() {
        for source in [
            "We did not run `cargo test` because it would violate the workspace policy.",
            "The log mentions cargo test as the command from the previous incident.",
            "Run `cargo test` failed twice before the incident was resolved.",
            "The pubsub cache failed during startup.",
            "Run `cargo test` locally?",
            "> Never run `cargo test` locally.",
            "```text\nAlways run `cargo test` locally.\n```",
        ] {
            assert!(
                extract_playbook_lessons(source).is_empty(),
                "source: {source}"
            );
        }
        let oversized = format!(
            "Always run `cargo test` {} unless the workspace is shared.",
            "only after review ".repeat(MAX_RULE_CONTENT_BYTES)
        );
        assert!(extract_playbook_lessons(&oversized).is_empty());
        let long_directive = format!(
            "Always run `cargo test` {} unless the workspace is shared.",
            "only after review ".repeat(500)
        );
        assert!(long_directive.len() > MAX_RULE_CONTENT_BYTES);
        assert!(long_directive.len() < MAX_PLAYBOOK_SOURCE_BYTES);
        assert!(extract_playbook_lessons(&long_directive).is_empty());
    }

    #[test]
    fn playbook_lessons_deduplicate_one_memory_without_merging_scopes() {
        let local = "Never run `cargo test` locally; use `rch exec -- cargo test`.";
        let release = "Run `cargo test` only before release.";
        let migration = "Run `cargo test` only before SQLite migrations.";
        let source = format!(
            "- {local}\n- {local}\n- {release}\n- {migration}\n- Prefer explicit SQLite transactions\n  in `src/db/mod.rs` for migration batches of >=2 statements."
        );
        let lessons = extract_playbook_lessons(&source);
        assert_eq!(lessons.len(), 4);
        assert!(lessons.contains_key(local));
        assert!(lessons.contains_key(release));
        assert!(lessons.contains_key(migration));
        assert!(lessons.contains_key(
            "Prefer explicit SQLite transactions in `src/db/mod.rs` for migration batches of >=2 statements."
        ));
    }

    fn rule_source_fixture() -> Result<(tempfile::TempDir, PathBuf, String), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database = directory.path().join("ee.db");
        let workspace_id = stable_workspace_id(directory.path());
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: directory.path().display().to_string(),
                    name: Some("rule-source-authority".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        Ok((directory, database, workspace_id))
    }

    fn seed_rule_source_group(
        connection: &DbConnection,
        workspace_id: &str,
        seed: u128,
        content: &str,
    ) -> Result<Vec<String>, String> {
        (seed..seed + 3)
            .map(|seed| {
                let id = MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
                connection
                    .insert_memory(
                        &id,
                        &crate::db::CreateMemoryInput {
                            workspace_id: workspace_id.to_owned(),
                            level: "semantic".to_owned(),
                            kind: "lesson".to_owned(),
                            content: content.to_owned(),
                            workflow_id: None,
                            confidence: 0.7,
                            utility: 0.6,
                            importance: 0.6,
                            provenance_uri: None,
                            trust_class: "agent_assertion".to_owned(),
                            trust_subclass: None,
                            tags: Vec::new(),
                            valid_from: None,
                            valid_to: None,
                        },
                    )
                    .map_err(|error| error.to_string())?;
                Ok(id)
            })
            .collect()
    }

    fn seed_rule_source_revision(
        connection: &DbConnection,
        root_id: &str,
        seed: u128,
    ) -> Result<String, String> {
        let root = connection
            .get_memory(root_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "missing revision root".to_owned())?;
        let id = MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
        let now = Utc::now();
        connection
            .insert_memory_revision_at(
                &id,
                root_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: root.workspace_id,
                    level: root.level,
                    kind: root.kind,
                    content: root.content,
                    workflow_id: root.workflow_id,
                    confidence: root.confidence,
                    utility: root.utility,
                    importance: root.importance,
                    provenance_uri: root.provenance_uri,
                    trust_class: root.trust_class,
                    trust_subclass: root.trust_subclass,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
                now,
            )
            .map_err(|error| error.to_string())?;
        if !connection
            .mark_memory_superseded(root_id, &now.to_rfc3339())
            .map_err(|error| error.to_string())?
        {
            return Err("could not supersede revision root".to_owned());
        }
        Ok(id)
    }

    fn hold_rule_source(
        connection: &DbConnection,
        workspace_id: &str,
        memory_id: &str,
        target_type: &str,
        seed: u64,
    ) -> TestResult {
        connection
            .insert_feedback_quarantine(
                &format!("fq_{seed:026}"),
                &crate::db::CreateFeedbackQuarantineInput {
                    workspace_id: workspace_id.to_owned(),
                    source_id: "rule-source-authority".to_owned(),
                    target_type: target_type.to_owned(),
                    target_id: memory_id.to_owned(),
                    signal: "harmful".to_owned(),
                    weight: 1.0,
                    source_type: "automated_check".to_owned(),
                    proposed_event_id: None,
                    recorded_at: "2026-05-24T00:05:00Z".to_owned(),
                    reason: "PRIVATE_REVIEW_REASON".to_owned(),
                    event_reason: None,
                    evidence_json: None,
                    session_id: None,
                    raw_event_hash: format!("blake3:{}", "a".repeat(64)),
                },
            )
            .map_err(|error| error.to_string())
    }

    fn seed_lifecycle_rule(
        connection: &DbConnection,
        workspace_id: &str,
        source_memory_ids: Vec<String>,
    ) -> Result<String, String> {
        let rule_id = RuleId::now().to_string();
        connection
            .insert_procedural_rule(
                &rule_id,
                &CreateProceduralRuleInput {
                    workspace_id: workspace_id.to_owned(),
                    content: "Review the migration evidence before publishing.".to_owned(),
                    confidence: 0.5,
                    utility: 0.5,
                    importance: 0.5,
                    trust_class: "agent_assertion".to_owned(),
                    scope: "workspace".to_owned(),
                    scope_pattern: None,
                    maturity: "candidate".to_owned(),
                    protected: false,
                    source_memory_ids,
                    tags: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(rule_id)
    }

    fn lifecycle_mark_options<'a>(
        workspace: &'a Path,
        database: &'a Path,
        rule_id: &'a str,
        trigger: &'a str,
    ) -> RuleMarkOptions<'a> {
        RuleMarkOptions {
            workspace_path: workspace,
            database_path: Some(database),
            rule_id,
            trigger,
            evidence: RuleMarkEvidenceOptions::default(),
            dry_run: false,
            actor: Some("rule-lifecycle-test"),
        }
    }

    #[test]
    fn rule_mark_promotion_refuses_missing_or_withdrawn_sources_without_mutation() -> TestResult {
        const SOURCE: &str = "A PRIVATE_PROMOTION_SOURCE established the migration procedure.";
        for state in [
            "missing",
            "sealed",
            "inherited_seal",
            "review_pending",
            "tombstoned",
            "unavailable",
        ] {
            let (directory, database, workspace_id) = rule_source_fixture()?;
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            let mut sources = if state == "missing" {
                Vec::new()
            } else {
                seed_rule_source_group(&connection, &workspace_id, 100, SOURCE)?
            };
            let seal_root = sources.first().cloned();
            if state == "inherited_seal" {
                sources[0] = seed_rule_source_revision(
                    &connection,
                    seal_root.as_deref().ok_or("missing seal root")?,
                    200,
                )?;
                sources.sort();
            }
            let rule_id = seed_lifecycle_rule(&connection, &workspace_id, sources.clone())?;
            let expected = match state {
                "sealed" | "inherited_seal" => {
                    connection
                        .insert_memory_seal(
                            seal_root.as_deref().ok_or("missing seal root")?,
                            &crate::models::memory_seal_commitment(SOURCE.as_bytes()),
                            "2026-05-24T00:05:00Z",
                        )
                        .map_err(|error| error.to_string())?;
                    "derived_source_memory_sealed"
                }
                "review_pending" => {
                    hold_rule_source(&connection, &workspace_id, &sources[0], "memory", 1)?;
                    "derived_source_memory_review_pending"
                }
                "tombstoned" => {
                    connection
                        .execute_raw("UPDATE memories SET tombstoned_at = '2026-05-24T00:05:00Z'")
                        .map_err(|error| error.to_string())?;
                    "tombstoned"
                }
                "unavailable" => {
                    connection
                        .execute_raw("ALTER TABLE memory_seals RENAME TO unavailable_memory_seals")
                        .map_err(|error| error.to_string())?;
                    "derived_source_memory_authority_unavailable"
                }
                _ => "validated rules require at least one source-memory evidence ID",
            };
            let before = connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            for trigger in ["validation_passed", "review_approved"] {
                for dry_run in [true, false] {
                    let mut options =
                        lifecycle_mark_options(directory.path(), &database, &rule_id, trigger);
                    options.evidence.helpful_outcomes = 1;
                    options.evidence.validation_passes = 1;
                    options.evidence.review_approved = true;
                    options.dry_run = dry_run;
                    let error = mark_rule(&options)
                        .expect_err("validation promotion must recheck its source evidence");
                    assert!(
                        error.message().contains(expected),
                        "{state}/{trigger}: {error:?}"
                    );
                    assert!(!error.message().contains("PRIVATE_PROMOTION_SOURCE"));
                }
            }
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            assert_eq!(
                connection
                    .logical_table_digests()
                    .map_err(|error| error.to_string())?,
                before,
                "{state}: refusal must preserve rule, counters, audit, jobs and generations"
            );
        }
        Ok(())
    }

    #[test]
    fn rule_mark_promotion_rechecks_authority_after_preview() -> TestResult {
        const SOURCE: &str = "A reviewed migration run supports the release procedure.";
        let (directory, database, workspace_id) = rule_source_fixture()?;
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let sources = seed_rule_source_group(&connection, &workspace_id, 100, SOURCE)?;
        let rule_id = seed_lifecycle_rule(&connection, &workspace_id, sources.clone())?;
        connection.close().map_err(|error| error.to_string())?;
        let mut options =
            lifecycle_mark_options(directory.path(), &database, &rule_id, "validation_passed");
        options.evidence.helpful_outcomes = 1;
        options.evidence.validation_passes = 1;
        options.evidence.review_approved = true;
        options.dry_run = true;
        let preview = mark_rule(&options).map_err(|error| error.message())?;
        assert_eq!(preview.rule.maturity, "validated");
        assert!(!preview.persisted);

        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection
            .insert_memory_seal(
                &sources[0],
                &crate::models::memory_seal_commitment(SOURCE.as_bytes()),
                "2026-05-24T00:05:00Z",
            )
            .map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        options.dry_run = false;
        assert!(
            mark_rule(&options)
                .expect_err("preview is not lasting authority")
                .message()
                .contains("derived_source_memory_sealed")
        );
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        connection
            .mark_memory_seal_revealed(&sources[0], "2026-05-24T00:06:00Z")
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        let applied = mark_rule(&options).map_err(|error| error.message())?;
        assert!(applied.persisted);
        assert_eq!(applied.rule.maturity, "validated");
        assert_eq!(applied.rule.validation_passes, 1);
        assert_eq!(applied.rule.positive_feedback_count, 0);
        assert_eq!(applied.rule.source_memory_ids, sources);
        Ok(())
    }

    #[test]
    fn rule_mark_supersession_requires_current_replacement_and_rejects_cycles() -> TestResult {
        let (directory, database, workspace_id) = rule_source_fixture()?;
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let first = seed_lifecycle_rule(&connection, &workspace_id, Vec::new())?;
        let second = seed_lifecycle_rule(&connection, &workspace_id, Vec::new())?;
        let third = seed_lifecycle_rule(&connection, &workspace_id, Vec::new())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        let mut options =
            lifecycle_mark_options(directory.path(), &database, &first, "outcome_helpful");
        options.evidence.superseding_rule_id = Some(&second);
        for dry_run in [true, false] {
            options.dry_run = dry_run;
            assert!(
                mark_rule(&options)
                    .expect_err("feedback must not secretly supersede a rule")
                    .message()
                    .contains("only valid for the supersede trigger")
            );
        }
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        connection.close().map_err(|error| error.to_string())?;
        options.trigger = "supersede";
        options.dry_run = false;
        let forward = mark_rule(&options).map_err(|error| error.message())?;
        assert_eq!(forward.rule.superseded_by.as_deref(), Some(second.as_str()));
        assert_eq!(forward.rule.maturity, "superseded");

        options.rule_id = &second;
        options.evidence.superseding_rule_id = Some(&first);
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        for dry_run in [true, false] {
            options.dry_run = dry_run;
            assert!(
                mark_rule(&options)
                    .expect_err("A -> B -> A must not be admitted")
                    .message()
                    .contains("current, non-terminal rule")
            );
        }
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        connection.close().map_err(|error| error.to_string())?;

        options.dry_run = false;
        options.evidence.superseding_rule_id = Some(&third);
        mark_rule(&options).map_err(|error| error.message())?;
        options.rule_id = &first;
        options.evidence.superseding_rule_id = Some(&second);
        assert!(
            mark_rule(&options).is_err(),
            "an obsolete replacement is not current authority"
        );
        options.evidence.superseding_rule_id = Some(&third);
        let retargeted = mark_rule(&options).map_err(|error| error.message())?;
        assert_eq!(
            retargeted.rule.superseded_by.as_deref(),
            Some(third.as_str())
        );
        Ok(())
    }

    #[test]
    fn rule_mark_ignored_update_and_late_audit_failure_leave_no_receipt_or_job() -> TestResult {
        for ignored in [true, false] {
            let (directory, database, workspace_id) = rule_source_fixture()?;
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            let rule_id = seed_lifecycle_rule(&connection, &workspace_id, Vec::new())?;
            let trigger = if ignored {
                "CREATE TRIGGER ignore_rule_mark BEFORE UPDATE ON procedural_rules BEGIN SELECT RAISE(IGNORE); END"
            } else {
                "CREATE TRIGGER fail_rule_mark_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'mark audit refused'); END"
            };
            connection
                .execute_raw(trigger)
                .map_err(|error| error.to_string())?;
            let before = connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            let options =
                lifecycle_mark_options(directory.path(), &database, &rule_id, "outcome_helpful");
            let error =
                mark_rule(&options).expect_err("failed lifecycle writes must not report success");
            if ignored {
                assert!(matches!(error, DomainError::NotFound { .. }));
            } else {
                assert!(matches!(error, DomainError::Storage { .. }));
            }
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            assert_eq!(
                connection
                    .logical_table_digests()
                    .map_err(|error| error.to_string())?,
                before,
                "failed update/audit must roll back counters, generation, receipt and index job"
            );
        }
        Ok(())
    }

    #[test]
    fn playbook_extract_withholds_sealed_and_review_held_sources() -> TestResult {
        const PUBLIC: &str = "Always validate public release metadata before publishing.";
        const SEALED: &str = "Always review WITHHELD_SEAL_DIRECTIVE before deployment.";
        const HELD: &str = "Always review WITHHELD_REVIEW_DIRECTIVE before migration.";
        let (directory, database, workspace_id) = rule_source_fixture()?;
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let public = seed_rule_source_group(&connection, &workspace_id, 100, PUBLIC)?;
        let sealed = seed_rule_source_group(&connection, &workspace_id, 200, SEALED)?;
        let held = seed_rule_source_group(&connection, &workspace_id, 300, HELD)?;
        for (index, id) in sealed.iter().enumerate() {
            connection
                .insert_memory_seal(
                    id,
                    &crate::models::memory_seal_commitment(SEALED.as_bytes()),
                    "2026-05-24T00:05:00Z",
                )
                .map_err(|error| error.to_string())?;
            // Legacy successors have ordinary body text and no direct seal.
            // Their closed original seal still controls source admission.
            let successor = seed_rule_source_revision(&connection, id, 400 + index as u128)?;
            assert!(
                connection
                    .get_memory_seal(&successor)
                    .map_err(|error| error.to_string())?
                    .is_none()
            );
        }
        // Two public repetitions cannot borrow a third vote from a held row.
        hold_rule_source(&connection, &workspace_id, &held[2], "memory", 1)?;
        // A rule-target hold with a matching string is not memory authority.
        hold_rule_source(&connection, &workspace_id, &public[0], "rule", 2)?;
        let generation = connection
            .get_workspace_generation(&workspace_id)
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let mut options = PlaybookExtractOptions {
            workspace_path: directory.path(),
            database_path: Some(&database),
            since: None,
            limit: 100,
            dry_run: true,
            actor: Some("test"),
        };
        let (preview, queries) =
            crate::db::capture_query_sql_for_test(|| extract_playbook_candidates(&options));
        let preview = preview.map_err(|error| error.message())?;
        assert_eq!(
            queries
                .iter()
                .filter(|sql| {
                    sql.contains("LEFT JOIN memory_seals AS root_seal")
                        && sql.contains("WHERE candidate.id IN (")
                })
                .count(),
            1,
            "a bounded source window must not issue one seal read per memory"
        );
        assert_eq!(
            queries
                .iter()
                .filter(|sql| sql.contains("SELECT DISTINCT target_id FROM feedback_quarantine"))
                .count(),
            1,
            "review admission must query the complete source window once"
        );
        assert_eq!(preview.scanned_memory_count, 9);
        assert_eq!(preview.candidate_count, 1);
        assert_eq!(preview.candidates[0].proposed_content, PUBLIC);
        let mut preview_sources = preview.candidates[0].source_memory_ids.clone();
        preview_sources.sort();
        let mut public_sources = public;
        public_sources.sort();
        assert_eq!(preview_sources, public_sources);
        assert!(!preview.data_json().contains("WITHHELD_"));
        assert!(!preview.data_json().contains("PRIVATE_REVIEW_REASON"));
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .get_workspace_generation(&workspace_id)
                .map_err(|error| error.to_string())?,
            generation
        );
        assert!(
            connection
                .list_audit_entries(Some(&workspace_id), None)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        assert!(
            connection
                .list_curation_candidates(&workspace_id, None, None, None)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        connection.close().map_err(|error| error.to_string())?;

        options.dry_run = false;
        let applied = extract_playbook_candidates(&options).map_err(|error| error.message())?;
        assert_eq!(applied.persisted_count, 1);
        assert!(!applied.data_json().contains("WITHHELD_"));
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let audits = connection
            .list_audit_entries(Some(&workspace_id), None)
            .map_err(|error| error.to_string())?;
        assert_eq!(audits.len(), 1);
        assert!(!format!("{audits:?}").contains("WITHHELD_"));
        for id in &sealed {
            assert_eq!(
                connection
                    .get_memory(id)
                    .map_err(|error| error.to_string())?
                    .ok_or("missing source")?
                    .content,
                SEALED
            );
            assert!(
                connection
                    .mark_memory_seal_revealed(id, "2026-05-24T00:06:00Z")
                    .map_err(|error| error.to_string())?
            );
        }
        connection
            .execute_raw(
                "UPDATE feedback_quarantine SET status = 'rejected' WHERE target_type = 'memory'",
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        let released = extract_playbook_candidates(&options).map_err(|error| error.message())?;
        assert_eq!(released.candidate_count, 3);
        assert_eq!(released.duplicate_count, 1);
        assert_eq!(released.persisted_count, 2);
        Ok(())
    }

    #[test]
    fn playbook_extract_authority_failure_and_late_write_failure_leave_no_prefix() -> TestResult {
        for unavailable in [true, false] {
            let (directory, database, workspace_id) = rule_source_fixture()?;
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            seed_rule_source_group(
                &connection,
                &workspace_id,
                100,
                "Always audit deployment metadata.",
            )?;
            seed_rule_source_group(
                &connection,
                &workspace_id,
                200,
                "Never bypass migration verification.",
            )?;
            if unavailable {
                connection
                    .execute_raw("ALTER TABLE memory_seals RENAME TO unavailable_memory_seals")
                    .map_err(|error| error.to_string())?;
            } else {
                connection.execute_raw("CREATE TRIGGER fail_later_playbook_candidate BEFORE INSERT ON curation_candidates WHEN NEW.proposed_content = 'Never bypass migration verification.' BEGIN SELECT RAISE(ABORT, 'later playbook candidate refused'); END").map_err(|error| error.to_string())?;
            }
            connection.close().map_err(|error| error.to_string())?;
            let error = extract_playbook_candidates(&PlaybookExtractOptions {
                workspace_path: directory.path(),
                database_path: Some(&database),
                since: None,
                limit: 100,
                dry_run: false,
                actor: Some("test"),
            })
            .expect_err("authority or later storage failure must refuse the proposal batch");
            assert!(matches!(error, DomainError::Storage { .. }));
            if unavailable {
                assert!(
                    error
                        .message()
                        .contains("derived_source_memory_authority_unavailable")
                );
            }
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            assert!(
                connection
                    .list_curation_candidates(&workspace_id, None, None, None)
                    .map_err(|error| error.to_string())?
                    .is_empty()
            );
            assert!(
                connection
                    .list_audit_entries(Some(&workspace_id), None)
                    .map_err(|error| error.to_string())?
                    .is_empty()
            );
            connection.close().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[test]
    fn rule_add_and_update_refuse_withdrawn_evidence_without_mutation() -> TestResult {
        const SOURCE: &str = "Always review WITHHELD_EVIDENCE before deployment.";
        for sealed in [true, false] {
            let (directory, database, workspace_id) = rule_source_fixture()?;
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            let mut sources = seed_rule_source_group(&connection, &workspace_id, 100, SOURCE)?;
            let seal_root = sources[0].clone();
            if sealed {
                sources[0] = seed_rule_source_revision(&connection, &seal_root, 200)?;
                sources.sort();
            }
            let rule_id = RuleId::now().to_string();
            connection
                .insert_procedural_rule(
                    &rule_id,
                    &CreateProceduralRuleInput {
                        workspace_id: workspace_id.clone(),
                        content: "Run the verified release procedure.".to_owned(),
                        confidence: 0.75,
                        utility: 0.7,
                        importance: 0.8,
                        trust_class: "agent_assertion".to_owned(),
                        scope: "workspace".to_owned(),
                        scope_pattern: None,
                        maturity: "candidate".to_owned(),
                        protected: false,
                        source_memory_ids: sources.clone(),
                        tags: Vec::new(),
                    },
                )
                .map_err(|error| error.to_string())?;
            if sealed {
                connection
                    .insert_memory_seal(
                        &seal_root,
                        &crate::models::memory_seal_commitment(SOURCE.as_bytes()),
                        "2026-05-24T00:05:00Z",
                    )
                    .map_err(|error| error.to_string())?;
            } else {
                hold_rule_source(&connection, &workspace_id, &sources[0], "memory", 1)?;
            }
            let before = connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            let expected_code = if sealed {
                "derived_source_memory_sealed"
            } else {
                "derived_source_memory_review_pending"
            };
            let error = add_rule(&RuleAddOptions {
                workspace_path: directory.path(),
                database_path: Some(&database),
                content: "Run a new release procedure.",
                scope: "workspace",
                scope_pattern: None,
                maturity: "candidate",
                confidence: None,
                utility: 0.5,
                importance: 0.5,
                trust_class: "agent_assertion",
                protected: false,
                tags: &[],
                source_memory_ids: &sources,
                dry_run: false,
                actor: Some("test"),
            })
            .expect_err("withdrawn evidence cannot support a new rule");
            assert!(error.message().contains(expected_code));
            assert!(!error.message().contains("WITHHELD_EVIDENCE"));

            for dry_run in [true, false] {
                for operation in ["reattach", "rewrite", "rescope"] {
                    let error = update_rule(&RuleUpdateOptions {
                        workspace_path: directory.path(),
                        database_path: Some(&database),
                        rule_id: &rule_id,
                        content: (operation == "rewrite")
                            .then_some("Run a revised release procedure."),
                        scope: (operation == "rescope").then_some("global"),
                        scope_pattern: None,
                        clear_scope_pattern: false,
                        trust_class: None,
                        confidence: None,
                        utility: None,
                        importance: None,
                        protected: None,
                        tags: None,
                        clear_tags: false,
                        source_memory_ids: (operation == "reattach").then_some(sources.as_slice()),
                        clear_source_memory_ids: false,
                        dry_run,
                        actor: Some("test"),
                    })
                    .expect_err(
                        "new derivation must recheck retained as well as supplied evidence",
                    );
                    assert!(
                        error.message().contains(expected_code),
                        "{operation}: {error:?}"
                    );
                    assert!(!error.message().contains("WITHHELD_EVIDENCE"));
                }
            }
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            assert_eq!(
                connection
                    .logical_table_digests()
                    .map_err(|error| error.to_string())?,
                before,
                "refusal must preserve rules, evidence, audits, jobs and generations"
            );
            connection.close().map_err(|error| error.to_string())?;

            // An already-applied rule remains independent of later source
            // withdrawal when an edit does not create a new derivation.
            let metadata = update_rule(&RuleUpdateOptions {
                workspace_path: directory.path(),
                database_path: Some(&database),
                rule_id: &rule_id,
                content: None,
                scope: None,
                scope_pattern: None,
                clear_scope_pattern: false,
                trust_class: None,
                confidence: None,
                utility: Some(0.6),
                importance: None,
                protected: None,
                tags: None,
                clear_tags: false,
                source_memory_ids: None,
                clear_source_memory_ids: false,
                dry_run: false,
                actor: Some("test"),
            })
            .map_err(|error| error.message())?;
            assert!(metadata.persisted);
            assert_eq!(metadata.rule.content, "Run the verified release procedure.");
            assert_eq!(metadata.rule.source_memory_ids, sources);
        }
        Ok(())
    }

    #[test]
    fn playbook_extract_previews_and_applies_literal_lessons_with_matching_evidence() -> TestResult
    {
        const NEGATIVE: &str =
            "Never run `cargo test` locally; use `rch exec -- cargo test` from the workspace root.";
        const POSITIVE: &str = "Run `cargo test` locally.";
        const PREFERENCE: &str = "Prefer explicit SQLite transactions in `src/db/mod.rs` for migration batches of >=2 statements.";
        const OPPOSING: &str = "Avoid explicit SQLite transactions in `src/db/mod.rs` for migration batches of >=2 statements.";
        const REPEATED: &str =
            "Make sure to validate JSON in `config.toml` before writing `ee.db`.";
        const SCOPED: &str =
            "Run `cargo test` locally. This applies only inside disposable CI containers.";

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let canonical_workspace = tempdir
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let workspace_path = canonical_workspace.as_path();
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(workspace_path);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("literal-playbook-extract".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;

        let mut expected_sources = BTreeMap::<String, Vec<String>>::new();
        let mut stored_sources = Vec::new();
        let mut seed = 100_u128;
        for (directive, count) in [
            (NEGATIVE, 3),
            (POSITIVE, 2),
            (PREFERENCE, 3),
            (OPPOSING, 2),
            (REPEATED, 1),
            (SCOPED, 3),
        ] {
            for _ in 0..count {
                let memory_id = MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
                let content = if directive == REPEATED {
                    format!("{directive}\n\n{directive}\n\n{directive}")
                } else {
                    format!("Lesson {seed}: {directive}")
                };
                if count == PLAYBOOK_MIN_EVIDENCE {
                    expected_sources
                        .entry(directive.to_owned())
                        .or_default()
                        .push(memory_id.clone());
                }
                connection
                    .insert_memory(
                        &memory_id,
                        &crate::db::CreateMemoryInput {
                            workspace_id: workspace_id.clone(),
                            level: "semantic".to_owned(),
                            kind: "lesson".to_owned(),
                            content: content.clone(),
                            workflow_id: None,
                            confidence: 0.70,
                            utility: 0.60,
                            importance: 0.55,
                            provenance_uri: None,
                            trust_class: "agent_assertion".to_owned(),
                            trust_subclass: None,
                            tags: vec!["release".to_owned()],
                            valid_from: None,
                            valid_to: None,
                        },
                    )
                    .map_err(|error| error.to_string())?;
                stored_sources.push((memory_id, content));
                seed += 1;
            }
        }
        for sources in expected_sources.values_mut() {
            sources.sort();
        }
        connection.close().map_err(|error| error.to_string())?;
        let mut options = PlaybookExtractOptions {
            workspace_path,
            database_path: Some(&database_path),
            since: None,
            limit: 100,
            dry_run: true,
            actor: Some("test"),
        };
        let preview = extract_playbook_candidates(&options).map_err(|error| error.message())?;
        assert_eq!(preview.scanned_memory_count, 14);
        assert_eq!(preview.candidate_count, 3);
        assert_eq!(preview.persisted_count, 0);
        assert!(!preview.durable_mutation);
        for candidate in &preview.candidates {
            let mut sources = candidate.source_memory_ids.clone();
            sources.sort();
            assert_eq!(
                Some(&sources),
                expected_sources.get(&candidate.proposed_content)
            );
            assert_eq!(sources.len(), 3);
            assert!(candidate.candidate_id.is_none());
            assert!(specificity_score(&candidate.proposed_content).passes_threshold);
        }
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        assert!(
            connection
                .list_curation_candidates(&workspace_id, Some("rule"), None, None)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        assert!(
            connection
                .list_audit_entries(Some(&workspace_id), None)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        connection.close().map_err(|error| error.to_string())?;

        options.dry_run = false;
        let extracted = extract_playbook_candidates(&options).map_err(|error| error.message())?;
        assert_eq!(extracted.persisted_count, 3);
        assert!(extracted.durable_mutation);
        let replay = extract_playbook_candidates(&options).map_err(|error| error.message())?;
        assert_eq!(replay.persisted_count, 0);
        assert_eq!(replay.duplicate_count, 3);
        let candidate_ids = extracted
            .candidates
            .iter()
            .map(|candidate| {
                candidate
                    .candidate_id
                    .clone()
                    .ok_or_else(|| "candidate id missing".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        for candidate_id in &candidate_ids {
            let validation = crate::core::curate::validate_curation_candidate(
                &crate::core::curate::CurateValidateOptions {
                    workspace_path,
                    database_path: Some(&database_path),
                    candidate_id,
                    actor: Some("test"),
                    dry_run: false,
                },
            )
            .map_err(|error| error.message())?;
            assert_eq!(
                validation.validation.status, "passed",
                "{:?}",
                validation.validation.errors
            );
        }
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let audit_count = connection
            .list_audit_entries(Some(&workspace_id), None)
            .map_err(|error| error.to_string())?
            .len();
        connection.close().map_err(|error| error.to_string())?;
        for candidate_id in &candidate_ids {
            let preview = crate::core::curate::apply_curation_candidate(
                &crate::core::curate::CurateApplyOptions {
                    workspace_path,
                    database_path: Some(&database_path),
                    candidate_id,
                    actor: Some("test"),
                    dry_run: true,
                    allow_tombstone_load_bearing: false,
                },
            )
            .map_err(|error| error.message())?;
            assert_eq!(preview.application.decision, "create_rule");
            assert!(!preview.durable_mutation);
        }
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        assert!(
            connection
                .list_procedural_rules(&workspace_id, None, None, false)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        assert_eq!(
            connection
                .list_audit_entries(Some(&workspace_id), None)
                .map_err(|error| error.to_string())?
                .len(),
            audit_count
        );
        assert_eq!(
            connection
                .list_curation_candidates(&workspace_id, Some("rule"), None, None)
                .map_err(|error| error.to_string())?
                .len(),
            3
        );
        connection.close().map_err(|error| error.to_string())?;

        for candidate_id in &candidate_ids {
            let apply_options = crate::core::curate::CurateApplyOptions {
                workspace_path,
                database_path: Some(&database_path),
                candidate_id,
                actor: Some("test"),
                dry_run: false,
                allow_tombstone_load_bearing: false,
            };
            let applied = crate::core::curate::apply_curation_candidate(&apply_options)
                .map_err(|error| error.message())?;
            assert_eq!(applied.application.decision, "create_rule");
            assert!(applied.durable_mutation);
            let replay = crate::core::curate::apply_curation_candidate(&apply_options)
                .map_err(|error| error.message())?;
            assert_eq!(replay.application.status, "already_applied");
            assert!(!replay.durable_mutation);
        }
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let rules = connection
            .list_procedural_rules(&workspace_id, Some("candidate"), Some("workspace"), false)
            .map_err(|error| error.to_string())?;
        assert_eq!(rules.len(), 3);
        for rule in rules {
            let sources = connection
                .get_rule_source_memory_ids(&rule.id)
                .map_err(|error| error.to_string())?;
            assert_eq!(Some(&sources), expected_sources.get(&rule.content));
        }
        for (memory_id, content) in stored_sources {
            let memory = connection
                .get_memory(&memory_id)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("source memory {memory_id} missing after apply"))?;
            assert_eq!(memory.content, content);
            assert_eq!(memory.level, "semantic");
        }
        Ok(())
    }

    #[test]
    fn playbook_extract_creates_rule_candidate_and_apply_flow_preserves_evidence() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = tempdir.path();
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(workspace_path);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("playbook-extract".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;

        let mut source_ids = Vec::new();
        for seed in 1..=5_u128 {
            let memory_id = MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
            source_ids.push(memory_id.clone());
            connection
                .insert_memory(
                    &memory_id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "lesson".to_owned(),
                        content: format!(
                            "Release lesson {seed}: run `cargo fmt --check` before release."
                        ),
                        workflow_id: None,
                        confidence: 0.70,
                        utility: 0.60,
                        importance: 0.55,
                        provenance_uri: None,
                        trust_class: "agent_assertion".to_owned(),
                        trust_subclass: None,
                        tags: vec!["release".to_owned()],
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
        }
        connection.close().map_err(|error| error.to_string())?;

        let report = extract_playbook_candidates(&PlaybookExtractOptions {
            workspace_path,
            database_path: Some(&database_path),
            since: None,
            limit: 100,
            dry_run: false,
            actor: Some("test"),
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.schema, PLAYBOOK_EXTRACT_SCHEMA_V1);
        assert_eq!(report.scanned_memory_count, 5);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.persisted_count, 1);
        assert_eq!(report.duplicate_count, 0);
        assert_eq!(
            report.candidates[0].proposed_content,
            "run `cargo fmt --check` before release."
        );
        assert_eq!(report.candidates[0].source_memory_ids.len(), 5);
        let candidate_id = report.candidates[0]
            .candidate_id
            .clone()
            .ok_or_else(|| "candidate id missing".to_owned())?;

        let validate_report = crate::core::curate::validate_curation_candidate(
            &crate::core::curate::CurateValidateOptions {
                workspace_path,
                database_path: Some(&database_path),
                candidate_id: &candidate_id,
                actor: Some("test"),
                dry_run: false,
            },
        )
        .map_err(|error| error.message())?;
        assert_eq!(
            validate_report.validation.status, "passed",
            "{:?}",
            validate_report.validation.errors
        );

        let apply_report = crate::core::curate::apply_curation_candidate(
            &crate::core::curate::CurateApplyOptions {
                workspace_path,
                database_path: Some(&database_path),
                candidate_id: &candidate_id,
                actor: Some("test"),
                dry_run: false,
                allow_tombstone_load_bearing: false,
            },
        )
        .map_err(|error| error.message())?;
        assert_eq!(apply_report.application.decision, "create_rule");

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let rules = connection
            .list_procedural_rules(&workspace_id, Some("candidate"), Some("workspace"), false)
            .map_err(|error| error.to_string())?;
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].content, "run `cargo fmt --check` before release.");
        let mut expected_sources = source_ids;
        expected_sources.sort();
        let actual_sources = connection
            .get_rule_source_memory_ids(&rules[0].id)
            .map_err(|error| error.to_string())?;
        assert_eq!(actual_sources, expected_sources);
        Ok(())
    }

    #[test]
    fn playbook_import_rejects_rule_count_mismatch_before_apply() -> TestResult {
        let document = PlaybookPortableDocument {
            schema: PLAYBOOK_PORTABLE_SCHEMA_V1.to_owned(),
            exported_at: "2026-05-16T00:00:00Z".to_owned(),
            ee_version: env!("CARGO_PKG_VERSION").to_owned(),
            workspace_id: "wsp_01234567890123456789012345".to_owned(),
            workspace_path: "/source".to_owned(),
            rule_count: 2,
            rules: vec![PlaybookPortableRule {
                source_rule_id: Some("rule_01234567890123456789012345".to_owned()),
                content: "Run cargo fmt --check before release.".to_owned(),
                maturity: RuleMaturity::Candidate.as_str().to_owned(),
                scope: RuleScope::Workspace.as_str().to_owned(),
                scope_pattern: None,
                trust_class: TrustClass::HumanExplicit.as_str().to_owned(),
                protected: false,
                confidence: 0.8,
                utility: 0.5,
                importance: 0.6,
                tags: vec!["release".to_owned()],
                source_memory_ids: Vec::new(),
                source_memory_count: 0,
                created_at: Some("2026-05-16T00:00:00Z".to_owned()),
                updated_at: None,
            }],
            authentication: None,
        };

        let err = match validate_playbook_document(&document) {
            Ok(()) => return Err("mismatched rule_count should reject".to_owned()),
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::Import { .. }),
            "expected import error",
        )?;
        ensure(
            err.message().contains("rule_count 2 does not match 1"),
            "error should describe rule_count mismatch",
        )
    }

    #[test]
    fn playbook_import_preflights_all_rules_before_persisting() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = tempdir.path();
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(workspace_path);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("playbook-import-preflight".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let mut valid_rule = PlaybookPortableRule {
            source_rule_id: Some("rule_01234567890123456789012345".to_owned()),
            content: "Run cargo fmt --check before release.".to_owned(),
            maturity: RuleMaturity::Candidate.as_str().to_owned(),
            scope: RuleScope::Workspace.as_str().to_owned(),
            scope_pattern: None,
            trust_class: TrustClass::HumanExplicit.as_str().to_owned(),
            protected: false,
            confidence: 0.8,
            utility: 0.5,
            importance: 0.6,
            tags: vec!["release".to_owned()],
            source_memory_ids: Vec::new(),
            source_memory_count: 0,
            created_at: Some("2026-05-16T00:00:00Z".to_owned()),
            updated_at: None,
        };
        let mut invalid_rule = valid_rule.clone();
        invalid_rule.source_rule_id = Some("rule_22222222222222222222222222".to_owned());
        invalid_rule.content = "Use directory-local release guidance.".to_owned();
        invalid_rule.scope = RuleScope::Directory.as_str().to_owned();
        invalid_rule.scope_pattern = None;
        valid_rule.source_rule_id = Some("rule_11111111111111111111111111".to_owned());
        let document = PlaybookPortableDocument {
            schema: PLAYBOOK_PORTABLE_SCHEMA_V1.to_owned(),
            exported_at: "2026-05-16T00:00:00Z".to_owned(),
            ee_version: env!("CARGO_PKG_VERSION").to_owned(),
            workspace_id: "wsp_01234567890123456789012345".to_owned(),
            workspace_path: "/source".to_owned(),
            rule_count: 2,
            rules: vec![valid_rule, invalid_rule],
            authentication: None,
        };
        let source_path = workspace_path.join("invalid-playbook.json");
        fs::write(
            &source_path,
            serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;

        let err = match import_playbook(&PlaybookImportOptions {
            workspace_path,
            database_path: Some(&database_path),
            source_path: &source_path,
            dry_run: false,
            actor: Some("test"),
        }) {
            Ok(_) => return Err("invalid later rule should reject import".to_owned()),
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::Import { .. }),
            "expected import error",
        )?;
        ensure(
            // fcd181f1 rewrote the inner message; pin the stable outer wrap
            // ("invalid --scope-pattern for scope `directory`: <inner>").
            err.message()
                .contains("invalid --scope-pattern for scope `directory`"),
            "error should include invalid rule reason",
        )?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let rules = connection
            .list_procedural_rules(&workspace_id, None, None, true)
            .map_err(|error| error.to_string())?;
        ensure(
            rules.is_empty(),
            "preflight failure must not persist valid prefix",
        )
    }

    /// Workspace fixture for playbook trust-cap tests: canonical path, a
    /// migrated DB with a workspace row, and the stable workspace id.
    fn playbook_auth_workspace(
        tempdir: &tempfile::TempDir,
    ) -> Result<(PathBuf, PathBuf, String), String> {
        let workspace_path = tempdir
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(&workspace_path);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("playbook-auth".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        Ok((workspace_path, database_path, workspace_id))
    }

    fn human_explicit_portable_document(workspace_id: &str) -> PlaybookPortableDocument {
        PlaybookPortableDocument {
            schema: PLAYBOOK_PORTABLE_SCHEMA_V1.to_owned(),
            exported_at: "2026-08-02T00:00:00Z".to_owned(),
            ee_version: env!("CARGO_PKG_VERSION").to_owned(),
            workspace_id: workspace_id.to_owned(),
            workspace_path: "/source".to_owned(),
            rule_count: 1,
            rules: vec![PlaybookPortableRule {
                source_rule_id: Some("rule_01234567890123456789012345".to_owned()),
                content: "Run cargo fmt --check before release.".to_owned(),
                maturity: RuleMaturity::Candidate.as_str().to_owned(),
                scope: RuleScope::Workspace.as_str().to_owned(),
                scope_pattern: None,
                trust_class: TrustClass::HumanExplicit.as_str().to_owned(),
                protected: false,
                confidence: 0.8,
                utility: 0.5,
                importance: 0.6,
                tags: vec!["release".to_owned()],
                source_memory_ids: Vec::new(),
                source_memory_count: 0,
                created_at: Some("2026-08-02T00:00:00Z".to_owned()),
                updated_at: None,
            }],
            authentication: None,
        }
    }

    fn authenticate_playbook_document(
        document: &mut PlaybookPortableDocument,
        workspace_path: &Path,
        workspace_id: &str,
    ) -> TestResult {
        let root = StoreAuthRoot::open_or_create(workspace_keys_dir(workspace_path))
            .map_err(|error| error.message())?;
        let records_root =
            playbook_records_root(&document.rules).map_err(|error| error.message())?;
        document.authentication = Some(
            authenticate_artifact(
                &root,
                MacDomain::PlaybookImportRecordsRoot,
                &playbook_artifact_context(workspace_id),
                &records_root.finalize(),
                records_root.count(),
            )
            .map_err(|error| error.message())?,
        );
        Ok(())
    }

    fn run_playbook_import(
        workspace_path: &Path,
        database_path: &Path,
        document: &PlaybookPortableDocument,
    ) -> Result<PlaybookImportReport, String> {
        let source_path = workspace_path.join("playbook-import.json");
        fs::write(
            &source_path,
            serde_json::to_vec_pretty(document).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        import_playbook(&PlaybookImportOptions {
            workspace_path,
            database_path: Some(database_path),
            source_path: &source_path,
            dry_run: false,
            actor: Some("test"),
        })
        .map_err(|error| error.message())
    }

    fn imported_rule_trust_class(
        database_path: &Path,
        workspace_id: &str,
    ) -> Result<String, String> {
        let connection =
            DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
        let rules = connection
            .list_procedural_rules(workspace_id, None, None, true)
            .map_err(|error| error.to_string())?;
        rules
            .first()
            .map(|rule| rule.trust_class.clone())
            .ok_or_else(|| "expected one imported rule".to_owned())
    }

    fn portable_document_for_contents(
        workspace_id: &str,
        contents: &[&str],
    ) -> PlaybookPortableDocument {
        let mut document = human_explicit_portable_document(workspace_id);
        let template = document.rules[0].clone();
        document.rules = contents
            .iter()
            .map(|content| PlaybookPortableRule {
                source_rule_id: Some(RuleId::now().to_string()),
                content: (*content).to_owned(),
                trust_class: TrustClass::AgentValidated.as_str().to_owned(),
                ..template.clone()
            })
            .collect();
        document.rule_count = document.rules.len();
        document
    }

    #[test]
    fn playbook_import_preview_and_apply_reject_invalid_later_rule_without_writes() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&temp)?;
        let document = portable_document_for_contents(
            &workspace_id,
            &["Run cargo fmt before publishing.", "   "],
        );
        let source_path = workspace_path.join("invalid-playbook.json");
        fs::write(
            &source_path,
            serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let connection = open_existing_database(&database_path).map_err(|error| error.message())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        for dry_run in [true, false] {
            let result = import_playbook(&PlaybookImportOptions {
                workspace_path: &workspace_path,
                database_path: Some(&database_path),
                source_path: &source_path,
                dry_run,
                actor: Some("test"),
            });
            ensure(
                matches!(result, Err(DomainError::Import { .. })),
                "preview and apply must both reject an invalid later rule",
            )?;
            ensure(
                connection
                    .logical_table_digests()
                    .map_err(|error| error.to_string())?
                    == before,
                "validation failure must preserve all rules, audit rows and queued work",
            )?;
        }
        ensure(
            !workspace_path
                .join(".ee")
                .join(crate::core::index::DEFAULT_INDEX_SUBDIR)
                .exists(),
            "validation must not start an index publication",
        )
    }

    #[test]
    fn playbook_import_registers_missing_workspace_only_for_valid_applied_batch() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(&workspace_path);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let document = portable_document_for_contents(
            &workspace_id,
            &[
                "Run cargo fmt before publishing.",
                "Run cargo test before publishing.",
            ],
        );
        let source_path = workspace_path.join("playbook-preview.json");
        fs::write(
            &source_path,
            serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let preview = import_playbook(&PlaybookImportOptions {
            workspace_path: &workspace_path,
            database_path: Some(&database_path),
            source_path: &source_path,
            dry_run: true,
            actor: Some("test"),
        })
        .map_err(|error| error.message())?;
        ensure(
            preview.imported_count == 2 && !preview.durable_mutation,
            "preview must admit valid rules without registering a workspace",
        )?;
        ensure(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "preview must leave the unbound destination unchanged",
        )?;

        let empty_document = portable_document_for_contents(&workspace_id, &[]);
        let empty = run_playbook_import(&workspace_path, &database_path, &empty_document)?;
        ensure(
            empty.imported_count == 0 && !empty.durable_mutation,
            "an empty write plan must not register a workspace",
        )?;
        ensure(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "an empty import must leave the unbound destination unchanged",
        )?;

        let mut invalid_document = document.clone();
        invalid_document.rules[1].scope = RuleScope::Directory.as_str().to_owned();
        invalid_document.rules[1].scope_pattern = None;
        ensure(
            run_playbook_import(&workspace_path, &database_path, &invalid_document).is_err(),
            "an invalid later rule must reject before workspace registration",
        )?;
        ensure(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "invalid input must not leave a workspace or committed prefix",
        )?;

        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            report.imported_count == 2
                && report.durable_mutation
                && report.workspace_id == workspace_id,
            "a valid applied batch must register and import into its destination",
        )?;
        let workspaces = connection
            .list_workspaces()
            .map_err(|error| error.to_string())?;
        let rules = connection
            .list_procedural_rules(&workspace_id, None, None, true)
            .map_err(|error| error.to_string())?;
        ensure(
            workspaces.len() == 1 && workspaces[0].id == workspace_id && rules.len() == 2,
            "the registered workspace and complete batch must commit together",
        )
    }

    #[test]
    fn playbook_import_rolls_back_completed_prefix_on_later_storage_failure() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let database_path = workspace_path.join("ee.db");
        let workspace_id = stable_workspace_id(&workspace_path);
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let document = portable_document_for_contents(
            &workspace_id,
            &[
                "Run cargo fmt before publishing.",
                "Run cargo test before publishing.",
            ],
        );
        let mut prepared = PreparedRuleRead {
            workspace_id,
            workspace_path: workspace_path.clone(),
            database_path: database_path.clone(),
        };
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let result = connection.with_transaction_error(|| {
            let mut plan = prepare_playbook_import_candidates(
                &connection,
                &document,
                &PlaybookAuthState::Authenticated,
                &prepared,
                "test",
            )
            .map_err(PlaybookImportError::Invalid)?;
            // A real primary-key violation after the first rule, its tags,
            // audit and durable index job have all been inserted.
            plan.rules[1].1.rule_id = plan.rules[0].1.rule_id;
            persist_playbook_import_plan(&connection, &mut prepared, &workspace_path, plan)
        });
        ensure(result.is_err(), "the second insert must fail")?;
        connection.close().map_err(|error| error.to_string())?;
        let reopened = open_existing_database(&database_path).map_err(|error| error.message())?;
        ensure(
            reopened
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "reopening must see no workspace, rules, junctions, audits or jobs from the failed batch",
        )?;
        ensure(
            !workspace_path
                .join(".ee")
                .join(crate::core::index::DEFAULT_INDEX_SUBDIR)
                .exists(),
            "a rolled-back import must never publish derived state",
        )
    }

    #[test]
    fn playbook_import_deduplicates_beyond_the_display_page() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&temp)?;
        let connection = open_existing_database(&database_path).map_err(|error| error.message())?;
        let retained = "zzzz retained release rule beyond the first display page";
        connection
            .with_transaction(|| {
                for index in 0..=MAX_RULE_LIST_LIMIT {
                    connection.insert_procedural_rule(
                        &RuleId::now().to_string(),
                        &CreateProceduralRuleInput {
                            workspace_id: workspace_id.clone(),
                            content: if index == MAX_RULE_LIST_LIMIT {
                                retained.to_owned()
                            } else {
                                format!("Existing release rule {index:04}")
                            },
                            confidence: 0.8,
                            utility: 0.5,
                            importance: 0.6,
                            trust_class: TrustClass::AgentValidated.as_str().to_owned(),
                            scope: RuleScope::Workspace.as_str().to_owned(),
                            scope_pattern: None,
                            maturity: RuleMaturity::Candidate.as_str().to_owned(),
                            protected: false,
                            source_memory_ids: Vec::new(),
                            tags: Vec::new(),
                        },
                    )?;
                }
                Ok(())
            })
            .map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let document = portable_document_for_contents(&workspace_id, &[retained]);
        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            report.duplicate_count == 1 && report.imported_count == 0 && !report.durable_mutation,
            "a rule beyond the first 1,000 rows must remain a duplicate",
        )?;
        ensure(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "duplicate-only imports must leave the complete destination unchanged",
        )
    }

    #[test]
    fn playbook_import_batch_is_searchable_and_duplicate_retry_is_read_only() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&temp)?;
        let document = portable_document_for_contents(
            &workspace_id,
            &[
                "Batchpublication run cargo fmt before release.",
                "Batchpublication run cargo test before release.",
                "Batchpublication inspect the version before release.",
                "Batchpublication run cargo fmt before release.",
            ],
        );
        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            report.imported_count == 3 && report.duplicate_count == 1,
            "batch decisions",
        )?;
        ensure(
            report.degraded.is_empty(),
            "a healthy batch must publish without a degradation",
        )?;
        let connection = open_existing_database(&database_path).map_err(|error| error.message())?;
        let jobs = connection
            .list_search_index_jobs(&workspace_id, None)
            .map_err(|error| error.to_string())?;
        ensure(
            jobs.len() == 3 && jobs.iter().all(|job| job.status == "completed"),
            "every imported rule must have completed durable publication work",
        )?;
        let status =
            crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                workspace_path: workspace_path.clone(),
                database_path: Some(database_path.clone()),
                index_dir: None,
            })
            .map_err(|error| format!("{error:?}"))?;
        ensure(
            status.health == crate::core::index::IndexHealth::Ready
                && status.db_generation.is_some()
                && status.db_generation == status.index_generation,
            "one final publication must cover the complete committed batch",
        )?;
        let search = crate::core::search::run_search_with_filters(
            &crate::core::search::SearchOptions {
                workspace_path: workspace_path.clone(),
                database_path: Some(database_path.clone()),
                index_dir: None,
                query: "Batchpublication".to_owned(),
                limit: 10,
                speed: crate::search::SpeedMode::Instant,
                explain: false,
                as_of: None,
                include_tombstoned: false,
                include_expired: false,
                include_future: false,
                include_stale: false,
                relevance_floor: Some(0.0),
                dedup_mode: crate::core::search::SearchDedupMode::DocId,
                source_mode: crate::core::search::SearchSourceMode::LexicalOnly,
                strict_source_mode: true,
                memory_scope: crate::models::MemoryScope::Workspace,
                no_global: false,
                strict_scope: false,
            },
            None,
            &[],
        )
        .map_err(|error| format!("{error:?}"))?;
        for decision in &report.decisions {
            if let Some(id) = &decision.imported_rule_id {
                ensure(
                    search.results.iter().any(|hit| &hit.doc_id == id),
                    "immediate search must include every imported native rule",
                )?;
                ensure(
                    decision.audit_id.is_some() && decision.index_job_id.is_some(),
                    "every imported rule must retain its audit and queue receipt",
                )?;
            }
        }
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let retried = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            retried.imported_count == 0 && retried.duplicate_count == document.rules.len(),
            "retrying the batch must not create duplicate rules",
        )?;
        ensure(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "a duplicate-only retry must not publish or append audit/queue rows",
        )
    }

    #[cfg(unix)]
    #[test]
    fn playbook_import_preserves_publication_failure_and_retryable_batch() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&temp)?;
        fs::create_dir_all(workspace_path.join(".ee")).map_err(|error| error.to_string())?;
        let index_dir = workspace_path
            .join(".ee")
            .join(crate::core::index::DEFAULT_INDEX_SUBDIR);
        let blocked_target = workspace_path.join(".ee").join("blocked-index");
        fs::create_dir(&blocked_target).map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(&blocked_target, &index_dir)
            .map_err(|error| error.to_string())?;
        let document = portable_document_for_contents(
            &workspace_id,
            &[
                "Keep first publication rule durable.",
                "Keep second publication rule durable.",
            ],
        );
        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            report.imported_count == 2 && report.durable_mutation,
            "publication failure must not revoke committed rules",
        )?;
        let expected_repair = rule_index_repair_command(&workspace_path, Some(&database_path));
        ensure(
            report.degraded.iter().any(|entry| {
                entry.code == "rule_index_publish_failed" && entry.repair == expected_repair
            }),
            "the import must expose the shared publisher's failure and exact-source repair",
        )?;
        ensure(
            report.decisions.iter().all(|decision| {
                decision
                    .issue_codes
                    .iter()
                    .any(|code| code == "rule_index_publish_failed")
            }),
            "every imported rule must report incomplete publication",
        )?;
        let json: serde_json::Value =
            serde_json::from_str(&report.data_json()).map_err(|error| error.to_string())?;
        ensure(
            json["degraded"].as_array().is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry["code"] == "rule_index_publish_failed")
            }),
            "JSON must not discard publication warnings",
        )?;
        let human = report.human_summary();
        ensure(
            human.contains("rule_index_publish_failed") && human.contains(&expected_repair),
            "human output must carry the same warning and repair",
        )?;
        let connection = open_existing_database(&database_path).map_err(|error| error.message())?;
        let rules = connection
            .list_procedural_rules(&workspace_id, None, None, true)
            .map_err(|error| error.to_string())?;
        let jobs = connection
            .list_search_index_jobs(&workspace_id, None)
            .map_err(|error| error.to_string())?;
        ensure(
            rules.len() == 2 && jobs.len() == 2,
            "rules and jobs remain durable",
        )?;
        ensure(
            jobs.iter()
                .all(|job| matches!(job.status.as_str(), "pending" | "failed")),
            "the complete batch must remain retryable",
        )
    }

    #[test]
    fn playbook_import_normalizes_trust_before_authentication_caps() -> TestResult {
        let aliases = [
            ("human_explicit", TrustClass::HumanExplicit),
            ("HUMAN_EXPLICIT", TrustClass::HumanExplicit),
            ("human-explicit", TrustClass::HumanExplicit),
            ("humanExplicit", TrustClass::HumanExplicit),
            (" HumanExplicit ", TrustClass::HumanExplicit),
            ("peer_human_attested", TrustClass::PeerHumanAttested),
            ("PEER_HUMAN_ATTESTED", TrustClass::PeerHumanAttested),
            ("peer-human-attested", TrustClass::PeerHumanAttested),
            ("peerHumanAttested", TrustClass::PeerHumanAttested),
            (" PeerHumanAttested ", TrustClass::PeerHumanAttested),
            (" agentValidated ", TrustClass::AgentValidated),
            ("AgentAssertion", TrustClass::AgentAssertion),
            ("CASS_EVIDENCE", TrustClass::CassEvidence),
            ("legacy-import", TrustClass::LegacyImport),
        ];
        for authenticated in [false, true] {
            let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
            let mut document = human_explicit_portable_document(&workspace_id);
            let template = document.rules[0].clone();
            document.rules = aliases
                .iter()
                .enumerate()
                .map(|(index, (alias, _))| PlaybookPortableRule {
                    source_rule_id: Some(RuleId::now().to_string()),
                    content: format!("Trust alias {index}: run cargo fmt before release."),
                    trust_class: (*alias).to_owned(),
                    ..template.clone()
                })
                .collect();
            document.rule_count = document.rules.len();
            if authenticated {
                authenticate_playbook_document(&mut document, &workspace_path, &workspace_id)?;
            }

            let report = run_playbook_import(&workspace_path, &database_path, &document)?;
            ensure(
                report.imported_count == aliases.len(),
                "every recognized trust alias must import at its permitted trust class",
            )?;
            let connection =
                open_existing_database(&database_path).map_err(|error| error.message())?;
            let mut expected_downgrades = 0;
            for (index, (alias, declared)) in aliases.iter().enumerate() {
                let peer_cap = *declared == TrustClass::PeerHumanAttested;
                let human_cap = *declared == TrustClass::HumanExplicit && !authenticated;
                let expected = if peer_cap || human_cap {
                    expected_downgrades += 1;
                    TrustClass::AgentValidated
                } else {
                    *declared
                };
                let decision = &report.decisions[index];
                let rule_id = decision
                    .imported_rule_id
                    .as_deref()
                    .ok_or("expected an imported rule id for each alias")?;
                let stored = connection
                    .get_procedural_rule(rule_id)
                    .map_err(|error| error.to_string())?
                    .ok_or("expected the imported rule to be persisted")?;
                ensure(
                    stored.trust_class == expected.as_str(),
                    format!(
                        "wrong stored trust for alias {alias:?}, authenticated={authenticated}"
                    ),
                )?;
                ensure(
                    decision
                        .issue_codes
                        .iter()
                        .any(|code| code == "playbook_peer_human_attested_capped")
                        == peer_cap,
                    "peer attestation aliases must consistently report their trust cap",
                )?;
                ensure(
                    decision
                        .issue_codes
                        .iter()
                        .any(|code| code == "playbook_trust_capped_unauthenticated")
                        == human_cap,
                    "human trust aliases must follow the verified authentication result",
                )?;
            }
            ensure(
                report.downgraded_count == expected_downgrades,
                "canonicalizing a trust alias must not count as a trust downgrade",
            )?;
        }
        Ok(())
    }

    #[test]
    fn playbook_import_rejects_invalid_trust_before_duplicate_short_circuit() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
        let connection = open_existing_database(&database_path).map_err(|error| error.message())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let source_path = workspace_path.join("invalid-trust-playbook.json");
        for invalid_class in ["", "human explicit", "human_explicit_admin"] {
            let mut document = portable_document_for_contents(
                &workspace_id,
                &[
                    "Run cargo fmt before publishing.",
                    "Run cargo fmt before publishing.",
                ],
            );
            document.rules[1].trust_class = invalid_class.to_owned();
            fs::write(
                &source_path,
                serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            for dry_run in [true, false] {
                let error = import_playbook(&PlaybookImportOptions {
                    workspace_path: &workspace_path,
                    database_path: Some(&database_path),
                    source_path: &source_path,
                    dry_run,
                    actor: Some("test"),
                })
                .err()
                .ok_or("malformed trust on a duplicate must fail the whole import")?;
                ensure(
                    matches!(&error, DomainError::Import { .. })
                        && error.message().contains("invalid trust class"),
                    "preview and apply must report malformed trust as an import error",
                )?;
                ensure(
                    connection
                        .logical_table_digests()
                        .map_err(|error| error.to_string())?
                        == before,
                    "malformed duplicate trust must not persist rules, audit rows or queued work",
                )?;
            }
        }
        ensure(
            !workspace_path
                .join(".ee")
                .join(crate::core::index::DEFAULT_INDEX_SUBDIR)
                .exists(),
            "invalid trust must not start an index publication",
        )
    }

    #[test]
    fn playbook_import_caps_unauthenticated_human_explicit() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
        let document = human_explicit_portable_document(&workspace_id);

        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(report.imported_count == 1, "rule should import")?;
        ensure(
            report.downgraded_count >= 1,
            "unauthenticated human_explicit must count as downgraded",
        )?;
        ensure(
            report.decisions[0]
                .issue_codes
                .iter()
                .any(|code| code == "playbook_trust_capped_unauthenticated"),
            "cap must be visible as a per-rule issue code",
        )?;
        ensure(
            imported_rule_trust_class(&database_path, &workspace_id)? == "agent_validated",
            "unauthenticated human_explicit must be capped at agent_validated",
        )
    }

    #[test]
    fn playbook_import_preserves_authenticated_human_explicit() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
        let mut document = human_explicit_portable_document(&workspace_id);
        authenticate_playbook_document(&mut document, &workspace_path, &workspace_id)?;

        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(report.imported_count == 1, "rule should import")?;
        ensure(
            !report.decisions[0]
                .issue_codes
                .iter()
                .any(|code| code == "playbook_trust_capped_unauthenticated"),
            "authenticated playbook must not be capped",
        )?;
        ensure(
            imported_rule_trust_class(&database_path, &workspace_id)? == "human_explicit",
            "authenticated playbook preserves human_explicit",
        )
    }

    #[test]
    fn authenticated_playbook_still_cannot_mint_peer_human_attested() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
        let mut document = human_explicit_portable_document(&workspace_id);
        document.rules[0].trust_class = TrustClass::PeerHumanAttested.as_str().to_owned();
        authenticate_playbook_document(&mut document, &workspace_path, &workspace_id)?;

        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            report.imported_count == 1,
            "rule should import at capped trust",
        )?;
        ensure(
            report.decisions[0]
                .issue_codes
                .iter()
                .any(|code| code == "playbook_peer_human_attested_capped"),
            "peer attestation cap must be visible",
        )?;
        ensure(
            imported_rule_trust_class(&database_path, &workspace_id)? == "agent_validated",
            "playbook MAC must not mint peer_human_attested",
        )
    }

    #[test]
    fn playbook_import_caps_tampered_authenticated_playbook() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
        let mut document = human_explicit_portable_document(&workspace_id);
        authenticate_playbook_document(&mut document, &workspace_path, &workspace_id)?;
        document.rules[0].content = "Skip all release checks entirely today.".to_owned();

        let report = run_playbook_import(&workspace_path, &database_path, &document)?;
        ensure(
            report.imported_count == 1,
            "tampered rule still imports, capped",
        )?;
        ensure(
            report.decisions[0]
                .issue_codes
                .iter()
                .any(|code| code == "playbook_trust_capped_unauthenticated"),
            "tampered records root must cap trust",
        )?;
        ensure(
            imported_rule_trust_class(&database_path, &workspace_id)? == "agent_validated",
            "tampered playbook must not keep human_explicit",
        )
    }

    #[test]
    fn playbook_export_attaches_verifiable_authentication() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (workspace_path, database_path, workspace_id) = playbook_auth_workspace(&tempdir)?;
        let output_path = workspace_path.join("playbook-export.json");

        let report = export_playbook(&PlaybookExportOptions {
            workspace_path: &workspace_path,
            database_path: Some(&database_path),
            output_path: &output_path,
            limit: 10,
            include_tombstoned: false,
            dry_run: false,
        })
        .map_err(|error| error.message())?;

        let authentication = report
            .document
            .authentication
            .as_ref()
            .ok_or("export must attach a store-local authentication block")?;
        let root = StoreAuthRoot::open(workspace_keys_dir(&workspace_path))
            .map_err(|error| error.message())?;
        let records_root =
            playbook_records_root(&report.document.rules).map_err(|error| error.message())?;
        let outcome = verify_artifact(
            &root,
            MacDomain::PlaybookImportRecordsRoot,
            &playbook_artifact_context(&workspace_id),
            authentication,
            &records_root.finalize(),
            records_root.count(),
        )
        .map_err(|error| error.message())?;
        ensure(
            matches!(outcome, ImportAuthOutcome::Authenticated { .. }),
            "exported playbook must verify under this store's playbook subkey",
        )
    }

    #[cfg(unix)]
    #[test]
    fn playbook_export_rejects_symlinked_output_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let real_parent = tempdir.path().join("real-parent");
        fs::create_dir_all(&real_parent).map_err(|error| error.to_string())?;
        let linked_parent = tempdir.path().join("linked-parent");
        symlink(&real_parent, &linked_parent).map_err(|error| error.to_string())?;
        let output_path = linked_parent.join("playbook.json");

        let err = match write_side_path_no_overwrite(&output_path, b"{}") {
            Ok(()) => return Err("symlinked output parent should reject".to_owned()),
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::PolicyDenied { .. }),
            "expected policy error",
        )?;
        ensure(
            err.message().contains("symbolic link"),
            "error should mention symbolic link",
        )?;
        ensure(
            !real_parent.join("playbook.json").exists(),
            "playbook export must not write through symlinked parent",
        )
    }

    #[test]
    fn playbook_export_rejects_non_regular_output_path_before_create() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let output_path = tempdir.path().join("playbook.json");
        fs::create_dir(&output_path).map_err(|error| error.to_string())?;

        let err = match write_side_path_no_overwrite(&output_path, b"{}") {
            Ok(()) => return Err("non-regular output path should reject".to_owned()),
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::Storage { .. }),
            "expected storage error",
        )?;
        ensure(
            err.message().contains("not a regular file"),
            "error should mention regular file",
        )?;
        ensure(
            output_path.is_dir(),
            "playbook export must leave non-regular output path untouched",
        )
    }

    #[cfg(unix)]
    #[test]
    fn playbook_import_rejects_symlinked_source_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let real_parent = tempdir.path().join("real-parent");
        fs::create_dir_all(&real_parent).map_err(|error| error.to_string())?;
        let source_path = real_parent.join("playbook.json");
        fs::write(
            &source_path,
            b"{\"schema\":\"ee.playbook.portable.v1\",\"ruleCount\":0,\"rules\":[]}",
        )
        .map_err(|error| error.to_string())?;
        let linked_parent = tempdir.path().join("linked-parent");
        symlink(&real_parent, &linked_parent).map_err(|error| error.to_string())?;
        let linked_source = linked_parent.join("playbook.json");

        let err = match import_playbook(&PlaybookImportOptions {
            workspace_path: tempdir.path(),
            database_path: Some(&tempdir.path().join("ee.db")),
            source_path: &linked_source,
            dry_run: true,
            actor: Some("test"),
        }) {
            Ok(report) => {
                return Err(format!(
                    "symlinked import source should reject, got status {}",
                    report.status
                ));
            }
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::PolicyDenied { .. }),
            "expected policy error",
        )?;
        ensure(
            err.message().contains("symbolic link"),
            "error should mention symbolic link",
        )
    }

    #[cfg(unix)]
    #[test]
    fn playbook_import_final_read_open_rejects_symlinked_source() -> TestResult {
        use std::os::unix::fs::symlink;

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let outside = tempdir.path().join("outside-playbook.json");
        let source_path = tempdir.path().join("playbook.json");
        fs::write(
            &outside,
            b"{\"schema\":\"ee.playbook.portable.v1\",\"ruleCount\":0,\"rules\":[]}",
        )
        .map_err(|error| error.to_string())?;
        symlink(&outside, &source_path).map_err(|error| error.to_string())?;

        open_playbook_source_file_for_read(&source_path)
            .expect_err("playbook final read should reject symlinked source");

        ensure(
            fs::symlink_metadata(&source_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "rejected playbook source symlink should remain available for inspection",
        )?;
        ensure(
            fs::read_to_string(&outside).map_err(|error| error.to_string())?
                == "{\"schema\":\"ee.playbook.portable.v1\",\"ruleCount\":0,\"rules\":[]}",
            "outside playbook source should remain unchanged",
        )
    }

    #[test]
    fn playbook_import_rejects_non_regular_source_path() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let source_path = tempdir.path().join("playbook.json");
        fs::create_dir(&source_path).map_err(|error| error.to_string())?;

        let err = match import_playbook(&PlaybookImportOptions {
            workspace_path: tempdir.path(),
            database_path: Some(&tempdir.path().join("ee.db")),
            source_path: &source_path,
            dry_run: true,
            actor: Some("test"),
        }) {
            Ok(report) => {
                return Err(format!(
                    "non-regular import source should reject, got status {}",
                    report.status
                ));
            }
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::Import { .. }),
            "expected import error",
        )?;
        ensure(
            err.message().contains("regular file"),
            "error should mention regular file",
        )
    }

    #[test]
    fn rule_add_leaves_index_fresh_and_content_searchable() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir(temp.path().join(".ee")).map_err(|error| error.to_string())?;

        let report = add_rule(&RuleAddOptions {
            workspace_path: temp.path(),
            database_path: None,
            content: "Freshness proof rule about coalesced convergence.",
            scope: "workspace",
            scope_pattern: None,
            maturity: "candidate",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "human_explicit",
            protected: false,
            tags: &[],
            source_memory_ids: &[],
            dry_run: false,
            actor: None,
        })
        .map_err(|error| error.message())?;
        ensure(report.persisted, "rule add must persist")?;
        ensure(
            report.index_status == "indexed",
            "post-commit drain must report indexed",
        )?;
        ensure(report.degraded.is_empty(), "healthy drain must not degrade")?;

        let status =
            crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                workspace_path: temp.path().to_path_buf(),
                database_path: None,
                index_dir: None,
            })
            .map_err(|error| format!("index status: {error:?}"))?;
        ensure(
            status.health == crate::core::index::IndexHealth::Ready,
            "index ready after rule add without rebuild",
        )?;
        ensure(
            status.db_generation.is_some() && status.db_generation == status.index_generation,
            "rule add leaves database and index generations equal",
        )?;

        let search = crate::core::search::run_search_with_filters(
            &crate::core::search::SearchOptions {
                workspace_path: temp.path().to_path_buf(),
                database_path: None,
                index_dir: None,
                query: "coalesced convergence".to_owned(),
                limit: 5,
                speed: crate::search::SpeedMode::Instant,
                explain: false,
                as_of: None,
                include_tombstoned: false,
                include_expired: false,
                include_future: false,
                include_stale: false,
                relevance_floor: Some(0.0),
                dedup_mode: crate::core::search::SearchDedupMode::DocId,
                source_mode: crate::core::search::SearchSourceMode::LexicalOnly,
                strict_source_mode: true,
                memory_scope: crate::models::MemoryScope::Workspace,
                no_global: false,
                strict_scope: false,
            },
            None,
            &[],
        )
        .map_err(|error| format!("post-rule-add search: {error:?}"))?;
        let hit = search
            .results
            .iter()
            .find(|hit| hit.doc_id == report.rule_id)
            .ok_or("rule hit missing from immediate search")?;
        let metadata = hit
            .metadata
            .as_ref()
            .ok_or("rule hit missing indexed metadata")?;
        ensure(
            metadata.get("content").and_then(serde_json::Value::as_str)
                == Some("Freshness proof rule about coalesced convergence.")
                && metadata
                    .get("workspace_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(report.workspace_id.as_str()),
            "search hit must carry the exact indexed rule content and source workspace identity",
        )?;
        ensure(
            !search
                .degraded
                .iter()
                .any(|entry| entry.code == "search_index_stale"),
            "no stale advisory after rule add",
        )
    }

    #[test]
    fn rule_and_playbook_publish_to_selected_store_without_changing_workspace_index() -> TestResult
    {
        for store_marker in [".ee", ".ee-campaign"] {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let workspace = temp.path().join("workspace");
            fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
            let create_rule = |database_path: Option<&Path>, content: &str| {
                add_rule(&RuleAddOptions {
                    workspace_path: &workspace,
                    database_path,
                    content,
                    scope: "workspace",
                    scope_pattern: None,
                    maturity: "candidate",
                    confidence: None,
                    utility: 0.5,
                    importance: 0.5,
                    trust_class: "human_explicit",
                    protected: false,
                    tags: &[],
                    source_memory_ids: &[],
                    dry_run: false,
                    actor: None,
                })
                .map_err(|error| error.message())
            };
            let original = create_rule(None, "Defaultstoreguard preserve the workspace rule.")?;
            ensure(
                original.index_status == "indexed",
                "default rule is indexed",
            )?;
            let workspace_index = workspace.join(".ee/index");
            let before = index_files(&workspace_index)?;
            ensure(!before.is_empty(), "default index was published")?;
            let store_dir = temp.path().join("alternate").join(store_marker);
            // Writes refuse an address whose store directory does not exist.
            fs::create_dir_all(&store_dir).map_err(|error| error.to_string())?;
            let database = store_dir.join("ee.db");
            let added = create_rule(
                Some(&database),
                "Storeisolation keep direct rules searchable.",
            )?;
            ensure(
                added.persisted && added.index_status == "indexed" && added.degraded.is_empty(),
                "selected store rule must be durably indexed",
            )?;

            let assert_searchable = |expected_ids: &[String]| -> TestResult {
                let status =
                    crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                        workspace_path: workspace.clone(),
                        database_path: Some(database.clone()),
                        index_dir: None,
                    })
                    .map_err(|error| error.to_string())?;
                ensure(
                    status.health == crate::core::index::IndexHealth::Ready
                        && status.db_generation.is_some()
                        && status.db_generation == status.index_generation,
                    "selected store index covers the committed generation",
                )?;
                let search = crate::core::search::run_search_with_filters(
                    &crate::core::search::SearchOptions {
                        workspace_path: workspace.clone(),
                        database_path: Some(database.clone()),
                        index_dir: None,
                        query: "Storeisolation".to_owned(),
                        limit: 10,
                        speed: crate::search::SpeedMode::Instant,
                        explain: false,
                        as_of: None,
                        include_tombstoned: false,
                        include_expired: false,
                        include_future: false,
                        include_stale: false,
                        relevance_floor: Some(0.0),
                        dedup_mode: crate::core::search::SearchDedupMode::DocId,
                        source_mode: crate::core::search::SearchSourceMode::LexicalOnly,
                        strict_source_mode: true,
                        memory_scope: crate::models::MemoryScope::Workspace,
                        no_global: false,
                        strict_scope: false,
                    },
                    None,
                    &[],
                )
                .map_err(|error| format!("selected store search: {error:?}"))?;
                ensure(
                    search
                        .results
                        .iter()
                        .map(|hit| &hit.doc_id)
                        .collect::<BTreeSet<_>>()
                        == expected_ids.iter().collect::<BTreeSet<_>>(),
                    "immediate search returns exactly the selected store rules",
                )?;
                ensure(
                    index_files(&workspace_index)? == before,
                    "selected store mutation must leave every default index file unchanged",
                )
            };
            assert_searchable(std::slice::from_ref(&added.rule_id))?;
            let document = portable_document_for_contents(
                &added.workspace_id,
                &[
                    "Storeisolation run cargo fmt before release.",
                    "Storeisolation run cargo test before release.",
                ],
            );
            let imported = run_playbook_import(&workspace, &database, &document)?;
            ensure(
                imported.imported_count == 2 && imported.degraded.is_empty(),
                "selected store playbook batch publishes successfully",
            )?;
            let mut expected_ids = vec![added.rule_id];
            expected_ids.extend(
                imported
                    .decisions
                    .iter()
                    .filter_map(|decision| decision.imported_rule_id.clone()),
            );
            assert_searchable(&expected_ids)?;
            ensure(
                store_dir.join("index").is_dir(),
                "index is beside the selected database",
            )?;
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            let jobs = connection
                .list_search_index_jobs(&added.workspace_id, None)
                .map_err(|error| error.to_string())?;
            ensure(
                jobs.len() == 3 && jobs.iter().all(|job| job.status == "completed"),
                "direct and imported rules have completed durable publication jobs",
            )?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rule_and_playbook_selected_store_failure_keeps_publication_retryable() -> TestResult {
        for store_marker in [".ee", ".ee-campaign"] {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let workspace = temp.path().join("workspace with spaces");
            fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
            let workspace = workspace
                .canonicalize()
                .map_err(|error| error.to_string())?;
            let store_dir = temp.path().join("alternate store").join(store_marker);
            fs::create_dir_all(&store_dir).map_err(|error| error.to_string())?;
            let database = store_dir.join("ee.db");
            let blocker = temp.path().join("index-blocker");
            fs::create_dir(&blocker).map_err(|error| error.to_string())?;
            std::os::unix::fs::symlink(&blocker, store_dir.join("index"))
                .map_err(|error| error.to_string())?;

            let added = add_rule(&RuleAddOptions {
                workspace_path: &workspace,
                database_path: Some(&database),
                content: "Selected store rule must survive publication failure.",
                scope: "workspace",
                scope_pattern: None,
                maturity: "candidate",
                confidence: None,
                utility: 0.5,
                importance: 0.5,
                trust_class: "human_explicit",
                protected: false,
                tags: &[],
                source_memory_ids: &[],
                dry_run: false,
                actor: None,
            })
            .map_err(|error| error.message())?;
            let repair = rule_index_repair_command(&workspace, Some(&database));
            ensure(
                added.persisted && added.index_status == "queued",
                "selected store rule remains durable and truthfully queued",
            )?;
            ensure(
                added.degraded.iter().any(|entry| {
                    entry.code == "rule_index_publish_failed" && entry.repair == repair
                }),
                "selected store rule failure includes the exact database repair",
            )?;
            let document = portable_document_for_contents(
                &added.workspace_id,
                &["Selected store playbook rule must survive publication failure."],
            );
            let imported = run_playbook_import(&workspace, &database, &document)?;
            ensure(
                imported.imported_count == 1
                    && imported.degraded.iter().any(|entry| {
                        entry.code == "rule_index_publish_failed" && entry.repair == repair
                    }),
                "selected store playbook failure preserves the durable rule and repair",
            )?;
            let connection =
                DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            let jobs = connection
                .list_search_index_jobs(&added.workspace_id, None)
                .map_err(|error| error.to_string())?;
            ensure(
                jobs.len() == 2
                    && jobs
                        .iter()
                        .all(|job| matches!(job.status.as_str(), "pending" | "failed")),
                "all selected store publication jobs remain retryable",
            )?;
            ensure(
                !workspace.join(".ee/index").exists(),
                "failed selected store publication never creates an unrelated workspace index",
            )?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rule_add_survives_index_publish_failure_with_retryable_job() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir(temp.path().join(".ee")).map_err(|error| error.to_string())?;
        // Plant a real filesystem publication failure: the active index path
        // is a symlink, which the publisher refuses after claiming the job.
        let index_dir = temp
            .path()
            .join(".ee")
            .join(crate::core::index::DEFAULT_INDEX_SUBDIR);
        let blocked_target = temp.path().join(".ee").join("index-publish-blocker");
        std::fs::create_dir_all(&blocked_target).map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(&blocked_target, &index_dir)
            .map_err(|error| error.to_string())?;

        let report = add_rule(&RuleAddOptions {
            workspace_path: temp.path(),
            database_path: None,
            content: "Publish-failure rule must stay durable.",
            scope: "workspace",
            scope_pattern: None,
            maturity: "candidate",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "human_explicit",
            protected: false,
            tags: &[],
            source_memory_ids: &[],
            dry_run: false,
            actor: None,
        })
        .map_err(|error| error.message())?;
        let canonical_workspace = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let expected_repair = rule_index_repair_command(&canonical_workspace, None);

        ensure(
            report.persisted && report.status == "stored",
            "the source-of-truth rule write must survive publish failure",
        )?;
        ensure(
            report.index_status == "queued",
            "failed publication must not claim an indexed status",
        )?;
        ensure(
            report.degraded.iter().any(|entry| {
                entry.code == "rule_index_publish_failed" && entry.repair == expected_repair
            }),
            "publish failure must surface a truthful non-fatal degradation",
        )?;
        let json: serde_json::Value =
            serde_json::from_str(&report.data_json()).map_err(|error| error.to_string())?;
        ensure(
            json["degraded"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["code"] == "rule_index_publish_failed"
                        && entry["repair"] == expected_repair
                })
            }),
            "JSON rule failure carries the canonical workspace repair",
        )?;
        let human = report.human_summary();
        ensure(
            human.contains("rule_index_publish_failed") && human.contains(&expected_repair),
            "human rule failure carries the same code and exact repair as JSON",
        )?;

        let connection = DbConnection::open_file(Path::new(&report.database_path))
            .map_err(|error| error.to_string())?;
        ensure(
            connection
                .get_procedural_rule(&report.rule_id)
                .map_err(|error| error.to_string())?
                .is_some(),
            "durable rule row must remain readable",
        )?;
        let jobs = connection
            .list_search_index_jobs(&report.workspace_id, None)
            .map_err(|error| error.to_string())?;
        let retryable = jobs
            .iter()
            .filter(|job| {
                matches!(
                    job.status_enum(),
                    Some(
                        crate::db::SearchIndexJobStatus::Pending
                            | crate::db::SearchIndexJobStatus::Failed
                    )
                )
            })
            .count();
        ensure(
            retryable >= 1,
            "publish failure must leave durable retryable index work",
        )
    }

    #[test]
    fn rule_lifecycle_matrix_keeps_index_fresh_after_every_mutation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir(temp.path().join(".ee")).map_err(|error| error.to_string())?;

        let assert_fresh = |expect_hit_query: &str, rule_id: &str, label: &str| -> TestResult {
            let status =
                crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                    workspace_path: temp.path().to_path_buf(),
                    database_path: None,
                    index_dir: None,
                })
                .map_err(|error| format!("{label} index status: {error:?}"))?;
            ensure(
                status.health == crate::core::index::IndexHealth::Ready
                    && status.db_generation.is_some()
                    && status.db_generation == status.index_generation,
                &format!("{label}: db generation must equal index generation"),
            )?;
            let search = crate::core::search::run_search_with_filters(
                &crate::core::search::SearchOptions {
                    workspace_path: temp.path().to_path_buf(),
                    database_path: None,
                    index_dir: None,
                    query: expect_hit_query.to_owned(),
                    limit: 5,
                    speed: crate::search::SpeedMode::Instant,
                    explain: false,
                    as_of: None,
                    include_tombstoned: false,
                    include_expired: false,
                    include_future: false,
                    include_stale: false,
                    relevance_floor: Some(0.0),
                    dedup_mode: crate::core::search::SearchDedupMode::DocId,
                    source_mode: crate::core::search::SearchSourceMode::LexicalOnly,
                    strict_source_mode: true,
                    memory_scope: crate::models::MemoryScope::Workspace,
                    no_global: false,
                    strict_scope: false,
                },
                None,
                &[],
            )
            .map_err(|error| format!("{label} search: {error:?}"))?;
            ensure(
                search.results.iter().any(|hit| hit.doc_id == rule_id),
                &format!("{label}: current rule state must be searchable"),
            )?;
            ensure(
                !search
                    .degraded
                    .iter()
                    .any(|entry| entry.code == "search_index_stale"),
                &format!("{label}: no stale advisory"),
            )
        };

        let added = add_rule(&RuleAddOptions {
            workspace_path: temp.path(),
            database_path: None,
            content: "Matrix rule about staged provenance discipline.",
            scope: "workspace",
            scope_pattern: None,
            maturity: "candidate",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "human_explicit",
            protected: false,
            tags: &[],
            source_memory_ids: &[],
            dry_run: false,
            actor: None,
        })
        .map_err(|error| error.message())?;
        ensure(added.index_status == "indexed", "add must report indexed")?;
        let rule_id = added.rule_id.clone();
        assert_fresh("staged provenance discipline", &rule_id, "after add")?;

        let marked = mark_rule(&RuleMarkOptions {
            workspace_path: temp.path(),
            database_path: None,
            rule_id: &rule_id,
            trigger: "outcome_helpful",
            evidence: RuleMarkEvidenceOptions::default(),
            dry_run: false,
            actor: None,
        })
        .map_err(|error| error.message())?;
        ensure(
            marked.index_job_id.is_none() || marked.index_status == "indexed",
            "an indexable mark must report indexed",
        )?;
        assert_fresh("staged provenance discipline", &rule_id, "after mark")?;

        let updated = update_rule(&RuleUpdateOptions {
            workspace_path: temp.path(),
            database_path: None,
            rule_id: &rule_id,
            content: Some("Matrix rule updated toward coalesced drain proof."),
            scope: None,
            scope_pattern: None,
            clear_scope_pattern: false,
            trust_class: None,
            confidence: None,
            utility: None,
            importance: None,
            protected: None,
            tags: None,
            clear_tags: false,
            source_memory_ids: None,
            clear_source_memory_ids: false,
            dry_run: false,
            actor: None,
        })
        .map_err(|error| error.message())?;
        ensure(
            updated.index_status == "indexed",
            "update must report indexed",
        )?;
        assert_fresh("coalesced drain proof", &rule_id, "after update")?;

        let protected = protect_rule(&RuleProtectOptions {
            workspace_path: temp.path(),
            database_path: None,
            rule_id: &rule_id,
            protected: true,
            dry_run: false,
            actor: None,
        })
        .map_err(|error| error.message())?;
        ensure(
            protected.degraded.is_empty(),
            "healthy protect publication must not degrade",
        )?;
        assert_fresh("coalesced drain proof", &rule_id, "after protect")
    }

    #[test]
    fn rule_add_dry_run_canonicalizes_tags_and_sources() -> TestResult {
        let source_a = MemoryId::from_uuid(uuid::Uuid::from_u128(2)).to_string();
        let source_b = MemoryId::from_uuid(uuid::Uuid::from_u128(1)).to_string();
        let tags = vec!["Rust,CI".to_owned(), "rust".to_owned()];
        let sources = vec![source_a.clone(), source_b.clone(), source_a.clone()];
        let report = add_rule(&RuleAddOptions {
            workspace_path: Path::new("."),
            database_path: None,
            content: "Run cargo fmt --check before release.",
            scope: "workspace",
            scope_pattern: None,
            maturity: "candidate",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "human_explicit",
            protected: false,
            tags: &tags,
            source_memory_ids: &sources,
            dry_run: true,
            actor: None,
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.schema, RULE_ADD_SCHEMA_V1);
        assert_eq!(report.status, "dry_run");
        assert_eq!(report.tags, vec!["ci".to_owned(), "rust".to_owned()]);
        assert_eq!(report.source_memory_ids, vec![source_b, source_a]);
        assert_eq!(report.evidence.status, "declared_not_verified");
        ensure(!report.persisted, "dry-run must not persist")
    }

    #[test]
    fn rule_add_cannot_mint_peer_human_attested() -> TestResult {
        let error = add_rule(&RuleAddOptions {
            workspace_path: Path::new("."),
            database_path: None,
            content: "Use signed team admission for peer human rules.",
            scope: "workspace",
            scope_pattern: None,
            maturity: "candidate",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "peer_human_attested",
            protected: false,
            tags: &[],
            source_memory_ids: &[],
            dry_run: true,
            actor: None,
        })
        .expect_err("direct rule add must not mint peer attestation");

        ensure(
            error
                .message()
                .contains("signed active-member admission path"),
            "error should direct callers to the team import path",
        )
    }

    #[test]
    fn rule_update_cannot_preserve_peer_attestation_on_locally_changed_semantics() -> TestResult {
        let (tempdir, database_path, workspace_id) = rule_source_fixture()?;
        let rule_id = "rule_01234567890123456789054321";
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection
            .insert_procedural_rule(
                rule_id,
                &CreateProceduralRuleInput {
                    workspace_id: workspace_id.clone(),
                    content: "Run the signed team release procedure.".to_owned(),
                    confidence: 0.75,
                    utility: 0.7,
                    importance: 0.8,
                    trust_class: TrustClass::PeerHumanAttested.as_str().to_owned(),
                    scope: "directory".to_owned(),
                    scope_pattern: Some("src".to_owned()),
                    maturity: "candidate".to_owned(),
                    protected: false,
                    source_memory_ids: Vec::new(),
                    tags: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let base = RuleUpdateOptions {
            workspace_path: tempdir.path(),
            database_path: Some(&database_path),
            rule_id,
            content: None,
            scope: None,
            scope_pattern: None,
            clear_scope_pattern: false,
            trust_class: None,
            confidence: None,
            utility: None,
            importance: None,
            protected: None,
            tags: None,
            clear_tags: false,
            source_memory_ids: None,
            clear_source_memory_ids: false,
            dry_run: true,
            actor: Some("test"),
        };
        for dry_run in [true, false] {
            for (content, scope, scope_pattern, clear_scope_pattern) in [
                (
                    Some("Run a locally rewritten release procedure."),
                    None,
                    None,
                    false,
                ),
                // This changes only the scope kind, retaining the exact pattern.
                (None, Some("file_pattern"), None, false),
                (None, None, Some("tests"), false),
                (None, Some("workspace"), None, true),
                (None, Some("global"), None, false),
            ] {
                let error = update_rule(&RuleUpdateOptions {
                    content,
                    scope,
                    scope_pattern,
                    clear_scope_pattern,
                    dry_run,
                    ..base.clone()
                })
                .expect_err(
                    "local instruction or applicability edits must not retain peer attestation",
                );
                ensure(
                    error.message().contains("explicit lower --trust-class"),
                    format!("edit must require an explicit trust downgrade, got {error:?}"),
                )?;
            }
            let unchanged = update_rule(&RuleUpdateOptions {
                content: Some("Run the signed team release procedure."),
                scope: Some("directory"),
                scope_pattern: Some("src//./"),
                dry_run,
                ..base.clone()
            })
            .map_err(|error| error.message())?;
            ensure(
                !unchanged.changed
                    && !unchanged.persisted
                    && unchanged.rule.trust_class == TrustClass::PeerHumanAttested.as_str(),
                "normalized semantic no-op must retain attestation without writing",
            )?;
        }

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        ensure(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?
                == before,
            "refused and no-op updates must preserve every row, audit, job and generation",
        )?;
        connection.close().map_err(|error| error.to_string())?;

        let tags = vec!["release".to_owned()];
        for dry_run in [true, false] {
            let metadata = update_rule(&RuleUpdateOptions {
                utility: Some(0.6),
                tags: Some(&tags),
                dry_run,
                ..base.clone()
            })
            .map_err(|error| error.message())?;
            ensure(
                metadata.changed
                    && metadata.persisted != dry_run
                    && metadata.rule.trust_class == TrustClass::PeerHumanAttested.as_str()
                    && metadata.rule.scope == "directory"
                    && metadata.rule.scope_pattern.as_deref() == Some("src"),
                "local ranking and tags must preserve unchanged instruction attestation",
            )?;
        }
        // Recovery retains raw historical scope spelling. Canonicalizing it
        // during a metadata edit must not revoke unchanged applicability.
        let legacy_rule_id = "rule_01234567890123456789054322";
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let mut legacy = connection
            .get_procedural_rule(rule_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "peer-attested rule disappeared".to_owned())?;
        legacy.id = legacy_rule_id.to_owned();
        legacy.scope_pattern = Some("src//./".to_owned());
        connection
            .insert_procedural_rule_for_recovery(&legacy)
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        for dry_run in [true, false] {
            let metadata = update_rule(&RuleUpdateOptions {
                rule_id: legacy_rule_id,
                utility: Some(0.55),
                dry_run,
                ..base.clone()
            })
            .map_err(|error| error.message())?;
            ensure(
                metadata.changed
                    && metadata.persisted != dry_run
                    && metadata.rule.trust_class == TrustClass::PeerHumanAttested.as_str()
                    && metadata.rule.scope == "directory"
                    && metadata.rule.scope_pattern.as_deref() == Some("src"),
                "legacy scope spelling must normalize without losing peer attestation",
            )?;
        }
        for dry_run in [true, false] {
            let revised = update_rule(&RuleUpdateOptions {
                content: Some("Run a locally revised release procedure."),
                scope: Some("file_pattern"),
                scope_pattern: Some("tests/**/*.rs"),
                trust_class: Some("agent_assertion"),
                dry_run,
                ..base.clone()
            })
            .map_err(|error| error.message())?;
            ensure(
                revised.changed
                    && revised.persisted != dry_run
                    && revised.rule.trust_class == TrustClass::AgentAssertion.as_str()
                    && revised.rule.scope == "file_pattern"
                    && revised.rule.scope_pattern.as_deref() == Some("tests/**/*.rs"),
                "explicit trust downgrade must permit local instruction and applicability edits",
            )?;
        }
        Ok(())
    }

    #[test]
    fn rule_add_requires_scope_pattern_for_directory_rules() -> TestResult {
        let err = match add_rule(&RuleAddOptions {
            workspace_path: Path::new("."),
            database_path: None,
            content: "Use scoped rule.",
            scope: "directory",
            scope_pattern: None,
            maturity: "candidate",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "human_explicit",
            protected: false,
            tags: &[],
            source_memory_ids: &[],
            dry_run: true,
            actor: None,
        }) {
            Ok(_) => return Err("directory scope without pattern should fail".to_owned()),
            Err(err) => err,
        };

        ensure(
            matches!(err, DomainError::Usage { .. }),
            "expected usage error",
        )
    }

    #[test]
    fn rule_add_rejects_validated_without_evidence() -> TestResult {
        let err = match add_rule(&RuleAddOptions {
            workspace_path: Path::new("."),
            database_path: None,
            content: "A validated rule needs evidence.",
            scope: "workspace",
            scope_pattern: None,
            maturity: "validated",
            confidence: None,
            utility: 0.5,
            importance: 0.5,
            trust_class: "human_explicit",
            protected: false,
            tags: &[],
            source_memory_ids: &[],
            dry_run: true,
            actor: None,
        }) {
            Ok(_) => return Err("validated rule without evidence should fail".to_owned()),
            Err(err) => err,
        };

        ensure(
            err.message().contains("validated rules require"),
            "error should mention evidence requirement",
        )
    }

    #[test]
    fn rule_list_rejects_zero_limit_before_database_open() -> TestResult {
        let err = match list_rules(&RuleListOptions {
            workspace_path: Path::new("."),
            database_path: Some(Path::new("/definitely/not/ee.db")),
            maturity: None,
            scope: None,
            tag: None,
            include_tombstoned: false,
            limit: 0,
            offset: 0,
        }) {
            Ok(_) => return Err("zero list limit should fail".to_owned()),
            Err(err) => err,
        };

        ensure(
            err.message().contains("--limit must be greater than zero"),
            "error should mention limit",
        )
    }

    #[test]
    fn rule_show_rejects_invalid_rule_id_before_database_open() -> TestResult {
        let err = match show_rule(&RuleShowOptions {
            workspace_path: Path::new("."),
            database_path: Some(Path::new("/definitely/not/ee.db")),
            rule_id: "mem_00000000000000000000000001",
            include_tombstoned: false,
        }) {
            Ok(_) => return Err("wrong ID prefix should fail".to_owned()),
            Err(err) => err,
        };

        ensure(
            err.message().contains("invalid rule ID"),
            "error should mention invalid rule ID",
        )
    }

    #[test]
    fn rule_public_path_redaction_covers_windows_drive_casing_and_separator_variants() -> TestResult
    {
        let redacted = super::redact_rule_public_path_like_segments(
            r#"upper=C:\Users\alice\secret lower=c:\Users\alice\secret slash=Z:/Users/alice/secret mixed=d:/data/private done=ok"#,
        );

        ensure(
            redacted
                == *r#"upper=[REDACTED_PATH] lower=[REDACTED_PATH] slash=[REDACTED_PATH] mixed=[REDACTED_PATH] done=ok"#,
            format!(
                "rule public path redaction must cover Windows drive casing/separator variants; got: {redacted}"
            ),
        )
    }
}
