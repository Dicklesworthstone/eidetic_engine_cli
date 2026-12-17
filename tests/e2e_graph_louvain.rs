//! bd-1g164: real-binary pin test for `ee graph louvain`.
//!
//! Mirrors the runtime shape of `graph_neighborhood_smoke.rs` and the
//! sibling pin tests for pagerank (bd-2wr4f), betweenness (bd-2r363),
//! hits (bd-177gh), path (bd-3vf6j), and centrality (bd-1duvm), but
//! exercises CLI angles unique to louvain:
//!
//! * three louvain-specific usage errors from
//!   `validate_graph_louvain_args` (resolution, threshold, max-level)
//!   layered on top of the shared `validate_graph_read_options`
//!   surfaces (min-weight, min-confidence, limit).
//! * empty workspace returns `status=computed` with `communityCount=0`
//!   and an empty `communities` array under the
//!   `ee.graph.algorithm.v1` envelope and `command="graph louvain"`.
//! * two disjoint two-node components (a -> b and c -> d) yield two
//!   communities of size 2 each, with community ids `community_0001`
//!   / `community_0002`, communities sorted by descending size then
//!   ascending first-node id, and intra-community nodes sorted
//!   alphabetically.
//! * `--seed 42` produces byte-identical output across repeated runs
//!   (deterministic replay contract).

#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use ee::db::{CreateMemoryLinkInput, DbConnection, MemoryLinkRelation, MemoryLinkSource};
use serde_json::Value;

type TestResult = Result<(), String>;

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn run_ee(args: &[&str]) -> Result<Output, String> {
    let iso_root =
        std::env::temp_dir().join(format!("ee-graph-louvain-iso-{}", std::process::id()));
    crate::isolated_ee::isolated_ee_command(&iso_root)?
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

fn unique_workspace(prefix: &str) -> Result<PathBuf, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("clock moved backwards: {error}"))?
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("ee-graph-louvain-pin")
        .join(format!("{prefix}-{}-{now}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(dir)
}

fn init_workspace(workspace_arg: &str) -> TestResult {
    let init = run_ee(&["--workspace", workspace_arg, "--json", "init"])?;
    ensure(
        init.status.success(),
        format!(
            "ee init must succeed; stderr: {}",
            String::from_utf8_lossy(&init.stderr)
        ),
    )
}

fn remember(workspace_arg: &str, content: &str) -> Result<String, String> {
    let output = run_ee(&[
        "--workspace",
        workspace_arg,
        "--json",
        "remember",
        "--level",
        "semantic",
        "--kind",
        "fact",
        content,
    ])?;
    if !output.status.success() {
        return Err(format!(
            "remember failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let parsed: Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    parsed["data"]["public_id"]
        .as_str()
        .or_else(|| parsed["data"]["memory_id"].as_str())
        .or_else(|| parsed["data"]["id"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("remember response missing memory id: {}", parsed))
}

fn insert_link(database_path: &std::path::Path, link_id: &str, src: &str, dst: &str) -> TestResult {
    insert_link_with_weight(database_path, link_id, src, dst, 0.9)
}

fn insert_link_with_weight(
    database_path: &std::path::Path,
    link_id: &str,
    src: &str,
    dst: &str,
    weight: f32,
) -> TestResult {
    let connection = DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
    connection
        .insert_memory_link(
            link_id,
            &CreateMemoryLinkInput {
                src_memory_id: src.to_owned(),
                dst_memory_id: dst.to_owned(),
                relation: MemoryLinkRelation::Supports,
                weight,
                confidence: 0.85,
                directed: true,
                evidence_count: 1,
                last_reinforced_at: Some("2026-05-01T00:00:00Z".to_string()),
                source: MemoryLinkSource::Human,
                created_by: Some("e2e-graph-louvain-pin".to_string()),
                metadata_json: None,
            },
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn run_graph_louvain(workspace_arg: &str, extra: &[&str]) -> Result<(Output, Value), String> {
    let mut args: Vec<&str> = vec!["--workspace", workspace_arg, "--json", "graph", "louvain"];
    args.extend_from_slice(extra);
    let output = run_ee(&args)?;
    let parsed: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("graph louvain stdout must be JSON: {error}"))?;
    Ok((output, parsed))
}

fn assert_envelope_shape(data: &Value) -> TestResult {
    ensure(
        data["schema"].as_str() == Some("ee.graph.algorithm.v1"),
        format!("schema must be ee.graph.algorithm.v1; got {data}"),
    )?;
    ensure(
        data["command"].as_str() == Some("graph louvain"),
        format!("command must be graph louvain; got {data}"),
    )?;
    ensure(
        data["status"].as_str() == Some("computed"),
        format!("status must be computed; got {data}"),
    )?;
    ensure(
        data["graph"].is_object(),
        format!("graph block must be present; got {data}"),
    )?;
    ensure(
        data["graph"]["nodeCount"].is_u64(),
        format!("graph.nodeCount must be numeric; got {data}"),
    )?;
    ensure(
        data["graph"]["edgeCount"].is_u64(),
        format!("graph.edgeCount must be numeric; got {data}"),
    )?;
    ensure(
        data["communities"].is_array(),
        format!("communities must be an array; got {data}"),
    )?;
    ensure(
        data["communityCount"].is_u64(),
        format!("communityCount must be numeric; got {data}"),
    )?;
    ensure(
        data["limited"].is_boolean(),
        format!("limited must be boolean; got {data}"),
    )?;
    Ok(())
}

fn assert_usage_error(parsed: &Value, message_needles: &[&str], repair_needle: &str) -> TestResult {
    let error = &parsed["error"];
    ensure(
        error.is_object(),
        format!("response must include an error object; got {parsed}"),
    )?;
    let message = error["message"].as_str().unwrap_or_default();
    for needle in message_needles {
        ensure(
            message.contains(needle),
            format!("usage message must contain {needle:?}; got {message}"),
        )?;
    }
    let repair = error["repair"].as_str().unwrap_or_default();
    ensure(
        repair.contains(repair_needle),
        format!("usage repair must contain {repair_needle:?}; got {repair}"),
    )?;
    Ok(())
}

fn seed_two_disjoint_components()
-> Result<(PathBuf, String, String, String, String, String), String> {
    let workspace = unique_workspace("disjoint")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;
    let a = remember(&workspace_arg, "Pin-test louvain component A node 1.")?;
    let b = remember(&workspace_arg, "Pin-test louvain component A node 2.")?;
    let c = remember(&workspace_arg, "Pin-test louvain component B node 1.")?;
    let d = remember(&workspace_arg, "Pin-test louvain component B node 2.")?;
    let database_path = workspace.join(".ee").join("ee.db");
    insert_link(&database_path, "link_00000000000000000000000001", &a, &b)?;
    insert_link(&database_path, "link_00000000000000000000000002", &c, &d)?;
    Ok((workspace, workspace_arg, a, b, c, d))
}

#[test]
fn graph_louvain_rejects_negative_resolution_with_usage_error() -> TestResult {
    let workspace = unique_workspace("usage-resolution")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &["--resolution=-1.0"])?;
    ensure(
        !output.status.success(),
        format!(
            "graph louvain --resolution -1.0 must fail; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ),
    )?;
    assert_usage_error(
        &parsed,
        &["--resolution must be a finite positive value"],
        "Use a value like 1.0.",
    )
}

#[test]
fn graph_louvain_rejects_negative_threshold_with_usage_error() -> TestResult {
    let workspace = unique_workspace("usage-threshold")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &["--threshold=-1.0"])?;
    ensure(
        !output.status.success(),
        format!(
            "graph louvain --threshold -1.0 must fail; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ),
    )?;
    assert_usage_error(
        &parsed,
        &["--threshold must be a finite non-negative value"],
        "Use a value like 1e-7.",
    )
}

#[test]
fn graph_louvain_rejects_zero_max_level_with_usage_error() -> TestResult {
    let workspace = unique_workspace("usage-max-level")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &["--max-level", "0"])?;
    ensure(
        !output.status.success(),
        format!(
            "graph louvain --max-level 0 must fail; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ),
    )?;
    assert_usage_error(
        &parsed,
        &["--max-level must be greater than zero"],
        "Omit --max-level or pass a positive value.",
    )
}

#[test]
fn graph_louvain_rejects_min_weight_out_of_range_with_usage_error() -> TestResult {
    let workspace = unique_workspace("usage-min-weight")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &["--min-weight", "2.0"])?;
    ensure(
        !output.status.success(),
        format!(
            "graph louvain --min-weight 2.0 must fail; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ),
    )?;
    assert_usage_error(
        &parsed,
        &["--min-weight", "finite value in [0.0, 1.0]"],
        "--min-weight",
    )
}

#[test]
fn graph_louvain_returns_empty_communities_on_fresh_workspace() -> TestResult {
    let workspace = unique_workspace("empty")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &[])?;
    ensure(
        output.status.success(),
        format!(
            "graph louvain on a fresh workspace must exit zero; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    ensure(
        parsed["schema"].as_str() == Some("ee.response.v2"),
        format!("envelope schema must be ee.response.v2; got {parsed}"),
    )?;
    ensure(
        parsed["success"] == Value::Bool(true),
        format!("success must be true; got {parsed}"),
    )?;
    let data = &parsed["data"];
    assert_envelope_shape(data)?;
    ensure(
        data["graph"]["nodeCount"].as_u64() == Some(0),
        format!("nodeCount must be 0 with no links; got {data}"),
    )?;
    ensure(
        data["graph"]["edgeCount"].as_u64() == Some(0),
        format!("edgeCount must be 0 with no links; got {data}"),
    )?;
    ensure(
        data["communityCount"].as_u64() == Some(0),
        format!("communityCount must be 0 with no links; got {data}"),
    )?;
    ensure(
        data["communities"].as_array().map(Vec::len) == Some(0),
        format!("communities must be empty with no links; got {data}"),
    )?;
    ensure(
        data["limited"] == Value::Bool(false),
        format!("limited must be false with no links; got {data}"),
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    ensure(
        stdout.lines().filter(|line| !line.is_empty()).count() == 1,
        format!("--json stdout must be a single line; got {stdout}"),
    )?;
    Ok(())
}

#[test]
fn graph_louvain_splits_disjoint_components_into_separate_communities() -> TestResult {
    let (_workspace, workspace_arg, a, b, c, d) = seed_two_disjoint_components()?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &[])?;
    ensure(
        output.status.success(),
        format!(
            "graph louvain on disjoint components must succeed; stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let data = &parsed["data"];
    assert_envelope_shape(data)?;
    ensure(
        data["graph"]["nodeCount"].as_u64() == Some(4),
        format!("nodeCount must reflect four seeded nodes; got {data}"),
    )?;
    ensure(
        data["graph"]["edgeCount"].as_u64() == Some(2),
        format!("edgeCount must reflect two seeded edges; got {data}"),
    )?;
    let communities = data["communities"]
        .as_array()
        .ok_or_else(|| format!("communities must be an array; got {data}"))?;
    ensure(
        communities.len() == 2,
        format!("two disjoint components must yield exactly two communities; got {communities:?}"),
    )?;
    ensure(
        data["communityCount"].as_u64() == Some(2),
        format!("communityCount must reflect two communities; got {data}"),
    )?;

    // Each community has size 2 and carries one src+dst pair. Verify
    // exactly: union of communities == {a,b,c,d}; intersection of
    // communities == empty; one community contains {a,b} and the
    // other contains {c,d}.
    let mut expected_pair_ab = BTreeSet::new();
    expected_pair_ab.insert(a.clone());
    expected_pair_ab.insert(b.clone());
    let mut expected_pair_cd = BTreeSet::new();
    expected_pair_cd.insert(c.clone());
    expected_pair_cd.insert(d.clone());

    let mut observed_pairs: Vec<BTreeSet<String>> = Vec::new();
    for (index, community) in communities.iter().enumerate() {
        let expected_id = format!("community_{:04}", index + 1);
        ensure(
            community["communityId"].as_str() == Some(expected_id.as_str()),
            format!("community[{index}].communityId must be {expected_id}; got {community}"),
        )?;
        ensure(
            community["size"].as_u64() == Some(2),
            format!("community[{index}].size must be 2; got {community}"),
        )?;
        let nodes = community["nodes"]
            .as_array()
            .ok_or_else(|| format!("community[{index}].nodes must be an array; got {community}"))?;
        ensure(
            nodes.len() == 2,
            format!("community[{index}] must contain two nodes; got {nodes:?}"),
        )?;
        // Intra-community nodes must be sorted alphabetically.
        let node_strings: Vec<String> = nodes
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let mut sorted_check = node_strings.clone();
        sorted_check.sort();
        ensure(
            node_strings == sorted_check,
            format!("community[{index}] nodes must be sorted ascending; got {node_strings:?}"),
        )?;
        observed_pairs.push(node_strings.into_iter().collect());
    }

    ensure(
        observed_pairs.contains(&expected_pair_ab),
        format!("communities must include the {{a={a}, b={b}}} component; got {observed_pairs:?}"),
    )?;
    ensure(
        observed_pairs.contains(&expected_pair_cd),
        format!("communities must include the {{c={c}, d={d}}} component; got {observed_pairs:?}"),
    )?;
    Ok(())
}

#[test]
fn graph_louvain_seeded_runs_are_byte_deterministic() -> TestResult {
    let (_workspace, workspace_arg, _a, _b, _c, _d) = seed_two_disjoint_components()?;

    let first = run_graph_louvain(&workspace_arg, &["--seed", "42"])?.0;
    let second = run_graph_louvain(&workspace_arg, &["--seed", "42"])?.0;
    ensure(
        first.status.success() && second.status.success(),
        "both seeded runs must succeed".to_string(),
    )?;
    let first_stdout = String::from_utf8_lossy(&first.stdout).into_owned();
    let second_stdout = String::from_utf8_lossy(&second.stdout).into_owned();
    ensure(
        first_stdout == second_stdout,
        format!(
            "louvain --seed 42 stdout must be byte-deterministic across runs; first={first_stdout:?} second={second_stdout:?}"
        ),
    )?;
    Ok(())
}

#[test]
fn graph_louvain_declines_zero_weight_workspace_with_singletons_and_degraded_envelope() -> TestResult
{
    let workspace = unique_workspace("declined-zero-weight")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let a = remember(&workspace_arg, "Declined louvain zero-weight node A.")?;
    let b = remember(&workspace_arg, "Declined louvain zero-weight node B.")?;
    let c = remember(&workspace_arg, "Declined louvain zero-weight node C.")?;
    let d = remember(&workspace_arg, "Declined louvain zero-weight node D.")?;
    let database_path = workspace.join(".ee").join("ee.db");
    insert_link_with_weight(
        &database_path,
        "link_00000000000000000000000011",
        &a,
        &b,
        0.0,
    )?;
    insert_link_with_weight(
        &database_path,
        "link_00000000000000000000000012",
        &c,
        &d,
        0.0,
    )?;

    let (output, parsed) = run_graph_louvain(&workspace_arg, &["--seed", "0"])?;
    ensure(
        output.status.success(),
        format!(
            "graph louvain on zero-weight workspace failed: {} (code {:?})\nstdout={}\nstderr={}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    ensure(
        parsed["schema"].as_str() == Some("ee.response.v2"),
        format!("envelope schema must be ee.response.v2; got {parsed}"),
    )?;
    ensure(
        parsed["success"] == Value::Bool(true),
        format!("success must be true; got {parsed}"),
    )?;

    let data = &parsed["data"];
    ensure(
        data["command"].as_str() == Some("graph louvain"),
        format!("command must be graph louvain; got {data}"),
    )?;
    ensure(
        data["status"].as_str() == Some("declined"),
        format!("zero-weight workspace must report status=declined; got {data}"),
    )?;
    ensure(
        data["graph"]["nodeCount"].as_u64() == Some(4),
        format!("nodeCount must be 4; got {data}"),
    )?;
    ensure(
        data["graph"]["edgeCount"].as_u64() == Some(2),
        format!("edgeCount must be 2; got {data}"),
    )?;
    ensure(
        data["communityCount"].as_u64() == Some(4),
        format!("declined partition must report 4 singleton communities; got {data}"),
    )?;

    let communities = data["communities"]
        .as_array()
        .ok_or_else(|| format!("communities must be an array; got {data}"))?;
    ensure(
        communities.len() == 4,
        format!(
            "expected 4 singleton communities, got {}",
            communities.len()
        ),
    )?;
    let mut seen = BTreeSet::new();
    for community in communities {
        ensure(
            community["size"].as_u64() == Some(1),
            format!("declined community must be a singleton; got {community}"),
        )?;
        let nodes = community["nodes"]
            .as_array()
            .ok_or_else(|| format!("community.nodes must be an array; got {community}"))?;
        ensure(
            nodes.len() == 1,
            format!("declined community must contain 1 node; got {nodes:?}"),
        )?;
        let id = nodes[0]
            .as_str()
            .ok_or_else(|| format!("node id must be a string; got {nodes:?}"))?;
        seen.insert(id.to_owned());
    }
    let expected: BTreeSet<String> = [a, b, c, d].into_iter().collect();
    ensure(
        seen == expected,
        format!(
            "singleton communities must cover all 4 nodes; got {seen:?}, expected {expected:?}"
        ),
    )?;

    // Both data.degraded and top-level envelope degraded must carry graph_louvain_declined.
    let expected_code = ee::models::degradation::GRAPH_LOUVAIN_DECLINED_CODE;
    ensure(
        data["degraded"].as_array().is_some_and(|entries| {
            entries.len() == 1 && entries[0]["code"].as_str() == Some(expected_code)
        }),
        format!(
            "data.degraded must name {expected_code}; got {}",
            data["degraded"]
        ),
    )?;
    ensure(
        parsed["degraded"].as_array().is_some_and(|entries| {
            entries.len() == 1 && entries[0]["code"].as_str() == Some(expected_code)
        }),
        format!(
            "top-level degraded must lift {expected_code}; got {}",
            parsed["degraded"]
        ),
    )?;

    // Repeated invocation with the same seed is byte-identical.
    let (second_output, _) = run_graph_louvain(&workspace_arg, &["--seed", "0"])?;
    ensure(
        second_output.status.success(),
        format!(
            "second declined run failed: {} (code {:?})\nstdout={}\nstderr={}",
            second_output.status,
            second_output.status.code(),
            String::from_utf8_lossy(&second_output.stdout),
            String::from_utf8_lossy(&second_output.stderr)
        ),
    )?;
    ensure(
        output.stdout == second_output.stdout,
        "declined graph louvain output must be byte-deterministic across repeated runs",
    )?;
    Ok(())
}
