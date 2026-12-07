//! Compatibility adapter for the original agent's `export memories` JSON array.
//! Only that data format is admitted; repository files and SQLite stores remain
//! scanner inputs. Storage, replay protection, and index publication belong to
//! the native JSONL importer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde::de::{DeserializeSeed, Error as _, SeqAccess, Visitor};
use serde_json::{Value as JsonValue, json};

use crate::core::jsonl_import::{
    JsonlImportError, JsonlImportOptions, JsonlImportReport, import_jsonl_records_from_text,
};
use crate::models::{
    EXPORT_FOOTER_SCHEMA_V1, EXPORT_HEADER_SCHEMA_V1, EXPORT_MEMORY_SCHEMA_V1,
    EXPORT_TAG_SCHEMA_V1, IMPORT_EIDETIC_LEGACY_SCHEMA_V1, MemoryContent, MemoryId, MemoryKind,
    MemoryLevel, Tag,
};

pub const LEGACY_EXPORT_MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
pub const LEGACY_EXPORT_MAX_RECORDS: usize = 10_000;
const MAX_RECORD_METADATA_BYTES: usize = 256 * 1024;
const MAX_RECORD_TAGS: usize = 256;
const LEGACY_CONFIDENCE_CAP: f64 = 0.30;
const MAX_ADAPTED_BYTES: usize = LEGACY_EXPORT_MAX_INPUT_BYTES as usize;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LegacyExportImportOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub source_path: PathBuf,
    /// Stable caller-selected identity for one legacy store, independent of
    /// export filenames and changing export contents.
    pub source_namespace: String,
    pub dry_run: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LegacyExportImportReport {
    pub status: String,
    pub dry_run: bool,
    pub native_import: Option<JsonlImportReport>,
    workspace_path: String,
    database_path: String,
    source_path: String,
    source_namespace: String,
    source_hash: String,
    record_count: usize,
    metadata_records_ignored: usize,
    metadata_fields_ignored: usize,
    records: Vec<JsonValue>,
    issues: Vec<JsonValue>,
}

impl LegacyExportImportReport {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let mut issues = self.issues.clone();
        if let Some(import) = &self.native_import {
            issues.extend(import.issues.iter().map(|issue| {
                json!({
                    "recordIndex": JsonValue::Null,
                    "code": issue.code,
                    "severity": issue.severity.as_str(),
                    "message": issue.message,
                    "repair": issue.repair,
                })
            }));
        }
        json!({
            "schema": IMPORT_EIDETIC_LEGACY_SCHEMA_V1,
            "command": "import eidetic-legacy",
            "sourceFormat": "memory-export",
            "workspacePath": self.workspace_path,
            "databasePath": self.database_path,
            "sourcePath": self.source_path,
            "sourceId": self.source_namespace,
            "sourceHash": self.source_hash,
            "dryRun": self.dry_run,
            "status": self.status,
            "recordCount": self.record_count,
            "preparedCount": self.records.len(),
            "metadataRecordsIgnored": self.metadata_records_ignored,
            "metadataFieldsIgnored": self.metadata_fields_ignored,
            "memoriesImported": self.native_import.as_ref().map_or(0, |r| r.memories_imported),
            "memoriesSkippedDuplicate": self.native_import.as_ref().map_or(0, |r| r.memories_skipped_duplicate),
            "importedMemoryIds": self.native_import.as_ref().map_or_else(Vec::new, |r| r.imported_memory_ids.clone()),
            "records": self.records,
            "issues": issues,
        })
    }

    #[must_use]
    pub fn degraded_json(&self) -> Vec<JsonValue> {
        self.native_import
            .as_ref()
            .map_or_else(Vec::new, JsonlImportReport::degraded_json)
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mode = if self.dry_run { "DRY RUN: " } else { "" };
        let imported = self
            .native_import
            .as_ref()
            .map_or(0, |r| r.memories_imported);
        let duplicates = self
            .native_import
            .as_ref()
            .map_or(0, |r| r.memories_skipped_duplicate);
        let mut output = format!(
            "{mode}legacy memory export {}: {} of {} records prepared, {imported} memories imported, {duplicates} existing identities preserved; {} metadata fields not imported.\n",
            self.status,
            self.records.len(),
            self.record_count,
            self.metadata_fields_ignored,
        );
        let data = self.data_json();
        for issue in data["issues"].as_array().into_iter().flatten() {
            if let (Some(code), Some(message)) = (issue["code"].as_str(), issue["message"].as_str())
            {
                output.push_str(&format!("  [{code}] {message}\n"));
            }
        }
        output
    }
}

#[derive(Debug)]
pub enum LegacyExportImportError {
    InvalidOptions(&'static str),
    Source(super::LegacyImportScanError),
    Read { message: String },
    Import(JsonlImportError),
}

impl LegacyExportImportError {
    #[must_use]
    pub const fn repair_hint(&self) -> Option<&'static str> {
        match self {
            Self::InvalidOptions(_) => Some(
                "use a non-secret --source-id of 1-128 ASCII letters, digits, dots, underscores, or hyphens",
            ),
            Self::Source(_) | Self::Read { .. } => Some(
                "pass a regular UTF-8 JSON file produced by the legacy export memories command",
            ),
            Self::Import(error) => error.repair_hint(),
        }
    }
}

impl fmt::Display for LegacyExportImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidOptions(message) => (*message).to_owned(),
            Self::Source(error) => error.to_string(),
            Self::Read { message } => message.clone(),
            Self::Import(error) => error.to_string(),
        };
        formatter.write_str(&super::redact_legacy_import_source_path(&message))
    }
}

impl std::error::Error for LegacyExportImportError {}

/// Exact field names emitted by the original agent's memory-export command.
/// Unknown fields and duplicate keys are rejected instead of acquiring meaning
/// as native trust, filesystem, revision, or execution controls.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyMemoryExportRecord {
    id: i64,
    content: String,
    memory_type: String,
    level: String,
    importance: f64,
    confidence: f64,
    tags_json: Option<String>,
    meta_json: Option<String>,
    created_at: String,
}

struct LegacyArraySeed<'a> {
    record_index: &'a mut usize,
}

impl<'de> DeserializeSeed<'de> for LegacyArraySeed<'_> {
    type Value = Vec<LegacyMemoryExportRecord>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for LegacyArraySeed<'_> {
    type Value = Vec<LegacyMemoryExportRecord>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded array of legacy memory-export records")
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut records = Vec::new();
        loop {
            *self.record_index = records.len() + 1;
            let Some(record) = sequence.next_element::<LegacyMemoryExportRecord>()? else {
                return Ok(records);
            };
            if records.len() == LEGACY_EXPORT_MAX_RECORDS {
                return Err(A::Error::custom("legacy export record limit exceeded"));
            }
            records.push(record);
        }
    }
}

struct PreparedLegacyMemory {
    memory_id: String,
    record: JsonValue,
    tags: Vec<String>,
    preview: JsonValue,
    metadata_fields_ignored: usize,
    timestamp_assumed_utc: bool,
}

/// Preview or import the strict legacy memory-export array. Every record is
/// validated and screened before the native writer can create any destination
/// directory, database, workspace, memory, audit event, or index job.
pub fn import_eidetic_legacy_export(
    options: &LegacyExportImportOptions,
) -> Result<LegacyExportImportReport, LegacyExportImportError> {
    validate_source_namespace(&options.source_namespace)?;
    let workspace_path =
        crate::config::workspace::canonical_workspace_root_or_lexical(&options.workspace_path);
    let database_path = crate::core::config_surface::resolve_workspace_database_path(
        &workspace_path,
        options.database_path.as_deref(),
    )
    .map_err(|error| LegacyExportImportError::Import(JsonlImportError::Configuration(error)))?;
    let database_display =
        crate::config::workspace::canonical_workspace_root_or_lexical(&database_path);
    let source_path = super::canonicalize_existing_source(&options.source_path)
        .map_err(LegacyExportImportError::Source)?;
    super::ensure_legacy_scan_file_is_regular(&source_path)
        .map_err(LegacyExportImportError::Source)?;
    let input = read_export_bounded(&source_path, LEGACY_EXPORT_MAX_INPUT_BYTES)?;
    let source_hash = hash_bytes(input.as_bytes());
    let source_display = super::redact_legacy_import_source_path(&source_path.to_string_lossy());
    let mut report = LegacyExportImportReport {
        status: if options.dry_run {
            "dry_run"
        } else {
            "completed"
        }
        .to_owned(),
        dry_run: options.dry_run,
        native_import: None,
        workspace_path: workspace_path.display().to_string(),
        database_path: database_display.display().to_string(),
        source_path: source_display.clone(),
        source_namespace: options.source_namespace.clone(),
        source_hash: source_hash.clone(),
        record_count: 0,
        metadata_records_ignored: 0,
        metadata_fields_ignored: 0,
        records: Vec::new(),
        issues: Vec::new(),
    };
    let mut record_index = 0;
    let mut deserializer = serde_json::Deserializer::from_str(&input);
    let parsed = LegacyArraySeed {
        record_index: &mut record_index,
    }
    .deserialize(&mut deserializer);
    let records = match parsed {
        Ok(records) if deserializer.end().is_ok() => records,
        _ => {
            report.status = "rejected".to_owned();
            report.issues.push(issue(
                (record_index > 0).then_some(record_index),
                "invalid_legacy_export",
                "error",
                "Expected a JSON array of at most 10000 legacy memory-export records with the documented field names and types; duplicate keys and trailing data are not accepted.",
            ));
            return Ok(report);
        }
    };
    report.record_count = records.len();
    let workspace_id = crate::core::workspace::stable_workspace_id(&workspace_path);
    let namespace_hash = hash_bytes(options.source_namespace.as_bytes());
    let source_path_hash = hash_bytes(source_path.to_string_lossy().as_bytes());
    let mut seen_ids = BTreeSet::new();
    let mut prepared = Vec::new();
    let mut provenance = BTreeMap::new();

    for (index, record) in records.into_iter().enumerate() {
        let index = index + 1;
        if !seen_ids.insert(record.id) {
            report.issues.push(issue(
                Some(index),
                "duplicate_legacy_memory_id",
                "error",
                "Each legacy memory ID must occur only once in an export.",
            ));
            continue;
        }
        match prepare_record(record, index, &workspace_id, &namespace_hash) {
            Ok(memory) => {
                if memory.metadata_fields_ignored > 0 {
                    report.metadata_records_ignored += 1;
                    report.metadata_fields_ignored += memory.metadata_fields_ignored;
                    report.issues.push(issue(
                        Some(index),
                        "legacy_metadata_not_imported",
                        "warning",
                        "Arbitrary meta_json fields are not restored; the source record hash retains their provenance. Metadata cannot set trust, paths, or native sidecars.",
                    ));
                }
                if memory.timestamp_assumed_utc {
                    report.issues.push(issue(
                        Some(index),
                        "legacy_timestamp_normalized_utc",
                        "warning",
                        "A timezone-free legacy timestamp was interpreted as UTC, matching the original writer's UTC timestamps and SQLite export behavior.",
                    ));
                }
                provenance.insert(
                    memory.memory_id.clone(),
                    json!({
                        "schema": IMPORT_EIDETIC_LEGACY_SCHEMA_V1,
                        "sourceType": "eidetic_legacy",
                        "sourceId": options.source_namespace,
                        "sourcePath": source_display,
                        "sourcePathHash": source_path_hash,
                        "sourceHash": source_hash,
                        "sourceRecordHash": memory.preview["sourceRecordHash"],
                        "legacyId": memory.preview["legacyId"],
                        "recordIndex": index,
                        "metadataFieldsIgnored": memory.metadata_fields_ignored,
                        "timestampAssumedUtc": memory.timestamp_assumed_utc,
                    }),
                );
                report.records.push(memory.preview.clone());
                prepared.push(memory);
            }
            Err((code, message)) => {
                report
                    .issues
                    .push(issue(Some(index), code, "error", message));
            }
        }
    }
    if report
        .issues
        .iter()
        .any(|entry| entry["severity"] == "error")
    {
        report.status = "rejected".to_owned();
        return Ok(report);
    }
    if source_overlaps_destination(&source_path, &workspace_path, &database_path) {
        report.status = "rejected".to_owned();
        report.issues.push(issue(
            None,
            "legacy_source_overlaps_destination",
            "error",
            "The legacy source must be outside the destination database, its sidecars, and its derived index.",
        ));
        return Ok(report);
    }
    if prepared.is_empty() {
        return Ok(report);
    }

    let adapted = match adapt_jsonl(&prepared, &workspace_id, &source_hash) {
        Ok(adapted) => adapted,
        Err((code, message)) => {
            report.status = "rejected".to_owned();
            report.issues.push(issue(None, code, "error", message));
            return Ok(report);
        }
    };
    let native = import_jsonl_records_from_text(
        &JsonlImportOptions {
            workspace_path,
            database_path: options.database_path.clone(),
            source_path,
            dry_run: options.dry_run,
        },
        &adapted,
        &provenance,
    )
    .map_err(LegacyExportImportError::Import)?;
    report.status = native.status.clone();
    report.native_import = Some(native);
    Ok(report)
}

fn validate_source_namespace(namespace: &str) -> Result<(), LegacyExportImportError> {
    let valid = !namespace.is_empty()
        && namespace.len() <= 128
        && namespace
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid || external_field_is_unsafe(namespace) {
        return Err(LegacyExportImportError::InvalidOptions(
            "Invalid legacy source identity; use a short non-secret identifier.",
        ));
    }
    Ok(())
}

fn read_export_bounded(path: &Path, limit: u64) -> Result<String, LegacyExportImportError> {
    let file = File::open(path).map_err(|error| LegacyExportImportError::Read {
        message: format!("Unable to read legacy export: {error}"),
    })?;
    if file
        .metadata()
        .map_err(|error| LegacyExportImportError::Read {
            message: format!("Unable to inspect legacy export: {error}"),
        })?
        .len()
        > limit
    {
        return Err(LegacyExportImportError::Read {
            message: format!("Legacy export exceeds the {limit}-byte input limit"),
        });
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| LegacyExportImportError::Read {
            message: format!("Unable to read legacy export: {error}"),
        })?;
    if bytes.len() as u64 > limit {
        return Err(LegacyExportImportError::Read {
            message: format!("Legacy export exceeds the {limit}-byte input limit"),
        });
    }
    String::from_utf8(bytes).map_err(|_| LegacyExportImportError::Read {
        message: "Legacy memory export must contain UTF-8 JSON".to_owned(),
    })
}

type RecordError = (&'static str, &'static str);

fn prepare_record(
    record: LegacyMemoryExportRecord,
    record_index: usize,
    workspace_id: &str,
    namespace_hash: &str,
) -> Result<PreparedLegacyMemory, RecordError> {
    if record.id <= 0 {
        return Err((
            "invalid_legacy_memory_id",
            "Legacy memory IDs must be positive integers.",
        ));
    }
    let level = record.level.parse::<MemoryLevel>().map_err(|_| {
        (
            "invalid_legacy_level",
            "Legacy level must be WORKING, EPISODIC, SEMANTIC, or PROCEDURAL.",
        )
    })?;
    let kind = record.memory_type.parse::<MemoryKind>().map_err(|_| {
        (
            "invalid_legacy_memory_type",
            "Legacy memory_type must map to a valid memory kind identifier.",
        )
    })?;
    for value in [record.memory_type.as_str(), kind.as_str()] {
        if external_field_is_unsafe(value) {
            return Err((
                "unsafe_legacy_memory_type",
                "Legacy memory_type requires review before import.",
            ));
        }
    }
    if !record.importance.is_finite()
        || !(0.0..=1.0).contains(&record.importance)
        || !record.confidence.is_finite()
        || !(0.0..=1.0).contains(&record.confidence)
    {
        return Err((
            "invalid_legacy_score",
            "Legacy importance and confidence must be finite numbers between 0 and 1.",
        ));
    }
    let (created_at, timestamp_assumed_utc) = normalize_legacy_timestamp(&record.created_at).ok_or((
        "invalid_legacy_timestamp",
        "Legacy created_at must be an ISO timestamp with an offset or the original writer's timezone-free UTC form.",
    ))?;
    let tags = parse_legacy_tags(record.tags_json.as_deref())?;
    let metadata = parse_legacy_metadata(record.meta_json.as_deref())?;
    let metadata_fields_ignored = metadata.len();
    let source_record_hash = hash_bytes(
        canonical_json(json!({
            "id": record.id,
            "content": record.content,
            "memory_type": kind.as_str(),
            "level": level.as_str(),
            "importance": record.importance,
            "confidence": record.confidence,
            "tags": tags,
            "metadata": metadata,
            "created_at": created_at,
        }))
        .to_string()
        .as_bytes(),
    );
    MemoryContent::parse(&record.content).map_err(|_| {
        (
            "invalid_legacy_content",
            "Legacy content must be a non-empty memory within the native content byte limit.",
        )
    })?;
    let screen = crate::policy::screen_external_text_for_ingestion(&record.content);
    if screen.instruction_like
        || !screen.rejected_reasons.is_empty()
        || screen
            .redacted_reasons
            .iter()
            .any(|reason| reason.starts_with("external_ingestion_"))
    {
        return Err((
            "legacy_content_requires_review",
            "Instruction-like or withheld legacy content requires review; no records were imported.",
        ));
    }
    let content = MemoryContent::parse(&screen.content).map_err(|_| {
        (
            "invalid_legacy_content",
            "Screened legacy content is outside the native memory bounds.",
        )
    })?;
    let confidence = record.confidence.min(LEGACY_CONFIDENCE_CAP);
    let memory_id = legacy_memory_id(workspace_id, namespace_hash, record.id);
    let provenance_uri = format!(
        "jsonl-import://eidetic-legacy/{}/{id}?record={}",
        namespace_hash.trim_start_matches("blake3:"),
        source_record_hash.trim_start_matches("blake3:"),
        id = record.id,
    );
    let preview = json!({
        "recordIndex": record_index,
        "legacyId": record.id,
        "memoryId": memory_id,
        "level": level.as_str(),
        "kind": kind.as_str(),
        "confidence": confidence,
        "importance": record.importance,
        "trustClass": "legacy_import",
        "createdAt": created_at,
        "contentPreview": content.as_str().chars().take(160).collect::<String>(),
        "sourceRecordHash": source_record_hash,
        "provenanceUri": provenance_uri,
        "redacted": screen.redacted,
        "redactionReasons": screen.redacted_reasons,
    });
    let memory = json!({
        "schema": EXPORT_MEMORY_SCHEMA_V1,
        "memory_id": memory_id,
        "workspace_id": workspace_id,
        "level": level.as_str(),
        "kind": kind.as_str(),
        "content": content.as_str(),
        "confidence": confidence,
        "importance": record.importance,
        "utility": 0.5,
        "trust_class": "legacy_import",
        "trust_subclass": "eidetic-legacy",
        "created_at": created_at,
        "updated_at": created_at,
        "valid_from": created_at,
        "superseded_at": JsonValue::Null,
        "source_agent": "eidetic-legacy",
        "provenance_uri": provenance_uri,
        "redacted": screen.redacted,
        "redaction_reason": if screen.redacted { Some(screen.redacted_reasons.join(",")) } else { None },
    });
    Ok(PreparedLegacyMemory {
        memory_id,
        record: memory,
        tags,
        preview,
        metadata_fields_ignored,
        timestamp_assumed_utc,
    })
}

fn external_field_is_unsafe(value: &str) -> bool {
    let screen = crate::policy::screen_external_text_for_ingestion(value);
    screen.redacted || screen.instruction_like || !screen.rejected_reasons.is_empty()
}

fn parse_legacy_tags(raw: Option<&str>) -> Result<Vec<String>, RecordError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.len() > MAX_RECORD_METADATA_BYTES {
        return Err((
            "invalid_legacy_tags",
            "Legacy tags_json exceeds its byte limit.",
        ));
    }
    let tags: Vec<String> = serde_json::from_str(raw).map_err(|_| {
        (
            "invalid_legacy_tags",
            "Legacy tags_json must encode an array of strings.",
        )
    })?;
    if tags.len() > MAX_RECORD_TAGS {
        return Err((
            "invalid_legacy_tags",
            "Legacy tags_json exceeds the 256-tag record limit.",
        ));
    }
    let mut canonical = BTreeSet::new();
    for tag in tags {
        let parsed = Tag::parse(&tag).map_err(|_| {
            (
                "invalid_legacy_tags",
                "A legacy tag cannot be represented as a native memory tag.",
            )
        })?;
        if external_field_is_unsafe(&tag) || external_field_is_unsafe(parsed.as_str()) {
            return Err((
                "unsafe_legacy_tags",
                "Legacy tags require review before import; no records were imported.",
            ));
        }
        canonical.insert(parsed.to_string());
    }
    Ok(canonical.into_iter().collect())
}

fn parse_legacy_metadata(raw: Option<&str>) -> Result<BTreeMap<String, JsonValue>, RecordError> {
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    if raw.len() > MAX_RECORD_METADATA_BYTES {
        return Err((
            "invalid_legacy_metadata",
            "Legacy meta_json exceeds its byte limit.",
        ));
    }
    serde_json::from_str(raw).map_err(|_| {
        (
            "invalid_legacy_metadata",
            "Legacy meta_json must encode a JSON object; arbitrary metadata is reported but not imported.",
        )
    })
}

fn normalize_legacy_timestamp(raw: &str) -> Option<(String, bool)> {
    if let Ok(timestamp) = DateTime::parse_from_rfc3339(raw) {
        return Some((
            timestamp
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            false,
        ));
    }
    // The original writer creates UTC datetimes. SQLite can return a naive
    // datetime to its JSON exporter, whose isoformat() then omits the offset.
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|timestamp| {
            (
                timestamp
                    .and_utc()
                    .to_rfc3339_opts(SecondsFormat::AutoSi, true),
                true,
            )
        })
}

fn canonical_json(value: JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(object) => {
            let sorted = object.into_iter().collect::<BTreeMap<_, _>>();
            JsonValue::Object(
                sorted
                    .into_iter()
                    .map(|(key, value)| (key, canonical_json(value)))
                    .collect(),
            )
        }
        JsonValue::Array(array) => {
            JsonValue::Array(array.into_iter().map(canonical_json).collect())
        }
        other => other,
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

fn legacy_memory_id(workspace_id: &str, namespace_hash: &str, legacy_id: i64) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ee.eidetic-legacy.memory-export.v1\0");
    for part in [workspace_id.as_bytes(), namespace_hash.as_bytes()] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.update(&legacy_id.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    MemoryId::from_uuid(uuid::Uuid::from_bytes(bytes)).to_string()
}

fn adapt_jsonl(
    records: &[PreparedLegacyMemory],
    workspace_id: &str,
    source_hash: &str,
) -> Result<String, RecordError> {
    let created_at = &records[0].record["created_at"];
    let export_id = format!("legacy-{}", source_hash.trim_start_matches("blake3:"));
    let tag_count: usize = records.iter().map(|memory| memory.tags.len()).sum();
    let mut output = String::new();
    append_adapted_record(
        &mut output,
        &json!({
        "schema": EXPORT_HEADER_SCHEMA_V1,
        "format_version": 1,
        "created_at": created_at,
        "workspace_id": workspace_id,
        "export_scope": "memories",
        "redaction_level": "minimal",
        "record_count": records.len() + tag_count,
        "ee_version": env!("CARGO_PKG_VERSION"),
        "export_id": export_id,
        "import_source": "legacy_scan",
        "trust_level": "untrusted",
        "source_schema_version": "eidetic_engine_agent.export.memories",
        }),
        MAX_ADAPTED_BYTES,
    )?;
    for memory in records {
        append_adapted_record(&mut output, &memory.record, MAX_ADAPTED_BYTES)?;
        for tag in &memory.tags {
            append_adapted_record(
                &mut output,
                &json!({
                "schema": EXPORT_TAG_SCHEMA_V1,
                "memory_id": memory.record["memory_id"],
                "tag": tag,
                "created_at": memory.record["created_at"],
                }),
                MAX_ADAPTED_BYTES,
            )?;
        }
    }
    append_adapted_record(
        &mut output,
        &json!({
        "schema": EXPORT_FOOTER_SCHEMA_V1,
        "export_id": export_id,
        "completed_at": created_at,
        "total_records": records.len() + tag_count + 2,
        "memory_count": records.len(),
        "link_count": 0,
        "tag_count": tag_count,
        "audit_count": 0,
        "success": true,
        }),
        MAX_ADAPTED_BYTES,
    )?;
    Ok(output)
}

fn append_adapted_record(
    output: &mut String,
    record: &JsonValue,
    limit: usize,
) -> Result<(), RecordError> {
    let line = record.to_string();
    if output.len().saturating_add(line.len()).saturating_add(1) > limit {
        return Err((
            "adapted_legacy_export_too_large",
            "The adapted record stream exceeds the byte limit; split the legacy export into smaller files while keeping the same source identity.",
        ));
    }
    output.push_str(&line);
    output.push('\n');
    Ok(())
}

fn source_overlaps_destination(source: &Path, workspace: &Path, database: &Path) -> bool {
    let database = crate::config::workspace::canonical_workspace_root_or_lexical(database);
    let index = crate::config::workspace::resolve_store_index_dir(workspace, Some(&database), None);
    let index = crate::config::workspace::canonical_workspace_root_or_lexical(&index);
    if source.starts_with(index) {
        return true;
    }
    let mut targets = vec![database.clone()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = database.as_os_str().to_os_string();
        sidecar.push(suffix);
        targets.push(PathBuf::from(sidecar));
    }
    targets.into_iter().any(|target| {
        if source == target.as_path() {
            return true;
        }
        #[cfg(unix)]
        if let (Ok(source), Ok(target)) = (std::fs::metadata(source), std::fs::metadata(target)) {
            use std::os::unix::fs::MetadataExt;
            if source.dev() == target.dev() && source.ino() == target.ino() {
                return true;
            }
        }
        false
    })
}

fn issue(record_index: Option<usize>, code: &str, severity: &str, message: &str) -> JsonValue {
    json!({
        "recordIndex": record_index,
        "code": code,
        "severity": severity,
        "message": message,
        "repair": JsonValue::Null,
    })
}

#[cfg(test)]
#[path = "legacy_memory_export_tests.rs"]
mod tests;
