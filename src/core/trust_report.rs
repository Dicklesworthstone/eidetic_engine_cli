use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Value as JsonValue, json};

use crate::core::bayes::FeedbackSignal;
use crate::db::{
    DatabaseConfig, DbConnection, DbError, DbOperation, StoredFeedbackEvent, StoredMemory,
    pack_ledger_core_array, parse_stored_pack_ledger,
    read_pool::{PoolConfig, registered_process_read_pool},
};
use crate::models::TRUST_REPORT_SCHEMA_V1;

const DEFAULT_BUCKET_COUNT: usize = 5;
const DEFAULT_LEADERBOARD_LIMIT: usize = 10;
const DEFAULT_PACK_ITEM_LIMIT: u32 = 10_000;
const MAX_PACK_RECORD_SCAN: u32 = 512;

/// Options for the read-only trust calibration report.
#[derive(Clone, Debug)]
pub struct TrustReportOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub bucket_count: usize,
    pub leaderboard_limit: usize,
    pub pack_item_limit: u32,
}

impl TrustReportOptions {
    #[must_use]
    pub fn new(workspace_path: PathBuf) -> Self {
        Self {
            workspace_path,
            database_path: None,
            bucket_count: DEFAULT_BUCKET_COUNT,
            leaderboard_limit: DEFAULT_LEADERBOARD_LIMIT,
            pack_item_limit: DEFAULT_PACK_ITEM_LIMIT,
        }
    }
}

/// Error returned by the trust report use case.
#[derive(Debug)]
pub enum TrustReportError {
    Storage(DbError),
}

impl fmt::Display for TrustReportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for TrustReportError {}

impl From<DbError> for TrustReportError {
    fn from(error: DbError) -> Self {
        Self::Storage(error)
    }
}

/// Calibration and reliability report for recorded outcome feedback.
#[derive(Clone, Debug, PartialEq)]
pub struct TrustReport {
    pub schema: &'static str,
    pub workspace_id: String,
    pub memory_count: usize,
    pub memory_with_outcome_count: usize,
    pub outcome_event_count: usize,
    pub helpful_event_count: usize,
    pub harmful_event_count: usize,
    pub packed_memory_count: usize,
    pub packed_memory_with_outcome_count: usize,
    pub bucket_count: usize,
    pub expected_calibration_error: f64,
    pub buckets: Vec<CalibrationBucket>,
    pub most_helpful: Vec<ReliabilityLeader>,
    pub most_harmful: Vec<ReliabilityLeader>,
    pub attempt_families: Vec<AttemptFamilyTrustRow>,
    pub recommendations: Vec<TrustRecommendation>,
}

impl TrustReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        json!({
            "schema": self.schema,
            "workspaceId": self.workspace_id,
            "memoryCount": self.memory_count,
            "outcomeEvents": {
                "total": self.outcome_event_count,
                "helpful": self.helpful_event_count,
                "harmful": self.harmful_event_count
            },
            "outcomeCoverage": {
                "memoryCount": self.memory_count,
                "withOutcomeCount": self.memory_with_outcome_count,
                "ratio": stable_ratio(self.memory_with_outcome_count, self.memory_count),
                "packedMemoryCount": self.packed_memory_count,
                "packedWithOutcomeCount": self.packed_memory_with_outcome_count,
                "packedRatio": stable_ratio(
                    self.packed_memory_with_outcome_count,
                    self.packed_memory_count
                )
            },
            "calibration": {
                "bucketCount": self.bucket_count,
                "expectedCalibrationError": round6(self.expected_calibration_error),
                "buckets": self
                    .buckets
                    .iter()
                    .map(CalibrationBucket::data_json)
                    .collect::<Vec<_>>()
            },
            "reliability": {
                "mostHelpful": self
                    .most_helpful
                    .iter()
                    .map(ReliabilityLeader::data_json)
                    .collect::<Vec<_>>(),
                "mostHarmful": self
                    .most_harmful
                    .iter()
                    .map(ReliabilityLeader::data_json)
                    .collect::<Vec<_>>()
            },
            "attemptFamilies": {
                "familyCount": self.attempt_families.len(),
                "discountedFamilyCount": self.attempt_families
                    .iter()
                    .filter(|family| family.discount_factor < 1.0)
                    .count(),
                "promotionBlockedFamilyCount": self.attempt_families
                    .iter()
                    .filter(|family| !family.promotion_eligible)
                    .count(),
                "families": self.attempt_families
                    .iter()
                    .map(AttemptFamilyTrustRow::data_json)
                    .collect::<Vec<_>>()
            },
            "recommendations": self
                .recommendations
                .iter()
                .map(TrustRecommendation::data_json)
                .collect::<Vec<_>>()
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let coverage = stable_ratio(self.memory_with_outcome_count, self.memory_count) * 100.0;
        let packed_coverage = stable_ratio(
            self.packed_memory_with_outcome_count,
            self.packed_memory_count,
        ) * 100.0;
        let mut output = format!(
            "Trust report: ECE {:.3}; memory outcome coverage {:.1}% ({}/{}); packed-memory outcome coverage {:.1}% ({}/{}); {} attempt family/families; {} recommendation(s).",
            self.expected_calibration_error,
            coverage,
            self.memory_with_outcome_count,
            self.memory_count,
            packed_coverage,
            self.packed_memory_with_outcome_count,
            self.packed_memory_count,
            self.attempt_families.len(),
            self.recommendations.len()
        );
        for family in &self.attempt_families {
            output.push_str(&format!(
                "\n  {}: {}; selected discount {:.6}; promotion {} ({}).",
                family.family_alias,
                family.summary,
                family.discount_factor,
                family.promotion_posture,
                family.promotion_reason,
            ));
        }
        output
    }
}

/// Redaction-safe recorded-vs-declared attempt-family posture exposed by
/// `ee trust report`. Only the public family alias leaves the process.
#[derive(Clone, Debug, PartialEq)]
pub struct AttemptFamilyTrustRow {
    pub family_alias: String,
    pub declared_size: Option<u32>,
    pub recorded_slots: u32,
    pub selected_count: u32,
    pub rejected_count: u32,
    pub unslotted_count: u32,
    pub unrecorded_count: u32,
    pub discount_factor: f32,
    pub promotion_eligible: bool,
    pub promotion_posture: String,
    pub promotion_reason: String,
    pub summary: String,
}

impl AttemptFamilyTrustRow {
    #[must_use]
    fn data_json(&self) -> serde_json::Value {
        json!({
            "familyAlias": self.family_alias,
            "declaredSize": self.declared_size,
            "recordedSlots": self.recorded_slots,
            "selectedCount": self.selected_count,
            "rejectedCount": self.rejected_count,
            "unslottedCount": self.unslotted_count,
            "unrecordedCount": self.unrecorded_count,
            "selectedDiscountFactor": round6(f64::from(self.discount_factor)),
            "promotionEligible": self.promotion_eligible,
            "promotionPosture": self.promotion_posture,
            "promotionReason": self.promotion_reason,
            "summary": self.summary,
        })
    }
}

/// One confidence bucket in the calibration curve.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationBucket {
    pub index: usize,
    pub lower_bound: f64,
    pub upper_bound: f64,
    pub memory_count: usize,
    pub outcome_memory_count: usize,
    pub helpful_weight: f64,
    pub harmful_weight: f64,
    pub predicted_helpfulness: Option<f64>,
    pub observed_helpfulness: Option<f64>,
    pub calibration_error: Option<f64>,
    pub posture: CalibrationPosture,
}

impl CalibrationBucket {
    #[must_use]
    fn data_json(&self) -> serde_json::Value {
        json!({
            "index": self.index,
            "range": {
                "minInclusive": round6(self.lower_bound),
                "maxExclusive": round6(self.upper_bound)
            },
            "memoryCount": self.memory_count,
            "outcomeMemoryCount": self.outcome_memory_count,
            "helpfulWeight": round6(self.helpful_weight),
            "harmfulWeight": round6(self.harmful_weight),
            "predictedHelpfulness": self.predicted_helpfulness.map(round6),
            "observedHelpfulness": self.observed_helpfulness.map(round6),
            "calibrationError": self.calibration_error.map(round6),
            "posture": self.posture.as_str()
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CalibrationPosture {
    NoOutcomeSignal,
    Calibrated,
    OverConfident,
    UnderConfident,
}

impl CalibrationPosture {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoOutcomeSignal => "no_outcome_signal",
            Self::Calibrated => "calibrated",
            Self::OverConfident => "over_confident",
            Self::UnderConfident => "under_confident",
        }
    }
}

/// Reliability row for memories with recorded outcome feedback.
#[derive(Clone, Debug, PartialEq)]
pub struct ReliabilityLeader {
    pub memory_id: String,
    pub level: String,
    pub kind: String,
    pub confidence: f64,
    pub utility: f64,
    pub helpful_weight: f64,
    pub harmful_weight: f64,
    pub net_weight: f64,
    pub event_count: usize,
    pub content_preview: String,
    pub candidate_action: ReliabilityCandidateAction,
}

impl ReliabilityLeader {
    #[must_use]
    fn data_json(&self) -> serde_json::Value {
        json!({
            "memoryId": self.memory_id,
            "level": self.level,
            "kind": self.kind,
            "confidence": round6(self.confidence),
            "utility": round6(self.utility),
            "helpfulWeight": round6(self.helpful_weight),
            "harmfulWeight": round6(self.harmful_weight),
            "netWeight": round6(self.net_weight),
            "eventCount": self.event_count,
            "contentPreview": self.content_preview,
            "candidateAction": self.candidate_action.as_str()
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReliabilityCandidateAction {
    PromoteCandidate,
    QuarantineCandidate,
    Observe,
}

impl ReliabilityCandidateAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PromoteCandidate => "promote_candidate",
            Self::QuarantineCandidate => "quarantine_candidate",
            Self::Observe => "observe",
        }
    }
}

/// Non-mutating action proposal derived from the report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustRecommendation {
    pub code: &'static str,
    pub severity: &'static str,
    pub summary: String,
    pub command: Option<String>,
}

impl TrustRecommendation {
    #[must_use]
    fn data_json(&self) -> serde_json::Value {
        json!({
            "code": self.code,
            "severity": self.severity,
            "summary": self.summary,
            "command": self.command
        })
    }
}

/// Generate a read-only trust report from the workspace database.
pub fn generate_trust_report(options: TrustReportOptions) -> Result<TrustReport, TrustReportError> {
    let workspace_root = default_workspace_root(&options.workspace_path);
    let database_path = options
        .database_path
        .unwrap_or_else(|| default_workspace_database_path(&workspace_root));
    let read_pool = registered_process_read_pool(
        DatabaseConfig::file(database_path),
        PoolConfig::default_single(),
    );
    let read_snapshot = read_pool.pin_snapshot()?;
    let result = {
        let connection = read_snapshot.checked_connection()?;
        let workspace_id = resolve_workspace_id(connection, &workspace_root)?;
        let memories = connection.list_memories(&workspace_id, None, false)?;
        let feedback_events = connection.list_feedback_events(&workspace_id)?;
        let packed_memory_ids = verified_packed_memory_ids(
            connection,
            &workspace_id,
            options.pack_item_limit,
            Utc::now(),
        )?;
        let attempt_families = attempt_family_trust_rows(connection, &memories)?;

        Ok(build_trust_report(
            workspace_id,
            memories
                .iter()
                .map(MemoryTrustInput::from)
                .collect::<Vec<_>>(),
            feedback_events
                .iter()
                .map(FeedbackTrustInput::from)
                .collect::<Vec<_>>(),
            packed_memory_ids,
            attempt_families,
            options.bucket_count,
            options.leaderboard_limit,
        ))
    };
    read_snapshot.commit()?;
    result
}

fn attempt_family_trust_rows(
    connection: &DbConnection,
    memories: &[StoredMemory],
) -> Result<Vec<AttemptFamilyTrustRow>, TrustReportError> {
    let memory_ids = memories
        .iter()
        .map(|memory| memory.id.clone())
        .collect::<Vec<_>>();
    let snapshots = connection
        .get_attempt_family_membership_snapshots_for_memory_ids_in_current_snapshot(&memory_ids)?;
    let mut families = BTreeMap::new();
    for snapshot in snapshots.by_memory_id.values() {
        for family in &snapshot.families {
            families
                .entry(family.family_id.clone())
                .or_insert_with(|| family.multiplicity());
        }
    }
    Ok(families
        .into_values()
        .map(|family| {
            let posture = family.promotion_posture();
            AttemptFamilyTrustRow {
                family_alias: crate::models::public_attempt_family_alias(&family.family_id),
                declared_size: family.declared_size,
                recorded_slots: family.recorded_slots,
                selected_count: family.selected_count,
                rejected_count: family.rejected_count,
                unslotted_count: family.unslotted_count,
                unrecorded_count: family.unrecorded_count(),
                discount_factor: family.discount_factor(),
                promotion_eligible: family.is_promotion_eligible(),
                promotion_posture: posture.as_str().to_owned(),
                promotion_reason: posture.reason().to_owned(),
                summary: family.summary(),
            }
        })
        .collect())
}

fn verified_packed_memory_ids(
    connection: &DbConnection,
    workspace_id: &str,
    item_limit: u32,
    now: DateTime<Utc>,
) -> Result<BTreeSet<String>, TrustReportError> {
    let pack_ids = connection.list_recent_pack_record_ids_for_workspace(
        workspace_id,
        MAX_PACK_RECORD_SCAN.saturating_add(1),
    )?;
    let mut packed_memory_ids = BTreeSet::new();
    let item_limit = usize::try_from(item_limit).unwrap_or(usize::MAX);
    let mut admitted_items = 0_usize;
    let record_cap_exhausted = pack_ids.len() > MAX_PACK_RECORD_SCAN as usize;
    for pack_id in pack_ids.into_iter().take(MAX_PACK_RECORD_SCAN as usize) {
        if admitted_items >= item_limit {
            break;
        }
        let record = connection.get_pack_record(&pack_id)?.ok_or_else(|| {
            TrustReportError::Storage(DbError::MalformedRow {
                operation: DbOperation::Query,
                message: "pack history changed during trust report generation".to_owned(),
            })
        })?;
        if record.workspace_id != workspace_id {
            return Err(TrustReportError::Storage(DbError::MalformedRow {
                operation: DbOperation::Query,
                message: "pack history changed workspace during trust report generation".to_owned(),
            }));
        }
        let parsed = parse_stored_pack_ledger(&record);
        let ledger = parsed.available_ledger().ok_or_else(|| {
            TrustReportError::Storage(DbError::MalformedRow {
                operation: DbOperation::Query,
                message: format!(
                    "pack selection evidence is unavailable for trust reporting (status {})",
                    parsed.status.as_str()
                ),
            })
        })?;
        let created_at = ledger
            .get("createdAt")
            .and_then(JsonValue::as_str)
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc))
            .ok_or_else(|| {
                TrustReportError::Storage(DbError::MalformedRow {
                    operation: DbOperation::Query,
                    message: "verified pack selection evidence contained an invalid timestamp"
                        .to_owned(),
                })
            })?;
        if created_at > now {
            return Err(TrustReportError::Storage(DbError::MalformedRow {
                operation: DbOperation::Query,
                message: "verified pack selection evidence is later than the report clock"
                    .to_owned(),
            }));
        }
        let items = pack_ledger_core_array(ledger, "selectedItems").ok_or_else(|| {
            TrustReportError::Storage(DbError::MalformedRow {
                operation: DbOperation::Query,
                message: "verified pack selection evidence omitted selectedItems".to_owned(),
            })
        })?;
        for item in items {
            if admitted_items >= item_limit {
                break;
            }
            admitted_items = admitted_items.saturating_add(1);
            match crate::core::pack_selection_identity::classify(item).map_err(|message| {
                TrustReportError::Storage(DbError::MalformedRow {
                    operation: DbOperation::Query,
                    message: format!("verified pack selection evidence {message}"),
                })
            })? {
                crate::core::pack_selection_identity::PackSelectionIdentity::Memory(memory_id) => {
                    packed_memory_ids.insert(memory_id.to_owned());
                }
                crate::core::pack_selection_identity::PackSelectionIdentity::Native { .. } => {}
            }
        }
    }
    if admitted_items < item_limit && record_cap_exhausted {
        return Err(TrustReportError::Storage(DbError::MalformedRow {
            operation: DbOperation::Query,
            message: "pack history exceeded the bounded trust-report window".to_owned(),
        }));
    }
    Ok(packed_memory_ids)
}

fn build_trust_report(
    workspace_id: String,
    memories: Vec<MemoryTrustInput>,
    feedback_events: Vec<FeedbackTrustInput>,
    packed_memory_ids: BTreeSet<String>,
    attempt_families: Vec<AttemptFamilyTrustRow>,
    bucket_count: usize,
    leaderboard_limit: usize,
) -> TrustReport {
    let bucket_count = bucket_count.max(1);
    let leaderboard_limit = leaderboard_limit.max(1);
    let memory_ids = memories
        .iter()
        .map(|memory| memory.id.clone())
        .collect::<BTreeSet<_>>();
    let mut outcome_by_memory = BTreeMap::<String, OutcomeAggregate>::new();
    let mut helpful_event_count = 0_usize;
    let mut harmful_event_count = 0_usize;

    for event in feedback_events {
        if event.target_type != "memory" || !memory_ids.contains(&event.target_id) {
            continue;
        }
        let Some(weight) = positive_feedback_weight(event.weight) else {
            continue;
        };
        match FeedbackSignal::from_signal_str(&event.signal) {
            FeedbackSignal::Helpful => {
                helpful_event_count += 1;
                outcome_by_memory
                    .entry(event.target_id)
                    .or_default()
                    .record_helpful(weight);
            }
            FeedbackSignal::Harmful => {
                harmful_event_count += 1;
                outcome_by_memory
                    .entry(event.target_id)
                    .or_default()
                    .record_harmful(weight);
            }
            FeedbackSignal::Neutral => {}
        }
    }

    let mut bucket_builders = (0..bucket_count)
        .map(|index| BucketBuilder::new(index, bucket_count))
        .collect::<Vec<_>>();
    let mut reliability_rows = Vec::new();

    for memory in &memories {
        let confidence = clamp_unit(memory.confidence);
        let bucket_index = bucket_index(confidence, bucket_count);
        let outcome = outcome_by_memory.get(&memory.id);
        bucket_builders[bucket_index].memory_count += 1;
        if let Some(outcome) = outcome {
            bucket_builders[bucket_index].record_outcome(confidence, outcome);
            reliability_rows.push(ReliabilityLeader {
                memory_id: memory.id.clone(),
                level: memory.level.clone(),
                kind: memory.kind.clone(),
                confidence,
                utility: clamp_unit(memory.utility),
                helpful_weight: outcome.helpful_weight,
                harmful_weight: outcome.harmful_weight,
                net_weight: outcome.net_weight(),
                event_count: outcome.event_count,
                content_preview: content_preview(&memory.content),
                candidate_action: candidate_action(outcome),
            });
        }
    }

    let buckets = bucket_builders
        .into_iter()
        .map(BucketBuilder::finish)
        .collect::<Vec<_>>();
    let outcome_memory_count = outcome_by_memory.len();
    let expected_calibration_error = expected_calibration_error(&buckets, outcome_memory_count);

    let mut most_helpful = reliability_rows.clone();
    most_helpful.retain(|leader| leader.net_weight > 0.0);
    most_helpful.sort_by(compare_most_helpful);
    most_helpful.truncate(leaderboard_limit);

    let mut most_harmful = reliability_rows;
    most_harmful.retain(|leader| leader.net_weight < 0.0);
    most_harmful.sort_by(compare_most_harmful);
    most_harmful.truncate(leaderboard_limit);

    let packed_memory_count = packed_memory_ids.len();
    let packed_memory_with_outcome_count = packed_memory_ids
        .iter()
        .filter(|memory_id| outcome_by_memory.contains_key(*memory_id))
        .count();
    let outcome_event_count = helpful_event_count + harmful_event_count;
    let recommendations = recommendations(
        memories.len(),
        outcome_memory_count,
        packed_memory_count,
        packed_memory_with_outcome_count,
        expected_calibration_error,
        &most_harmful,
    );

    TrustReport {
        schema: TRUST_REPORT_SCHEMA_V1,
        workspace_id,
        memory_count: memories.len(),
        memory_with_outcome_count: outcome_memory_count,
        outcome_event_count,
        helpful_event_count,
        harmful_event_count,
        packed_memory_count,
        packed_memory_with_outcome_count,
        bucket_count,
        expected_calibration_error,
        buckets,
        most_helpful,
        most_harmful,
        attempt_families,
        recommendations,
    }
}

#[derive(Clone, Debug)]
struct MemoryTrustInput {
    id: String,
    level: String,
    kind: String,
    content: String,
    confidence: f32,
    utility: f32,
}

impl From<&StoredMemory> for MemoryTrustInput {
    fn from(memory: &StoredMemory) -> Self {
        Self {
            id: memory.id.clone(),
            level: memory.level.clone(),
            kind: memory.kind.clone(),
            content: memory.content.clone(),
            confidence: memory.confidence,
            utility: memory.utility,
        }
    }
}

#[derive(Clone, Debug)]
struct FeedbackTrustInput {
    target_type: String,
    target_id: String,
    signal: String,
    weight: f32,
}

impl From<&StoredFeedbackEvent> for FeedbackTrustInput {
    fn from(event: &StoredFeedbackEvent) -> Self {
        Self {
            target_type: event.target_type.clone(),
            target_id: event.target_id.clone(),
            signal: event.signal.clone(),
            weight: event.weight,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct OutcomeAggregate {
    helpful_weight: f64,
    harmful_weight: f64,
    event_count: usize,
}

impl OutcomeAggregate {
    fn record_helpful(&mut self, weight: f64) {
        self.helpful_weight += weight;
        self.event_count += 1;
    }

    fn record_harmful(&mut self, weight: f64) {
        self.harmful_weight += weight;
        self.event_count += 1;
    }

    fn net_weight(self) -> f64 {
        self.helpful_weight - self.harmful_weight
    }
}

#[derive(Clone, Debug)]
struct BucketBuilder {
    index: usize,
    lower_bound: f64,
    upper_bound: f64,
    memory_count: usize,
    outcome_memory_count: usize,
    predicted_sum: f64,
    helpful_weight: f64,
    harmful_weight: f64,
}

impl BucketBuilder {
    fn new(index: usize, bucket_count: usize) -> Self {
        let width = 1.0 / bucket_count as f64;
        Self {
            index,
            lower_bound: index as f64 * width,
            upper_bound: if index + 1 == bucket_count {
                1.0
            } else {
                (index + 1) as f64 * width
            },
            memory_count: 0,
            outcome_memory_count: 0,
            predicted_sum: 0.0,
            helpful_weight: 0.0,
            harmful_weight: 0.0,
        }
    }

    fn record_outcome(&mut self, confidence: f64, outcome: &OutcomeAggregate) {
        self.outcome_memory_count += 1;
        self.predicted_sum += confidence;
        self.helpful_weight += outcome.helpful_weight;
        self.harmful_weight += outcome.harmful_weight;
    }

    fn finish(self) -> CalibrationBucket {
        let predicted_helpfulness = if self.outcome_memory_count == 0 {
            None
        } else {
            Some(self.predicted_sum / self.outcome_memory_count as f64)
        };
        let total_outcome_weight = self.helpful_weight + self.harmful_weight;
        let observed_helpfulness = if total_outcome_weight <= f64::EPSILON {
            None
        } else {
            Some(self.helpful_weight / total_outcome_weight)
        };
        let calibration_error = predicted_helpfulness
            .zip(observed_helpfulness)
            .map(|(predicted, observed)| (predicted - observed).abs());
        let posture = match predicted_helpfulness.zip(observed_helpfulness) {
            None => CalibrationPosture::NoOutcomeSignal,
            Some((predicted, observed)) if (predicted - observed).abs() <= 0.05 => {
                CalibrationPosture::Calibrated
            }
            Some((predicted, observed)) if predicted > observed => {
                CalibrationPosture::OverConfident
            }
            Some(_) => CalibrationPosture::UnderConfident,
        };

        CalibrationBucket {
            index: self.index,
            lower_bound: self.lower_bound,
            upper_bound: self.upper_bound,
            memory_count: self.memory_count,
            outcome_memory_count: self.outcome_memory_count,
            helpful_weight: self.helpful_weight,
            harmful_weight: self.harmful_weight,
            predicted_helpfulness,
            observed_helpfulness,
            calibration_error,
            posture,
        }
    }
}

fn expected_calibration_error(buckets: &[CalibrationBucket], outcome_memory_count: usize) -> f64 {
    if outcome_memory_count == 0 {
        return 0.0;
    }
    buckets
        .iter()
        .filter_map(|bucket| {
            bucket.calibration_error.map(|error| {
                error * bucket.outcome_memory_count as f64 / outcome_memory_count as f64
            })
        })
        .sum()
}

fn compare_most_helpful(left: &ReliabilityLeader, right: &ReliabilityLeader) -> Ordering {
    compare_f64_desc(left.net_weight, right.net_weight)
        .then_with(|| compare_f64_desc(left.helpful_weight, right.helpful_weight))
        .then_with(|| left.memory_id.cmp(&right.memory_id))
}

fn compare_most_harmful(left: &ReliabilityLeader, right: &ReliabilityLeader) -> Ordering {
    compare_f64_asc(left.net_weight, right.net_weight)
        .then_with(|| compare_f64_desc(left.harmful_weight, right.harmful_weight))
        .then_with(|| left.memory_id.cmp(&right.memory_id))
}

fn compare_f64_desc(left: f64, right: f64) -> Ordering {
    right.partial_cmp(&left).unwrap_or(Ordering::Equal)
}

fn compare_f64_asc(left: f64, right: f64) -> Ordering {
    left.partial_cmp(&right).unwrap_or(Ordering::Equal)
}

fn positive_feedback_weight(weight: f32) -> Option<f64> {
    let weight = f64::from(weight);
    (weight.is_finite() && weight > 0.0).then_some(weight)
}

fn candidate_action(outcome: &OutcomeAggregate) -> ReliabilityCandidateAction {
    match outcome.net_weight() {
        net if net >= 2.0 => ReliabilityCandidateAction::PromoteCandidate,
        net if net <= -1.0 => ReliabilityCandidateAction::QuarantineCandidate,
        _ => ReliabilityCandidateAction::Observe,
    }
}

fn recommendations(
    memory_count: usize,
    outcome_memory_count: usize,
    packed_memory_count: usize,
    packed_memory_with_outcome_count: usize,
    expected_calibration_error: f64,
    most_harmful: &[ReliabilityLeader],
) -> Vec<TrustRecommendation> {
    let mut recommendations = Vec::new();
    if memory_count > 0 && stable_ratio(outcome_memory_count, memory_count) < 0.2 {
        recommendations.push(TrustRecommendation {
            code: "increase_outcome_coverage",
            severity: "medium",
            summary: "Outcome coverage is low; wire ambient capture and explicit outcome hooks for packed memories.".to_string(),
            command: Some("ee outcome <memory-id> --signal helpful|harmful --json".to_string()),
        });
    }
    if packed_memory_count > 0
        && stable_ratio(packed_memory_with_outcome_count, packed_memory_count) < 0.5
    {
        recommendations.push(TrustRecommendation {
            code: "close_packed_memory_feedback_loop",
            severity: "medium",
            summary: "Packed memories are not receiving enough outcome signal after use."
                .to_string(),
            command: Some(
                "ee pack <task> --json && ee outcome --pack <pack-id> --item <n> --signal helpful|harmful --json"
                    .to_string(),
            ),
        });
    }
    if expected_calibration_error > 0.2 {
        recommendations.push(TrustRecommendation {
            code: "review_confidence_calibration",
            severity: "warning",
            summary: "Observed helpfulness diverges from stored confidence; review confidence/decay policy before trusting rank scores.".to_string(),
            command: None,
        });
    }
    if most_harmful
        .first()
        .is_some_and(|leader| leader.net_weight <= -1.0)
    {
        recommendations.push(TrustRecommendation {
            code: "review_harmful_memory_candidates",
            severity: "high",
            summary: "One or more memories have net harmful outcomes; review quarantine candidates explicitly.".to_string(),
            command: Some("ee outcome quarantine list --json".to_string()),
        });
    }
    recommendations
}

fn bucket_index(confidence: f64, bucket_count: usize) -> usize {
    let bucket_count = bucket_count.max(1);
    let raw = (confidence * bucket_count as f64).floor() as usize;
    raw.min(bucket_count - 1)
}

fn stable_ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        round6(numerator as f64 / denominator as f64)
    }
}

fn clamp_unit(value: f32) -> f64 {
    let value = f64::from(value);
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn round6(value: f64) -> f64 {
    if value.is_finite() {
        (value * 1_000_000.0).round() / 1_000_000.0
    } else {
        0.0
    }
}

fn content_preview(content: &str) -> String {
    const MAX_CHARS: usize = 160;
    let collapsed = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_CHARS {
        return collapsed;
    }
    collapsed.chars().take(MAX_CHARS).collect()
}

fn default_workspace_root(workspace_path: &Path) -> PathBuf {
    crate::config::workspace::canonical_workspace_root_or_lexical(workspace_path)
}

fn default_workspace_database_path(workspace_path: &Path) -> PathBuf {
    crate::core::config_surface::resolve_workspace_database_path(workspace_path, None)
        .unwrap_or_else(|_| {
            default_workspace_root(workspace_path)
                .join(".ee")
                .join("ee.db")
        })
}

fn resolve_workspace_id(
    connection: &DbConnection,
    workspace_path: &Path,
) -> Result<String, DbError> {
    let requested = crate::core::curate::stable_workspace_id(workspace_path);
    if let Ok(Some(workspace)) = crate::core::workspace::select_existing_workspace_row(
        connection,
        &requested,
        &[workspace_path],
    ) {
        return Ok(workspace.id);
    }
    Ok(connection
        .get_workspace_by_path(&workspace_path.to_string_lossy())?
        .map(|workspace| workspace.id)
        .unwrap_or(requested))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(id: &str, confidence: f32, utility: f32, content: &str) -> MemoryTrustInput {
        MemoryTrustInput {
            id: id.to_string(),
            level: "procedural".to_string(),
            kind: "rule".to_string(),
            content: content.to_string(),
            confidence,
            utility,
        }
    }

    fn feedback(target_id: &str, signal: &str, weight: f32) -> FeedbackTrustInput {
        FeedbackTrustInput {
            target_type: "memory".to_string(),
            target_id: target_id.to_string(),
            signal: signal.to_string(),
            weight,
        }
    }

    #[test]
    fn human_summary_exposes_multiplicity_without_raw_family_id() {
        let raw_family_id = "AKIA-DO-NOT-LEAK-ATTEMPT-FAMILY";
        let family_alias = crate::models::public_attempt_family_alias(raw_family_id);
        let report = build_trust_report(
            "wsp_test".to_string(),
            Vec::new(),
            Vec::new(),
            BTreeSet::new(),
            vec![AttemptFamilyTrustRow {
                family_alias: family_alias.clone(),
                declared_size: Some(18),
                recorded_slots: 1,
                selected_count: 1,
                rejected_count: 0,
                unslotted_count: 0,
                unrecorded_count: 17,
                discount_factor: 1.0 / 18.0,
                promotion_eligible: false,
                promotion_posture: "blocked_incomplete".to_string(),
                promotion_reason: "17 declared attempt slots are unrecorded".to_string(),
                summary: "1 of 18 attempt slots recorded; 17 unrecorded".to_string(),
            }],
            5,
            10,
        );

        let human = report.human_summary();
        assert!(human.contains("1 of 18 attempt slots recorded; 17 unrecorded"));
        assert!(human.contains("selected discount 0.055556"));
        assert!(human.contains(&family_alias));
        assert!(!human.contains(raw_family_id));
    }

    #[test]
    fn calibration_curve_and_leaderboards_are_deterministic() {
        let memories = vec![
            memory("mem_a", 0.60, 0.70, "helpful rule"),
            memory("mem_b", 0.20, 0.30, "harmful rule"),
            memory("mem_c", 0.90, 0.50, "mixed rule"),
        ];
        let feedback_events = vec![
            feedback("mem_a", "helpful", 2.0),
            feedback("mem_b", "harmful", 1.0),
            feedback("mem_c", "positive", 1.0),
            feedback("mem_c", "negative", 1.0),
        ];
        let report = build_trust_report(
            "wsp_test".to_string(),
            memories,
            feedback_events,
            BTreeSet::from(["mem_a".to_string(), "mem_c".to_string()]),
            Vec::new(),
            5,
            10,
        );

        assert_eq!(report.memory_count, 3);
        assert_eq!(report.memory_with_outcome_count, 3);
        assert_eq!(report.helpful_event_count, 2);
        assert_eq!(report.harmful_event_count, 2);
        assert_eq!(report.packed_memory_with_outcome_count, 2);
        assert_eq!(round6(report.expected_calibration_error), 0.333333);
        assert_eq!(
            report.buckets[3].posture,
            CalibrationPosture::UnderConfident
        );
        assert_eq!(report.buckets[4].posture, CalibrationPosture::OverConfident);
        assert_eq!(report.most_helpful[0].memory_id, "mem_a");
        assert_eq!(
            report.most_helpful[0].candidate_action,
            ReliabilityCandidateAction::PromoteCandidate
        );
        assert_eq!(report.most_harmful[0].memory_id, "mem_b");
        assert_eq!(
            report.most_harmful[0].candidate_action,
            ReliabilityCandidateAction::QuarantineCandidate
        );
        assert!(
            report
                .recommendations
                .iter()
                .any(|recommendation| recommendation.code == "review_confidence_calibration")
        );
    }

    #[test]
    fn low_feedback_coverage_recommends_closing_the_loop_without_mutation() {
        let report = build_trust_report(
            "wsp_test".to_string(),
            vec![
                memory("mem_a", 0.80, 0.70, "rule one"),
                memory("mem_b", 0.20, 0.30, "rule two"),
                memory("mem_c", 0.60, 0.50, "rule three"),
                memory("mem_d", 0.40, 0.40, "rule four"),
                memory("mem_e", 0.50, 0.50, "rule five"),
            ],
            vec![feedback("mem_a", "helpful", 1.0)],
            BTreeSet::from([
                "mem_a".to_string(),
                "mem_b".to_string(),
                "mem_c".to_string(),
            ]),
            Vec::new(),
            5,
            10,
        );

        assert_eq!(report.memory_with_outcome_count, 1);
        assert_eq!(report.packed_memory_with_outcome_count, 1);
        assert!(
            report
                .recommendations
                .iter()
                .any(|recommendation| recommendation.code == "close_packed_memory_feedback_loop")
        );
        assert!(
            !report
                .recommendations
                .iter()
                .any(|recommendation| recommendation.summary.contains("auto"))
        );
    }

    #[test]
    fn stale_and_outdated_feedback_count_as_harmful_outcomes() {
        let report = build_trust_report(
            "wsp_test".to_string(),
            vec![
                memory("mem_outdated", 0.80, 0.40, "outdated convention"),
                memory("mem_stale", 0.70, 0.30, "stale rule"),
            ],
            vec![
                feedback("mem_stale", "stale", 1.0),
                feedback("mem_outdated", "outdated", 1.0),
            ],
            BTreeSet::from(["mem_stale".to_string()]),
            Vec::new(),
            5,
            10,
        );

        assert_eq!(report.memory_with_outcome_count, 2);
        assert_eq!(report.outcome_event_count, 2);
        assert_eq!(report.helpful_event_count, 0);
        assert_eq!(report.harmful_event_count, 2);
        assert_eq!(report.packed_memory_with_outcome_count, 1);
        assert!(
            report.most_helpful.is_empty(),
            "harmful-only workspaces should not populate mostHelpful"
        );
        assert_eq!(report.most_harmful[0].memory_id, "mem_outdated");
        assert_eq!(
            report.most_harmful[0].candidate_action,
            ReliabilityCandidateAction::QuarantineCandidate
        );
        assert!(
            report
                .recommendations
                .iter()
                .any(|recommendation| recommendation.code == "review_harmful_memory_candidates")
        );
    }

    #[test]
    fn helpful_only_feedback_does_not_populate_harmful_leaderboard() {
        let report = build_trust_report(
            "wsp_test".to_string(),
            vec![
                memory("mem_helpful_a", 0.80, 0.40, "useful convention"),
                memory("mem_helpful_b", 0.70, 0.30, "another useful rule"),
            ],
            vec![
                feedback("mem_helpful_a", "helpful", 1.0),
                feedback("mem_helpful_b", "positive", 1.0),
            ],
            BTreeSet::new(),
            Vec::new(),
            5,
            10,
        );

        assert_eq!(report.memory_with_outcome_count, 2);
        assert_eq!(report.helpful_event_count, 2);
        assert_eq!(report.harmful_event_count, 0);
        assert_eq!(report.most_helpful.len(), 2);
        assert!(
            report.most_harmful.is_empty(),
            "helpful-only workspaces should not populate mostHarmful"
        );
    }

    #[test]
    fn zero_and_non_finite_feedback_weights_do_not_create_outcome_signal() {
        let report = build_trust_report(
            "wsp_test".to_string(),
            vec![
                memory("mem_zero", 0.80, 0.40, "zero weight"),
                memory("mem_negative", 0.70, 0.30, "negative weight"),
                memory("mem_nan", 0.60, 0.20, "nan weight"),
                memory("mem_infinite", 0.50, 0.10, "infinite weight"),
                memory("mem_real", 0.40, 0.30, "real outcome"),
            ],
            vec![
                feedback("mem_zero", "helpful", 0.0),
                feedback("mem_negative", "harmful", -1.0),
                feedback("mem_nan", "helpful", f32::NAN),
                feedback("mem_infinite", "harmful", f32::INFINITY),
                feedback("mem_real", "helpful", 1.0),
            ],
            BTreeSet::from([
                "mem_zero".to_string(),
                "mem_negative".to_string(),
                "mem_nan".to_string(),
                "mem_infinite".to_string(),
                "mem_real".to_string(),
            ]),
            Vec::new(),
            5,
            10,
        );

        assert_eq!(report.memory_with_outcome_count, 1);
        assert_eq!(report.outcome_event_count, 1);
        assert_eq!(report.helpful_event_count, 1);
        assert_eq!(report.harmful_event_count, 0);
        assert_eq!(report.packed_memory_with_outcome_count, 1);
        assert_eq!(report.most_helpful.len(), 1);
        assert_eq!(report.most_helpful[0].memory_id, "mem_real");
        assert!(report.most_harmful.is_empty());
    }

    #[test]
    fn empty_report_coerces_boundaries_without_false_recommendations() {
        let report = build_trust_report(
            "wsp_test".to_string(),
            Vec::new(),
            vec![feedback("missing_memory", "helpful", 1.0)],
            BTreeSet::new(),
            Vec::new(),
            0,
            0,
        );

        assert_eq!(report.memory_count, 0);
        assert_eq!(report.memory_with_outcome_count, 0);
        assert_eq!(report.outcome_event_count, 0);
        assert_eq!(
            report.bucket_count, 1,
            "bucket count has a safe lower bound"
        );
        assert_eq!(report.buckets.len(), 1);
        assert_eq!(
            report.buckets[0].posture,
            CalibrationPosture::NoOutcomeSignal
        );
        assert_eq!(report.expected_calibration_error, 0.0);
        assert!(report.most_helpful.is_empty());
        assert!(report.most_harmful.is_empty());
        assert!(
            report.recommendations.is_empty(),
            "an empty workspace should not invent trust actions"
        );
        assert_eq!(
            report.data_json()["outcomeCoverage"]["ratio"],
            serde_json::json!(0.0)
        );
    }
}
