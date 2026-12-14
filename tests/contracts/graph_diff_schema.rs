//! bd-3a1op.6: structural contract for the graph-diff wire schema
//! (historical `ee.graph.diff.v1` and bounded `ee.graph.diff.v2`, ADR 0066).
//!
//! Pins schema identity, `public_schemas()` registry wiring, the report's
//! required field set, the summary counters, and the community-delta /
//! mover shapes, so surface drift fails loudly. Follows
//! `graph_suggest_links_schema.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use ee::output::{public_schemas, render_schema_export_json};
use serde_json::Value;

type TestResult = Result<(), String>;

const SCHEMA_ID: &str = "ee.graph.diff.v1";
const SCHEMA_REL: &str = "docs/schemas/ee.graph.diff.v1.json";

fn load_schema() -> Result<Value, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SCHEMA_REL);
    let bytes =
        std::fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|error| format!("parse {}: {error}", path.display()))
}

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn string_set(value: &Value, pointer: &str) -> Result<BTreeSet<String>, String> {
    let array = value
        .pointer(pointer)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("schema is missing array at {pointer}"))?;
    let mut out = BTreeSet::new();
    for entry in array {
        out.insert(
            entry
                .as_str()
                .ok_or_else(|| format!("{pointer} contains non-string entry: {entry}"))?
                .to_owned(),
        );
    }
    Ok(out)
}

#[test]
fn graph_diff_schema_identity_and_registry_are_pinned() -> TestResult {
    let schema = load_schema()?;
    ensure(
        schema.pointer("/title").and_then(Value::as_str) == Some(SCHEMA_ID),
        "schema title must equal its id",
    )?;
    ensure(
        schema
            .pointer("/properties/schema/const")
            .and_then(Value::as_str)
            == Some(SCHEMA_ID),
        "properties.schema.const must pin the id",
    )?;

    let registry = public_schemas();
    let entry = registry
        .iter()
        .find(|entry| entry.id == SCHEMA_ID)
        .ok_or("public schema registry missing ee.graph.diff.v1")?;
    ensure(entry.version == "1", "registry version must be 1")?;
    ensure(entry.category == "graph", "registry category must be graph")?;
    let exported: Value = serde_json::from_str(&render_schema_export_json(Some(SCHEMA_ID)))
        .map_err(|error| format!("registry export did not parse: {error}"))?;
    ensure(
        exported.pointer("/title").and_then(Value::as_str) == Some(SCHEMA_ID),
        "registry definition must embed the schema",
    )
}

#[test]
fn graph_diff_required_fields_and_shapes_are_pinned() -> TestResult {
    let schema = load_schema()?;

    let required = string_set(&schema, "/required")?;
    let expected: BTreeSet<String> = [
        "schema",
        "graphType",
        "from",
        "to",
        "summary",
        "nodesAdded",
        "nodesRemoved",
        "edgesAdded",
        "edgesRemoved",
        "communities",
        "movers",
        "detailCap",
        "truncated",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    ensure(
        required == expected,
        format!("report required set drifted: {required:?}"),
    )?;

    let summary = string_set(&schema, "/properties/summary/required")?;
    let expected_summary: BTreeSet<String> = [
        "nodesAdded",
        "nodesRemoved",
        "edgesAdded",
        "edgesRemoved",
        "communitiesMatched",
        "communityBirths",
        "communityDeaths",
        "centralityMovers",
        "centralityOmitted",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    ensure(
        summary == expected_summary,
        format!("summary counter set drifted: {summary:?}"),
    )?;

    // Communities: matched pairs carry fingerprints + jaccard + churn;
    // births/deaths are endpoints; zero-churn matches are only counted.
    let communities = string_set(&schema, "/properties/communities/required")?;
    let expected_communities: BTreeSet<String> = ["matched", "births", "deaths", "unchanged"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    ensure(
        communities == expected_communities,
        format!("community-delta shape drifted: {communities:?}"),
    )?;
    let matched = string_set(
        &schema,
        "/properties/communities/properties/matched/items/required",
    )?;
    let expected_matched: BTreeSet<String> = [
        "fromFingerprint",
        "toFingerprint",
        "jaccard",
        "joined",
        "left",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    ensure(
        matched == expected_matched,
        format!("matched-community shape drifted: {matched:?}"),
    )?;

    // Movers come strictly from persisted per-side pagerank.
    let mover = string_set(&schema, "/properties/movers/items/required")?;
    let expected_mover: BTreeSet<String> = ["memoryId", "fromPagerank", "toPagerank", "delta"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    ensure(
        mover == expected_mover,
        format!("mover shape drifted: {mover:?}"),
    )?;

    // Edges are content-hash keyed.
    let edge = string_set(&schema, "/$defs/edge/required")?;
    let expected_edge: BTreeSet<String> = ["key", "source", "target", "relation", "directed"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    ensure(
        edge == expected_edge,
        format!("edge shape drifted: {edge:?}"),
    )
}

fn load_v2_schema() -> Result<Value, String> {
    serde_json::from_str(include_str!("../../docs/schemas/ee.graph.diff.v2.json"))
        .map_err(|error| format!("parse graph diff v2 schema: {error}"))
}

fn persisted_communities(
    id: &str,
    version: u32,
    groups: &[(&str, usize)],
    rank: f64,
) -> Result<ee::core::graph_diff::SnapshotGraphView, String> {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for (prefix, size) in groups {
        let hub = format!("{prefix}_000");
        for index in 0..*size {
            let node = format!("{prefix}_{index:03}");
            nodes.push(serde_json::json!({"id": node, "pagerank": rank}));
            if index > 0 {
                edges.push(serde_json::json!({
                    "source": hub,
                    "target": node,
                    "relation": "related",
                    "directed": false,
                }));
            }
        }
    }
    ee::core::graph_diff::parse_snapshot_graph(
        id,
        version,
        "2026-12-14T00:00:00Z",
        &serde_json::json!({
            "schema": "ee.graph.snapshot.metrics.v1",
            "graphType": "memory_links",
            "nodes": nodes,
            "edges": edges,
        })
        .to_string(),
    )
}

fn rich_v2_report() -> Result<Value, String> {
    let from = persisted_communities("from", 1, &[("keep", 65), ("lost", 65)], 0.125)?;
    let to = persisted_communities("to", 2, &[("keep", 130), ("born", 65)], 0.25)?;
    serde_json::to_value(ee::core::graph_diff::diff_snapshots("memory_links", &from, &to))
        .map_err(|error| format!("serialize real graph diff: {error}"))
}

#[test]
fn graph_diff_v2_registry_export_and_detail_bounds_are_pinned() -> TestResult {
    use ee::core::graph_diff::{GRAPH_DIFF_DETAIL_CAP, GRAPH_DIFF_MOVERS_CAP, GRAPH_DIFF_SCHEMA_V2};

    let schema = load_v2_schema()?;
    let entry = public_schemas()
        .iter()
        .find(|entry| entry.id == GRAPH_DIFF_SCHEMA_V2)
        .ok_or("public schema registry missing ee.graph.diff.v2")?;
    ensure(entry.version == "2", "v2 registry version must be 2")?;
    ensure(entry.category == "graph", "v2 registry category must be graph")?;
    let exported: Value =
        serde_json::from_str(&render_schema_export_json(Some(GRAPH_DIFF_SCHEMA_V2)))
            .map_err(|error| format!("v2 registry export did not parse: {error}"))?;
    ensure(exported == schema, "v2 registry export drifted from the published schema")?;
    ensure(
        schema["properties"]["detailCap"]["const"] == GRAPH_DIFF_DETAIL_CAP,
        "structural detail cap drifted",
    )?;
    ensure(
        schema["properties"]["moversCap"]["const"] == GRAPH_DIFF_MOVERS_CAP,
        "centrality mover cap drifted",
    )?;
    for pointer in [
        "/properties/nodesAdded",
        "/properties/nodesRemoved",
        "/properties/edgesAdded",
        "/properties/edgesRemoved",
        "/properties/communities/properties/matched",
        "/properties/communities/properties/births",
        "/properties/communities/properties/deaths",
        "/properties/communities/properties/matched/items/properties/joined",
        "/properties/communities/properties/matched/items/properties/left",
        "/$defs/communityEndpoint/properties/members",
    ] {
        ensure(
            schema.pointer(pointer).and_then(|node| node.get("maxItems"))
                == Some(&serde_json::json!(GRAPH_DIFF_DETAIL_CAP)),
            format!("missing structural bound at {pointer}"),
        )?;
    }
    ensure(
        schema["properties"]["movers"]["maxItems"] == GRAPH_DIFF_MOVERS_CAP,
        "mover array must have its separate bound",
    )?;
    let golden: Value = serde_json::from_str(include_str!(
        "../fixtures/golden/schema/schema_list_json.golden"
    ))
    .map_err(|error| format!("schema-list golden did not parse: {error}"))?;
    ensure(
        golden["data"]["schemas"]
            .as_array()
            .ok_or("schema-list golden missing schemas")?
            .iter()
            .filter(|entry| entry["id"] == GRAPH_DIFF_SCHEMA_V2 && entry["version"] == "2")
            .count()
            == 1,
        "schema-list golden must contain exactly one v2 entry",
    )
}

#[test]
fn graph_diff_v2_real_reports_validate_with_all_community_shapes() -> TestResult {
    use ee::core::graph_diff::diff_snapshots;
    use ee::testing::validate_json_schema_instance;

    let schema = load_v2_schema()?;
    let empty = persisted_communities("empty", 1, &[], 0.125)?;
    let small = persisted_communities("small", 2, &[("keep", 65)], 0.125)?;
    let large = persisted_communities("large", 3, &[("keep", 130)], 0.25)?;
    for (from, to) in [
        (&empty, &empty),
        (&small, &small),
        (&empty, &small),
        (&small, &empty),
        (&small, &large),
        (&large, &small),
    ] {
        let emitted = serde_json::to_value(diff_snapshots("memory_links", from, to))
            .map_err(|error| format!("serialize graph diff: {error}"))?;
        validate_json_schema_instance(&emitted, &schema)?;
    }
    let rich = rich_v2_report()?;
    validate_json_schema_instance(&rich, &schema)?;
    ensure(rich["summary"]["centralityMovers"] == 65, "full mover count was clipped")?;
    ensure(rich["movers"].as_array().unwrap().len() == 10, "mover details escaped cap")?;
    ensure(
        rich["communities"]["matched"][0]["joinedCount"] == 65
            && rich["communities"]["matched"][0]["joinedTruncated"] == true
            && rich["communities"]["births"][0]["membersTruncated"] == true
            && rich["communities"]["deaths"][0]["membersTruncated"] == true,
        "real community clipping metadata is missing",
    )
}

#[test]
fn graph_diff_v2_schema_rejects_missing_or_malformed_truncation_metadata() -> TestResult {
    use ee::testing::validate_json_schema_instance;

    let schema = load_v2_schema()?;
    let valid = rich_v2_report()?;
    validate_json_schema_instance(&valid, &schema)?;
    for pointer in [
        "/moversCap",
        "/truncated/communitiesMatched",
        "/truncated/communityBirths",
        "/truncated/communityDeaths",
        "/truncated/communityMembers",
        "/truncated/centralityMovers",
        "/communities/matched/0/joinedCount",
        "/communities/matched/0/leftCount",
        "/communities/matched/0/joinedTruncated",
        "/communities/matched/0/leftTruncated",
        "/communities/births/0/membersTruncated",
        "/communities/deaths/0/membersTruncated",
    ] {
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let mut missing = valid.clone();
        missing
            .pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("fixture missing parent at {parent}"))?
            .remove(key);
        ensure(
            validate_json_schema_instance(&missing, &schema).is_err(),
            format!("schema accepted missing {pointer}"),
        )?;
        let mut malformed = valid.clone();
        *malformed.pointer_mut(pointer).unwrap() = Value::Null;
        ensure(
            validate_json_schema_instance(&malformed, &schema).is_err(),
            format!("schema accepted null {pointer}"),
        )?;
    }
    for (pointer, bad_value) in [
        ("/schema", serde_json::json!("ee.graph.diff.v1")),
        ("/detailCap", serde_json::json!(65)),
        ("/moversCap", serde_json::json!(11)),
        ("/summary/communityBirths", serde_json::json!(-1)),
        ("/summary/centralityMovers", serde_json::json!(-1)),
        ("/communities/matched/0/joinedCount", serde_json::json!(-1)),
        ("/communities/matched/0/leftCount", serde_json::json!(-1)),
        ("/communities/births/0/size", serde_json::json!(-1)),
    ] {
        let mut malformed = valid.clone();
        *malformed.pointer_mut(pointer).unwrap() = bad_value;
        ensure(
            validate_json_schema_instance(&malformed, &schema).is_err(),
            format!("schema accepted invalid {pointer}"),
        )?;
    }
    Ok(())
}

#[test]
fn graph_diff_v2_schema_rejects_oversized_detail_arrays() -> TestResult {
    use ee::testing::validate_json_schema_instance;

    let schema = load_v2_schema()?;
    let valid = rich_v2_report()?;
    for (pointer, cap) in [
        ("/nodesAdded", 64),
        ("/nodesRemoved", 64),
        ("/edgesAdded", 64),
        ("/edgesRemoved", 64),
        ("/communities/matched", 64),
        ("/communities/births", 64),
        ("/communities/deaths", 64),
        ("/communities/matched/0/joined", 64),
        ("/communities/matched/0/left", 64),
        ("/communities/births/0/members", 64),
        ("/communities/deaths/0/members", 64),
        ("/movers", 10),
    ] {
        let mut oversized = valid.clone();
        let entries = oversized
            .pointer_mut(pointer)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("fixture missing array at {pointer}"))?;
        let sample = entries.first().cloned().unwrap_or_else(|| serde_json::json!("member"));
        *entries = vec![sample; cap + 1];
        ensure(
            validate_json_schema_instance(&oversized, &schema).is_err(),
            format!("schema accepted oversized {pointer}"),
        )?;
    }
    Ok(())
}
