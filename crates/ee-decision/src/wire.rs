//! Versioned wire contracts, error taxonomy, and strict wire-version guards
//! for the portable Eidetic Engine decision library.
//!
//! Every error variant is privacy-safe by construction: diagnostic text never
//! echoes ineligible or hidden record identifiers or record bodies.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ports::ByteAccountingReport;

/// Pinned CLI release version that this portable decision library and its
/// published wire fixtures track.
pub const PINNED_CLI_VERSION: &str = "0.20.1";

/// Crate semantic version matching `Cargo.toml`.
pub const DECISION_LIBRARY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Top-level versioned wire contract for portable decision library requests
/// and responses.
pub const DECISION_WIRE_SCHEMA_V1: &str = "ee.decision.v1";

/// Versioned wire schema for explicit premise-revocation invalidation receipts.
pub const PREMISE_INVALIDATION_SCHEMA_V1: &str = "ee.premise_invalidation.v1";

/// Versioned wire schema for portable selection and explanation reports.
pub const SELECTION_REPORT_SCHEMA_V1: &str = "ee.decision.selection.v1";

/// Versioned wire schema for fixture bundle manifests.
pub const FIXTURE_MANIFEST_SCHEMA_V1: &str = "ee.decision.fixture_manifest.v1";

/// All wire schemas recognized by this revision of `ee-decision`.
pub const SUPPORTED_WIRE_SCHEMAS: &[&str] = &[
    DECISION_WIRE_SCHEMA_V1,
    SELECTION_REPORT_SCHEMA_V1,
    PREMISE_INVALIDATION_SCHEMA_V1,
    FIXTURE_MANIFEST_SCHEMA_V1,
    crate::ask::ASK_SCHEMA_V1,
    crate::context_delta::CONTEXT_DELTA_SCHEMA_V2,
    crate::outcomes::EVIDENCE_OUTCOME_SCHEMA_V1,
    crate::proof::PROOF_BROKER_SCHEMA_V1,
    crate::proof::PROOF_OUTCOME_VIEW_SCHEMA_V1,
    crate::sentinel::MEMORY_SENTINEL_SPEC_SCHEMA_V1,
    crate::sentinel::MEMORY_SENTINEL_RESULT_SCHEMA_V1,
];

/// Structured byte-budget exhaustion detail.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteBudgetError {
    pub category: String,
    pub requested_bytes: u64,
    pub consumed_bytes: u64,
    pub budget_bytes: u64,
}

impl fmt::Display for ByteBudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "insufficient byte budget for `{}`: requested {} bytes, consumed {} of {} bytes",
            self.category, self.requested_bytes, self.consumed_bytes, self.budget_bytes
        )
    }
}

impl std::error::Error for ByteBudgetError {}

/// Canonical, privacy-safe error type returned across all portable decision
/// library entry points.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum DecisionError {
    /// Caller supplied an unknown or unsupported wire schema version.
    UnknownWireVersion {
        received: String,
        expected: String,
        supported: Vec<String>,
    },
    /// Cooperative cancellation token fired before or during evaluation.
    Cancelled {
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Deterministic byte budget was insufficient for the requested operation.
    InsufficientByteBudget(ByteBudgetError),
    /// Caller supplied malformed or out-of-range parameters.
    InvalidInput { message: String },
    /// Conflicting copies of an eligible record ID were detected.
    AmbiguousEligibleRecord { message: String },
    /// Context delta validation, digest verification, or application failed.
    ContextDeltaInvalid { kind: String, message: String },
    /// Extractiveness invariant failed during answer composition/validation.
    ExtractivenessViolation { message: String },
    /// Proof record is stale, missing, or unusable for reuse.
    StaleProof { reason: String },
}

impl DecisionError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownWireVersion { .. } => "unknown_wire_version",
            Self::Cancelled { .. } => "cancelled",
            Self::InsufficientByteBudget(_) => "insufficient_byte_budget",
            Self::InvalidInput { .. } => "invalid_input",
            Self::AmbiguousEligibleRecord { .. } => "ambiguous_eligible_record",
            Self::ContextDeltaInvalid { .. } => "context_delta_invalid",
            Self::ExtractivenessViolation { .. } => "extractiveness_violation",
            Self::StaleProof { .. } => "stale_proof",
        }
    }
}

impl fmt::Display for DecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownWireVersion {
                received,
                expected,
                supported,
            } => write!(
                f,
                "unknown wire version `{received}` (expected `{expected}`; supported: {})",
                supported.join(", ")
            ),
            Self::Cancelled { stage, reason } => match reason {
                Some(reason) => write!(f, "decision cancelled during `{stage}`: {reason}"),
                None => write!(f, "decision cancelled during `{stage}`"),
            },
            Self::InsufficientByteBudget(err) => write!(f, "{err}"),
            Self::InvalidInput { message }
            | Self::AmbiguousEligibleRecord { message }
            | Self::ContextDeltaInvalid { message, .. }
            | Self::ExtractivenessViolation { message } => f.write_str(message),
            Self::StaleProof { reason } => write!(f, "stale or unusable proof: {reason}"),
        }
    }
}

impl std::error::Error for DecisionError {}

impl From<ByteBudgetError> for DecisionError {
    fn from(value: ByteBudgetError) -> Self {
        Self::InsufficientByteBudget(value)
    }
}

/// Validate a caller-provided wire schema version against an expected schema.
///
/// Rejects unknown or mismatched versions cleanly without touching records or
/// leaking corpus text into diagnostics.
pub fn validate_wire_version(received: &str, expected: &str) -> Result<(), DecisionError> {
    if received == expected {
        return Ok(());
    }
    Err(DecisionError::UnknownWireVersion {
        received: received.to_owned(),
        expected: expected.to_owned(),
        supported: SUPPORTED_WIRE_SCHEMAS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    })
}

/// Validate that a wire schema string is in [`SUPPORTED_WIRE_SCHEMAS`].
pub fn validate_known_wire_schema(received: &str) -> Result<(), DecisionError> {
    if SUPPORTED_WIRE_SCHEMAS.contains(&received) {
        return Ok(());
    }
    Err(DecisionError::UnknownWireVersion {
        received: received.to_owned(),
        expected: DECISION_WIRE_SCHEMA_V1.to_owned(),
        supported: SUPPORTED_WIRE_SCHEMAS
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    })
}

/// Versioned wire envelope binding a decision payload to its pinned CLI
/// version, library version, canonical digest, and exact byte accounting.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionWireEnvelope<T> {
    pub schema: String,
    pub cli_version: String,
    pub library_version: String,
    pub evaluated_at: String,
    pub digest: String,
    pub byte_accounting: ByteAccountingReport,
    pub payload: T,
}

impl<T: Serialize> DecisionWireEnvelope<T> {
    /// Wrap a decision payload in a versioned `ee.decision.v1` wire envelope.
    pub fn wrap(
        evaluated_at: String,
        payload: T,
        digester: &dyn crate::ports::DigestProvider,
        accountant: &mut dyn crate::ports::ByteAccountant,
    ) -> Result<Self, DecisionError> {
        let payload_bytes =
            serde_json::to_vec(&payload).map_err(|err| DecisionError::InvalidInput {
                message: format!("failed to serialize decision wire payload: {err}"),
            })?;
        accountant.charge(payload_bytes.len() as u64, "wire_envelope_payload")?;
        let digest = digester.digest_v1(&payload_bytes);
        Ok(Self {
            schema: DECISION_WIRE_SCHEMA_V1.to_owned(),
            cli_version: PINNED_CLI_VERSION.to_owned(),
            library_version: DECISION_LIBRARY_VERSION.to_owned(),
            evaluated_at,
            digest,
            byte_accounting: accountant.report(),
            payload,
        })
    }
}

/// Decode a versioned `DecisionWireEnvelope<T>` and fail closed on any unknown
/// or unsupported wire schema version.
pub fn decode_wire_envelope<T: for<'de> Deserialize<'de>>(
    raw_json: &str,
) -> Result<DecisionWireEnvelope<T>, DecisionError> {
    let raw: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|err| DecisionError::InvalidInput {
            message: format!("malformed decision wire JSON: {err}"),
        })?;
    let schema = raw
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    validate_wire_version(schema, DECISION_WIRE_SCHEMA_V1)?;
    serde_json::from_value(raw).map_err(|err| DecisionError::InvalidInput {
        message: format!("invalid `ee.decision.v1` envelope structure: {err}"),
    })
}
