//! bd-1wtsb: response-envelope conformance matrix.
//!
//! This is the first shared harness for the broad machine-surface contract in
//! bd-1wtsb. It keeps the requirement accounting explicit and validates
//! representative emitted artifacts against the JSON Schema documents that
//! already live under `docs/schemas/`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use ee::testing::validate_json_schema_instance;
use serde_json::{Value, json};

type TestResult = Result<(), String>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RequirementLevel {
    Must,
    Should,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CoverageStatus {
    Validated,
    HarnessOnly,
}

#[derive(Clone, Debug)]
struct SurfaceRequirement {
    id: &'static str,
    surface: &'static str,
    schema_id: &'static str,
    schema_file: Option<&'static str>,
    level: RequirementLevel,
    status: CoverageStatus,
}

#[derive(Clone, Debug)]
struct SchemaCase {
    requirement_id: &'static str,
    schema_file: &'static str,
    value: Value,
}

const SURFACE_REQUIREMENTS: &[SurfaceRequirement] = &[
    SurfaceRequirement {
        id: "BD-1WTSB-STATUS",
        surface: "status",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-DOCTOR",
        surface: "doctor",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-CONTEXT",
        surface: "context",
        schema_id: "ee.pack.v2",
        schema_file: Some("ee.pack.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-SEARCH",
        surface: "search",
        schema_id: "ee.search.document.v1",
        schema_file: Some("ee.search.document.v1.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-WHY",
        surface: "why",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-PACK",
        surface: "pack",
        schema_id: "ee.pack.v2",
        schema_file: Some("ee.pack.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-SWARM",
        surface: "swarm",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-PREFLIGHT",
        surface: "preflight",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-CAPABILITIES",
        surface: "capabilities",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-EVAL",
        surface: "eval",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-PERF-BENCH",
        surface: "perf",
        schema_id: "ee.perf.v1",
        schema_file: None,
        level: RequirementLevel::Should,
        status: CoverageStatus::HarnessOnly,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-PERF-LIVE",
        surface: "perf live",
        schema_id: "ee.perf.live.v1",
        schema_file: Some("ee.perf.live.v1.json"),
        level: RequirementLevel::Should,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-INSIGHTS",
        surface: "insights",
        schema_id: "ee.response.v2",
        schema_file: Some("ee.response.v2.json"),
        level: RequirementLevel::Must,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-PROXIMITY",
        surface: "proximity",
        schema_id: "ee.proximity.v1",
        schema_file: Some("ee.proximity.v1.json"),
        level: RequirementLevel::Should,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-TEST-EVENT",
        surface: "test event log",
        schema_id: "ee.test_event.v1",
        schema_file: Some("test_event_v1.json"),
        level: RequirementLevel::Should,
        status: CoverageStatus::Validated,
    },
    SurfaceRequirement {
        id: "BD-1WTSB-PROOF-CHECK",
        surface: "proof check",
        schema_id: "ee.proof_check.v1",
        schema_file: Some("ee.proof_check.v1.json"),
        level: RequirementLevel::Should,
        status: CoverageStatus::Validated,
    },
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn schema_path(file_name: &str) -> PathBuf {
    repo_root().join("docs").join("schemas").join(file_name)
}

fn read_json(path: PathBuf) -> Result<Value, String> {
    let text =
        fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn schema_doc(file_name: &str) -> Result<Value, String> {
    read_json(schema_path(file_name))
}

fn schema_cases() -> Result<Vec<SchemaCase>, String> {
    Ok(vec![
        SchemaCase {
            requirement_id: "BD-1WTSB-STATUS",
            schema_file: "ee.response.v2.json",
            value: json!({
                "schema": "ee.response.v2",
                "success": true,
                "data": {
                    "command": "status",
                    "posture": {"overall": "ok"}
                },
                "degraded": [{
                    "code": "index_stale",
                    "severity": "warning",
                    "message": "Search index is stale.",
                    "repair": "ee index rebuild --workspace ."
                }]
            }),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-DOCTOR-ERROR",
            schema_file: "ee.error.v2.json",
            value: json!({
                "schema": "ee.error.v2",
                "error": {
                    "code": "storage",
                    "message": "Database not found.",
                    "severity": "high",
                    "repair": "ee init --workspace .",
                    "details": {
                        "recovery": [{
                            "priority": 1,
                            "kind": "seed",
                            "rationale": "Initialize the workspace database.",
                            "command": "ee init --workspace .",
                            "riskClass": "mutating_local_repair",
                            "requiresHumanApproval": false,
                            "mutatesExternalState": false,
                            "mutatesTrackerState": false,
                            "privacyClass": "workspace_metadata_only"
                        }]
                    }
                }
            }),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-CONTEXT",
            schema_file: "ee.pack.v2.json",
            value: pack_response_sample(true),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-PACK",
            schema_file: "ee.pack.v2.json",
            value: pack_response_sample(false),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-SEARCH",
            schema_file: "ee.search.document.v1.json",
            value: json!({
                "docId": "mem_schema_contract",
                "memoryId": "mem_schema_contract",
                "score": 0.91,
                "relevanceScore": 0.91,
                "scoreKind": "rrf_fused",
                "calibrationId": "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "scoreInterval": [0.72, 0.97],
                "coverageGuarantee": 0.95,
                "calibrated": true,
                "source": "hybrid",
                "why": "Selected by hybrid retrieval with schema-backed provenance.",
                "provenance": [{
                    "kind": "provenance_uri",
                    "uri": "file://AGENTS.md#L1"
                }],
                "explanation": {
                    "summary": "Matched conformance query.",
                    "factors": [{
                        "name": "lexical",
                        "value": 0.72,
                        "contribution": "matched query terms",
                        "sourceField": "lexicalScore",
                        "formula": "bm25"
                    }]
                }
            }),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-PERF-LIVE",
            schema_file: "ee.perf.live.v1.json",
            value: perf_live_sample(),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-TEST-EVENT",
            schema_file: "test_event_v1.json",
            value: json!({
                "schema": "ee.test_event.v1",
                "ts": "2026-05-22T15:44:00Z",
                "test_id": "bd-1wtsb.response-envelope-conformance",
                "kind": "schema_gate",
                "fields": {
                    "target_schema": "ee.response.v2",
                    "log_lines_checked": 1,
                    "kinds_observed": ["schema_gate"],
                    "orphans_in_schema": [],
                    "orphans_in_src": []
                }
            }),
        },
        SchemaCase {
            requirement_id: "BD-1WTSB-PROOF-CHECK",
            schema_file: "ee.proof_check.v1.json",
            value: json!({
                "schema": "ee.proof_check.v1",
                "success": true,
                "checks": [],
                "degraded": ["degraded.proof_tool_missing"]
            }),
        },
    ])
}

fn pack_response_sample(deprecated_alias: bool) -> Value {
    let degraded = if deprecated_alias {
        vec![json!({
            "code": "deprecated_alias",
            "severity": "info",
            "message": "`ee context` is a soft-deprecated compatibility alias for canonical `ee pack`; both run the same context-pack engine.",
            "repair": "Use `ee pack \"<task>\" --workspace . --json`."
        })]
    } else {
        Vec::new()
    };
    json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {
            "command": "pack",
            "embed_backend": "hash_fallback",
            "request": {
                "query": "response envelope conformance",
                "profile": "balanced",
                "maxTokens": 4000,
                "candidatePool": 100,
                "memoryScope": "workspace",
                "strictScope": false,
                "sections": ["procedural_rules"]
            },
            "rerank": {
                "schema": "ee.rerank_posture.v1",
                "mode": "fusion_only_degraded",
                "configured": "auto",
                "topK": 50,
                "rerankScoreCount": 0,
                "scoreKind": "rrf_fused",
                "available": false,
                "degradedCode": "rerank_model_unavailable",
                "advisory": {
                    "code": "rerank_model_unavailable",
                    "severity": "low",
                    "permanent": true,
                    "message": "No usable local reranker is registered.",
                    "repair": null,
                    "resolution": "automatic_repair_unavailable"
                },
                "advisorySummary": {
                    "scope": "process",
                    "permanent": true,
                    "distinctCount": 1,
                    "emittedCount": 1,
                    "suppressedCount": 0,
                    "sessionOccurrenceCount": 1,
                    "sessionSuppressedCount": 0
                }
            },
            "pack": {
                "schema": "ee.pack.v2",
                "query": "response envelope conformance",
                "budget": {
                    "maxTokens": 4000,
                    "usedTokens": 9
                },
                "items": [{
                    "rank": 1,
                    "memoryId": "mem_schema_contract",
                    "section": "procedural_rules",
                    "content": "Machine JSON must keep a stable response envelope.",
                    "estimatedTokens": 9,
                    "scores": {
                        "relevance": 0.9,
                        "utility": 0.8
                    },
                    "why": "Pins the context pack payload contract.",
                    "provenance": [{
                        "uri": "file://AGENTS.md#L1",
                        "label": "AGENTS.md"
                    }],
                    "trust": {
                        "class": "human_explicit"
                    }
                }],
                "skipped": [],
                "skippedTotal": 0,
                "provenanceFooter": {},
                "selectionAudit": {},
                "quality": {},
                "advisoryBanner": {}
            },
            "degraded": degraded.clone()
        },
        "degraded": degraded
    })
}

fn perf_live_sample() -> Value {
    let surface = |name: &str| {
        json!({
            "surface": name,
            "p50Ms": null,
            "p95Ms": null,
            "p99Ms": null,
            "p999Ms": null,
            "qps": null,
            "inflight": null,
            "qosClassCounts": {}
        })
    };
    json!({
        "schema": "ee.perf.live.v1",
        "ts": "2026-05-22T15:44:00Z",
        "intervalMs": 1000,
        "sideEffectFree": true,
        "redactionStatus": "redaction_safe",
        "beadId": "bd-1zwi4",
        "surfaces": {
            "context": surface("context"),
            "search": surface("search"),
            "remember": surface("remember"),
            "why": surface("why"),
            "packBuild": surface("packBuild")
        },
        "readPool": {
            "activePins": 0,
            "expiredPins": 0,
            "releaseFailures": 0,
            "queueDepth": 0
        },
        "auditLane": {
            "batchCount": null,
            "batchSizeP50": null,
            "batchSizeP99": null,
            "backpressureEvents": null,
            "channelDepth": null
        },
        "l2Cache": {
            "status": "disabled",
            "hits": null,
            "misses": null,
            "hitRateBasisPoints": null,
            "byteSize": null,
            "evictions": null
        },
        "rch": {
            "workersHealthy": 0,
            "slotsAvailable": null,
            "queueDepth": 0,
            "headOfLineAgeMs": null
        },
        "graphSnapshot": {
            "ageMs": null,
            "refreshedCount": 0,
            "refreshLockWaitMsP99": null
        },
        "hostPressure": {
            "cpuUserPct": null,
            "cpuIowaitPct": null,
            "memoryRssMb": null,
            "pageCacheMb": null,
            "fsyncLatencyP99Ms": null
        },
        "beadActivity": {
            "activeAgents": 0,
            "readyBeads": 0,
            "inProgressBeads": 0,
            "blockedBeads": 0
        },
        "degraded": []
    })
}

#[test]
fn bd_1wtsb_surface_matrix_covers_required_machine_surfaces() -> TestResult {
    let required_surfaces = [
        "status",
        "doctor",
        "context",
        "search",
        "why",
        "pack",
        "swarm",
        "preflight",
        "capabilities",
        "eval",
        "perf",
        "insights",
        "proximity",
    ];

    for surface in required_surfaces {
        let matches = SURFACE_REQUIREMENTS
            .iter()
            .filter(|requirement| {
                requirement.surface == surface || requirement.surface.starts_with(surface)
            })
            .collect::<Vec<_>>();
        if matches.is_empty() {
            return Err(format!("bd-1wtsb surface matrix missing {surface}"));
        }
    }

    let must_count = SURFACE_REQUIREMENTS
        .iter()
        .filter(|requirement| requirement.level == RequirementLevel::Must)
        .count();
    let validated_must_count = SURFACE_REQUIREMENTS
        .iter()
        .filter(|requirement| {
            requirement.level == RequirementLevel::Must
                && requirement.status == CoverageStatus::Validated
        })
        .count();
    if must_count == 0 || must_count != validated_must_count {
        return Err(format!(
            "bd-1wtsb MUST coverage incomplete: {validated_must_count}/{must_count}"
        ));
    }

    Ok(())
}

#[test]
fn bd_1wtsb_schema_files_exist_for_validated_surface_cases() -> TestResult {
    for requirement in SURFACE_REQUIREMENTS
        .iter()
        .filter(|requirement| requirement.status == CoverageStatus::Validated)
    {
        let schema_file = requirement
            .schema_file
            .ok_or_else(|| format!("{} missing schema file", requirement.id))?;
        let schema = schema_doc(schema_file)?;
        if !schema_declares_id(&schema, requirement.schema_id) {
            return Err(format!(
                "{} expected docs/schemas/{schema_file} to declare {}",
                requirement.id, requirement.schema_id
            ));
        }
    }
    Ok(())
}

fn schema_declares_id(schema: &Value, schema_id: &str) -> bool {
    schema.get("title").and_then(Value::as_str) == Some(schema_id)
        || schema
            .pointer("/properties/schema/const")
            .and_then(Value::as_str)
            == Some(schema_id)
        || schema
            .pointer("/properties/data/properties/schema/const")
            .and_then(Value::as_str)
            == Some(schema_id)
}

#[test]
fn bd_1wtsb_representative_artifacts_validate_against_declared_schemas() -> TestResult {
    for case in schema_cases()? {
        let schema = schema_doc(case.schema_file)?;
        validate_json_schema_instance(&case.value, &schema)
            .map_err(|error| format!("{}: {error}", case.requirement_id))?;
    }
    Ok(())
}

#[test]
fn replay_and_diff_goldens_structurally_validate_against_current_schemas() -> TestResult {
    let cases = [
        (
            "ee.pack.replay.v2.json",
            "pack_replay_available.json.golden",
        ),
        (
            "ee.pack.replay.v2.json",
            "pack_replay_missing_ledger.json.golden",
        ),
        ("ee.pack.diff.v3.json", "pack_diff_no_change.json.golden"),
        (
            "ee.pack.diff.v3.json",
            "pack_diff_ranking_change.json.golden",
        ),
        (
            "ee.pack.diff.v3.json",
            "pack_diff_redaction_change.json.golden",
        ),
        (
            "ee.pack.diff.v3.json",
            "pack_diff_degraded_assets.json.golden",
        ),
    ];

    for (schema_file, golden_file) in cases {
        let schema = schema_doc(schema_file)?;
        let golden = read_json(
            repo_root()
                .join("tests")
                .join("fixtures")
                .join("golden")
                .join("pack")
                .join(golden_file),
        )?;
        validate_json_schema_instance(&golden, &schema)
            .map_err(|error| format!("{golden_file} against {schema_file}: {error}"))?;
    }
    Ok(())
}

#[test]
fn pack_diff_v3_schema_enforces_typed_identity_and_revision_contract() -> TestResult {
    let schema = schema_doc("ee.pack.diff.v3.json")?;
    let mut evidence = read_json(
        repo_root()
            .join("tests")
            .join("fixtures")
            .join("golden")
            .join("pack")
            .join("pack_diff_ranking_change.json.golden"),
    )?;
    let entity_pointers = [
        "/data/diff/changed/0/entity",
        "/data/diff/changed/0/old/entity",
        "/data/diff/changed/0/new/entity",
    ];
    for pointer in entity_pointers {
        let slot = evidence
            .pointer_mut(pointer)
            .ok_or_else(|| format!("missing entity pointer {pointer}"))?;
        *slot = json!({"kind": "evidence_span", "id": "ev_00000000000000000000000001"});
    }
    for (pointer, replacement) in [
        (
            "/data/diff/changed/0/old/entityRevision",
            json!(format!("blake3:{}", "a".repeat(64))),
        ),
        (
            "/data/diff/changed/0/new/entityRevision",
            json!(format!("blake3:{}", "b".repeat(64))),
        ),
        ("/data/diff/changed/0/revisionChanged", json!(true)),
    ] {
        let slot = evidence
            .pointer_mut(pointer)
            .ok_or_else(|| format!("missing revision pointer {pointer}"))?;
        *slot = replacement;
    }
    validate_json_schema_instance(&evidence, &schema)
        .map_err(|error| format!("valid native evidence diff rejected: {error}"))?;

    for pointer in entity_pointers {
        let mut malformed = evidence.clone();
        let slot = malformed
            .pointer_mut(pointer)
            .ok_or_else(|| format!("missing entity pointer {pointer}"))?;
        *slot = json!({"kind": "evidence_span", "id": "mem_00000000000000000000000001"});
        if validate_json_schema_instance(&malformed, &schema).is_ok() {
            return Err(format!(
                "validator accepted mismatched kind and ID at {pointer}"
            ));
        }
    }

    for pointer in [
        "/data/diff/changed/0",
        "/data/diff/changed/0/old",
        "/data/diff/changed/0/new",
    ] {
        let mut malformed = evidence.clone();
        let object = malformed
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("missing item object {pointer}"))?;
        object.insert(
            "memoryId".to_owned(),
            json!("mem_00000000000000000000000001"),
        );
        if validate_json_schema_instance(&malformed, &schema).is_ok() {
            return Err(format!("validator accepted legacy memoryId at {pointer}"));
        }
    }

    for (pointer, field) in [
        ("/data/diff/changed/0", "revisionChanged"),
        ("/data/diff/changed/0/old", "entityRevision"),
        ("/data/diff/changed/0/new", "entityRevision"),
    ] {
        let mut malformed = evidence.clone();
        let object = malformed
            .pointer_mut(pointer)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("missing item object {pointer}"))?;
        if object.remove(field).is_none() {
            return Err(format!("missing required fixture field {pointer}/{field}"));
        }
        if validate_json_schema_instance(&malformed, &schema).is_ok() {
            return Err(format!("validator accepted missing {pointer}/{field}"));
        }
    }

    for pointer in [
        "/data/diff/changed/0/old/entityRevision",
        "/data/diff/changed/0/new/entityRevision",
    ] {
        let mut malformed = evidence.clone();
        let slot = malformed
            .pointer_mut(pointer)
            .ok_or_else(|| format!("missing revision pointer {pointer}"))?;
        *slot = json!("blake3:not-a-revision");
        if validate_json_schema_instance(&malformed, &schema).is_ok() {
            return Err(format!(
                "validator accepted malformed revision at {pointer}"
            ));
        }
    }
    Ok(())
}

#[test]
fn replay_schema_validation_enforces_public_scalar_and_collection_constraints() -> TestResult {
    let schema = schema_doc("ee.pack.replay.v2.json")?;
    let golden = read_json(
        repo_root()
            .join("tests")
            .join("fixtures")
            .join("golden")
            .join("pack")
            .join("pack_replay_available.json.golden"),
    )?;

    let mutations = [
        ("canonical hash pattern", "/data/pack/packHash", json!("x")),
        (
            "non-empty replay text",
            "/data/replay/ledger/request/query/text",
            json!(""),
        ),
        (
            "score maximum",
            "/data/replay/ledger/selectedItems/0/scores/relevance",
            json!(1.5),
        ),
        (
            "RFC 3339 timestamp",
            "/data/replay/ledger/createdAt",
            json!("not-a-timestamp"),
        ),
    ];
    for (label, pointer, replacement) in mutations {
        let mut malformed = golden.clone();
        let slot = malformed
            .pointer_mut(pointer)
            .ok_or_else(|| format!("missing mutation pointer {pointer}"))?;
        *slot = replacement;
        if validate_json_schema_instance(&malformed, &schema).is_ok() {
            return Err(format!("validator accepted malformed {label}"));
        }
    }

    for (kind, id, evidence_id) in [
        (
            "evidence_span",
            "ev_00000000000000000000000001",
            Some("ev_00000000000000000000000001"),
        ),
        ("rule", "rul_0000000000000000000000001", None),
    ] {
        let mut native = golden.clone();
        let item = native
            .pointer_mut("/data/replay/ledger/selectedItems/0")
            .and_then(Value::as_object_mut)
            .ok_or("missing selected item fixture")?;
        item.remove("memoryId");
        item.insert("entityKind".to_owned(), json!(kind));
        item.insert("entityId".to_owned(), json!(id));
        item.insert(
            "entityRevision".to_owned(),
            json!("blake3:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
        );
        if let Some(evidence_id) = evidence_id {
            item.insert("evidenceSpanId".to_owned(), json!(evidence_id));
        }
        validate_json_schema_instance(&native, &schema)
            .map_err(|error| format!("validator rejected native {kind} selected item: {error}"))?;

        let mut fabricated_memory_alias = native.clone();
        fabricated_memory_alias
            .pointer_mut("/data/replay/ledger/selectedItems/0")
            .and_then(Value::as_object_mut)
            .ok_or("missing native selected item fixture")?
            .insert(
                "memoryId".to_owned(),
                json!("mem_00000000000000000000000001"),
            );
        if validate_json_schema_instance(&fabricated_memory_alias, &schema).is_ok() {
            return Err(format!(
                "validator accepted native {kind} with a fabricated memoryId"
            ));
        }

        let mut missing_identity = native.clone();
        missing_identity
            .pointer_mut("/data/replay/ledger/selectedItems/0")
            .and_then(Value::as_object_mut)
            .ok_or("missing native selected item fixture")?
            .remove("entityId");
        if validate_json_schema_instance(&missing_identity, &schema).is_ok() {
            return Err(format!("validator accepted native {kind} without entityId"));
        }
    }

    let keyword_cases = [
        (
            json!(["same", "same"]),
            json!({"type": "array", "uniqueItems": true}),
        ),
        (json!(-1), json!({"type": "integer", "minimum": 0})),
        (json!(2), json!({"type": "integer", "maximum": 1})),
    ];
    for (value, keyword_schema) in keyword_cases {
        if validate_json_schema_instance(&value, &keyword_schema).is_ok() {
            return Err(format!(
                "validator accepted {value} against constraint {keyword_schema}"
            ));
        }
    }
    Ok(())
}

#[test]
fn every_response_v2_schema_requires_top_level_degraded() -> TestResult {
    let schemas_dir = repo_root().join("docs").join("schemas");
    let mut response_schema_count = 0_usize;

    for entry in fs::read_dir(&schemas_dir)
        .map_err(|error| format!("read {}: {error}", schemas_dir.display()))?
    {
        let path = entry
            .map_err(|error| format!("read schema directory entry: {error}"))?
            .path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let schema = read_json(path.clone())?;
        if schema
            .pointer("/properties/schema/const")
            .and_then(Value::as_str)
            != Some("ee.response.v2")
        {
            continue;
        }
        response_schema_count += 1;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("<unknown>");
        let required = schema
            .get("required")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{file_name}: top-level required must be an array"))?;
        if !required.iter().any(|field| field == "degraded") {
            return Err(format!(
                "{file_name}: ee.response.v2 schema must require top-level degraded"
            ));
        }
        if schema
            .pointer("/properties/degraded/type")
            .and_then(Value::as_str)
            != Some("array")
        {
            return Err(format!(
                "{file_name}: ee.response.v2 degraded property must be an array"
            ));
        }
    }

    if response_schema_count == 0 {
        return Err("no ee.response.v2 schemas were discovered".to_owned());
    }
    Ok(())
}

#[test]
fn response_v2_field_presets_retain_required_degraded_array() -> TestResult {
    let schema = schema_doc("ee.response.v2.json")?;
    for preset in ["minimal", "summary", "standard"] {
        let fields = schema
            .pointer(&format!("/field_presets/{preset}"))
            .and_then(Value::as_array)
            .ok_or_else(|| format!("ee.response.v2 {preset} preset must be an array"))?;
        if !fields.iter().any(|field| field == "degraded") {
            return Err(format!(
                "ee.response.v2 {preset} preset must retain required degraded"
            ));
        }
    }
    Ok(())
}

#[test]
fn bd_1wtsb_validator_rejects_unexpected_envelope_fields() -> TestResult {
    let schema = schema_doc("ee.response.v2.json")?;
    let mut value = json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {"command": "status"},
        "degraded": []
    });
    value
        .as_object_mut()
        .expect("object")
        .insert("legacy_success".to_owned(), Value::Bool(true));

    match validate_json_schema_instance(&value, &schema) {
        Ok(()) => Err("validator accepted unknown top-level envelope field".to_owned()),
        Err(_) => Ok(()),
    }
}
