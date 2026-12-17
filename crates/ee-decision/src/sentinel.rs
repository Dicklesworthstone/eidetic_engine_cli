//! Portable memory sentinel specifications and pure injected-observation
//! evaluation (`ee.memory_sentinel.spec.v1` / `ee.memory_sentinel.result.v1`).
//!
//! Callers inject observed host/workspace facts through [`SentinelObservation`];
//! this module performs zero filesystem I/O, env lookups, or command execution.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::ports::{ByteAccountant, CancellationToken, DecisionClock, parse_rfc3339_unix_secs};
use crate::wire::DecisionError;

pub const MEMORY_SENTINEL_SPEC_SCHEMA_V1: &str = "ee.memory_sentinel.spec.v1";
pub const MEMORY_SENTINEL_RESULT_SCHEMA_V1: &str = "ee.memory_sentinel.result.v1";

/// Canonical sentinel predicate kind matching `src/models/memory_sentinel.rs`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySentinelKind {
    PathExists,
    FileHashOrMarker,
    JsonSchemaContainsField,
    ConfigKeyExists,
    EnvVarRegistered,
    DegradedCodeFixtureExists,
    DependencyCapabilityPresent,
    CommandHelpContainsFlag,
    JsonValueCompare,
}

impl MemorySentinelKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PathExists => "path_exists",
            Self::FileHashOrMarker => "file_hash_or_marker",
            Self::JsonSchemaContainsField => "json_schema_contains_field",
            Self::ConfigKeyExists => "config_key_exists",
            Self::EnvVarRegistered => "env_var_registered",
            Self::DegradedCodeFixtureExists => "degraded_code_fixture_exists",
            Self::DependencyCapabilityPresent => "dependency_capability_present",
            Self::CommandHelpContainsFlag => "command_help_contains_flag",
            Self::JsonValueCompare => "json_value_compare",
        }
    }

    #[must_use]
    pub const fn safety_class(self) -> MemorySentinelSafetyClass {
        match self {
            Self::CommandHelpContainsFlag => MemorySentinelSafetyClass::AllowlistedIntrospection,
            Self::PathExists
            | Self::FileHashOrMarker
            | Self::JsonSchemaContainsField
            | Self::ConfigKeyExists
            | Self::EnvVarRegistered
            | Self::DegradedCodeFixtureExists
            | Self::DependencyCapabilityPresent
            | Self::JsonValueCompare => MemorySentinelSafetyClass::PurePredicate,
        }
    }
}

/// Safety class for a memory sentinel predicate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySentinelSafetyClass {
    PurePredicate,
    AllowlistedIntrospection,
}

/// Evaluated validity state of a sentinel at the injected clock instant.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySentinelState {
    Fresh,
    Stale,
    Drifted,
    MissingSource,
    Unverifiable,
    Disabled,
}

impl MemorySentinelState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Drifted => "drifted",
            Self::MissingSource => "missing_source",
            Self::Unverifiable => "unverifiable",
            Self::Disabled => "disabled",
        }
    }

    /// True only when the sentinel actively proves freshness right now.
    #[must_use]
    pub const fn is_fresh(self) -> bool {
        matches!(self, Self::Fresh)
    }
}

/// Comparison operator for [`MemorySentinelKind::JsonValueCompare`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonValueCompareOperator {
    Eq,
    Ne,
    Le,
    Ge,
    Lt,
    Gt,
}

impl JsonValueCompareOperator {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Le => "<=",
            Self::Ge => ">=",
            Self::Lt => "<",
            Self::Gt => ">",
        }
    }

    #[must_use]
    pub fn evaluate_scalar(self, actual: &JsonValue, expected: &JsonValue) -> Option<bool> {
        let equal = match (actual, expected) {
            (JsonValue::Number(a), JsonValue::Number(b)) => {
                let ord = compare_json_numbers(a, b)?;
                return Some(match self {
                    Self::Eq => ord.is_eq(),
                    Self::Ne => ord.is_ne(),
                    Self::Le => ord.is_le(),
                    Self::Ge => ord.is_ge(),
                    Self::Lt => ord.is_lt(),
                    Self::Gt => ord.is_gt(),
                });
            }
            (JsonValue::String(a), JsonValue::String(b)) => a == b,
            (JsonValue::Bool(a), JsonValue::Bool(b)) => a == b,
            (JsonValue::Null, JsonValue::Null) => true,
            _ => return None,
        };
        match self {
            Self::Eq => Some(equal),
            Self::Ne => Some(!equal),
            Self::Le | Self::Ge | Self::Lt | Self::Gt => None,
        }
    }
}

fn compare_json_numbers(
    actual: &serde_json::Number,
    expected: &serde_json::Number,
) -> Option<std::cmp::Ordering> {
    let a_str = actual.to_string();
    let b_str = expected.to_string();
    let a_is_float = a_str.contains(['.', 'e', 'E']);
    let b_is_float = b_str.contains(['.', 'e', 'E']);
    if !a_is_float && !b_is_float {
        let ai: i128 = a_str.parse().ok()?;
        let bi: i128 = b_str.parse().ok()?;
        return Some(ai.cmp(&bi));
    }
    let af: f64 = a_str.parse().ok()?;
    let bf: f64 = b_str.parse().ok()?;
    if !af.is_finite() || !bf.is_finite() {
        return None;
    }
    af.partial_cmp(&bf)
}

/// Portable memory sentinel declaration.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySentinelSpec {
    pub sentinel_id: String,
    pub memory_id: String,
    pub kind: MemorySentinelKind,
    pub target: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional maximum observation age in seconds before a previously passing
    /// observation becomes [`MemorySentinelState::Stale`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_operator: Option<JsonValueCompareOperator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_value: Option<JsonValue>,
}

fn default_true() -> bool {
    true
}

/// Caller-injected observation for one sentinel target (zero host I/O inside library).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SentinelObservation {
    pub sentinel_id: String,
    pub observed_at: String,
    pub source_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_value: Option<JsonValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate_holds: Option<bool>,
}

/// Pure evaluation outcome for one sentinel (`ee.memory_sentinel.result.v1`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SentinelEvaluation {
    pub schema: String,
    pub sentinel_id: String,
    pub memory_id: String,
    pub kind: MemorySentinelKind,
    pub safety_class: MemorySentinelSafetyClass,
    pub state: MemorySentinelState,
    pub evaluated_at: String,
    pub reason_code: String,
}

/// Evaluate one sentinel strictly from an optional caller-injected observation
/// and deterministic clock.
pub fn evaluate_sentinel(
    spec: &MemorySentinelSpec,
    observation: Option<&SentinelObservation>,
    clock: &dyn DecisionClock,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<SentinelEvaluation, DecisionError> {
    cancel.check("sentinel.evaluate")?;
    let evaluated_at = clock.now_rfc3339();
    let now_secs = clock.now_unix_secs();

    let (state, reason_code) = if !spec.enabled {
        (MemorySentinelState::Disabled, "sentinel_disabled")
    } else if let Some(obs) = observation {
        let obs_secs = parse_rfc3339_unix_secs(&obs.observed_at)?;
        let age_secs = now_secs.saturating_sub(obs_secs);
        if !obs.source_present {
            (
                MemorySentinelState::MissingSource,
                "memory_drift_source_missing",
            )
        } else if let Some(max_age) = spec.max_age_secs
            && (age_secs < 0 || age_secs as u64 > max_age)
        {
            (MemorySentinelState::Stale, "sentinel_observation_stale")
        } else if let Some(expected_digest) = spec.expected_digest.as_deref() {
            match obs.observed_digest.as_deref() {
                Some(actual) if actual == expected_digest => {
                    (MemorySentinelState::Fresh, "sentinel_digest_verified")
                }
                Some(_) => (MemorySentinelState::Drifted, "memory_drift_source_changed"),
                None => (
                    MemorySentinelState::Unverifiable,
                    "memory_drift_source_unverifiable",
                ),
            }
        } else if spec.kind == MemorySentinelKind::JsonValueCompare {
            match (
                spec.compare_operator,
                spec.expected_value.as_ref(),
                obs.observed_value.as_ref(),
            ) {
                (Some(op), Some(expected), Some(actual)) => {
                    match op.evaluate_scalar(actual, expected) {
                        Some(true) => (MemorySentinelState::Fresh, "sentinel_comparison_holds"),
                        Some(false) => (MemorySentinelState::Drifted, "sentinel_comparison_failed"),
                        None => (
                            MemorySentinelState::Unverifiable,
                            "sentinel_comparison_unanswerable",
                        ),
                    }
                }
                _ => (
                    MemorySentinelState::Unverifiable,
                    "sentinel_observation_incomplete",
                ),
            }
        } else {
            match obs.predicate_holds {
                Some(true) => (MemorySentinelState::Fresh, "sentinel_predicate_verified"),
                Some(false) => (MemorySentinelState::Drifted, "sentinel_predicate_failed"),
                None => (
                    MemorySentinelState::Unverifiable,
                    "sentinel_predicate_unobserved",
                ),
            }
        }
    } else {
        (
            MemorySentinelState::Unverifiable,
            "sentinel_observation_missing",
        )
    };

    let result = SentinelEvaluation {
        schema: MEMORY_SENTINEL_RESULT_SCHEMA_V1.to_owned(),
        sentinel_id: spec.sentinel_id.clone(),
        memory_id: spec.memory_id.clone(),
        kind: spec.kind,
        safety_class: spec.kind.safety_class(),
        state,
        evaluated_at,
        reason_code: reason_code.to_owned(),
    };
    let encoded_len = serde_json::to_vec(&result)
        .map_err(|err| DecisionError::InvalidInput {
            message: format!("failed to serialize sentinel evaluation: {err}"),
        })?
        .len() as u64;
    accountant.charge(encoded_len, "sentinel_evaluation")?;
    Ok(result)
}

/// Evaluate a slice of sentinels in deterministic order (`sentinel_id` asc)
/// strictly for eligible memory IDs. Sentinels attached to hidden or ineligible
/// memories are skipped silently so they cannot influence results or budgets.
pub fn evaluate_sentinels(
    specs: &[MemorySentinelSpec],
    observations: &[SentinelObservation],
    eligible_memory_ids: &std::collections::BTreeSet<String>,
    clock: &dyn DecisionClock,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<Vec<SentinelEvaluation>, DecisionError> {
    cancel.check("sentinel.batch.start")?;
    let mut eligible_specs: Vec<&MemorySentinelSpec> = specs
        .iter()
        .filter(|spec| eligible_memory_ids.contains(&spec.memory_id))
        .collect();
    eligible_specs.sort_by(|a, b| a.sentinel_id.cmp(&b.sentinel_id));

    let mut results = Vec::with_capacity(eligible_specs.len());
    for spec in eligible_specs {
        let obs = observations
            .iter()
            .find(|obs| obs.sentinel_id == spec.sentinel_id);
        results.push(evaluate_sentinel(spec, obs, clock, cancel, accountant)?);
    }
    Ok(results)
}
