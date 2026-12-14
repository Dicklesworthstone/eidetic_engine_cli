//! Contract checks for the daemon request/response JSON Schemas.
//!
//! bd-333u0 pins the response `result` / `error` xor invariant structurally.
//! bd-3cwdd pins real Rust-serialized daemon envelopes against the published
//! schema files so Rust type drift cannot silently diverge from the docs.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use ee::core::index::{IndexRebuildOptions, IndexRebuildStatus, rebuild_index};
use ee::core::search::PERFORMANCE_FALLBACK_REDACTED_MESSAGE;
use ee::daemon::DAEMON_RESPONSE_SCHEMA_V1;
use ee::daemon::protocol::{
    DaemonRequest, DaemonResponse, METHOD_ORIENT_HOOK, METHOD_PACK_SEARCH, METHOD_RECALL,
};
use ee::daemon::server::{
    DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1, DAEMON_SEARCH_EXECUTION_FAILED_CODE,
    DAEMON_SEARCH_PARAMS_INVALID_CODE,
    DAEMON_SEARCH_REQUEST_SCHEMA_V2, DAEMON_SEARCH_RESPONSE_SCHEMA_V3,
    DAEMON_SEARCH_RESPONSE_SCHEMA_V4, DaemonSearchResult, METHOD_CAPABILITIES, METHOD_CONTEXT,
    METHOD_ECHO, METHOD_SEARCH, METHOD_SHUTDOWN, METHOD_TELEMETRY, METHOD_WRITE,
    METHOD_WRITE_JOURNAL, METHOD_WRITE_JOURNAL_V2, dispatch,
};
use ee::db::{CreateWorkspaceInput, DbConnection};

type TestResult = Result<(), String>;

const REQUEST_SCHEMA_PATH: &str = "docs/schemas/ee.daemon.request.v1.json";
const RESPONSE_SCHEMA_PATH: &str = "docs/schemas/ee.daemon.response.v1.json";
const SEARCH_REQUEST_SCHEMA_PATH: &str = "docs/schemas/ee.daemon.search.request.v2.json";
const SEARCH_RESPONSE_SCHEMA_PATH: &str = "docs/schemas/ee.daemon.search.response.v4.json";
const LEGACY_SEARCH_RESPONSE_SCHEMA_PATH: &str = "docs/schemas/ee.daemon.search.response.v3.json";
const SEARCH_RESPONSE_UINT64_INSTANCE_POINTERS: &[&str] = &[
    "/response/data/resultCount",
    "/response/data/rerank/topK",
    "/response/data/rerank/rerankScoreCount",
    "/response/data/rerank/advisorySummary/distinctCount",
    "/response/data/rerank/advisorySummary/emittedCount",
    "/response/data/rerank/advisorySummary/suppressedCount",
    "/response/data/rerank/advisorySummary/sessionOccurrenceCount",
    "/response/data/rerank/advisorySummary/sessionSuppressedCount",
    "/performance/data/query/lengthBytes",
    "/performance/data/queryPlan/requestedLimit",
    "/performance/data/queryPlan/candidateBudget",
    "/performance/data/dbReads/indexStatusChecks",
    "/performance/data/dbReads/memoryReads",
    "/performance/data/dbReads/tagReads",
    "/performance/data/dbReads/artifactLinkReads",
    "/performance/data/profileRuntime/budgets/search/candidateLimit",
    "/performance/data/profileRuntime/budgets/search/concurrentIndexReaders",
    "/performance/data/profileRuntime/budgets/pack/maxTokens",
    "/performance/data/profileRuntime/budgets/pack/maxCandidateMemories",
    "/performance/data/profileRuntime/budgets/cache/memoryCapMb",
    "/performance/data/profileRuntime/budgets/cache/entryCap",
    "/performance/data/profileRuntime/budgets/cache/hotsetPrewarmLimit",
    "/performance/data/profileRuntime/budgets/writeSpool/queueCap",
    "/performance/data/profileRuntime/budgets/writeSpool/batchCap",
    "/performance/data/profileRuntime/budgets/writeSpool/retryBudget",
    "/performance/data/profileRuntime/budgets/steward/maintenanceWindowMs",
    "/performance/data/profileRuntime/budgets/steward/graphRefreshBudget",
    "/performance/data/search/returnedHits",
    "/performance/data/search/sourceCounts/lexical",
    "/performance/data/search/sourceCounts/semanticFast",
    "/performance/data/search/sourceCounts/semanticQuality",
    "/performance/data/search/sourceCounts/hybrid",
    "/performance/data/search/sourceCounts/reranked",
    "/performance/data/search/fieldCoverage/fastScoreCount",
    "/performance/data/search/fieldCoverage/qualityScoreCount",
    "/performance/data/search/fieldCoverage/lexicalScoreCount",
    "/performance/data/search/fieldCoverage/rerankScoreCount",
    "/performance/data/search/fieldCoverage/metadataCount",
    "/performance/data/search/fieldCoverage/explanationCount",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_schema(schema_path: &str) -> Result<Value, String> {
    let path = repo_root().join(schema_path);
    let text =
        fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn read_request_schema() -> Result<Value, String> {
    read_schema(REQUEST_SCHEMA_PATH)
}

fn read_response_schema() -> Result<Value, String> {
    read_schema(RESPONSE_SCHEMA_PATH)
}

fn collect_string_set(value: &Value, context: &str) -> Result<BTreeSet<String>, String> {
    let array = value
        .as_array()
        .ok_or_else(|| format!("{context} must be an array, got {value}"))?;
    array
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{context} contains non-string value {entry}"))
        })
        .collect()
}

fn string_set(fields: &[&str]) -> BTreeSet<String> {
    fields.iter().map(|field| (*field).to_owned()).collect()
}

fn serialized_request() -> Result<Value, String> {
    let mut request = DaemonRequest::new(
        "req-schema-cross-validation",
        "agent-schema-cross-validation",
        METHOD_ECHO,
        serde_json::json!({"hello": "world", "n": 42}),
    );
    request.workspace_id = Some("workspace-schema-cross-validation".to_owned());
    serde_json::to_value(request).map_err(|error| format!("serialize DaemonRequest: {error}"))
}

fn capabilities_request() -> Result<Value, String> {
    let request = DaemonRequest::new(
        "req-capabilities-schema-cross-validation",
        "agent-schema-cross-validation",
        METHOD_CAPABILITIES,
        serde_json::json!({}),
    );
    serde_json::to_value(request).map_err(|error| format!("serialize DaemonRequest: {error}"))
}

fn success_response() -> Value {
    serde_json::to_value(DaemonResponse::ok(
        "req-success",
        "agent-a",
        Some("workspace-a".to_owned()),
        serde_json::json!({"echo": true}),
    ))
    .expect("DaemonResponse::ok must serialize")
}

fn capabilities_response() -> Value {
    serde_json::to_value(DaemonResponse::ok(
        "req-capabilities",
        "agent-a",
        None,
        serde_json::json!({
            "protocol": "ee.daemon",
            "request_schemas": ["ee.daemon.request.v1"],
            "response_schemas": [DAEMON_RESPONSE_SCHEMA_V1],
            "methods": [
                METHOD_CAPABILITIES,
                METHOD_CONTEXT,
                METHOD_ECHO,
                METHOD_SEARCH,
                METHOD_SHUTDOWN,
                METHOD_TELEMETRY,
                METHOD_WRITE,
                METHOD_WRITE_JOURNAL,
                METHOD_WRITE_JOURNAL_V2
            ],
            "authorization": {
                "ee.daemon.capabilities": "same_uid",
                "ee.daemon.context": "same_uid_workspace",
                "ee.daemon.echo": "same_uid",
                "ee.daemon.search": "same_uid_workspace",
                "ee.daemon.shutdown": "same_uid",
                "ee.daemon.telemetry": "same_uid",
                "ee.daemon.write": "same_uid_workspace",
                "ee.daemon.write_journal": "same_uid_workspace",
                "ee.daemon.write_journal.v2": "same_uid_workspace"
            },
            "method_schemas": {
                "ee.daemon.write_journal.v2": {
                    "response": "ee.daemon.write.v1",
                    "storage_binding": DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1
                },
                "ee.daemon.search": {
                    "request": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                    "response": DAEMON_SEARCH_RESPONSE_SCHEMA_V4
                }
            },
            "forward_compat": {
                "v1_unknown_fields": "rejected",
                "v1_unknown_methods": "daemon_unknown_method",
                "v2_migration": "Call ee.daemon.capabilities with ee.daemon.request.v1 before sending any non-v1 schema or method; downgrade to an advertised schema/method when absent."
            }
        }),
    ))
    .expect("DaemonResponse::ok must serialize")
}

fn error_response() -> Value {
    serde_json::to_value(
        DaemonResponse::err(
            "req-error",
            "agent-a",
            None,
            "daemon_unknown_method",
            "unknown method",
        )
        .with_degraded("daemon_unknown_method"),
    )
    .expect("DaemonResponse::err must serialize")
}

fn actual_daemon_search_result(query: &str) -> Result<Value, String> {
    let temp = tempfile::tempdir().map_err(|error| format!("search tempdir: {error}"))?;
    let workspace = temp.path().join("workspace");
    let state_dir = workspace.join(".ee");
    fs::create_dir_all(&state_dir).map_err(|error| format!("create search workspace: {error}"))?;
    let database = state_dir.join("ee.db");
    let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
    connection.migrate().map_err(|error| error.to_string())?;
    connection
        .insert_workspace(
            "wsp_00000000000000000000000001",
            &CreateWorkspaceInput {
                path: workspace.display().to_string(),
                name: Some("daemon schema contract".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;
    connection.close().map_err(|error| error.to_string())?;

    let workspace_id = workspace.display().to_string();
    let index_dir = state_dir.join("missing-index");
    let mut request = DaemonRequest::new(
        "req-search-response-schema",
        "agent-search-response-schema",
        METHOD_SEARCH,
        serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": query,
            "workspacePath": workspace_id,
            "databasePath": database,
            "indexDir": index_dir,
            "speed": "instant",
            "sourceMode": "lexical_only",
            "strictSourceMode": true,
            "dedupe": "doc_id",
            "memoryScope": "swarm",
            "explainPerformance": true
        }),
    );
    request.workspace_id = Some(workspace.display().to_string());
    let missing = dispatch(&request);
    // Since c8dfc4403 an absent workspace index is answered from the complete
    // current source snapshot by in-memory lexical retrieval. Strict source
    // mode permits that for lexical_only, as requested here, and refuses it
    // for every other mode. Until then this request was an execution error.
    if missing.error.is_some()
        || missing.result.is_none()
        || !missing
            .degraded_codes
            .iter()
            .any(|code| code == "search_live_snapshot_lexical")
    {
        return Err(format!(
            "an absent index must be served from the live source snapshot: error {:?}, degraded {:?}",
            missing.error, missing.degraded_codes
        ));
    }

    // Build the real empty index for the positive response and exceed the
    // profile's limit to exercise an actual redacted fallback.
    let rebuilt = rebuild_index(&IndexRebuildOptions {
        workspace_path: workspace.clone(),
        database_path: Some(database),
        index_dir: Some(index_dir),
        dry_run: false,
    })
    .map_err(|error| format!("build daemon schema fixture index: {error}"))?;
    if rebuilt.status != IndexRebuildStatus::NoDocuments || !rebuilt.errors.is_empty() {
        return Err(format!(
            "daemon schema fixture must publish a valid empty index: {rebuilt:?}"
        ));
    }
    request.params["limit"] = serde_json::json!(1000);
    let response = dispatch(&request);
    if let Some(error) = response.error {
        return Err(format!(
            "real daemon search did not serialize a result: {}: {}",
            error.code, error.message
        ));
    }
    let result = response
        .result
        .ok_or_else(|| "real daemon search response omitted result".to_owned())?;
    if !result
        .pointer("/performance/data/fallbacks")
        .and_then(Value::as_array)
        .is_some_and(|fallbacks| {
            fallbacks.iter().any(|fallback| {
                fallback.get("code").and_then(Value::as_str) == Some("profile_search_limit_capped")
            })
        })
    {
        return Err("real daemon response must report the capped-limit fallback".to_owned());
    }
    Ok(result)
}

#[test]
fn daemon_schema_cross_validation_accepts_serialized_rust_request() -> TestResult {
    let schema = read_request_schema()?;
    validate_json_schema(&serialized_request()?, &schema, "$")
}

#[test]
fn daemon_schema_cross_validation_accepts_capabilities_request() -> TestResult {
    let schema = read_request_schema()?;
    validate_json_schema(&capabilities_request()?, &schema, "$")
}

#[test]
fn daemon_schema_cross_validation_accepts_serialized_rust_result_response() -> TestResult {
    let schema = read_response_schema()?;
    validate_json_schema(&success_response(), &schema, "$")
}

#[test]
fn daemon_schema_cross_validation_accepts_capabilities_response() -> TestResult {
    let schema = read_response_schema()?;
    validate_json_schema(&capabilities_response(), &schema, "$")
}

#[test]
fn daemon_schema_cross_validation_accepts_serialized_rust_error_response() -> TestResult {
    let schema = read_response_schema()?;
    validate_json_schema(&error_response(), &schema, "$")
}

#[test]
fn daemon_response_schema_structurally_requires_result_xor_error() -> TestResult {
    let schema = read_response_schema()?;
    let root_required = collect_string_set(&schema["required"], "schema root required")?;
    let expected_root_required = string_set(&["schema", "request_id", "agent_id"]);
    if root_required != expected_root_required {
        return Err(format!(
            "schema root required drifted; expected {expected_root_required:?}, got {root_required:?}"
        ));
    }

    let one_of = schema
        .pointer("/oneOf")
        .and_then(Value::as_array)
        .ok_or_else(|| "schema root oneOf missing".to_string())?;
    if one_of.len() != 2 {
        return Err(format!(
            "schema root oneOf must have 2 branches, got {}",
            one_of.len()
        ));
    }

    let actual_branch_required = one_of
        .iter()
        .enumerate()
        .map(|(index, branch)| {
            collect_string_set(
                &branch["required"],
                &format!("schema root oneOf[{index}].required"),
            )
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let expected_branch_required = [string_set(&["result"]), string_set(&["error"])]
        .into_iter()
        .collect::<BTreeSet<_>>();
    if actual_branch_required != expected_branch_required {
        return Err(format!(
            "schema root oneOf required branches drifted; expected {expected_branch_required:?}, got {actual_branch_required:?}"
        ));
    }

    Ok(())
}

#[test]
fn daemon_response_schema_documents_seed_error_codes() -> TestResult {
    let schema = read_response_schema()?;
    let description = schema
        .pointer("/properties/error/description")
        .and_then(Value::as_str)
        .ok_or_else(|| "schema error.description missing".to_string())?;

    for code in [
        "daemon_unknown_method",
        "daemon_method_unauthorized",
        "daemon_request_decode_failed",
        "daemon_request_schema_mismatch",
        "daemon_context_params_invalid",
        "daemon_context_deadline_exceeded",
        "daemon_context_execution_failed",
        DAEMON_SEARCH_PARAMS_INVALID_CODE,
        DAEMON_SEARCH_EXECUTION_FAILED_CODE,
    ] {
        if !description.contains(code) {
            return Err(format!("schema error.description missing {code}"));
        }
    }

    Ok(())
}

#[test]
fn daemon_search_method_schemas_pin_paths_timings_and_nested_strictness() -> TestResult {
    let request = read_schema(SEARCH_REQUEST_SCHEMA_PATH)?;
    let response = read_schema(SEARCH_RESPONSE_SCHEMA_PATH)?;
    if request.pointer("/$id").and_then(Value::as_str)
        != Some("https://eidetic-engine/schemas/ee.daemon.search.request.v2.json")
        || response.pointer("/$id").and_then(Value::as_str)
            != Some("https://eidetic-engine/schemas/ee.daemon.search.response.v4.json")
    {
        return Err("daemon search method schema ids drifted".to_owned());
    }
    for (schema, pointer, context) in [
        (&request, "/additionalProperties", "search request"),
        (&response, "/additionalProperties", "search response"),
        (
            &response,
            "/properties/response/additionalProperties",
            "canonical response",
        ),
        (
            &response,
            "/properties/response/properties/data/additionalProperties",
            "canonical search data",
        ),
        (
            &response,
            "/$defs/degradation/additionalProperties",
            "canonical response degradation",
        ),
        (
            &response,
            "/$defs/rerankPosture/additionalProperties",
            "canonical rerank posture",
        ),
        (
            &response,
            "/$defs/rerankAdvisory/additionalProperties",
            "canonical rerank advisory",
        ),
        (
            &response,
            "/$defs/rerankAdvisorySummary/additionalProperties",
            "canonical rerank advisory summary",
        ),
        (
            &response,
            "/properties/timing/additionalProperties",
            "search timing",
        ),
        (
            &response,
            "/$defs/performance/additionalProperties",
            "canonical performance envelope",
        ),
        (
            &response,
            "/$defs/performance/properties/data/additionalProperties",
            "canonical performance data",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/additionalProperties",
            "performance runtime profile",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/additionalProperties",
            "performance runtime budgets",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/search/additionalProperties",
            "performance runtime search budget",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/pack/additionalProperties",
            "performance runtime pack budget",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/cache/additionalProperties",
            "performance runtime cache budget",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/writeSpool/additionalProperties",
            "performance runtime write-spool budget",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/steward/additionalProperties",
            "performance runtime steward budget",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/verification/additionalProperties",
            "performance runtime verification budget",
        ),
        (
            &response,
            "/$defs/performanceRuntimeProfile/properties/budgets/properties/diagnostics/additionalProperties",
            "performance runtime diagnostics budget",
        ),
        (
            &response,
            "/$defs/performanceSearch/additionalProperties",
            "performance search report",
        ),
        (
            &response,
            "/$defs/performanceSearch/properties/sourceCounts/additionalProperties",
            "performance search source counts",
        ),
        (
            &response,
            "/$defs/performanceSearch/properties/scoreDistribution/additionalProperties",
            "performance search score distribution",
        ),
        (
            &response,
            "/$defs/performanceSearch/properties/fieldCoverage/additionalProperties",
            "performance search field coverage",
        ),
        (
            &response,
            "/$defs/performanceNamedTiming/additionalProperties",
            "named performance timing",
        ),
        (
            &response,
            "/$defs/performance/properties/data/properties/redaction/additionalProperties",
            "performance redaction",
        ),
        (
            &response,
            "/$defs/performanceFallback/additionalProperties",
            "redacted performance fallback",
        ),
        (
            &response,
            "/$defs/searchDocument/additionalProperties",
            "search document",
        ),
    ] {
        if schema.pointer(pointer).and_then(Value::as_bool) != Some(false) {
            return Err(format!("{context} must reject unknown fields"));
        }
    }
    let timing_required = collect_string_set(
        &response["properties"]["timing"]["required"],
        "search timing required",
    )?;
    let expected_timing = string_set(&["daemonTotal", "embedderPreparation", "indexOpen", "query"]);
    if timing_required != expected_timing {
        return Err(format!(
            "search timing required fields drifted; expected {expected_timing:?}, got {timing_required:?}"
        ));
    }
    if request
        .pointer("/required")
        .and_then(Value::as_array)
        .is_some_and(|required| {
            required
                .iter()
                .any(|field| field.as_str() == Some("explainPerformance"))
        })
    {
        return Err("search request explainPerformance must remain optional".to_owned());
    }
    if request
        .pointer("/properties/explainPerformance/type")
        .and_then(Value::as_str)
        != Some("boolean")
    {
        return Err("search request explainPerformance must be a boolean".to_owned());
    }
    if response
        .pointer("/required")
        .and_then(Value::as_array)
        .is_some_and(|required| {
            required
                .iter()
                .any(|field| field.as_str() == Some("performance"))
        })
    {
        return Err("search response performance must remain optional".to_owned());
    }
    if response
        .pointer("/$defs/performance/properties/data/properties/redaction/properties/queryTextIncluded/const")
        .and_then(Value::as_bool)
        != Some(false)
        || response
            .pointer("/$defs/performanceFallback/properties/message/const")
            .and_then(Value::as_str)
            != Some(PERFORMANCE_FALLBACK_REDACTED_MESSAGE)
    {
        return Err(
            "search performance schema must pin its query and fallback redaction claims"
                .to_owned(),
        );
    }
    if response
        .pointer("/properties/performance/$ref")
        .and_then(Value::as_str)
        != Some("#/$defs/performance")
        || response
            .pointer("/$defs/performance/properties/schema/const")
            .and_then(Value::as_str)
            != Some("ee.explain.performance.v1")
        || response
            .pointer("/$defs/performance/properties/success/const")
            .and_then(Value::as_bool)
            != Some(true)
    {
        return Err(
            "search response performance must reference the canonical performance envelope"
                .to_owned(),
        );
    }
    let uint64 = response
        .pointer("/$defs/uint64")
        .ok_or_else(|| "search response uint64 definition missing".to_owned())?;
    if uint64.get("type").and_then(Value::as_str) != Some("integer")
        || uint64.get("minimum").and_then(Value::as_u64) != Some(0)
        || uint64.get("maximum").and_then(Value::as_u64) != Some(u64::MAX)
    {
        return Err(format!(
            "search response uint64 definition must pin the mathematical uint64 domain exactly: {uint64}"
        ));
    }
    for pointer in [
        "/properties/response/properties/data/properties/resultCount/$ref",
        "/$defs/rerankPosture/properties/topK/$ref",
        "/$defs/rerankPosture/properties/rerankScoreCount/$ref",
        "/$defs/rerankAdvisorySummary/properties/distinctCount/$ref",
        "/$defs/rerankAdvisorySummary/properties/emittedCount/$ref",
        "/$defs/rerankAdvisorySummary/properties/suppressedCount/$ref",
        "/$defs/rerankAdvisorySummary/properties/sessionOccurrenceCount/$ref",
        "/$defs/rerankAdvisorySummary/properties/sessionSuppressedCount/$ref",
        "/$defs/performance/properties/data/properties/query/properties/lengthBytes/$ref",
        "/$defs/performance/properties/data/properties/queryPlan/properties/requestedLimit/$ref",
        "/$defs/performance/properties/data/properties/queryPlan/properties/candidateBudget/$ref",
        "/$defs/performance/properties/data/properties/dbReads/properties/indexStatusChecks/$ref",
        "/$defs/performance/properties/data/properties/dbReads/properties/memoryReads/$ref",
        "/$defs/performance/properties/data/properties/dbReads/properties/tagReads/$ref",
        "/$defs/performance/properties/data/properties/dbReads/properties/artifactLinkReads/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/search/properties/candidateLimit/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/search/properties/concurrentIndexReaders/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/pack/properties/maxTokens/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/pack/properties/maxCandidateMemories/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/cache/properties/memoryCapMb/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/cache/properties/entryCap/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/cache/properties/hotsetPrewarmLimit/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/writeSpool/properties/queueCap/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/writeSpool/properties/batchCap/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/writeSpool/properties/retryBudget/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/steward/properties/maintenanceWindowMs/$ref",
        "/$defs/performanceRuntimeProfile/properties/budgets/properties/steward/properties/graphRefreshBudget/$ref",
        "/$defs/performanceSearch/properties/returnedHits/$ref",
        "/$defs/performanceSearch/properties/sourceCounts/properties/lexical/$ref",
        "/$defs/performanceSearch/properties/sourceCounts/properties/semanticFast/$ref",
        "/$defs/performanceSearch/properties/sourceCounts/properties/semanticQuality/$ref",
        "/$defs/performanceSearch/properties/sourceCounts/properties/hybrid/$ref",
        "/$defs/performanceSearch/properties/sourceCounts/properties/reranked/$ref",
        "/$defs/performanceSearch/properties/fieldCoverage/properties/fastScoreCount/$ref",
        "/$defs/performanceSearch/properties/fieldCoverage/properties/qualityScoreCount/$ref",
        "/$defs/performanceSearch/properties/fieldCoverage/properties/lexicalScoreCount/$ref",
        "/$defs/performanceSearch/properties/fieldCoverage/properties/rerankScoreCount/$ref",
        "/$defs/performanceSearch/properties/fieldCoverage/properties/metadataCount/$ref",
        "/$defs/performanceSearch/properties/fieldCoverage/properties/explanationCount/$ref",
    ] {
        if response.pointer(pointer).and_then(Value::as_str) != Some("#/$defs/uint64") {
            return Err(format!(
                "search response unsigned field {pointer} must use the pinned uint64 domain"
            ));
        }
    }
    let request_description = request
        .pointer("/description")
        .and_then(Value::as_str)
        .ok_or_else(|| "search request description missing".to_owned())?;
    for phrase in ["absolute", "canonical", "symlink escape"] {
        if !request_description.contains(phrase) {
            return Err(format!(
                "search request containment contract missing {phrase:?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn daemon_search_request_v2_schema_accepts_only_canonical_enum_values() -> TestResult {
    let schema = read_schema(SEARCH_REQUEST_SCHEMA_PATH)?;
    let base = serde_json::json!({
        "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
        "query": "release",
        "workspacePath": "/tmp/ee-daemon-search-contract",
        "speed": "default",
        "dedupe": "doc_id",
        "sourceMode": "hybrid",
        "memoryScope": "swarm"
    });
    validate_json_schema(&base, &schema, "$")?;

    for (field, canonical) in [
        ("speed", "quality"),
        ("dedupe", "mi"),
        ("sourceMode", "semantic_only"),
        ("memoryScope", "workspace"),
    ] {
        let mut value = base.clone();
        value[field] = serde_json::json!(canonical);
        validate_json_schema(&value, &schema, "$")
            .map_err(|error| format!("canonical {field}={canonical:?} rejected: {error}"))?;
    }

    for (field, noncanonical) in [
        ("speed", " Quality "),
        ("dedupe", "doc-id"),
        ("sourceMode", "lexical"),
        ("sourceMode", "Semantic_Only"),
        ("memoryScope", " SWARM "),
    ] {
        let mut value = base.clone();
        value[field] = serde_json::json!(noncanonical);
        if validate_json_schema(&value, &schema, "$").is_ok() {
            return Err(format!(
                "request schema accepted noncanonical {field}={noncanonical:?}"
            ));
        }
    }

    // DaemonSearchParams serializes failIfWarming when true and the server
    // accepts it under deny_unknown_fields, so the strict schema must too.
    let mut fail_if_warming = base.clone();
    fail_if_warming["failIfWarming"] = serde_json::json!(true);
    validate_json_schema(&fail_if_warming, &schema, "$")
        .map_err(|error| format!("request schema rejected failIfWarming: {error}"))?;

    let mut blank_query = base;
    blank_query["query"] = serde_json::json!("   \t");
    if validate_json_schema(&blank_query, &schema, "$").is_ok() {
        return Err("request schema accepted a whitespace-only query".to_owned());
    }
    Ok(())
}

#[test]
fn real_daemon_search_response_v4_validates_and_redacts_performance_fallbacks() -> TestResult {
    const SECRET_QUERY: &str = "release sk_live_daemon_query_must_not_escape_performance";
    let schema = read_schema(SEARCH_RESPONSE_SCHEMA_PATH)?;
    let result = actual_daemon_search_result(SECRET_QUERY)?;
    validate_json_schema(&result, &schema, "$")?;

    if result
        .pointer("/performance/data/redaction/queryTextIncluded")
        .and_then(Value::as_bool)
        != Some(false)
    {
        return Err("real performance response must pin queryTextIncluded=false".to_owned());
    }
    let performance = result
        .get("performance")
        .ok_or_else(|| "real response omitted requested performance envelope".to_owned())?;
    let rendered = serde_json::to_string(performance)
        .map_err(|error| format!("serialize real performance envelope: {error}"))?;
    if rendered.contains(SECRET_QUERY) || rendered.contains("sk_live_daemon_query") {
        return Err(format!(
            "real performance envelope leaked planted query: {rendered}"
        ));
    }
    let fallbacks = performance
        .pointer("/data/fallbacks")
        .and_then(Value::as_array)
        .ok_or_else(|| "real performance envelope omitted fallbacks[]".to_owned())?;
    if fallbacks.is_empty()
        || fallbacks.iter().any(|fallback| {
            fallback.get("message").and_then(Value::as_str)
                != Some(PERFORMANCE_FALLBACK_REDACTED_MESSAGE)
        })
    {
        return Err(format!(
            "real performance fallbacks are not uniformly redacted: {fallbacks:?}"
        ));
    }

    let mut false_claim = result.clone();
    false_claim["performance"]["data"]["redaction"]["queryTextIncluded"] = serde_json::json!(true);
    if validate_json_schema(&false_claim, &schema, "$").is_ok() {
        return Err("response schema accepted queryTextIncluded=true".to_owned());
    }
    let mut leaked_fallback = result;
    leaked_fallback["performance"]["data"]["fallbacks"][0]["message"] =
        serde_json::json!(SECRET_QUERY);
    if validate_json_schema(&leaked_fallback, &schema, "$").is_ok() {
        return Err("response schema accepted a query-bearing performance fallback".to_owned());
    }
    Ok(())
}

#[test]
fn daemon_search_response_v4_schema_rejects_rust_validator_drift_matrix() -> TestResult {
    let schema = read_schema(SEARCH_RESPONSE_SCHEMA_PATH)?;
    let valid = actual_daemon_search_result("schema drift matrix")?;
    validate_json_schema(&valid, &schema, "$")?;

    let mut invalid_cases = Vec::new();

    let mut profile_unknown = valid.clone();
    profile_unknown["performance"]["data"]["profileRuntime"]["budgets"]["search"]["unexpected"] =
        serde_json::json!(1);
    invalid_cases.push(("profileRuntime nested unknown field", profile_unknown));

    let mut profile_enum = valid.clone();
    profile_enum["performance"]["data"]["profileRuntime"]["budgets"]["verification"]["heavyStrategy"] =
        serde_json::json!("remote_magic");
    invalid_cases.push(("profileRuntime nested enum drift", profile_enum));

    let mut profile_source = valid.clone();
    profile_source["performance"]["data"]["profileRuntime"]["source"] = serde_json::json!("");
    invalid_cases.push(("profileRuntime empty source", profile_source));

    let mut profile_missing = valid.clone();
    profile_missing["performance"]["data"]["profileRuntime"]["budgets"]
        .as_object_mut()
        .ok_or_else(|| "runtime budgets fixture must be an object".to_owned())?
        .remove("diagnostics");
    invalid_cases.push(("profileRuntime missing required budget", profile_missing));

    for (case, budget, field, invalid_value) in [
        (
            "profileRuntime pack enum drift",
            "pack",
            "explanationVerbosity",
            serde_json::json!("brief"),
        ),
        (
            "profileRuntime cache negative value",
            "cache",
            "entryCap",
            serde_json::json!(-1),
        ),
        (
            "profileRuntime writeSpool type drift",
            "writeSpool",
            "retryBudget",
            serde_json::json!("3"),
        ),
        (
            "profileRuntime steward type drift",
            "steward",
            "daemonPrewarm",
            serde_json::json!(1),
        ),
        (
            "profileRuntime diagnostics enum drift",
            "diagnostics",
            "redaction",
            serde_json::json!("none"),
        ),
    ] {
        let mut invalid = valid.clone();
        invalid["performance"]["data"]["profileRuntime"]["budgets"][budget][field] = invalid_value;
        invalid_cases.push((case, invalid));
    }

    let mut search_status = valid.clone();
    search_status["performance"]["data"]["search"]["status"] = serde_json::json!("partial");
    invalid_cases.push(("search status vocabulary drift", search_status));

    let mut search_type = valid.clone();
    search_type["performance"]["data"]["search"]["returnedHits"] = serde_json::json!("0");
    invalid_cases.push(("search unsigned type drift", search_type));

    let mut source_counts_unknown = valid.clone();
    source_counts_unknown["performance"]["data"]["search"]["sourceCounts"]["other"] =
        serde_json::json!(0);
    invalid_cases.push(("search sourceCounts unknown field", source_counts_unknown));

    let mut score_distribution_type = valid.clone();
    score_distribution_type["performance"]["data"]["search"]["scoreDistribution"]["top"] =
        serde_json::json!("none");
    invalid_cases.push((
        "search scoreDistribution type drift",
        score_distribution_type,
    ));

    let mut field_coverage_negative = valid.clone();
    field_coverage_negative["performance"]["data"]["search"]["fieldCoverage"]["metadataCount"] =
        serde_json::json!(-1);
    invalid_cases.push((
        "search fieldCoverage negative value",
        field_coverage_negative,
    ));

    let mut errors_type = valid.clone();
    errors_type["performance"]["data"]["search"]["errors"] = serde_json::json!([7]);
    invalid_cases.push(("search errors item type drift", errors_type));

    let mut elapsed_value = valid.clone();
    elapsed_value["performance"]["data"]["search"]["elapsed"]["nondeterministic"] =
        serde_json::json!(false);
    invalid_cases.push(("search elapsed value drift", elapsed_value));

    let invalid_named_timing = serde_json::json!({
        "elapsedMs": 1.0,
        "elapsedMsBucket": "1_9ms",
        "nondeterministic": true
    });
    let mut search_timing = valid.clone();
    search_timing["performance"]["data"]["search"]["timings"] =
        serde_json::json!([invalid_named_timing.clone()]);
    invalid_cases.push(("search timing missing name", search_timing));

    let mut aggregate_timing = valid.clone();
    aggregate_timing["performance"]["data"]["timings"] = serde_json::json!([invalid_named_timing]);
    invalid_cases.push(("aggregate timing missing name", aggregate_timing));

    let mut aggregate_timing_extra = valid.clone();
    aggregate_timing_extra["performance"]["data"]["timings"] = serde_json::json!([{
        "elapsedMs": 1.0,
        "elapsedMsBucket": "1_9ms",
        "nondeterministic": true,
        "name": "query",
        "unexpected": true
    }]);
    invalid_cases.push(("aggregate timing unknown field", aggregate_timing_extra));

    let mut safe_fields_order = valid.clone();
    safe_fields_order["performance"]["data"]["redaction"]["safeFields"] = serde_json::json!([
        "elapsedMs",
        "counts",
        "elapsedMsBucket",
        "status",
        "fingerprints",
        "degradationCodes"
    ]);
    invalid_cases.push(("redaction safeFields order drift", safe_fields_order));

    let mut fallback_sources = valid;
    fallback_sources["performance"]["data"]["fallbacks"][0]["sources"] =
        serde_json::json!(["search", "reranker"]);
    invalid_cases.push(("fallback source drift", fallback_sources));

    for (case, invalid) in invalid_cases {
        if validate_json_schema(&invalid, &schema, "$").is_ok() {
            return Err(format!(
                "daemon search response v3 schema accepted invalid {case}"
            ));
        }
    }
    Ok(())
}

#[test]
fn daemon_search_response_v4_uint64_boundaries_match_rust_validation() -> TestResult {
    const COUNTER_PATH: &str = "/response/data/rerank/advisorySummary/sessionOccurrenceCount";

    let schema = read_schema(SEARCH_RESPONSE_SCHEMA_PATH)?;
    let valid = actual_daemon_search_result("uint64 schema boundaries")?;
    if SEARCH_RESPONSE_UINT64_INSTANCE_POINTERS.len() != 39 {
        return Err(format!(
            "daemon search uint64 instance selector count drifted: expected 39, got {}",
            SEARCH_RESPONSE_UINT64_INSTANCE_POINTERS.len()
        ));
    }

    for pointer in SEARCH_RESPONSE_UINT64_INSTANCE_POINTERS {
        let original = valid
            .pointer(pointer)
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("real daemon response omitted uint64 field {pointer}"))?;
        let mut integral_decimal = valid.clone();
        let field = integral_decimal
            .pointer_mut(pointer)
            .ok_or_else(|| format!("could not mutate uint64 field {pointer}"))?;
        *field = serde_json::json!(original as f64);
        validate_json_schema(&integral_decimal, &schema, "$").map_err(|error| {
            format!("Draft 2020-12 schema rejected integral decimal at {pointer}: {error}")
        })?;
        let renderings = DaemonSearchResult::from_value(integral_decimal)
            .map_err(|error| format!("Rust rejected integral decimal at {pointer}: {error}"))?
            .into_renderings()
            .map_err(|error| format!("render canonical uint64 at {pointer}: {error}"))?;
        let canonical = if let Some(response_pointer) = pointer.strip_prefix("/response") {
            renderings.response.pointer(response_pointer)
        } else if let Some(performance_pointer) = pointer.strip_prefix("/performance") {
            renderings
                .performance
                .as_ref()
                .and_then(|performance| performance.pointer(performance_pointer))
        } else {
            None
        }
        .ok_or_else(|| format!("canonicalized rendering omitted uint64 field {pointer}"))?;
        if canonical.as_u64() != Some(original)
            || !canonical
                .as_number()
                .is_some_and(serde_json::Number::is_u64)
        {
            return Err(format!(
                "Rust did not canonicalize integral decimal at {pointer} to u64 {original}: {canonical}"
            ));
        }
    }

    let mut maximum = valid.clone();
    maximum["response"]["data"]["rerank"]["advisorySummary"]["sessionOccurrenceCount"] =
        serde_json::json!(u64::MAX);
    validate_json_schema(&maximum, &schema, "$")
        .map_err(|error| format!("schema rejected u64::MAX at {COUNTER_PATH}: {error}"))?;
    let maximum_renderings = DaemonSearchResult::from_value(maximum)
        .map_err(|error| format!("Rust rejected u64::MAX at {COUNTER_PATH}: {error}"))?
        .into_renderings()
        .map_err(|error| format!("render u64::MAX at {COUNTER_PATH}: {error}"))?;
    if maximum_renderings
        .response
        .pointer("/data/rerank/advisorySummary/sessionOccurrenceCount")
        .and_then(Value::as_u64)
        != Some(u64::MAX)
    {
        return Err(format!("Rust did not preserve u64::MAX at {COUNTER_PATH}"));
    }

    let mut maximum_decimal = valid.clone();
    maximum_decimal["response"]["data"]["rerank"]["advisorySummary"]["sessionOccurrenceCount"] =
        serde_json::from_str("18446744073709551615.0")
            .map_err(|error| format!("parse u64::MAX decimal fixture: {error}"))?;
    let maximum_decimal_wire = serde_json::to_string(&maximum_decimal)
        .map_err(|error| format!("serialize u64::MAX decimal wire fixture: {error}"))?;
    if !maximum_decimal_wire.contains("\"sessionOccurrenceCount\":18446744073709551615.0") {
        return Err("u64::MAX decimal wire fixture lost its exact token".to_owned());
    }
    let maximum_decimal_wire: Value = serde_json::from_str(&maximum_decimal_wire)
        .map_err(|error| format!("parse u64::MAX decimal wire response: {error}"))?;
    validate_json_schema(&maximum_decimal_wire, &schema, "$")
        .map_err(|error| format!("schema rejected u64::MAX decimal at {COUNTER_PATH}: {error}"))?;
    let maximum_decimal_renderings = DaemonSearchResult::from_value(maximum_decimal_wire)
        .map_err(|error| format!("Rust rejected u64::MAX decimal at {COUNTER_PATH}: {error}"))?
        .into_renderings()
        .map_err(|error| format!("render u64::MAX decimal at {COUNTER_PATH}: {error}"))?;
    if maximum_decimal_renderings
        .response
        .pointer("/data/rerank/advisorySummary/sessionOccurrenceCount")
        .and_then(Value::as_u64)
        != Some(u64::MAX)
    {
        return Err(format!(
            "Rust did not canonicalize u64::MAX decimal at {COUNTER_PATH}"
        ));
    }

    let over_u64: Value = serde_json::from_str("18446744073709551616")
        .map_err(|error| format!("parse over-u64 fixture: {error}"))?;
    let over_u64_decimal: Value = serde_json::from_str("18446744073709551616.0")
        .map_err(|error| format!("parse over-u64 decimal fixture: {error}"))?;
    let near_boundary_fraction: Value = serde_json::from_str("18446744073709551614.5")
        .map_err(|error| format!("parse near-boundary fractional fixture: {error}"))?;
    for (case, invalid_number) in [
        ("fractional", serde_json::json!(1.5)),
        ("negative", serde_json::json!(-1)),
        ("over-u64 integer", over_u64),
        ("over-u64 decimal", over_u64_decimal),
        ("near-boundary fractional", near_boundary_fraction),
        ("non-number", serde_json::json!("1")),
    ] {
        for pointer in SEARCH_RESPONSE_UINT64_INSTANCE_POINTERS {
            let mut invalid = valid.clone();
            *invalid
                .pointer_mut(pointer)
                .ok_or_else(|| format!("could not mutate uint64 field {pointer}"))? =
                invalid_number.clone();
            if validate_json_schema(&invalid, &schema, "$").is_ok() {
                return Err(format!(
                    "schema accepted invalid {case} at uint64 field {pointer}"
                ));
            }
            if DaemonSearchResult::from_value(invalid).is_ok() {
                return Err(format!(
                    "Rust accepted invalid {case} at uint64 field {pointer}"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn daemon_search_versions_pin_distinct_reuse_contracts() -> TestResult {
    let current_schema = read_schema(SEARCH_RESPONSE_SCHEMA_PATH)?;
    let legacy_schema = read_schema(LEGACY_SEARCH_RESPONSE_SCHEMA_PATH)?;
    let current = actual_daemon_search_result("schema version reuse contract")?;
    validate_json_schema(&current, &current_schema, "$")?;
    DaemonSearchResult::from_value(current.clone())?;

    let mut legacy = current.clone();
    legacy["schema"] = serde_json::json!(DAEMON_SEARCH_RESPONSE_SCHEMA_V3);
    legacy["reuseContract"] = serde_json::json!({
        "daemonProcess": "long_lived",
        "defaultSearchEmbedder": "process_scoped",
        "searchIndex": "per_request"
    });
    validate_json_schema(&legacy, &legacy_schema, "$")?;
    DaemonSearchResult::from_value(legacy.clone())?;

    let mut legacy_with_new_contract = current.clone();
    legacy_with_new_contract["schema"] = serde_json::json!(DAEMON_SEARCH_RESPONSE_SCHEMA_V3);
    let mut current_with_legacy_contract = legacy;
    current_with_legacy_contract["schema"] = serde_json::json!(DAEMON_SEARCH_RESPONSE_SCHEMA_V4);
    let mut current_without_admission = current.clone();
    current_without_admission["reuseContract"]
        .as_object_mut()
        .ok_or("reuse contract must be an object")?
        .remove("searchIndexAdmission");
    let mut current_with_unknown_field = current;
    current_with_unknown_field["reuseContract"]["unknown"] = serde_json::json!(true);
    for (label, invalid, schema) in [
        (
            "v3 with resident fields",
            legacy_with_new_contract,
            &legacy_schema,
        ),
        (
            "v4 with legacy fields",
            current_with_legacy_contract,
            &current_schema,
        ),
        (
            "v4 without admission",
            current_without_admission,
            &current_schema,
        ),
        (
            "v4 unknown reuse field",
            current_with_unknown_field,
            &current_schema,
        ),
    ] {
        if validate_json_schema(&invalid, schema, "$").is_ok()
            || DaemonSearchResult::from_value(invalid).is_ok()
        {
            return Err(format!("schema or Rust accepted {label}"));
        }
    }
    Ok(())
}

#[test]
fn daemon_search_current_method_schemas_are_registered_and_exportable() -> TestResult {
    for (schema_id, schema_path, expected_id) in [
        (
            DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            SEARCH_REQUEST_SCHEMA_PATH,
            "https://eidetic-engine/schemas/ee.daemon.search.request.v2.json",
        ),
        (
            DAEMON_SEARCH_RESPONSE_SCHEMA_V3,
            LEGACY_SEARCH_RESPONSE_SCHEMA_PATH,
            "https://eidetic-engine/schemas/ee.daemon.search.response.v3.json",
        ),
        (
            DAEMON_SEARCH_RESPONSE_SCHEMA_V4,
            SEARCH_RESPONSE_SCHEMA_PATH,
            "https://eidetic-engine/schemas/ee.daemon.search.response.v4.json",
        ),
        (
            ee::daemon::protocol::DAEMON_ORIENT_HOOK_REQUEST_SCHEMA_V1,
            "docs/schemas/ee.daemon.orient_hook.request.v1.json",
            "https://eidetic-engine/schemas/ee.daemon.orient_hook.request.v1.json",
        ),
        (
            ee::daemon::protocol::DAEMON_RECALL_REQUEST_SCHEMA_V1,
            "docs/schemas/ee.daemon.recall.request.v1.json",
            "https://eidetic-engine/schemas/ee.daemon.recall.request.v1.json",
        ),
        (
            ee::daemon::protocol::DAEMON_MEMORY_READ_RESPONSE_SCHEMA_V1,
            "docs/schemas/ee.daemon.memory_read.response.v1.json",
            "https://eidetic-engine/schemas/ee.daemon.memory_read.response.v1.json",
        ),
    ] {
        let registration_count = ee::output::public_schemas()
            .iter()
            .filter(|entry| entry.id == schema_id)
            .count();
        if registration_count != 1 {
            return Err(format!(
                "{schema_id} must be registered exactly once, got {registration_count}"
            ));
        }
        let on_disk = read_schema(schema_path)?;
        let exported: Value =
            serde_json::from_str(&ee::output::render_schema_export_json(Some(schema_id)))
                .map_err(|error| format!("parse exported {schema_id}: {error}"))?;
        if on_disk != exported {
            return Err(format!(
                "{schema_id} export must byte-semantically match {schema_path}"
            ));
        }
        if exported.pointer("/$id").and_then(Value::as_str) != Some(expected_id) {
            return Err(format!("{schema_id} exported document id drifted"));
        }
    }
    Ok(())
}

#[test]
fn daemon_request_schema_documents_strict_v1_capabilities_migration() -> TestResult {
    let schema = read_request_schema()?;
    let description = schema
        .pointer("/description")
        .and_then(Value::as_str)
        .ok_or_else(|| "schema description missing".to_string())?;

    for needle in [
        METHOD_CAPABILITIES,
        "unknown top-level fields and unknown methods are rejected",
        "downgrade or fall back to the in-process CLI path",
    ] {
        if !description.contains(needle) {
            return Err(format!(
                "request schema description missing migration phrase {needle:?}"
            ));
        }
    }

    Ok(())
}

#[test]
fn daemon_request_schema_advertises_seed_methods() -> TestResult {
    let schema = read_request_schema()?;
    let methods = schema
        .pointer("/properties/method/enum")
        .and_then(Value::as_array)
        .ok_or_else(|| "schema method enum missing".to_string())?;

    for method in [
        METHOD_CAPABILITIES,
        METHOD_ECHO,
        METHOD_CONTEXT,
        METHOD_SEARCH,
        METHOD_PACK_SEARCH,
        METHOD_ORIENT_HOOK,
        METHOD_RECALL,
        METHOD_SHUTDOWN,
        METHOD_TELEMETRY,
        METHOD_WRITE,
        METHOD_WRITE_JOURNAL,
        METHOD_WRITE_JOURNAL_V2,
    ] {
        if !methods.iter().any(|value| value.as_str() == Some(method)) {
            return Err(format!("request schema method enum missing {method}"));
        }
    }

    Ok(())
}

#[test]
fn daemon_response_schema_accepts_result_response() -> TestResult {
    let schema = read_response_schema()?;
    validate_json_schema(&success_response(), &schema, "$")
}

#[test]
fn daemon_response_schema_accepts_error_response() -> TestResult {
    let schema = read_response_schema()?;
    validate_json_schema(&error_response(), &schema, "$")
}

#[test]
fn daemon_response_schema_rejects_both_result_and_error() -> TestResult {
    let schema = read_response_schema()?;
    let mut response = success_response();
    response
        .as_object_mut()
        .ok_or_else(|| "success response is not an object".to_string())?
        .insert(
            "error".to_string(),
            serde_json::json!({
                "code": "daemon_unknown_method",
                "message": "unknown method"
            }),
        );

    match validate_json_schema(&response, &schema, "$") {
        Ok(()) => Err("validator accepted response with both result and error".to_string()),
        Err(_) => Ok(()),
    }
}

#[test]
fn daemon_response_schema_rejects_neither_result_nor_error() -> TestResult {
    let schema = read_response_schema()?;
    let response = serde_json::json!({
        "schema": DAEMON_RESPONSE_SCHEMA_V1,
        "request_id": "req-empty",
        "agent_id": "agent-a",
        "degraded_codes": []
    });

    match validate_json_schema(&response, &schema, "$") {
        Ok(()) => Err("validator accepted response missing both result and error".to_string()),
        Err(_) => Ok(()),
    }
}

/// bd-2yg7d / bd-1dzhz: the daemon schema descriptions are the machine-facing
/// contract for where clients should expect the socket. The production
/// resolver (`default_daemon_socket_path`, ADR 0090) never defaults to a bare
/// shared socket directly under /tmp — that shape was the bd-3j0td
/// cross-tenant attack surface — so no daemon schema may describe it as a
/// default. The forbidden-substring arm is the planted regression trap: it
/// fails against the pre-fix descriptions that claimed the bare path on
/// macOS, and fails again if anyone reintroduces the claim.
#[test]
fn daemon_schema_descriptions_document_per_uid_socket_default() -> TestResult {
    const DAEMON_LIFECYCLE_SCHEMAS: &[&str] = &[
        REQUEST_SCHEMA_PATH,
        "docs/schemas/ee.daemon.start.v1.json",
        "docs/schemas/ee.daemon.stop.v1.json",
    ];
    // The pre-fix descriptions claimed this bare shared default on macOS.
    let forbidden_bare_default = "/tmp/ee-daemon.sock";
    // The true fallback documented by the resolver: a per-UID parent under
    // the temp root, alongside the XDG-first Linux default.
    let required_per_uid_fallback = "${TMPDIR:-/tmp}/ee-${uid}/d-<workspace-hash>.sock";
    let required_xdg_default = "${XDG_RUNTIME_DIR}/ee/d-<workspace-hash>.sock";

    for schema_path in DAEMON_LIFECYCLE_SCHEMAS {
        let path = repo_root().join(schema_path);
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if text.contains(forbidden_bare_default) {
            return Err(format!(
                "{schema_path} still documents the forbidden bare shared socket default \
                 {forbidden_bare_default}; the resolver publishes per-UID paths only \
                 (bd-3j0td, bd-10ex7, ADR 0090)"
            ));
        }
        if !text.contains(required_per_uid_fallback) {
            return Err(format!(
                "{schema_path} does not document the per-UID fallback \
                 {required_per_uid_fallback} that production `default_daemon_socket_path` uses"
            ));
        }
        if !text.contains(required_xdg_default) {
            return Err(format!(
                "{schema_path} does not document the XDG-first Linux default \
                 {required_xdg_default}"
            ));
        }
    }
    Ok(())
}

fn validate_json_schema(value: &Value, schema: &Value, path: &str) -> TestResult {
    ee::testing::validate_json_schema_instance(value, schema)
        .map_err(|error| format!("{path}: {error}"))
}
