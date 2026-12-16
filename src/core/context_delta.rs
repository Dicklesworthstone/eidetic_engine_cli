use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

#[path = "context_delta_items.rs"]
mod ordered_items;

pub const CONTEXT_DELTA_SCHEMA_V2: &str = "ee.context.delta.v2";
/// Versioned canonical representation tag for context-delta pack snapshot identity.
pub const CONTEXT_DELTA_SNAPSHOT_DIGEST_SCHEMA_V1: &str = "ee.context.delta.snapshot.v1";
/// Versioned digest prefix emitted by full-pack canonical snapshots and required
/// by delta reconstruction before accepting a reconstructed pack identity.
pub const CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1: &str = "blake3:v1:";
pub const CONTEXT_DELTA_PRIOR_UNKNOWN_CODE: &str = "context_delta_prior_unknown";
pub const CONTEXT_DELTA_OVERSIZED_CODE: &str = "context_delta_larger_than_full";
pub const CONTEXT_DELTA_FORMAT_UNSUPPORTED_CODE: &str = "context_delta_format_unsupported";
/// `--since last` could not resolve a baseline for this agent
/// (bd-7lvbg.6): no `EE_AGENT_NAME` identity, an empty ledger, or a
/// ledger read failure. Honest full-pack fallback, severity info.
pub const CONTEXT_DELTA_NO_BASELINE_CODE: &str = "context_delta_no_baseline";
pub const CONTEXT_DELTA_PROFILE_POLICY_DRIFT_CODE: &str = "context_delta_profile_policy_drift";

/// bd-n0vkg: pinned repair string for `context_delta_prior_unknown`.
/// MUST stay byte-identical to
/// `tests/fixtures/failure_modes/context_delta_prior_unknown.json`'s
/// `expected_emission.repair_string`. Every CLI emission site for this
/// code routes through this const, and
/// `tests/contracts/context_delta_prior_unknown_repair_pinned.rs`
/// enforces the equality at every `cargo test --test contracts`
/// invocation so the J6 catalog's pinned-repair contract stays a real
/// guarantee instead of documentation drift.
pub const CONTEXT_DELTA_PRIOR_UNKNOWN_REPAIR: &str = "Run ee context without --since, or pass a pack hash from a prior ee context --json response in the same workspace while the pack record is still retained.";

const CONTEXT_DELTA_FORMAT_JSON: &str = "json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaPackSnapshot {
    pub pack_hash: String,
    pub db_generation: u64,
    pub full_bytes: u64,
    pub net_pack_tokens: u32,
    pub items: Vec<ContextDeltaItemSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_digest: Option<String>,
    #[serde(default, skip)]
    server_verified_pack_record: bool,
}

impl ContextDeltaPackSnapshot {
    #[must_use]
    pub fn new(
        pack_hash: impl Into<String>,
        db_generation: u64,
        full_bytes: u64,
        net_pack_tokens: u32,
        items: Vec<ContextDeltaItemSnapshot>,
    ) -> Self {
        Self {
            pack_hash: pack_hash.into(),
            db_generation,
            full_bytes,
            net_pack_tokens,
            items,
            policy_digest: None,
            server_verified_pack_record: false,
        }
    }

    /// Construct a snapshot whose `pack_hash` is computed locally from the
    /// versioned canonical representation (`CONTEXT_DELTA_SNAPSHOT_DIGEST_SCHEMA_V1`).
    #[must_use]
    pub fn new_canonical(
        db_generation: u64,
        full_bytes: u64,
        net_pack_tokens: u32,
        items: Vec<ContextDeltaItemSnapshot>,
        policy_digest: Option<String>,
    ) -> Self {
        let mut snapshot = Self {
            pack_hash: String::new(),
            db_generation,
            full_bytes,
            net_pack_tokens,
            items,
            policy_digest,
            server_verified_pack_record: false,
        };
        snapshot.pack_hash = snapshot.compute_canonical_digest();
        snapshot
    }

    /// Encode this snapshot's canonical representation (`ee.context.delta.snapshot.v1`).
    ///
    /// Both full-pack generation and local delta reconstruction serialize via
    /// this function so identical item projections, ordering, token counts,
    /// full byte counts, generations, and policy digests produce identical bytes.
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

    /// Compute this snapshot's versioned canonical BLAKE3 digest (`blake3:v1:<64 hex>`).
    #[must_use]
    pub fn compute_canonical_digest(&self) -> String {
        compute_canonical_context_delta_snapshot_digest(&self.canonical_bytes())
    }

    /// Recompute and bind `pack_hash` to this snapshot's versioned canonical digest.
    #[must_use]
    pub fn with_canonical_pack_hash(mut self) -> Self {
        self.pack_hash = self.compute_canonical_digest();
        self
    }

    /// Verify that `self.pack_hash` uses a supported digest version and matches
    /// the locally recomputed canonical digest of `self`.
    ///
    /// # Errors
    ///
    /// Returns [`ContextDeltaErrorKind::UnsupportedDigestVersion`] on missing,
    /// unversioned, unknown-version, or truncated digests, or
    /// [`ContextDeltaErrorKind::DigestMismatch`] if the payload disagrees with
    /// `self.pack_hash`. Diagnostics never include private record bytes.
    pub fn verify_canonical_identity(&self) -> Result<(), ContextDeltaError> {
        validate_canonical_snapshot_digest_format(&self.pack_hash)?;
        let expected = self.compute_canonical_digest();
        if self.pack_hash != expected {
            return Err(ContextDeltaError::digest_mismatch());
        }
        Ok(())
    }

    /// Bind an effective context profile policy digest to this snapshot so
    /// deltas refuse to bridge packs built under different effective policies.
    #[must_use]
    pub fn with_policy_digest(mut self, policy_digest: impl Into<String>) -> Self {
        self.policy_digest = Some(policy_digest.into());
        self
    }

    /// Mark a snapshot as derived from a centrally validated persisted ledger.
    /// Kept crate-private so arbitrary API callers cannot self-assert authority.
    #[must_use]
    pub(crate) fn with_server_verified_pack_record(mut self) -> Self {
        self.server_verified_pack_record = true;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextDeltaOptions {
    pub max_delta_bytes: Option<u64>,
}

impl ContextDeltaOptions {
    #[must_use]
    pub const fn new(max_delta_bytes: Option<u64>) -> Self {
        Self { max_delta_bytes }
    }
}

/// Top-level envelope matching `ee.context.delta.v2` (see
/// `docs/schemas/ee.context.delta.v2.json`). Always serializes as
/// `{schema, success, data, degraded}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaEnvelope {
    pub schema: &'static str,
    pub success: bool,
    pub data: ContextDeltaPayload,
    pub degraded: Vec<ContextDeltaDegradation>,
}

impl ContextDeltaEnvelope {
    /// Returns true when this envelope carried a real item-scoped delta.
    /// False when the server fell back to emitting a full pack (the
    /// fallback reason is then carried on `data.server_decision`).
    #[must_use]
    pub fn emits_delta(&self) -> bool {
        self.data.server_decision.fallback_reason.is_none()
    }

    /// bd-270ep: project a pack-side `ContextResponseDegradation` onto the
    /// agent-visible delta envelope. The kernel constructs `degraded[]`
    /// from its own oversized/fallback bookkeeping only and has no view of
    /// the surrounding `ContextResponse`, so without this projection the
    /// `--since` happy-path silently drops any pack-assembly
    /// degradations (BM25-only fallback, scope-strict miss, slow pack
    /// assembly, RPC fallback, …) that `run_context_pack` attached
    /// upstream. This is the symmetric counterpart of
    /// `push_context_delta_kernel_degradation` (which runs in the other
    /// direction on the fallback path).
    pub fn append_response_degradation(
        &mut self,
        code: impl Into<String>,
        severity: impl Into<String>,
        message: impl Into<String>,
        repair: Option<String>,
    ) {
        self.degraded.push(ContextDeltaDegradation {
            code: code.into(),
            severity: severity.into(),
            message: message.into(),
            repair,
            details: None,
        });
    }

    /// bd-xm5qz: re-measure the envelope after the CLI's response-side
    /// degradation merge, recompute `tokenSavings.deltaBytes` so it
    /// reports the bytes the agent actually receives, and re-enforce
    /// `max_delta_bytes` against the post-merge size.
    ///
    /// Without this step, `compute_context_delta` measured the envelope
    /// with `degraded[]` still empty and the CLI then appended
    /// pack-pipeline degradations directly
    /// into `degraded[]` — so two contracts broke at once: the
    /// configured byte budget could be silently exceeded, and
    /// `tokenSavings.deltaBytes` (used by agents to budget the
    /// transport) reported a smaller number than the actual emission.
    ///
    /// On overflow this method flips `serverDecision.fallbackReason` to
    /// `DeltaLargerThanFull` and pushes `CONTEXT_DELTA_OVERSIZED_CODE`
    /// onto `degraded[]` (if not already present) so `emits_delta()`
    /// returns `false` and the caller falls back to the full-pack
    /// emission. Callers can therefore use a single
    /// `envelope.emits_delta()` branch for both the kernel oversize and
    /// the post-merge oversize paths.
    ///
    /// Returns the post-merge serialized byte count on success. Idempotent
    /// — calling it twice without modifying the envelope re-emits the
    /// same size and does not duplicate the `CONTEXT_DELTA_OVERSIZED_CODE`
    /// entry.
    pub fn finalize_with_budget(
        &mut self,
        max_delta_bytes: Option<u64>,
    ) -> Result<u64, ContextDeltaError> {
        self.finalize_with_budget_and_transport_overhead(max_delta_bytes, 0)
    }

    /// bd-2pgex: same contract as [`finalize_with_budget`], but the
    /// caller declares how many extra transport bytes will be appended
    /// to the serialized envelope (e.g. the CLI appends a single
    /// trailing `\n` for NDJSON-style line termination). Those bytes
    /// are folded into both the budget check and
    /// `tokenSavings.deltaBytes` so the number the agent is billed
    /// for is the number this method measures, and the budget cannot
    /// be silently exceeded by 1 byte at the boundary.
    pub fn finalize_with_budget_and_transport_overhead(
        &mut self,
        max_delta_bytes: Option<u64>,
        transport_overhead_bytes: u64,
    ) -> Result<u64, ContextDeltaError> {
        let measured = stable_serialized_len_with_overhead(self, transport_overhead_bytes)?;

        if let Some(budget) = max_delta_bytes
            && measured > budget
        {
            if self.data.server_decision.fallback_reason.is_none() {
                self.data.server_decision.fallback_reason =
                    Some(ContextDeltaFallbackReason::DeltaLargerThanFull);
            }
            let already_marked = self
                .degraded
                .iter()
                .any(|entry| entry.code == CONTEXT_DELTA_OVERSIZED_CODE);
            if !already_marked {
                // bd-2pgex drift-1: do NOT interpolate the pre-marker
                // measurement into this message. The marker itself adds
                // bytes to the envelope, and the re-measure below brings
                // `tokenSavings.deltaBytes` up to the post-marker size —
                // so the previous `Delta envelope is {measured} bytes`
                // text disagreed with the machine-readable transport
                // budget. Point agents at `data.tokenSavings.deltaBytes`
                // as the single source of truth instead.
                self.degraded.push(ContextDeltaDegradation {
                    code: CONTEXT_DELTA_OVERSIZED_CODE.to_string(),
                    severity: "info".to_string(),
                    message: format!(
                        "Delta envelope exceeded the configured {budget} byte limit after \
                         merging response degradations; see data.tokenSavings.deltaBytes for the \
                         actual emission size. Emit the full pack instead."
                    ),
                    repair: None,
                    details: None,
                });
                // The new degraded entry adds bytes; re-measure so
                // tokenSavings.deltaBytes still matches the emission.
                return stable_serialized_len_with_overhead(self, transport_overhead_bytes);
            }
        }

        Ok(measured)
    }

    /// Finalize byte accounting for the markdown delta transport.
    ///
    /// Markdown deltas are not the serialized JSON envelope, so they must
    /// enforce `--max-delta-bytes` against the prompt text that will actually
    /// be emitted. The JSON envelope still carries `tokenSavings` internally,
    /// and keeping it aligned with the rendered markdown makes fallback
    /// decisions and tests reason about the same transport shape.
    pub fn finalize_markdown_with_budget(
        &mut self,
        max_delta_bytes: Option<u64>,
        transport_overhead_bytes: u64,
    ) -> u64 {
        let measured = measured_total(
            render_context_delta_markdown(self).len() as u64,
            transport_overhead_bytes,
        );
        let token_count = self.data.token_savings.net_pack_tokens;
        let full_bytes = self.data.token_savings.full_bytes;
        self.data.token_savings = token_savings(full_bytes, measured, token_count);

        if let Some(budget) = max_delta_bytes
            && measured > budget
        {
            if self.data.server_decision.fallback_reason.is_none() {
                self.data.server_decision.fallback_reason =
                    Some(ContextDeltaFallbackReason::DeltaLargerThanFull);
            }
            let already_marked = self
                .degraded
                .iter()
                .any(|entry| entry.code == CONTEXT_DELTA_OVERSIZED_CODE);
            if !already_marked {
                self.degraded.push(ContextDeltaDegradation {
                    code: CONTEXT_DELTA_OVERSIZED_CODE.to_string(),
                    severity: "info".to_string(),
                    message: format!(
                        "Markdown delta document exceeded the configured {budget} byte limit; \
                         emit the full pack instead."
                    ),
                    repair: None,
                    details: None,
                });
                let remeasured = measured_total(
                    render_context_delta_markdown(self).len() as u64,
                    transport_overhead_bytes,
                );
                self.data.token_savings = token_savings(full_bytes, remeasured, token_count);
                return remeasured;
            }
        }

        measured
    }
}

fn measured_total(serialized_len: u64, transport_overhead_bytes: u64) -> u64 {
    serialized_len.saturating_add(transport_overhead_bytes)
}

/// The `data` payload of `ee.context.delta.v2`. Field set is closed
/// (`additionalProperties: false`); add new fields only after bumping
/// the schema to v3.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaPayload {
    pub prior_pack_hash: String,
    pub new_pack_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_db_generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_db_generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_feature_flag_set_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_feature_flag_set_hash: Option<String>,
    pub items: ContextDeltaItems,
    pub token_savings: ContextDeltaTokenSavings,
    pub server_decision: ContextDeltaServerDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<BTreeMap<String, JsonValue>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaServerDecision {
    pub computed_from_server_verified_pack_record: bool,
    pub delta_chained: bool,
    pub format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<ContextDeltaFallbackReason>,
}

/// Closed enum mirroring `serverDecision.fallbackReason` in the v2
/// schema. Wire form is snake_case strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextDeltaFallbackReason {
    PriorUnknown,
    DeltaLargerThanFull,
    RedactionDrift,
    ComputeBudgetExceeded,
    EnvelopeOversized,
    PriorCorrupted,
    FormatUnsupported,
    FeatureFlagDrift,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaDegradation {
    pub code: String,
    pub severity: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<BTreeMap<String, JsonValue>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaItems {
    pub added: Vec<ContextDeltaItemSnapshot>,
    pub removed: Vec<String>,
    pub modified: Vec<ContextDeltaModifiedItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaModifiedItem {
    pub id: String,
    pub field_changes: BTreeMap<String, ContextDeltaFieldChange>,
}

/// Field-level change shape. Matches the `fieldChange` `oneOf` in
/// the v2 schema: ordinary changes serialize as a two-element
/// `[old, new]` array; redaction-safe changes serialize as a struct
/// with `newValue`, `oldValueOmitted`, and `reason`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ContextDeltaFieldChange {
    Pair([JsonValue; 2]),
    Redacted(ContextDeltaFieldChangeRedaction),
}

impl ContextDeltaFieldChange {
    #[must_use]
    pub fn pair(old: Option<JsonValue>, new: Option<JsonValue>) -> Self {
        Self::Pair([
            old.unwrap_or(JsonValue::Null),
            new.unwrap_or(JsonValue::Null),
        ])
    }

    #[must_use]
    pub fn redacted(new_value: JsonValue, reason: ContextDeltaRedactionReason) -> Self {
        Self::Redacted(ContextDeltaFieldChangeRedaction {
            new_value,
            old_value_omitted: true,
            reason,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaFieldChangeRedaction {
    pub new_value: JsonValue,
    pub old_value_omitted: bool,
    pub reason: ContextDeltaRedactionReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextDeltaRedactionReason {
    RedactionDrift,
    PolicyRestricted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDeltaTokenSavings {
    pub full_bytes: u64,
    pub delta_bytes: u64,
    pub saved_bytes: i64,
    #[serde(serialize_with = "serialize_saved_percent")]
    pub saved_percent: f64,
    pub net_pack_tokens: u32,
}

fn serialize_saved_percent<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    // Savings are computed to two decimal places. Shortest-float formatting
    // drops a trailing zero (52.00 -> 52.0), which can make the envelope's
    // self-reported size oscillate forever. Pad the JSON number's spelling,
    // without rounding values or discarding any caller-provided precision.
    let mut encoded = value.to_string();
    if !encoded.contains(['e', 'E']) {
        if let Some((_, fraction)) = encoded.split_once('.') {
            if fraction.len() == 1 {
                encoded.push('0');
            }
        } else {
            encoded.push_str(".00");
        }
    }
    let number = encoded
        .parse::<serde_json::Number>()
        .map_err(serde::ser::Error::custom)?;
    number.serialize(serializer)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextDeltaErrorKind {
    InvalidEnvelope,
    ScopeMismatch,
    BaselineMismatch,
    InvalidEdit,
    UnsupportedDigestVersion,
    DigestMismatch,
    Serialization,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextDeltaError {
    kind: ContextDeltaErrorKind,
    message: String,
}

impl ContextDeltaError {
    pub(crate) fn with_kind(kind: ContextDeltaErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> ContextDeltaErrorKind {
        self.kind
    }

    /// Whether the caller should discard the delta and request a fresh full pack.
    #[must_use]
    pub const fn requires_full_refresh(&self) -> bool {
        !matches!(self.kind, ContextDeltaErrorKind::Serialization)
    }

    pub(crate) fn digest_mismatch() -> Self {
        Self::with_kind(
            ContextDeltaErrorKind::DigestMismatch,
            "context delta cannot be applied: recomputed canonical pack digest does not match target digest; request a fresh full pack",
        )
    }

    pub(crate) fn unsupported_digest_version(reason: &'static str) -> Self {
        Self::with_kind(
            ContextDeltaErrorKind::UnsupportedDigestVersion,
            format!("context delta cannot be applied: {reason}; request a fresh full pack"),
        )
    }

    fn serialize(context: &str, error: serde_json::Error) -> Self {
        Self {
            kind: ContextDeltaErrorKind::Serialization,
            message: format!("{context} could not be serialized: {error}"),
        }
    }
}

fn push_len_prefixed_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn push_labeled_bytes(out: &mut Vec<u8>, label: &str, bytes: &[u8]) {
    push_len_prefixed_bytes(out, label.as_bytes());
    push_len_prefixed_bytes(out, bytes);
}

fn write_canonical_json_bytes(value: &JsonValue, out: &mut Vec<u8>) {
    match value {
        JsonValue::Null => out.extend_from_slice(b"null"),
        JsonValue::Bool(flag) => {
            out.extend_from_slice(if *flag { b"true" } else { b"false" });
        }
        JsonValue::Number(number) => {
            out.extend_from_slice(number.to_string().as_bytes());
        }
        JsonValue::String(text) => {
            // serde_json::to_string on a &str never fails and emits canonical JSON escaping.
            let encoded = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned());
            out.extend_from_slice(encoded.as_bytes());
        }
        JsonValue::Array(elements) => {
            out.push(b'[');
            for (index, element) in elements.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical_json_bytes(element, out);
            }
            out.push(b']');
        }
        JsonValue::Object(map) => {
            out.push(b'{');
            let mut entries: Vec<(&str, &JsonValue)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by_key(|(left, _)| *left);
            for (index, (key, val)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                let encoded_key = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_owned());
                out.extend_from_slice(encoded_key.as_bytes());
                out.push(b':');
                write_canonical_json_bytes(val, out);
            }
            out.push(b'}');
        }
    }
}

/// Deterministic, versioned canonical byte representation for a context pack
/// snapshot (`CONTEXT_DELTA_SNAPSHOT_DIGEST_SCHEMA_V1`).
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

#[must_use]
pub fn compute_canonical_context_delta_snapshot_digest(canonical_bytes: &[u8]) -> String {
    let digest = blake3::hash(canonical_bytes);
    format!(
        "{CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1}{}",
        digest.to_hex()
    )
}

pub(crate) fn validate_canonical_snapshot_digest_format(
    digest: &str,
) -> Result<(), ContextDeltaError> {
    if let Some(hex) = digest.strip_prefix(CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1) {
        if hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Ok(());
        }
        return Err(ContextDeltaError::unsupported_digest_version(
            "truncated or malformed canonical pack digest",
        ));
    }
    Err(ContextDeltaError::unsupported_digest_version(
        "unsupported or unversioned canonical pack digest version",
    ))
}

impl fmt::Display for ContextDeltaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ContextDeltaError {}

pub fn compute_context_delta(
    prior: &ContextDeltaPackSnapshot,
    new: &ContextDeltaPackSnapshot,
    options: ContextDeltaOptions,
) -> Result<ContextDeltaEnvelope, ContextDeltaError> {
    let policy_drift = (prior.policy_digest.is_some() || new.policy_digest.is_some())
        && prior.policy_digest != new.policy_digest;
    let emit_policy_digests = policy_drift
        || prior
            .policy_digest
            .as_deref()
            .is_some_and(|digest| digest.starts_with("blake3:"))
        || new
            .policy_digest
            .as_deref()
            .is_some_and(|digest| digest.starts_with("blake3:"));
    let items = ordered_items::diff_items(&prior.items, &new.items)?;
    let mut envelope = ContextDeltaEnvelope {
        schema: CONTEXT_DELTA_SCHEMA_V2,
        success: true,
        data: ContextDeltaPayload {
            prior_pack_hash: prior.pack_hash.clone(),
            new_pack_hash: new.pack_hash.clone(),
            workspace_id: None,
            base_db_generation: Some(prior.db_generation),
            new_db_generation: Some(new.db_generation),
            prior_feature_flag_set_hash: emit_policy_digests
                .then(|| prior.policy_digest.clone())
                .flatten(),
            new_feature_flag_set_hash: emit_policy_digests
                .then(|| new.policy_digest.clone())
                .flatten(),
            items,
            token_savings: token_savings(new.full_bytes, 0, new.net_pack_tokens),
            server_decision: ContextDeltaServerDecision {
                computed_from_server_verified_pack_record: prior.server_verified_pack_record,
                delta_chained: false,
                format: CONTEXT_DELTA_FORMAT_JSON,
                fallback_reason: policy_drift
                    .then_some(ContextDeltaFallbackReason::FeatureFlagDrift),
            },
            trace: None,
        },
        degraded: Vec::new(),
    };

    if policy_drift {
        envelope.degraded.push(ContextDeltaDegradation {
            code: CONTEXT_DELTA_PROFILE_POLICY_DRIFT_CODE.to_string(),
            severity: "info".to_string(),
            message: "Effective context profile policy changed since the prior pack; refusing cross-policy delta and emitting the full pack instead.".to_string(),
            repair: Some("Retry without --since to receive a full context pack under the updated profile policy.".to_string()),
            details: None,
        });
    }

    let candidate_delta_bytes = stable_serialized_len(&mut envelope)?;
    envelope.data.token_savings =
        token_savings(new.full_bytes, candidate_delta_bytes, new.net_pack_tokens);

    if !policy_drift
        && let Some(max_delta_bytes) = options.max_delta_bytes
        && candidate_delta_bytes > max_delta_bytes
    {
        envelope.data.server_decision.fallback_reason =
            Some(ContextDeltaFallbackReason::DeltaLargerThanFull);
        envelope.degraded.push(ContextDeltaDegradation {
            code: CONTEXT_DELTA_OVERSIZED_CODE.to_string(),
            severity: "info".to_string(),
            message: format!(
                "Delta envelope is {candidate_delta_bytes} bytes, above the configured \
                 {max_delta_bytes} byte limit; emit the full pack instead."
            ),
            repair: None,
            details: None,
        });
        // bd-gj2bg: the fallback marker just grew the serialized envelope, so
        // re-converge the measurement — tokenSavings.deltaBytes must describe
        // the envelope as it now is, even though most callers fall back to
        // the full pack before serializing it.
        let post_marker_bytes = stable_serialized_len(&mut envelope)?;
        envelope.data.token_savings =
            token_savings(new.full_bytes, post_marker_bytes, new.net_pack_tokens);
    }

    Ok(envelope)
}

fn diff_item_fields(
    prior: &ContextDeltaItemSnapshot,
    new: &ContextDeltaItemSnapshot,
) -> Option<ContextDeltaModifiedItem> {
    let field_names = prior
        .fields
        .keys()
        .chain(new.fields.keys())
        .collect::<BTreeSet<_>>();
    let mut field_changes = BTreeMap::new();

    for field_name in field_names {
        let old = prior.fields.get(field_name);
        let new_value = new.fields.get(field_name);
        if old != new_value {
            field_changes.insert(
                field_name.clone(),
                ContextDeltaFieldChange::pair(old.cloned(), new_value.cloned()),
            );
        }
    }

    (!field_changes.is_empty()).then(|| ContextDeltaModifiedItem {
        id: new.id.clone(),
        field_changes,
    })
}

fn stable_serialized_len(envelope: &mut ContextDeltaEnvelope) -> Result<u64, ContextDeltaError> {
    stable_serialized_len_with_overhead(envelope, 0)
}

fn stable_serialized_len_with_overhead(
    envelope: &mut ContextDeltaEnvelope,
    transport_overhead_bytes: u64,
) -> Result<u64, ContextDeltaError> {
    let mut delta_bytes = 0;
    for _ in 0..8 {
        envelope.data.token_savings = token_savings(
            envelope.data.token_savings.full_bytes,
            delta_bytes,
            envelope.data.token_savings.net_pack_tokens,
        );
        let serialized = serde_json::to_vec(envelope)
            .map_err(|error| ContextDeltaError::serialize("context delta envelope", error))?;
        let next_delta_bytes = measured_total(serialized.len() as u64, transport_overhead_bytes);
        if next_delta_bytes == delta_bytes {
            return Ok(delta_bytes);
        }
        delta_bytes = next_delta_bytes;
    }
    // Integer-width boundaries can still make the total oscillate, even with
    // stable fractional padding. Withhold this delta rather than report an
    // unverified byte count or enforce a budget against a stale measurement.
    if envelope.data.server_decision.fallback_reason.is_none() {
        envelope.data.server_decision.fallback_reason =
            Some(ContextDeltaFallbackReason::ComputeBudgetExceeded);
    }
    Err(ContextDeltaError::with_kind(
        ContextDeltaErrorKind::Serialization,
        "context delta emission size did not converge after 8 measurements; emit the full pack instead",
    ))
}

fn token_savings(
    full_bytes: u64,
    delta_bytes: u64,
    net_pack_tokens: u32,
) -> ContextDeltaTokenSavings {
    let saved_bytes = full_bytes as i64 - delta_bytes as i64;
    ContextDeltaTokenSavings {
        full_bytes,
        delta_bytes,
        saved_bytes,
        saved_percent: saved_percent(full_bytes, saved_bytes),
        net_pack_tokens,
    }
}

fn saved_percent(full_bytes: u64, saved_bytes: i64) -> f64 {
    if full_bytes == 0 {
        return 0.0;
    }
    ((saved_bytes as f64 / full_bytes as f64) * 10_000.0).round() / 100.0
}

/// Render a context-delta envelope as a compact markdown document
/// (bd-7lvbg.6): added items in full (they ARE the new content),
/// changed items as field-level lines, removed items as one-line id
/// stubs — never full bodies. Unchanged items are intentionally not
/// re-emitted; consumers apply the delta per
/// docs/agent-ux/context-delta-apply.md.
#[must_use]
pub fn render_context_delta_markdown(envelope: &ContextDeltaEnvelope) -> String {
    fn field_value_line(value: &JsonValue) -> String {
        match value {
            JsonValue::String(text) => text.clone(),
            other => other.to_string(),
        }
    }

    let payload = &envelope.data;
    let mut out = String::with_capacity(1024);
    out.push_str("# context delta\n\n");
    out.push_str(&format!(
        "**Prior:** `{}` → **New:** `{}`\n\n",
        payload.prior_pack_hash, payload.new_pack_hash
    ));
    out.push_str(
        "Unchanged items are not re-emitted. Apply per \
         docs/agent-ux/context-delta-apply.md.\n",
    );

    out.push_str(&format!("\n## added ({})\n", payload.items.added.len()));
    for (index, item) in payload.items.added.iter().enumerate() {
        out.push_str(&format!("\n### {}. `{}`\n\n", index + 1, item.id));
        for (name, value) in &item.fields {
            out.push_str(&format!("- **{name}:** {}\n", field_value_line(value)));
        }
    }

    out.push_str(&format!(
        "\n## changed ({})\n",
        payload.items.modified.len()
    ));
    for item in &payload.items.modified {
        out.push_str(&format!("\n### `{}`\n\n", item.id));
        for (field, change) in &item.field_changes {
            match change {
                ContextDeltaFieldChange::Pair(pair) => {
                    out.push_str(&format!(
                        "- **{field}:** {} → {}\n",
                        field_value_line(&pair[0]),
                        field_value_line(&pair[1]),
                    ));
                }
                ContextDeltaFieldChange::Redacted(redaction) => {
                    out.push_str(&format!(
                        "- **{field}:** (prior value omitted: {:?}) → {}\n",
                        redaction.reason,
                        field_value_line(&redaction.new_value),
                    ));
                }
            }
        }
    }

    out.push_str(&format!(
        "\n## removed ({})\n\n",
        payload.items.removed.len()
    ));
    for id in &payload.items.removed {
        out.push_str(&format!("- `{id}`\n"));
    }

    if !envelope.degraded.is_empty() {
        out.push_str(&format!("\n## degraded ({})\n\n", envelope.degraded.len()));
        for entry in &envelope.degraded {
            out.push_str(&format!(
                "- **{}** ({}): {}\n",
                entry.code, entry.severity, entry.message
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use std::collections::BTreeMap;

    use super::{
        CONTEXT_DELTA_FORMAT_JSON, CONTEXT_DELTA_OVERSIZED_CODE, CONTEXT_DELTA_SCHEMA_V2,
        ContextDeltaDegradation, ContextDeltaEnvelope, ContextDeltaFallbackReason,
        ContextDeltaFieldChange, ContextDeltaFieldChangeRedaction, ContextDeltaItemSnapshot,
        ContextDeltaItems, ContextDeltaModifiedItem, ContextDeltaOptions, ContextDeltaPackSnapshot,
        ContextDeltaPayload, ContextDeltaRedactionReason, ContextDeltaServerDecision,
        compute_context_delta, render_context_delta_markdown, token_savings,
    };

    type TestResult = Result<(), String>;

    fn item(id: &str, content: &str, tokens: u32) -> ContextDeltaItemSnapshot {
        ContextDeltaItemSnapshot::new(id)
            .with_field("contentHash", json!(content))
            .with_field("estimatedTokens", json!(tokens))
            .with_field("section", json!("facts"))
    }

    fn snapshot(
        hash: &str,
        generation: u64,
        full_bytes: u64,
        items: Vec<ContextDeltaItemSnapshot>,
    ) -> ContextDeltaPackSnapshot {
        ContextDeltaPackSnapshot::new(hash, generation, full_bytes, 123, items)
    }

    #[test]
    fn identical_packs_emit_empty_delta() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "a", 10)]);
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "a", 10)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;

        assert!(delta.emits_delta());
        assert_eq!(delta.schema, CONTEXT_DELTA_SCHEMA_V2);
        assert!(delta.success);
        assert!(delta.degraded.is_empty());
        assert!(delta.data.items.added.is_empty());
        assert!(delta.data.items.removed.is_empty());
        assert!(delta.data.items.modified.is_empty());
        Ok(())
    }

    #[test]
    fn no_op_delta_serializes_empty_arrays_not_special_case_shape() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "a", 10)]);
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "a", 10)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        let serialized =
            serde_json::to_string(&delta).map_err(|error| format!("serialize delta: {error}"))?;

        assert!(serialized.contains("\"added\":[]"));
        assert!(serialized.contains("\"removed\":[]"));
        assert!(serialized.contains("\"modified\":[]"));
        assert!(
            !serialized.contains("noChange"),
            "no-op deltas must keep the normal item-diff shape"
        );
        Ok(())
    }

    #[test]
    fn added_and_removed_items_are_reported_in_stable_order() -> TestResult {
        let prior = snapshot(
            "h1",
            1,
            1000,
            vec![item("mem_c", "c", 30), item("mem_a", "a", 10)],
        );
        let new = snapshot(
            "h2",
            2,
            1000,
            vec![item("mem_b", "b", 20), item("mem_c", "c", 30)],
        );
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;

        assert_eq!(
            delta
                .data
                .items
                .added
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["mem_b", "mem_c"]
        );
        assert_eq!(
            delta.data.items.removed,
            vec!["mem_a".to_string(), "mem_c".to_string()]
        );
        Ok(())
    }

    #[test]
    fn modified_item_emits_old_new_field_pair() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "old", 10)]);
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "new", 12)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;

        assert_eq!(delta.data.items.modified.len(), 1);
        let modified = &delta.data.items.modified[0];
        assert_eq!(modified.id, "mem_a");
        match &modified.field_changes["contentHash"] {
            ContextDeltaFieldChange::Pair([old, new]) => {
                assert_eq!(*old, json!("old"));
                assert_eq!(*new, json!("new"));
            }
            ContextDeltaFieldChange::Redacted(_) => {
                return Err("contentHash change should be an ordinary pair, not redacted".into());
            }
        }
        match &modified.field_changes["estimatedTokens"] {
            ContextDeltaFieldChange::Pair([old, new]) => {
                assert_eq!(*old, json!(10));
                assert_eq!(*new, json!(12));
            }
            ContextDeltaFieldChange::Redacted(_) => {
                return Err(
                    "estimatedTokens change should be an ordinary pair, not redacted".into(),
                );
            }
        }
        Ok(())
    }

    #[test]
    fn modified_field_change_serializes_as_two_item_array() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "old", 10)]);
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "new", 12)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        let serialized =
            serde_json::to_value(&delta).map_err(|error| format!("serialize delta: {error}"))?;

        let field_changes = serialized
            .pointer("/data/items/modified/0/fieldChanges/contentHash")
            .ok_or_else(|| "missing fieldChanges entry".to_string())?;
        let pair = field_changes
            .as_array()
            .ok_or_else(|| "fieldChange must serialize as a JSON array".to_string())?;
        assert_eq!(
            pair.len(),
            2,
            "fieldChange pair must have exactly two elements"
        );
        assert_eq!(pair[0], json!("old"));
        assert_eq!(pair[1], json!("new"));
        Ok(())
    }

    #[test]
    fn empty_prior_returns_full_added_set() -> TestResult {
        let prior = snapshot("h1", 1, 1000, Vec::new());
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "a", 10)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;

        assert_eq!(delta.data.items.added.len(), 1);
        assert!(delta.data.items.removed.is_empty());
        Ok(())
    }

    #[test]
    fn empty_new_returns_full_removed_set() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "a", 10)]);
        let new = snapshot("h2", 2, 1000, Vec::new());
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;

        assert!(delta.data.items.added.is_empty());
        assert_eq!(delta.data.items.removed, vec!["mem_a".to_string()]);
        Ok(())
    }

    #[test]
    fn oversized_delta_falls_back_to_full_pack() -> TestResult {
        let prior = snapshot("h1", 1, 1000, Vec::new());
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "a", 10)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(Some(1)))
            .map_err(|error| error.to_string())?;

        assert!(!delta.emits_delta());
        assert_eq!(
            delta.data.server_decision.fallback_reason,
            Some(ContextDeltaFallbackReason::DeltaLargerThanFull)
        );
        assert_eq!(delta.degraded.len(), 1);
        assert_eq!(delta.degraded[0].code, CONTEXT_DELTA_OVERSIZED_CODE);
        Ok(())
    }

    #[test]
    fn max_delta_bytes_equal_to_candidate_size_still_emits_delta() -> TestResult {
        let prior = snapshot("h1", 1, 1000, Vec::new());
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "a", 10)]);
        let baseline = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        let bounded = compute_context_delta(
            &prior,
            &new,
            ContextDeltaOptions::new(Some(baseline.data.token_savings.delta_bytes)),
        )
        .map_err(|error| error.to_string())?;

        assert!(bounded.emits_delta());
        assert_eq!(
            bounded.data.token_savings.delta_bytes,
            baseline.data.token_savings.delta_bytes
        );
        Ok(())
    }

    #[test]
    fn token_savings_reports_new_pack_token_budget() -> TestResult {
        let prior =
            ContextDeltaPackSnapshot::new("h1", 1, 1000, 321, vec![item("mem_a", "old", 10)]);
        let new = ContextDeltaPackSnapshot::new(
            "h2",
            2,
            1200,
            654,
            vec![item("mem_a", "new", 12), item("mem_b", "b", 20)],
        );
        let mut delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;

        assert_eq!(delta.data.token_savings.full_bytes, 1200);
        assert_eq!(delta.data.token_savings.net_pack_tokens, 654);
        assert!(
            delta.data.token_savings.delta_bytes > 0,
            "delta byte accounting should be finalized after serialization"
        );
        assert!(delta.emits_delta());
        let serialized = serde_json::to_vec(&delta).map_err(|error| error.to_string())?;
        let measured = serialized.len() as u64;
        assert_eq!(delta.data.token_savings.delta_bytes, measured);
        assert_eq!(delta.data.token_savings.saved_bytes, 1200 - measured as i64);
        assert_eq!(
            delta
                .finalize_with_budget(Some(measured))
                .map_err(|error| error.to_string())?,
            measured,
        );
        assert!(delta.emits_delta());
        assert_eq!(
            serde_json::to_vec(&delta).map_err(|error| error.to_string())?,
            serialized,
            "exact-budget finalization must preserve the verified emission",
        );
        Ok(())
    }

    #[test]
    fn saved_percent_padding_preserves_numeric_type_and_extra_precision() -> TestResult {
        for (value, spelling) in [
            (52.0, "52.00"),
            (88.9, "88.90"),
            (52.08, "52.08"),
            (1.23456789, "1.23456789"),
            (-0.0, "-0.00"),
            (-12.3, "-12.30"),
        ] {
            let mut savings = token_savings(1200, 576, 654);
            savings.saved_percent = value;
            let rendered = serde_json::to_string(&savings).map_err(|error| error.to_string())?;
            assert!(
                rendered.contains(&format!("\"savedPercent\":{spelling},")),
                "{rendered}",
            );
            let parsed: serde_json::Value =
                serde_json::from_str(&rendered).map_err(|error| error.to_string())?;
            let number = parsed["savedPercent"]
                .as_f64()
                .ok_or_else(|| format!("savedPercent must remain numeric: {rendered}"))?;
            assert_eq!(number.to_bits(), value.to_bits(), "{rendered}");
        }
        Ok(())
    }

    #[test]
    fn remaining_integer_width_cycle_withholds_an_unverified_delta() -> TestResult {
        let prior =
            ContextDeltaPackSnapshot::new("h1", 1, 1000, 321, vec![item("mem_a", "old", 10)]);
        let new = ContextDeltaPackSnapshot::new(
            "h2",
            2,
            1200,
            654,
            vec![item("mem_a", "new", 12), item("mem_b", "b", 20)],
        );
        let mut delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        delta.data.token_savings.full_bytes = 582;
        // savedBytes crosses 10 -> 9. Fractional padding cannot remove this
        // integer-width discontinuity, and neither reported size is correct.
        for (reported, saved, percent, emitted) in [(572, 10, 1.72, 573), (573, 9, 1.55, 572)] {
            delta.data.token_savings.delta_bytes = reported;
            delta.data.token_savings.saved_bytes = saved;
            delta.data.token_savings.saved_percent = percent;
            let serialized = serde_json::to_vec(&delta).map_err(|error| error.to_string())?;
            assert_eq!(serialized.len() as u64, emitted);
            assert_ne!(reported, emitted);
        }
        let error = match delta.finalize_with_budget(None) {
            Err(error) => error,
            Ok(bytes) => return Err(format!("a remaining cycle returned a stale size: {bytes}")),
        };
        assert!(error.to_string().contains("did not converge"), "{error}");
        assert!(!delta.emits_delta());
        assert_eq!(
            delta.data.server_decision.fallback_reason,
            Some(ContextDeltaFallbackReason::ComputeBudgetExceeded),
        );
        Ok(())
    }

    #[test]
    fn envelope_has_required_top_level_keys() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "a", 10)]);
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "b", 11)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        let serialized =
            serde_json::to_value(&delta).map_err(|error| format!("serialize delta: {error}"))?;
        let object = serialized
            .as_object()
            .ok_or_else(|| "envelope must serialize as a JSON object".to_string())?;

        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["data", "degraded", "schema", "success"]);
        assert_eq!(object["schema"], json!(CONTEXT_DELTA_SCHEMA_V2));
        assert_eq!(object["success"], json!(true));
        Ok(())
    }

    #[test]
    fn server_decision_present_on_every_envelope() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "a", 10)]);
        let new = snapshot("h2", 2, 1000, vec![item("mem_a", "b", 11)]);
        let delta = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        let serialized =
            serde_json::to_value(&delta).map_err(|error| format!("serialize delta: {error}"))?;

        let server = serialized
            .pointer("/data/serverDecision")
            .ok_or_else(|| "serverDecision missing".to_string())?
            .as_object()
            .ok_or_else(|| "serverDecision must be an object".to_string())?;
        assert_eq!(server["computedFromServerVerifiedPackRecord"], json!(false));
        assert_eq!(server["deltaChained"], json!(false));
        assert_eq!(server["format"], json!("json"));
        Ok(())
    }

    #[test]
    fn same_inputs_serialize_byte_stable_across_runs() -> TestResult {
        let prior = snapshot("h1", 1, 1000, vec![item("mem_a", "a", 10)]);
        let new = snapshot(
            "h2",
            2,
            1000,
            vec![item("mem_b", "b", 20), item("mem_a", "new", 11)],
        );

        let first = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
            .and_then(|delta| {
                serde_json::to_string(&delta).map_err(|error| {
                    super::ContextDeltaError::serialize("test context delta", error)
                })
            })
            .map_err(|error| error.to_string())?;
        for _ in 0..3 {
            let next = compute_context_delta(&prior, &new, ContextDeltaOptions::new(None))
                .and_then(|delta| {
                    serde_json::to_string(&delta).map_err(|error| {
                        super::ContextDeltaError::serialize("test context delta", error)
                    })
                })
                .map_err(|error| error.to_string())?;
            assert_eq!(first, next);
        }
        Ok(())
    }
    /// bd-7lvbg.6: the markdown delta rendering is a stable contract —
    /// added items in full, changed items as field lines (redactions
    /// honored), removed items as one-line id stubs.
    #[test]
    fn markdown_delta_rendering_matches_golden() -> TestResult {
        let envelope = ContextDeltaEnvelope {
            schema: CONTEXT_DELTA_SCHEMA_V2,
            success: true,
            data: ContextDeltaPayload {
                prior_pack_hash: "blake3:prior0000".to_string(),
                new_pack_hash: "blake3:new0000".to_string(),
                workspace_id: None,
                base_db_generation: Some(1),
                new_db_generation: Some(2),
                prior_feature_flag_set_hash: None,
                new_feature_flag_set_hash: None,
                items: ContextDeltaItems {
                    added: vec![
                        ContextDeltaItemSnapshot::new("mem_added_01")
                            .with_field("content", json!("Run cargo fmt --check before release."))
                            .with_field("section", json!("procedural_rules"))
                            .with_field("why", json!("matched release workflow query")),
                    ],
                    removed: vec!["mem_removed_01".to_string(), "mem_removed_02".to_string()],
                    modified: vec![ContextDeltaModifiedItem {
                        id: "mem_changed_01".to_string(),
                        field_changes: BTreeMap::from([
                            (
                                "confidence".to_string(),
                                ContextDeltaFieldChange::Pair([json!(0.5), json!(0.8)]),
                            ),
                            (
                                "why".to_string(),
                                ContextDeltaFieldChange::Redacted(
                                    ContextDeltaFieldChangeRedaction {
                                        new_value: json!("trust class promoted"),
                                        old_value_omitted: true,
                                        reason: ContextDeltaRedactionReason::RedactionDrift,
                                    },
                                ),
                            ),
                        ]),
                    }],
                },
                token_savings: token_savings(100, 50, 10),
                server_decision: ContextDeltaServerDecision {
                    computed_from_server_verified_pack_record: true,
                    delta_chained: false,
                    format: CONTEXT_DELTA_FORMAT_JSON,
                    fallback_reason: None,
                },
                trace: None,
            },
            degraded: vec![ContextDeltaDegradation {
                code: "search_lexical_only".to_string(),
                severity: "info".to_string(),
                message: "semantic backend unavailable; lexical retrieval only.".to_string(),
                repair: None,
                details: None,
            }],
        };
        let rendered = render_context_delta_markdown(&envelope);
        let expected =
            include_str!("../../tests/fixtures/golden/context_delta/markdown_delta.golden");
        if rendered != expected {
            return Err(format!(
                "markdown delta rendering drifted from the golden:\n--- expected\n{expected}\n+++ actual\n{rendered}"
            ));
        }
        Ok(())
    }

    #[test]
    fn markdown_finalize_accounts_for_rendered_transport_bytes() -> TestResult {
        let mut envelope = ContextDeltaEnvelope {
            schema: CONTEXT_DELTA_SCHEMA_V2,
            success: true,
            data: ContextDeltaPayload {
                prior_pack_hash: "blake3:prior0000".to_string(),
                new_pack_hash: "blake3:new0000".to_string(),
                workspace_id: None,
                base_db_generation: Some(1),
                new_db_generation: Some(2),
                prior_feature_flag_set_hash: None,
                new_feature_flag_set_hash: None,
                items: ContextDeltaItems {
                    added: vec![
                        ContextDeltaItemSnapshot::new("mem_added_01")
                            .with_field("content", json!("Run cargo fmt --check before release.")),
                    ],
                    removed: Vec::new(),
                    modified: Vec::new(),
                },
                token_savings: token_savings(1_000, 0, 10),
                server_decision: ContextDeltaServerDecision {
                    computed_from_server_verified_pack_record: true,
                    delta_chained: false,
                    format: "markdown",
                    fallback_reason: None,
                },
                trace: None,
            },
            degraded: Vec::new(),
        };
        let body_bytes = render_context_delta_markdown(&envelope).len() as u64;
        let overhead = 1;
        let exact_budget = body_bytes + overhead;

        let final_bytes = envelope.finalize_markdown_with_budget(Some(exact_budget), overhead);

        assert!(envelope.emits_delta());
        assert_eq!(final_bytes, exact_budget);
        assert_eq!(envelope.data.token_savings.delta_bytes, exact_budget);
        assert_eq!(
            envelope.data.token_savings.saved_bytes,
            envelope.data.token_savings.full_bytes as i64 - exact_budget as i64,
        );
        Ok(())
    }

    #[test]
    fn markdown_finalize_falls_back_when_rendered_transport_exceeds_budget() -> TestResult {
        let mut envelope = ContextDeltaEnvelope {
            schema: CONTEXT_DELTA_SCHEMA_V2,
            success: true,
            data: ContextDeltaPayload {
                prior_pack_hash: "blake3:prior0000".to_string(),
                new_pack_hash: "blake3:new0000".to_string(),
                workspace_id: None,
                base_db_generation: Some(1),
                new_db_generation: Some(2),
                prior_feature_flag_set_hash: None,
                new_feature_flag_set_hash: None,
                items: ContextDeltaItems {
                    added: vec![
                        ContextDeltaItemSnapshot::new("mem_added_01")
                            .with_field("content", json!("Run cargo fmt --check before release.")),
                    ],
                    removed: Vec::new(),
                    modified: Vec::new(),
                },
                token_savings: token_savings(1_000, 0, 10),
                server_decision: ContextDeltaServerDecision {
                    computed_from_server_verified_pack_record: true,
                    delta_chained: false,
                    format: "markdown",
                    fallback_reason: None,
                },
                trace: None,
            },
            degraded: Vec::new(),
        };
        let body_bytes = render_context_delta_markdown(&envelope).len() as u64;
        let overhead = 1;
        let tight_budget = body_bytes;

        let final_bytes = envelope.finalize_markdown_with_budget(Some(tight_budget), overhead);

        assert!(!envelope.emits_delta());
        assert_eq!(
            envelope.data.server_decision.fallback_reason,
            Some(ContextDeltaFallbackReason::DeltaLargerThanFull),
        );
        assert_eq!(
            envelope
                .degraded
                .iter()
                .filter(|entry| entry.code == CONTEXT_DELTA_OVERSIZED_CODE)
                .count(),
            1,
        );
        let rendered_after_marker = render_context_delta_markdown(&envelope);
        assert_eq!(
            envelope.data.token_savings.delta_bytes,
            rendered_after_marker.len() as u64 + overhead,
        );
        assert_eq!(final_bytes, envelope.data.token_savings.delta_bytes);
        Ok(())
    }

    /// bd-gj2bg: when the kernel-level max-delta fallback fires, the
    /// oversized marker grows the envelope — tokenSavings.deltaBytes must
    /// be re-converged so the envelope is internally consistent even if a
    /// caller serializes it directly instead of falling back.
    #[test]
    fn oversized_fallback_envelope_reports_post_marker_delta_bytes() -> TestResult {
        let prior = snapshot("h1", 1, 5_000, vec![item("mem_a", "a", 10)]);
        let new = snapshot(
            "h2",
            2,
            5_000,
            vec![item("mem_a", "a", 10), item("mem_b", "b", 20)],
        );
        let mut envelope = compute_context_delta(&prior, &new, ContextDeltaOptions::new(Some(1)))
            .map_err(|error| error.to_string())?;
        if envelope.emits_delta() {
            return Err("a 1-byte budget must trigger the oversized fallback".to_string());
        }
        let reported = envelope.data.token_savings.delta_bytes;
        let remeasured =
            super::stable_serialized_len(&mut envelope).map_err(|error| error.to_string())?;
        if reported != remeasured {
            return Err(format!(
                "post-marker deltaBytes is stale: reported {reported}, envelope actually \
                 serializes to {remeasured} bytes"
            ));
        }
        Ok(())
    }

    #[test]
    fn profile_policy_digest_change_forces_full_pack_fallback() -> TestResult {
        let prior = snapshot("h1", 1, 5_000, vec![item("mem_a", "a", 10)])
            .with_policy_digest("blake3:policy_v1");
        let same_policy = snapshot("h2", 2, 5_000, vec![item("mem_a", "a", 10)])
            .with_policy_digest("blake3:policy_v1");
        let changed_policy = snapshot("h3", 2, 5_000, vec![item("mem_a", "a", 10)])
            .with_policy_digest("blake3:policy_v2");

        let ok_delta = compute_context_delta(&prior, &same_policy, ContextDeltaOptions::new(None))
            .map_err(|error| error.to_string())?;
        assert!(
            ok_delta.emits_delta(),
            "matching policy digest allows delta"
        );
        assert_eq!(
            ok_delta.data.prior_feature_flag_set_hash.as_deref(),
            Some("blake3:policy_v1")
        );
        assert_eq!(
            ok_delta.data.new_feature_flag_set_hash.as_deref(),
            Some("blake3:policy_v1")
        );

        let drifted =
            compute_context_delta(&prior, &changed_policy, ContextDeltaOptions::new(None))
                .map_err(|error| error.to_string())?;
        assert!(
            !drifted.emits_delta(),
            "changed policy digest must refuse cross-policy delta"
        );
        assert_eq!(
            drifted.data.server_decision.fallback_reason,
            Some(ContextDeltaFallbackReason::FeatureFlagDrift)
        );
        assert!(
            drifted
                .degraded
                .iter()
                .any(|entry| entry.code == super::CONTEXT_DELTA_PROFILE_POLICY_DRIFT_CODE)
        );
        assert!(
            drifted.apply_to_snapshot(&prior).is_err(),
            "client apply must also reject policy-drifted delta"
        );
        Ok(())
    }
}
