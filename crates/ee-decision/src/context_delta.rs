//! Portable `ee.context.delta.v2` computation, wire decoding, and verified
//! local reconstruction using canonical `ee.context.delta.snapshot.v1` digests.
//!
//! Canonical byte encoding and `blake3:v1:<64 hex>` digests match
//! `eidetic-engine`'s `src/core/context_delta.rs` byte-for-byte.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::ports::{ByteAccountant, CancellationToken, DigestProvider};
use crate::wire::{DecisionError, validate_wire_version};

/// Wire schema identifier for context delta v2 envelopes.
pub const CONTEXT_DELTA_SCHEMA_V2: &str = "ee.context.delta.v2";

/// Versioned canonical representation tag for context-delta pack snapshot identity.
pub const CONTEXT_DELTA_SNAPSHOT_DIGEST_SCHEMA_V1: &str = "ee.context.delta.snapshot.v1";

/// Required prefix for canonical v1 pack snapshot digests.
pub const CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1: &str = "blake3:v1:";

/// One ordered item snapshot participating in a context pack / delta.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaItemSnapshot {
    pub id: String,
    pub fields: BTreeMap<String, JsonValue>,
}

impl ContextDeltaItemSnapshot {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            fields: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_field(mut self, name: impl Into<String>, value: JsonValue) -> Self {
        self.fields.insert(name.into(), value);
        self
    }
}

/// Canonical context pack snapshot bound by a `blake3:v1:<64 hex>` digest.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaPackSnapshot {
    pub pack_hash: String,
    pub db_generation: u64,
    pub full_bytes: u64,
    pub net_pack_tokens: u32,
    pub items: Vec<ContextDeltaItemSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_digest: Option<String>,
}

impl ContextDeltaPackSnapshot {
    /// Construct a snapshot and bind `pack_hash` via `digester.digest_v1(...)`
    /// over its canonical `ee.context.delta.snapshot.v1` bytes.
    #[must_use]
    pub fn new_canonical(
        db_generation: u64,
        full_bytes: u64,
        net_pack_tokens: u32,
        items: Vec<ContextDeltaItemSnapshot>,
        policy_digest: Option<String>,
        digester: &dyn DigestProvider,
    ) -> Self {
        let mut snap = Self {
            pack_hash: String::new(),
            db_generation,
            full_bytes,
            net_pack_tokens,
            items,
            policy_digest,
        };
        let bytes = snap.canonical_bytes();
        snap.pack_hash = digester.digest_v1(&bytes);
        snap
    }

    /// Encode this snapshot's canonical representation (`ee.context.delta.snapshot.v1`).
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        canonical_context_delta_snapshot_bytes(
            self.db_generation,
            self.full_bytes,
            self.net_pack_tokens,
            self.policy_digest.as_deref(),
            &self.items,
        )
    }

    /// Verify `pack_hash` uses `blake3:v1:` and matches the recomputed digest.
    pub fn verify_canonical_identity(
        &self,
        digester: &dyn DigestProvider,
    ) -> Result<(), DecisionError> {
        validate_canonical_snapshot_digest_format(&self.pack_hash)?;
        let expected = digester.digest_v1(&self.canonical_bytes());
        if self.pack_hash != expected {
            return Err(DecisionError::ContextDeltaInvalid {
                kind: "digest_mismatch".to_owned(),
                message: "context-delta snapshot canonical digest mismatch".to_owned(),
            });
        }
        Ok(())
    }
}

/// Encode the exact canonical byte representation shared with `eidetic-engine`.
#[must_use]
pub fn canonical_context_delta_snapshot_bytes(
    db_generation: u64,
    full_bytes: u64,
    net_pack_tokens: u32,
    policy_digest: Option<&str>,
    items: &[ContextDeltaItemSnapshot],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(256 + items.len() * 128);
    push_labeled_bytes(
        &mut out,
        "schema",
        CONTEXT_DELTA_SNAPSHOT_DIGEST_SCHEMA_V1.as_bytes(),
    );
    push_labeled_bytes(&mut out, "db_generation", &db_generation.to_le_bytes());
    push_labeled_bytes(&mut out, "full_bytes", &full_bytes.to_le_bytes());
    push_labeled_bytes(&mut out, "net_pack_tokens", &net_pack_tokens.to_le_bytes());
    match policy_digest {
        Some(digest) => {
            out.push(1);
            push_labeled_bytes(&mut out, "policy_digest", digest.as_bytes());
        }
        None => {
            out.push(0);
        }
    }
    push_labeled_bytes(&mut out, "items.count", &(items.len() as u64).to_le_bytes());
    let mut json_scratch = Vec::new();
    for item in items {
        push_labeled_bytes(&mut out, "item.id", item.id.as_bytes());
        push_labeled_bytes(
            &mut out,
            "item.fields.count",
            &(item.fields.len() as u64).to_le_bytes(),
        );
        for (field_name, field_value) in &item.fields {
            push_labeled_bytes(&mut out, "field.name", field_name.as_bytes());
            json_scratch.clear();
            write_canonical_json_bytes(field_value, &mut json_scratch);
            push_labeled_bytes(&mut out, "field.value", &json_scratch);
        }
    }
    out
}

/// Validate canonical digest format (`blake3:v1:<64 lowercase hex>`).
pub fn validate_canonical_snapshot_digest_format(digest: &str) -> Result<(), DecisionError> {
    if let Some(hex) = digest.strip_prefix(CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1) {
        if hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Ok(());
        }
        return Err(DecisionError::ContextDeltaInvalid {
            kind: "unsupported_digest_version".to_owned(),
            message: "truncated or malformed canonical pack digest".to_owned(),
        });
    }
    Err(DecisionError::ContextDeltaInvalid {
        kind: "unsupported_digest_version".to_owned(),
        message: "unsupported or unversioned canonical pack digest version".to_owned(),
    })
}

/// Compute `blake3:v1:<64 hex>` directly over canonical bytes (default BLAKE3).
#[must_use]
pub fn compute_canonical_context_delta_snapshot_digest(canonical_bytes: &[u8]) -> String {
    format!(
        "{CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1}{}",
        blake3::hash(canonical_bytes).to_hex()
    )
}

fn push_labeled_bytes(out: &mut Vec<u8>, label: &str, bytes: &[u8]) {
    out.extend_from_slice(&(label.len() as u64).to_le_bytes());
    out.extend_from_slice(label.as_bytes());
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn write_canonical_json_bytes(value: &JsonValue, out: &mut Vec<u8>) {
    match value {
        JsonValue::Null => out.extend_from_slice(b"null"),
        JsonValue::Bool(true) => out.extend_from_slice(b"true"),
        JsonValue::Bool(false) => out.extend_from_slice(b"false"),
        JsonValue::Number(num) => out.extend_from_slice(num.to_string().as_bytes()),
        JsonValue::String(text) => {
            if let Ok(encoded) = serde_json::to_vec(text) {
                out.extend_from_slice(&encoded);
            }
        }
        JsonValue::Array(items) => {
            out.push(b'[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_canonical_json_bytes(item, out);
            }
            out.push(b']');
        }
        JsonValue::Object(map) => {
            out.push(b'{');
            let mut entries: Vec<(&str, &JsonValue)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                if let Ok(encoded_key) = serde_json::to_vec(key) {
                    out.extend_from_slice(&encoded_key);
                }
                out.push(b':');
                write_canonical_json_bytes(val, out);
            }
            out.push(b'}');
        }
    }
}

/// Wire-compatible representation of one field update inside a modified item.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ContextDeltaFieldChange {
    Pair([JsonValue; 2]),
    Redacted {
        #[serde(rename = "newValue")]
        new_value: JsonValue,
        #[serde(rename = "oldValueOmitted")]
        old_value_omitted: bool,
        reason: String,
    },
}

/// One modified item entry in `ee.context.delta.v2`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaModifiedItem {
    pub id: String,
    pub field_changes: BTreeMap<String, ContextDeltaFieldChange>,
}

/// Added / removed / modified item sets in `ee.context.delta.v2`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaItems {
    pub added: Vec<ContextDeltaItemSnapshot>,
    pub removed: Vec<String>,
    pub modified: Vec<ContextDeltaModifiedItem>,
}

/// Exact byte savings accounting reported in `ee.context.delta.v2`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaTokenSavings {
    pub full_bytes: u64,
    pub delta_bytes: u64,
    pub saved_bytes: i64,
    pub saved_percent: f64,
    pub net_pack_tokens: u32,
}

/// Server/evaluator decision metadata in `ee.context.delta.v2`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaServerDecision {
    pub computed_from_server_verified_pack_record: bool,
    pub delta_chained: bool,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

/// Core data payload of `ee.context.delta.v2`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaPayload {
    pub prior_pack_hash: String,
    pub new_pack_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_db_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_db_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_feature_flag_set_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_feature_flag_set_hash: Option<String>,
    pub items: ContextDeltaItems,
    pub token_savings: ContextDeltaTokenSavings,
    pub server_decision: ContextDeltaServerDecision,
}

/// Degradation entry carried on `ee.context.delta.v2`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaDegradation {
    pub code: String,
    pub severity: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<String>,
}

/// Top-level `ee.context.delta.v2` wire envelope.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaEnvelope {
    pub schema: String,
    pub success: bool,
    pub data: ContextDeltaPayload,
    #[serde(default)]
    pub degraded: Vec<ContextDeltaDegradation>,
}

/// Compute a verified `ee.context.delta.v2` delta between two canonical
/// snapshots while enforcing cancellation and deterministic byte accounting.
pub fn compute_context_delta(
    prior: &ContextDeltaPackSnapshot,
    new: &ContextDeltaPackSnapshot,
    workspace_id: Option<&str>,
    digester: &dyn DigestProvider,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<ContextDeltaEnvelope, DecisionError> {
    cancel.check("context_delta.start")?;
    prior.verify_canonical_identity(digester)?;
    new.verify_canonical_identity(digester)?;

    let prior_map = index_unique_items(&prior.items, "prior")?;
    let new_map = index_unique_items(&new.items, "new")?;

    let mut removed = Vec::new();
    for item in &prior.items {
        cancel.check("context_delta.removed")?;
        if !new_map.contains_key(item.id.as_str()) {
            removed.push(item.id.clone());
        }
    }

    let mut added = Vec::new();
    let mut modified = Vec::new();
    for item in &new.items {
        cancel.check("context_delta.diff")?;
        match prior_map.get(item.id.as_str()) {
            None => added.push(item.clone()),
            Some(old_item) => {
                let mut field_changes = BTreeMap::new();
                let mut all_keys: BTreeSet<&str> = old_item
                    .fields
                    .keys()
                    .map(String::as_str)
                    .chain(item.fields.keys().map(String::as_str))
                    .collect();
                for key in std::mem::take(&mut all_keys) {
                    let old_val = old_item.fields.get(key).unwrap_or(&JsonValue::Null);
                    let new_val = item.fields.get(key).unwrap_or(&JsonValue::Null);
                    if old_val != new_val {
                        field_changes.insert(
                            key.to_owned(),
                            ContextDeltaFieldChange::Pair([old_val.clone(), new_val.clone()]),
                        );
                    }
                }
                if !field_changes.is_empty() {
                    modified.push(ContextDeltaModifiedItem {
                        id: item.id.clone(),
                        field_changes,
                    });
                }
            }
        }
    }

    let items = ContextDeltaItems {
        added,
        removed,
        modified,
    };
    let mut envelope = ContextDeltaEnvelope {
        schema: CONTEXT_DELTA_SCHEMA_V2.to_owned(),
        success: true,
        data: ContextDeltaPayload {
            prior_pack_hash: prior.pack_hash.clone(),
            new_pack_hash: new.pack_hash.clone(),
            workspace_id: workspace_id.map(ToOwned::to_owned),
            base_db_generation: Some(prior.db_generation),
            new_db_generation: Some(new.db_generation),
            prior_feature_flag_set_hash: prior.policy_digest.clone(),
            new_feature_flag_set_hash: new.policy_digest.clone(),
            items,
            token_savings: ContextDeltaTokenSavings {
                full_bytes: new.full_bytes,
                delta_bytes: 0,
                saved_bytes: 0,
                saved_percent: 0.0,
                net_pack_tokens: new.net_pack_tokens,
            },
            server_decision: ContextDeltaServerDecision {
                computed_from_server_verified_pack_record: false,
                delta_chained: false,
                format: "json".to_owned(),
                fallback_reason: None,
            },
        },
        degraded: Vec::new(),
    };

    let serialized = serde_json::to_vec(&envelope).map_err(|err| DecisionError::InvalidInput {
        message: format!("failed to serialize context delta: {err}"),
    })?;
    let delta_bytes = serialized.len() as u64;
    let saved_bytes = new.full_bytes as i64 - delta_bytes as i64;
    let saved_percent = if new.full_bytes == 0 {
        0.0
    } else {
        ((saved_bytes as f64) * 100.0 / (new.full_bytes as f64) * 100.0).round() / 100.0
    };
    envelope.data.token_savings.delta_bytes = delta_bytes;
    envelope.data.token_savings.saved_bytes = saved_bytes;
    envelope.data.token_savings.saved_percent = saved_percent;

    let final_bytes = serde_json::to_vec(&envelope).map_err(|err| DecisionError::InvalidInput {
        message: format!("failed to finalize context delta bytes: {err}"),
    })?;
    accountant.charge(final_bytes.len() as u64, "context_delta_envelope")?;
    Ok(envelope)
}

/// Decode a raw `ee.context.delta.v2` wire JSON string, failing closed on any
/// unknown wire schema version or chained delta.
pub fn decode_context_delta_wire(raw_json: &str) -> Result<ContextDeltaEnvelope, DecisionError> {
    let raw: JsonValue =
        serde_json::from_str(raw_json).map_err(|err| DecisionError::InvalidInput {
            message: format!("malformed context-delta wire JSON: {err}"),
        })?;
    let schema = raw.get("schema").and_then(JsonValue::as_str).unwrap_or("");
    validate_wire_version(schema, CONTEXT_DELTA_SCHEMA_V2)?;
    let envelope: ContextDeltaEnvelope =
        serde_json::from_value(raw).map_err(|err| DecisionError::ContextDeltaInvalid {
            kind: "malformed_wire".to_owned(),
            message: format!("invalid `ee.context.delta.v2` payload: {err}"),
        })?;
    if !envelope.success || envelope.data.server_decision.delta_chained {
        return Err(DecisionError::ContextDeltaInvalid {
            kind: "invalid_envelope".to_owned(),
            message: "context-delta v2 requires success=true and forbids delta chaining".to_owned(),
        });
    }
    validate_canonical_snapshot_digest_format(&envelope.data.prior_pack_hash)?;
    validate_canonical_snapshot_digest_format(&envelope.data.new_pack_hash)?;
    Ok(envelope)
}

/// Apply a verified `ee.context.delta.v2` envelope to `prior` and check that
/// the reconstructed snapshot's recomputed digest matches `new_pack_hash`.
pub fn apply_context_delta(
    prior: &ContextDeltaPackSnapshot,
    envelope: &ContextDeltaEnvelope,
    digester: &dyn DigestProvider,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<ContextDeltaPackSnapshot, DecisionError> {
    cancel.check("context_delta.apply.start")?;
    validate_wire_version(&envelope.schema, CONTEXT_DELTA_SCHEMA_V2)?;
    prior.verify_canonical_identity(digester)?;
    if prior.pack_hash != envelope.data.prior_pack_hash {
        return Err(DecisionError::ContextDeltaInvalid {
            kind: "baseline_mismatch".to_owned(),
            message: "prior snapshot digest does not match delta priorPackHash".to_owned(),
        });
    }

    let prior_map = index_unique_items(&prior.items, "prior")?;
    let mut removed = BTreeSet::new();
    for id in &envelope.data.items.removed {
        if id.trim().is_empty()
            || !removed.insert(id.as_str())
            || !prior_map.contains_key(id.as_str())
        {
            return Err(DecisionError::ContextDeltaInvalid {
                kind: "invalid_edit".to_owned(),
                message: "context-delta removal target is missing, blank, or duplicated".to_owned(),
            });
        }
    }

    let mut modified_map = BTreeMap::new();
    for change in &envelope.data.items.modified {
        if change.id.trim().is_empty()
            || removed.contains(change.id.as_str())
            || !prior_map.contains_key(change.id.as_str())
            || modified_map.insert(change.id.as_str(), change).is_some()
        {
            return Err(DecisionError::ContextDeltaInvalid {
                kind: "invalid_edit".to_owned(),
                message: "context-delta modification target is invalid or ambiguous".to_owned(),
            });
        }
    }

    let mut reconstructed_items = Vec::new();
    for original in &prior.items {
        cancel.check("context_delta.apply.items")?;
        if removed.contains(original.id.as_str()) {
            continue;
        }
        let mut item = original.clone();
        if let Some(change) = modified_map.get(item.id.as_str()) {
            for (field, edit) in &change.field_changes {
                match edit {
                    ContextDeltaFieldChange::Pair([old, new]) => {
                        if item.fields.get(field).unwrap_or(&JsonValue::Null) != old {
                            return Err(DecisionError::ContextDeltaInvalid {
                                kind: "invalid_edit".to_owned(),
                                message: "context-delta old field value does not match baseline"
                                    .to_owned(),
                            });
                        }
                        item.fields.insert(field.clone(), new.clone());
                    }
                    ContextDeltaFieldChange::Redacted {
                        new_value,
                        old_value_omitted,
                        ..
                    } => {
                        if !old_value_omitted {
                            return Err(DecisionError::ContextDeltaInvalid {
                                kind: "invalid_edit".to_owned(),
                                message: "redacted field change must set oldValueOmitted=true"
                                    .to_owned(),
                            });
                        }
                        item.fields.insert(field.clone(), new_value.clone());
                    }
                }
            }
        }
        reconstructed_items.push(item);
    }
    for added in &envelope.data.items.added {
        cancel.check("context_delta.apply.added")?;
        reconstructed_items.push(added.clone());
    }

    let new_generation = envelope
        .data
        .new_db_generation
        .unwrap_or(prior.db_generation);
    let candidate = ContextDeltaPackSnapshot {
        pack_hash: envelope.data.new_pack_hash.clone(),
        db_generation: new_generation,
        full_bytes: envelope.data.token_savings.full_bytes,
        net_pack_tokens: envelope.data.token_savings.net_pack_tokens,
        items: reconstructed_items,
        policy_digest: envelope.data.new_feature_flag_set_hash.clone(),
    };
    let canonical = candidate.canonical_bytes();
    accountant.charge(canonical.len() as u64, "context_delta_reconstructed")?;
    candidate.verify_canonical_identity(digester)?;
    Ok(candidate)
}

fn index_unique_items<'a>(
    items: &'a [ContextDeltaItemSnapshot],
    label: &str,
) -> Result<BTreeMap<&'a str, &'a ContextDeltaItemSnapshot>, DecisionError> {
    let mut map = BTreeMap::new();
    for item in items {
        if item.id.trim().is_empty() || map.insert(item.id.as_str(), item).is_some() {
            return Err(DecisionError::ContextDeltaInvalid {
                kind: "invalid_items".to_owned(),
                message: format!("{label} snapshot contains blank or duplicate item identifier"),
            });
        }
    }
    Ok(map)
}
