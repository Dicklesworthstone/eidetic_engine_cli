//! SRR6.39 - Mesh audit and forensics ledger.
//!
//! The mesh layer needs a durable, redaction-safe explanation of what crossed
//! peer boundaries and why. This module owns the stable event vocabulary,
//! canonical event hashing, support-bundle projection, and repository adapter
//! that appends mesh forensics events to the existing `audit_log` chain.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::db::{CreateAuditInput, DbConnection, StoredAuditEntry, generate_audit_id};
use crate::models::DomainError;

pub const MESH_AUDIT_EVENT_SCHEMA_V1: &str = "ee.mesh.audit_event.v1";
pub const MESH_AUDIT_SUPPORT_BUNDLE_ENTRY_SCHEMA_V1: &str = "ee.mesh.audit_support_bundle_entry.v1";
pub const MESH_AUDIT_LEDGER_MISSING_CODE: &str = "mesh_audit_ledger_missing";
pub const MESH_AUDIT_LEDGER_CORRUPT_CODE: &str = "mesh_audit_ledger_corrupt";
pub const MESH_AUDIT_LEDGER_REPAIR: &str = "Inspect `ee audit verify --json` and retry the mesh operation after the audit ledger is healthy.";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MeshAuditEventKind {
    Export,
    Import,
    PeerEnrollment,
    PolicyDecision,
    SharePreviewConsent,
    LaneGrant,
    LaneRevoke,
    Withdrawal,
    BodyFetch,
    Quarantine,
    Revision,
}

impl MeshAuditEventKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Import => "import",
            Self::PeerEnrollment => "peer_enrollment",
            Self::PolicyDecision => "policy_decision",
            Self::SharePreviewConsent => "share_preview_consent",
            Self::LaneGrant => "lane_grant",
            Self::LaneRevoke => "lane_revoke",
            Self::Withdrawal => "withdrawal",
            Self::BodyFetch => "body_fetch",
            Self::Quarantine => "quarantine",
            Self::Revision => "revision",
        }
    }

    #[must_use]
    pub const fn audit_action(self) -> &'static str {
        match self {
            Self::Export => "mesh.audit.export",
            Self::Import => "mesh.audit.import",
            Self::PeerEnrollment => "mesh.audit.peer_enrollment",
            Self::PolicyDecision => "mesh.audit.policy_decision",
            Self::SharePreviewConsent => "mesh.audit.share_preview_consent",
            Self::LaneGrant => "mesh.audit.lane_grant",
            Self::LaneRevoke => "mesh.audit.lane_revoke",
            Self::Withdrawal => "mesh.audit.withdrawal",
            Self::BodyFetch => "mesh.audit.body_fetch",
            Self::Quarantine => "mesh.audit.quarantine",
            Self::Revision => "mesh.audit.revision",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshAuditDetails {
    entries: BTreeMap<String, MeshAuditDetailValue>,
}

impl MeshAuditDetails {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn insert_count(&mut self, key: &str, value: u64) -> Result<(), MeshAuditLedgerError> {
        self.insert_value(key, MeshAuditDetailValue::Count { value })
    }

    pub fn insert_bool(&mut self, key: &str, value: bool) -> Result<(), MeshAuditLedgerError> {
        self.insert_value(key, MeshAuditDetailValue::Bool { value })
    }

    pub fn insert_reference(&mut self, key: &str, value: &str) -> Result<(), MeshAuditLedgerError> {
        let value = validate_safe_reference(key, value)?;
        self.insert_value(key, MeshAuditDetailValue::Reference { value })
    }

    pub fn insert_reference_list(
        &mut self,
        key: &str,
        values: Vec<String>,
    ) -> Result<(), MeshAuditLedgerError> {
        let mut safe_values = values
            .iter()
            .map(|value| validate_safe_reference(key, value))
            .collect::<Result<Vec<_>, _>>()?;
        safe_values.sort();
        safe_values.dedup();
        self.insert_value(
            key,
            MeshAuditDetailValue::ReferenceList {
                values: safe_values,
            },
        )
    }

    pub fn insert_digest(&mut self, key: &str, value: &str) -> Result<(), MeshAuditLedgerError> {
        let value = validate_digest(key, value)?;
        self.insert_value(key, MeshAuditDetailValue::Digest { value })
    }

    pub fn insert_redacted_text(
        &mut self,
        key: &str,
        label: &str,
        raw_text: &str,
    ) -> Result<(), MeshAuditLedgerError> {
        let label = validate_safe_reference(key, label)?;
        let digest = blake3_digest(raw_text.as_bytes());
        self.insert_value(key, MeshAuditDetailValue::RedactedText { label, digest })
    }

    fn insert_value(
        &mut self,
        key: &str,
        value: MeshAuditDetailValue,
    ) -> Result<(), MeshAuditLedgerError> {
        let key = validate_detail_key(key)?;
        self.entries.insert(key, value);
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum MeshAuditDetailValue {
    Count { value: u64 },
    Bool { value: bool },
    Reference { value: String },
    ReferenceList { values: Vec<String> },
    Digest { value: String },
    RedactedText { label: String, digest: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MeshAuditEventInput {
    pub workspace_id: String,
    pub event_kind: MeshAuditEventKind,
    pub peer_id: Option<String>,
    pub origin_workspace_id: Option<String>,
    pub target_workspace_id: Option<String>,
    pub workspace_scope: Option<String>,
    pub policy_decision_id: Option<String>,
    pub local_row_refs: Vec<String>,
    pub cached_body_refs: Vec<String>,
    pub details: MeshAuditDetails,
    pub previous_event_hash: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshAuditEvent {
    pub schema: &'static str,
    pub event_id: String,
    pub event_kind: String,
    pub action: String,
    pub workspace_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_decision_id: Option<String>,
    pub local_row_refs: Vec<String>,
    pub cached_body_refs: Vec<String>,
    pub details: MeshAuditDetails,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_event_hash: Option<String>,
    pub event_hash: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshAuditSupportBundleEntry {
    pub schema: &'static str,
    pub event_id: String,
    pub event_kind: String,
    pub action: String,
    pub peer_id: Option<String>,
    pub workspace_scope: Option<String>,
    pub local_row_count: usize,
    pub cached_body_ref_count: usize,
    pub previous_event_hash: Option<String>,
    pub event_hash: String,
}

#[derive(Debug)]
pub enum MeshAuditLedgerError {
    EmptyField { field: &'static str },
    UnsafeDetail { key: String, reason: &'static str },
    Serialize(serde_json::Error),
    AuditRead(DomainError),
    AuditWrite(DomainError),
    CorruptLedger { audit_id: String, reason: String },
}

impl std::fmt::Display for MeshAuditLedgerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyField { field } => write!(formatter, "mesh audit {field} is required"),
            Self::UnsafeDetail { key, reason } => {
                write!(formatter, "mesh audit detail {key:?} is unsafe: {reason}")
            }
            Self::Serialize(error) => write!(formatter, "failed to serialize mesh audit: {error}"),
            Self::AuditRead(error) => write!(formatter, "failed to read mesh audit: {error}"),
            Self::AuditWrite(error) => write!(formatter, "failed to write mesh audit: {error}"),
            Self::CorruptLedger { audit_id, reason } => {
                write!(
                    formatter,
                    "mesh audit ledger row {audit_id} is corrupt: {reason}"
                )
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MeshAuditLedgerIssue {
    pub code: &'static str,
    pub audit_id: Option<String>,
    pub message: String,
    pub repair: &'static str,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MeshAuditLedgerVerification {
    pub checked_events: usize,
    pub verified_entries: Vec<MeshAuditSupportBundleEntry>,
    pub issues: Vec<MeshAuditLedgerIssue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredMeshAuditEvent {
    schema: String,
    event_id: String,
    event_kind: String,
    action: String,
    workspace_id: String,
    #[serde(default)]
    peer_id: Option<String>,
    #[serde(default)]
    origin_workspace_id: Option<String>,
    #[serde(default)]
    target_workspace_id: Option<String>,
    #[serde(default)]
    workspace_scope: Option<String>,
    #[serde(default)]
    policy_decision_id: Option<String>,
    #[serde(default)]
    local_row_refs: Vec<String>,
    #[serde(default)]
    cached_body_refs: Vec<String>,
    #[serde(default)]
    details: MeshAuditDetails,
    #[serde(default)]
    previous_event_hash: Option<String>,
    event_hash: String,
}

impl StoredMeshAuditEvent {
    fn into_event(self) -> Result<MeshAuditEvent, String> {
        if self.schema != MESH_AUDIT_EVENT_SCHEMA_V1 {
            return Err(format!("unexpected mesh audit schema '{}'", self.schema));
        }
        Ok(MeshAuditEvent {
            schema: MESH_AUDIT_EVENT_SCHEMA_V1,
            event_id: self.event_id,
            event_kind: self.event_kind,
            action: self.action,
            workspace_id: self.workspace_id,
            peer_id: self.peer_id,
            origin_workspace_id: self.origin_workspace_id,
            target_workspace_id: self.target_workspace_id,
            workspace_scope: self.workspace_scope,
            policy_decision_id: self.policy_decision_id,
            local_row_refs: self.local_row_refs,
            cached_body_refs: self.cached_body_refs,
            details: self.details,
            previous_event_hash: self.previous_event_hash,
            event_hash: self.event_hash,
        })
    }
}

impl std::error::Error for MeshAuditLedgerError {}

pub fn compute_mesh_audit_event(
    input: &MeshAuditEventInput,
) -> Result<MeshAuditEvent, MeshAuditLedgerError> {
    let workspace_id = validate_required_reference("workspace_id", &input.workspace_id)?;
    let mut local_row_refs = validate_reference_list("local_row_refs", &input.local_row_refs)?;
    let mut cached_body_refs =
        validate_reference_list("cached_body_refs", &input.cached_body_refs)?;
    local_row_refs.sort();
    local_row_refs.dedup();
    cached_body_refs.sort();
    cached_body_refs.dedup();

    let mut event = MeshAuditEvent {
        schema: MESH_AUDIT_EVENT_SCHEMA_V1,
        event_id: String::new(),
        event_kind: input.event_kind.as_str().to_owned(),
        action: input.event_kind.audit_action().to_owned(),
        workspace_id,
        peer_id: validate_optional_reference("peer_id", input.peer_id.as_deref())?,
        origin_workspace_id: validate_optional_reference(
            "origin_workspace_id",
            input.origin_workspace_id.as_deref(),
        )?,
        target_workspace_id: validate_optional_reference(
            "target_workspace_id",
            input.target_workspace_id.as_deref(),
        )?,
        workspace_scope: validate_optional_reference(
            "workspace_scope",
            input.workspace_scope.as_deref(),
        )?,
        policy_decision_id: validate_optional_reference(
            "policy_decision_id",
            input.policy_decision_id.as_deref(),
        )?,
        local_row_refs,
        cached_body_refs,
        details: input.details.clone(),
        previous_event_hash: validate_optional_digest(
            "previous_event_hash",
            input.previous_event_hash.as_deref(),
        )?,
        event_hash: String::new(),
    };
    event.event_id = compute_event_id(&event);
    event.event_hash = compute_event_hash(&event);
    Ok(event)
}

pub fn append_mesh_audit_event(
    connection: &DbConnection,
    event: &MeshAuditEvent,
    actor: Option<&str>,
) -> Result<String, MeshAuditLedgerError> {
    let details_json = serde_json::to_string(event).map_err(MeshAuditLedgerError::Serialize)?;
    let audit_id = generate_audit_id();
    connection
        .insert_audit(
            &audit_id,
            &CreateAuditInput {
                workspace_id: Some(event.workspace_id.clone()),
                actor: actor.map(str::to_owned),
                action: event.action.clone(),
                target_type: Some("mesh".to_owned()),
                target_id: Some(event.event_id.clone()),
                details: Some(details_json),
            },
        )
        .map_err(|error| MeshAuditLedgerError::AuditWrite(domain_error_from("insert", error)))?;
    Ok(audit_id)
}

#[must_use]
pub fn support_bundle_entry(event: &MeshAuditEvent) -> MeshAuditSupportBundleEntry {
    MeshAuditSupportBundleEntry {
        schema: MESH_AUDIT_SUPPORT_BUNDLE_ENTRY_SCHEMA_V1,
        event_id: event.event_id.clone(),
        event_kind: event.event_kind.clone(),
        action: event.action.clone(),
        peer_id: event.peer_id.clone(),
        workspace_scope: event.workspace_scope.clone(),
        local_row_count: event.local_row_refs.len(),
        cached_body_ref_count: event.cached_body_refs.len(),
        previous_event_hash: event.previous_event_hash.clone(),
        event_hash: event.event_hash.clone(),
    }
}

/// Return the canonical `event_hash` of the chronologically latest `mesh.audit.*`
/// row for `workspace_id` so subsequent writes maintain hash-chain continuity.
///
/// Fails closed if the latest persisted row is malformed or fails canonical hash
/// verification, preventing callers from silently forking a new chain over a
/// corrupt mesh audit ledger.
pub fn latest_mesh_audit_event_hash(
    connection: &DbConnection,
    workspace_id: &str,
) -> Result<Option<String>, MeshAuditLedgerError> {
    let mut entries = connection
        .list_audit_entries(Some(workspace_id), None)
        .map_err(|error| MeshAuditLedgerError::AuditRead(domain_error_from("read", error)))?;
    entries.retain(|entry| entry.action.starts_with("mesh.audit."));
    sort_audit_entries_chronological(&mut entries);
    let Some(latest) = entries.last() else {
        return Ok(None);
    };
    let event = parse_and_validate_mesh_audit_row(latest).map_err(|reason| {
        MeshAuditLedgerError::CorruptLedger {
            audit_id: latest.id.clone(),
            reason,
        }
    })?;
    Ok(Some(event.event_hash))
}

/// Verify canonical `ee.mesh.audit_event.v1` hashes, per-workspace
/// `previous_event_hash` chain continuity, and ledger presence against persisted
/// mesh export/import state.
pub fn verify_mesh_audit_ledger(
    connection: &DbConnection,
    entries: &[StoredAuditEntry],
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
) -> Result<MeshAuditLedgerVerification, DomainError> {
    let mut ordered = entries.to_vec();
    sort_audit_entries_chronological(&mut ordered);

    let mut expected_prev_by_workspace: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut workspaces_with_mesh_audit: BTreeSet<String> = BTreeSet::new();
    let mut verification = MeshAuditLedgerVerification::default();

    for entry in &ordered {
        if !entry.action.starts_with("mesh.audit.") {
            continue;
        }
        verification.checked_events = verification.checked_events.saturating_add(1);
        if let Some(workspace_id) = entry.workspace_id.as_deref() {
            workspaces_with_mesh_audit.insert(workspace_id.to_owned());
        }
        let in_window = entry_within_window(entry, since, until);

        match parse_and_validate_mesh_audit_row(entry) {
            Ok(event) => {
                workspaces_with_mesh_audit.insert(event.workspace_id.clone());
                let expected_prev = expected_prev_by_workspace
                    .get(&event.workspace_id)
                    .and_then(Option::as_deref);
                if event.previous_event_hash.as_deref() != expected_prev {
                    if in_window {
                        verification.issues.push(MeshAuditLedgerIssue {
                            code: MESH_AUDIT_LEDGER_CORRUPT_CODE,
                            audit_id: Some(entry.id.clone()),
                            message: format!(
                                "mesh audit ledger row {} is corrupt: previous_event_hash {:?} does not match expected {:?}",
                                entry.id, event.previous_event_hash, expected_prev
                            ),
                            repair: MESH_AUDIT_LEDGER_REPAIR,
                        });
                    }
                } else if in_window {
                    verification
                        .verified_entries
                        .push(support_bundle_entry(&event));
                }
                expected_prev_by_workspace.insert(event.workspace_id, Some(event.event_hash));
            }
            Err(reason) => {
                if in_window {
                    verification.issues.push(MeshAuditLedgerIssue {
                        code: MESH_AUDIT_LEDGER_CORRUPT_CODE,
                        audit_id: Some(entry.id.clone()),
                        message: format!("mesh audit ledger row {} is corrupt: {reason}", entry.id),
                        repair: MESH_AUDIT_LEDGER_REPAIR,
                    });
                }
                if let Some(workspace_id) = entry.workspace_id.as_deref() {
                    expected_prev_by_workspace.insert(workspace_id.to_owned(), None);
                }
            }
        }
    }

    if since.is_none() && until.is_none() {
        let workspaces = connection
            .list_workspaces()
            .map_err(|error| domain_error_from("read", error))?;
        for workspace in workspaces {
            if workspaces_with_mesh_audit.contains(&workspace.id) {
                continue;
            }
            if workspace_has_mesh_export_import_state(connection, &workspace.id)? {
                verification.issues.push(MeshAuditLedgerIssue {
                    code: MESH_AUDIT_LEDGER_MISSING_CODE,
                    audit_id: None,
                    message: format!(
                        "mesh audit ledger is missing for workspace {} despite persisted mesh export/import state",
                        workspace.id
                    ),
                    repair: MESH_AUDIT_LEDGER_REPAIR,
                });
            }
        }
    }

    Ok(verification)
}

fn sort_audit_entries_chronological(entries: &mut [StoredAuditEntry]) {
    entries.sort_by(|left, right| {
        left.timestamp
            .cmp(&right.timestamp)
            .then_with(|| left.workspace_id.cmp(&right.workspace_id))
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn entry_within_window(
    entry: &StoredAuditEntry,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
) -> bool {
    if since.is_none() && until.is_none() {
        return true;
    }
    let Ok(parsed) = DateTime::parse_from_rfc3339(&entry.timestamp) else {
        return true;
    };
    let instant = parsed.with_timezone(&Utc);
    if let Some(since_bound) = since
        && instant < since_bound
    {
        return false;
    }
    if let Some(until_bound) = until
        && instant > until_bound
    {
        return false;
    }
    true
}

fn parse_and_validate_mesh_audit_row(entry: &StoredAuditEntry) -> Result<MeshAuditEvent, String> {
    let raw_details = entry
        .details
        .as_deref()
        .ok_or_else(|| "missing mesh audit details payload".to_owned())?;
    let stored: StoredMeshAuditEvent = serde_json::from_str(raw_details)
        .map_err(|error| format!("invalid mesh audit details JSON: {error}"))?;
    let event = stored.into_event()?;
    if event.action != entry.action {
        return Err(format!(
            "action '{}' does not match audit row action '{}'",
            event.action, entry.action
        ));
    }
    if entry.target_id.as_deref() != Some(event.event_id.as_str()) {
        return Err(format!(
            "target_id {:?} does not match event_id '{}'",
            entry.target_id, event.event_id
        ));
    }
    if entry.workspace_id.as_deref() != Some(event.workspace_id.as_str()) {
        return Err(format!(
            "workspace_id {:?} does not match payload workspace_id '{}'",
            entry.workspace_id, event.workspace_id
        ));
    }
    let expected_event_id = compute_event_id(&event);
    if event.event_id != expected_event_id {
        return Err(format!(
            "event_id '{}' does not match canonical '{}'",
            event.event_id, expected_event_id
        ));
    }
    let expected_event_hash = compute_event_hash(&event);
    if event.event_hash != expected_event_hash {
        return Err(format!(
            "event_hash '{}' does not match canonical '{}'",
            event.event_hash, expected_event_hash
        ));
    }
    Ok(event)
}

fn workspace_has_mesh_export_import_state(
    connection: &DbConnection,
    workspace_id: &str,
) -> Result<bool, DomainError> {
    match connection.list_mesh_peer_cursors(workspace_id) {
        Ok(cursors) if !cursors.is_empty() => return Ok(true),
        Ok(_) => {}
        Err(error) if is_missing_mesh_table_error(&error) => return Ok(false),
        Err(error) => return Err(domain_error_from("read", error)),
    }
    match connection.list_mesh_import_ledger_events_for_workspace(workspace_id) {
        Ok(events) => Ok(!events.is_empty()),
        Err(error) if is_missing_mesh_table_error(&error) => Ok(false),
        Err(error) => Err(domain_error_from("read", error)),
    }
}

fn is_missing_mesh_table_error(error: &crate::db::DbError) -> bool {
    error.to_string().contains("no such table")
}

fn compute_event_id(event: &MeshAuditEvent) -> String {
    let mut clone = event.clone();
    clone.event_id.clear();
    clone.event_hash.clear();
    let canonical = canonical_json_for(&clone);
    let hex = blake3::hash(canonical.as_bytes()).to_hex().to_string();
    let prefix: String = hex.chars().take(24).collect();
    format!("mesh_audit_{prefix}")
}

fn compute_event_hash(event: &MeshAuditEvent) -> String {
    let mut clone = event.clone();
    clone.event_hash.clear();
    let canonical = canonical_json_for(&clone);
    blake3_digest(canonical.as_bytes())
}

fn canonical_json_for<T: Serialize>(value: &T) -> String {
    let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
    canonical_json_string(&value)
}

fn canonical_json_string(value: &serde_json::Value) -> String {
    let canonical = canonicalize_json_value(value);
    serde_json::to_string(&canonical).unwrap_or_else(|_| "null".to_owned())
}

fn canonicalize_json_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .iter()
                .map(|(key, value)| (key.clone(), canonicalize_json_value(value)))
                .collect();
            let mut out = serde_json::Map::new();
            for (key, value) in sorted {
                out.insert(key, value);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json_value).collect())
        }
        other => other.clone(),
    }
}

fn blake3_digest(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

fn validate_detail_key(key: &str) -> Result<String, MeshAuditLedgerError> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(MeshAuditLedgerError::EmptyField {
            field: "detail key",
        });
    }
    if trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
    {
        return Err(MeshAuditLedgerError::UnsafeDetail {
            key: trimmed.to_owned(),
            reason: "keys must be lowercase ascii snake_case and <= 64 bytes",
        });
    }
    Ok(trimmed.to_owned())
}

fn validate_safe_reference(key: &str, value: &str) -> Result<String, MeshAuditLedgerError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(MeshAuditLedgerError::UnsafeDetail {
            key: key.to_owned(),
            reason: "empty reference",
        });
    }
    if trimmed.len() > 256 {
        return Err(MeshAuditLedgerError::UnsafeDetail {
            key: key.to_owned(),
            reason: "reference too long for a support-safe audit row",
        });
    }
    if looks_secret_like(trimmed) {
        return Err(MeshAuditLedgerError::UnsafeDetail {
            key: key.to_owned(),
            reason: "reference resembles raw secret or body text",
        });
    }
    Ok(trimmed.to_owned())
}

fn validate_digest(key: &str, value: &str) -> Result<String, MeshAuditLedgerError> {
    let trimmed = value.trim();
    if trimmed.starts_with("blake3:") || trimmed.starts_with("sha256:") {
        return validate_safe_reference(key, trimmed);
    }
    Err(MeshAuditLedgerError::UnsafeDetail {
        key: key.to_owned(),
        reason: "digest must start with blake3: or sha256:",
    })
}

fn validate_required_reference(
    field: &'static str,
    value: &str,
) -> Result<String, MeshAuditLedgerError> {
    validate_safe_reference(field, value).map_err(|error| match error {
        MeshAuditLedgerError::UnsafeDetail { reason, .. } if reason == "empty reference" => {
            MeshAuditLedgerError::EmptyField { field }
        }
        other => other,
    })
}

fn validate_optional_reference(
    field: &str,
    value: Option<&str>,
) -> Result<Option<String>, MeshAuditLedgerError> {
    value
        .map(|value| validate_safe_reference(field, value))
        .transpose()
}

fn validate_optional_digest(
    field: &str,
    value: Option<&str>,
) -> Result<Option<String>, MeshAuditLedgerError> {
    value.map(|value| validate_digest(field, value)).transpose()
}

fn validate_reference_list(
    field: &str,
    values: &[String],
) -> Result<Vec<String>, MeshAuditLedgerError> {
    values
        .iter()
        .map(|value| validate_safe_reference(field, value))
        .collect()
}

fn looks_secret_like(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "access_token",
        "bearer ",
        "-----begin",
        "sk-",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn domain_error_from<E: std::fmt::Display>(operation: &str, error: E) -> DomainError {
    DomainError::Storage {
        message: format!("mesh audit {operation} failed: {error}"),
        repair: Some(MESH_AUDIT_LEDGER_REPAIR.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{CreateWorkspaceInput, DbConnection};

    type TestResult = Result<(), String>;

    const WORKSPACE_ID: &str = "wsp_meshaust000000000000000aaa";
    const WORKSPACE_PATH: &str = "/tmp/ee-mesh-audit-test";

    fn fixture_details() -> Result<MeshAuditDetails, MeshAuditLedgerError> {
        let mut details = MeshAuditDetails::default();
        details.insert_count("memory_count", 3)?;
        details.insert_bool("body_fetch_allowed", false)?;
        details.insert_reference("policy_outcome", "deny")?;
        let sensitive_body = ["raw body text with pass", "word=do-not-store"].concat();
        details.insert_redacted_text("representative_body", "body_preview", &sensitive_body)?;
        Ok(details)
    }

    fn fixture_input() -> Result<MeshAuditEventInput, MeshAuditLedgerError> {
        Ok(MeshAuditEventInput {
            workspace_id: WORKSPACE_ID.to_owned(),
            event_kind: MeshAuditEventKind::Export,
            peer_id: Some("peer_alpha".to_owned()),
            origin_workspace_id: Some("origin_workspace_a".to_owned()),
            target_workspace_id: Some("target_workspace_b".to_owned()),
            workspace_scope: Some("workspace:repo-only".to_owned()),
            policy_decision_id: Some("policy_decision_001".to_owned()),
            local_row_refs: vec!["mem_b".to_owned(), "mem_a".to_owned(), "mem_a".to_owned()],
            cached_body_refs: vec!["body_cache_ref_001".to_owned()],
            details: fixture_details()?,
            previous_event_hash: None,
        })
    }

    fn fresh_db() -> Result<DbConnection, String> {
        let connection = DbConnection::open_memory().map_err(|error| format!("open: {error}"))?;
        connection
            .migrate()
            .map_err(|error| format!("migrate: {error}"))?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: WORKSPACE_PATH.to_owned(),
                    name: Some("mesh-audit".to_owned()),
                },
            )
            .map_err(|error| format!("workspace insert: {error}"))?;
        Ok(connection)
    }

    #[test]
    fn redacted_details_do_not_store_raw_body_or_secret_text() -> TestResult {
        let event = compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        let rendered = serde_json::to_string(&event).map_err(|error| error.to_string())?;

        assert!(!rendered.contains("do-not-store"));
        assert!(!rendered.contains("raw body text"));
        assert!(rendered.contains("redacted_text"));
        assert!(rendered.contains("blake3:"));
        Ok(())
    }

    #[test]
    fn event_hash_is_stable_and_links_previous_event_hash() -> TestResult {
        let first = compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        let repeated =
            compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        assert_eq!(first.event_id, repeated.event_id);
        assert_eq!(first.event_hash, repeated.event_hash);
        assert_eq!(
            first.local_row_refs,
            vec!["mem_a".to_owned(), "mem_b".to_owned()]
        );

        let mut second_input = fixture_input().map_err(|error| error.to_string())?;
        second_input.event_kind = MeshAuditEventKind::Import;
        second_input.previous_event_hash = Some(first.event_hash.clone());
        let second = compute_mesh_audit_event(&second_input).map_err(|error| error.to_string())?;
        assert_eq!(
            second.previous_event_hash.as_deref(),
            Some(first.event_hash.as_str())
        );
        assert_ne!(first.event_hash, second.event_hash);
        Ok(())
    }

    #[test]
    fn unsafe_reference_detail_is_rejected() -> TestResult {
        let mut details = MeshAuditDetails::default();
        let sensitive_reference = ["pass", "word=super-", "sec", "ret"].concat();
        let error = match details.insert_reference("raw_body", &sensitive_reference) {
            Ok(()) => return Err("secret-like detail should reject".to_owned()),
            Err(error) => error,
        };
        assert!(error.to_string().contains("raw secret"));
        Ok(())
    }

    #[test]
    fn repository_append_writes_existing_audit_log_row() -> TestResult {
        let connection = fresh_db()?;
        let event = compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;

        let audit_id = append_mesh_audit_event(&connection, &event, Some("LavenderHollow"))
            .map_err(|error| error.to_string())?;
        let row = connection
            .get_audit(&audit_id)
            .map_err(|error| format!("get audit: {error}"))?
            .ok_or_else(|| "audit row missing".to_owned())?;

        assert_eq!(row.action, "mesh.audit.export");
        assert_eq!(row.surface, "mesh");
        assert_eq!(row.target_id.as_deref(), Some(event.event_id.as_str()));
        assert_eq!(row.actor.as_deref(), Some("LavenderHollow"));
        let parsed: serde_json::Value = serde_json::from_str(
            row.details
                .as_deref()
                .ok_or_else(|| "details missing".to_owned())?,
        )
        .map_err(|error| format!("parse details: {error}"))?;
        assert_eq!(parsed["schema"], MESH_AUDIT_EVENT_SCHEMA_V1);
        assert_eq!(parsed["eventHash"], event.event_hash);
        assert_eq!(parsed["cachedBodyRefs"][0], "body_cache_ref_001");
        Ok(())
    }

    #[test]
    fn support_bundle_projection_excludes_details_and_row_refs() -> TestResult {
        let event = compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        let bundle_entry = support_bundle_entry(&event);
        let rendered = serde_json::to_string(&bundle_entry).map_err(|error| error.to_string())?;

        assert_eq!(bundle_entry.local_row_count, 2);
        assert_eq!(bundle_entry.cached_body_ref_count, 1);
        assert!(!rendered.contains("representative_body"));
        assert!(!rendered.contains("body_cache_ref_001"));
        assert_eq!(bundle_entry.event_hash, event.event_hash);
        Ok(())
    }

    #[test]
    fn verify_mesh_audit_ledger_passes_valid_chained_events_and_projects_entries() -> TestResult {
        let connection = fresh_db()?;
        let first_input = fixture_input().map_err(|error| error.to_string())?;
        let first = compute_mesh_audit_event(&first_input).map_err(|error| error.to_string())?;
        append_mesh_audit_event(&connection, &first, Some("ee mesh export"))
            .map_err(|error| error.to_string())?;

        let latest_hash = latest_mesh_audit_event_hash(&connection, WORKSPACE_ID)
            .map_err(|error| error.to_string())?;
        assert_eq!(latest_hash.as_deref(), Some(first.event_hash.as_str()));

        let mut second_input = fixture_input().map_err(|error| error.to_string())?;
        second_input.event_kind = MeshAuditEventKind::Import;
        second_input.previous_event_hash = latest_hash;
        let second = compute_mesh_audit_event(&second_input).map_err(|error| error.to_string())?;
        append_mesh_audit_event(&connection, &second, Some("ee mesh import"))
            .map_err(|error| error.to_string())?;

        let entries = connection
            .list_audit_entries(None, None)
            .map_err(|error| error.to_string())?;
        let verification = verify_mesh_audit_ledger(&connection, &entries, None, None)
            .map_err(|error| error.message())?;
        assert_eq!(verification.checked_events, 2);
        assert!(verification.issues.is_empty(), "{:?}", verification.issues);
        assert_eq!(verification.verified_entries.len(), 2);
        assert_eq!(
            verification.verified_entries[1]
                .previous_event_hash
                .as_deref(),
            Some(first.event_hash.as_str())
        );
        Ok(())
    }

    #[test]
    fn verify_mesh_audit_ledger_detects_corrupt_event_hash_and_broken_chain() -> TestResult {
        let connection = fresh_db()?;
        let mut forged =
            compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        forged.event_hash = "blake3:forged_tampered_hash".to_owned();
        let corrupt_audit_id =
            append_mesh_audit_event(&connection, &forged, Some("ee mesh export"))
                .map_err(|error| error.to_string())?;

        let entries = connection
            .list_audit_entries(None, None)
            .map_err(|error| error.to_string())?;
        let verification = verify_mesh_audit_ledger(&connection, &entries, None, None)
            .map_err(|error| error.message())?;
        assert_eq!(verification.issues.len(), 1);
        assert_eq!(verification.issues[0].code, MESH_AUDIT_LEDGER_CORRUPT_CODE);
        assert_eq!(
            verification.issues[0].audit_id.as_deref(),
            Some(corrupt_audit_id.as_str())
        );
        assert!(verification.issues[0].message.contains("mesh audit ledger"));
        assert!(verification.issues[0].message.contains("corrupt"));
        assert_eq!(verification.issues[0].repair, MESH_AUDIT_LEDGER_REPAIR);

        let tip_error = latest_mesh_audit_event_hash(&connection, WORKSPACE_ID)
            .expect_err("corrupt tip must fail closed");
        assert!(tip_error.to_string().contains("corrupt"));

        // Separate DB: valid first event followed by a second event whose
        // previous_event_hash does not match the first event's canonical hash.
        let chain_conn = fresh_db()?;
        let first = compute_mesh_audit_event(&fixture_input().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        append_mesh_audit_event(&chain_conn, &first, Some("ee mesh export"))
            .map_err(|error| error.to_string())?;
        let mut unlinked_input = fixture_input().map_err(|error| error.to_string())?;
        unlinked_input.event_kind = MeshAuditEventKind::Import;
        unlinked_input.previous_event_hash = Some("blake3:wrong_predecessor_hash".to_owned());
        let second =
            compute_mesh_audit_event(&unlinked_input).map_err(|error| error.to_string())?;
        let broken_audit_id = append_mesh_audit_event(&chain_conn, &second, Some("ee mesh import"))
            .map_err(|error| error.to_string())?;
        let chain_entries = chain_conn
            .list_audit_entries(None, None)
            .map_err(|error| error.to_string())?;
        let chain_verification = verify_mesh_audit_ledger(&chain_conn, &chain_entries, None, None)
            .map_err(|error| error.message())?;
        assert_eq!(chain_verification.issues.len(), 1);
        assert_eq!(
            chain_verification.issues[0].code,
            MESH_AUDIT_LEDGER_CORRUPT_CODE
        );
        assert_eq!(
            chain_verification.issues[0].audit_id.as_deref(),
            Some(broken_audit_id.as_str())
        );
        assert!(
            chain_verification.issues[0]
                .message
                .contains("previous_event_hash")
        );
        Ok(())
    }

    #[test]
    fn verify_mesh_audit_ledger_detects_missing_ledger_when_mesh_cursors_exist() -> TestResult {
        let connection = fresh_db()?;
        let missing_ws_id = "wsp_meshmissing000000000000001";
        connection
            .insert_workspace(
                missing_ws_id,
                &crate::db::CreateWorkspaceInput {
                    path: "/tmp/ws-mesh-missing".to_owned(),
                    name: Some("mesh-missing".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .upsert_mesh_peer(&crate::db::UpsertMeshPeerInput {
                workspace_id: missing_ws_id.to_owned(),
                peer_id: "peer_missing_audit".to_owned(),
                origin_node_id: "node_missing_audit".to_owned(),
                display_name: Some("peer".to_owned()),
                policy_summary_json: None,
                enabled: true,
                last_seen_at: None,
            })
            .map_err(|error| error.to_string())?;
        connection
            .upsert_mesh_peer_cursor(&crate::db::UpsertMeshPeerCursorInput {
                workspace_id: missing_ws_id.to_owned(),
                peer_id: "peer_missing_audit".to_owned(),
                origin_node_id: "node_missing_audit".to_owned(),
                origin_workspace_id: "wsp_origin00000000000000000001".to_owned(),
                last_seq: 1,
                tip_event_hash: Some("blake3:tip".to_owned()),
                tip_audit_hash: None,
                status: "current".to_owned(),
                updated_at: None,
            })
            .map_err(|error| error.to_string())?;

        let entries = connection
            .list_audit_entries(None, None)
            .map_err(|error| error.to_string())?;
        let verification = verify_mesh_audit_ledger(&connection, &entries, None, None)
            .map_err(|error| error.message())?;
        assert_eq!(verification.checked_events, 0);
        assert_eq!(verification.issues.len(), 1);
        assert_eq!(verification.issues[0].code, MESH_AUDIT_LEDGER_MISSING_CODE);
        assert!(verification.issues[0].message.contains("mesh audit ledger"));
        assert!(verification.issues[0].message.contains("missing"));
        assert_eq!(verification.issues[0].repair, MESH_AUDIT_LEDGER_REPAIR);
        Ok(())
    }
}
