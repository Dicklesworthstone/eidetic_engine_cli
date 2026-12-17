//! NetworkX differential tests for FrankenNetworkX graph algorithms.
//!
//! The heavyweight Python dependency is deliberately behind the
//! `differential-networkx` feature so ordinary local-first `ee` builds and test
//! runs keep working without Python packages. Nightly CI and explicit RCH runs
//! enable the feature and compare fnx top-K node rankings against NetworkX on a
//! deterministic 100-node fixture.

#![cfg(feature = "graph")]

use ee::graph::health::louvain_partition;
#[cfg(feature = "differential-networkx")]
use ee::graph::ppr::{
    PersonalizedPageRankPolicy, compute_personalized_pagerank_result_with_policy,
};
#[cfg(feature = "differential-networkx")]
use fnx_algorithms::{
    CentralityScore, degree_centrality_directed, in_degree_centrality, out_degree_centrality,
};
#[cfg(feature = "differential-networkx")]
use fnx_classes::digraph::DiGraph;
use fnx_classes::{AttrMap, Graph};
use fnx_runtime::{CgseValue, CompatibilityMode};
#[cfg(feature = "differential-networkx")]
use serde::Deserialize;
#[cfg(feature = "differential-networkx")]
use serde::de::DeserializeOwned;
#[cfg(feature = "differential-networkx")]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
#[cfg(feature = "differential-networkx")]
use std::io::Write;
#[cfg(feature = "differential-networkx")]
use std::process::{Command, Stdio};

type TestResult<T = ()> = Result<T, String>;

const NETWORKX_PYTHON_ENV: &str = "EE_NETWORKX_PYTHON";

fn resolve_networkx_python_from(override_value: Option<&str>) -> TestResult<String> {
    match override_value {
        None => Ok("python3".to_owned()),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err(format!(
                    "{NETWORKX_PYTHON_ENV} is set but empty; pass a Python interpreter path with networkx installed or unset it to use python3"
                ))
            } else {
                Ok(trimmed.to_owned())
            }
        }
    }
}

#[cfg(feature = "differential-networkx")]
fn resolve_networkx_python_env() -> TestResult<String> {
    match std::env::var(NETWORKX_PYTHON_ENV) {
        Ok(raw) => resolve_networkx_python_from(Some(&raw)),
        Err(std::env::VarError::NotPresent) => resolve_networkx_python_from(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!(
            "{NETWORKX_PYTHON_ENV} is set to a non-UTF-8 path; pass a valid UTF-8 Python interpreter path with networkx installed or unset it to use python3"
        )),
    }
}

#[test]
fn networkx_python_override_resolution_fails_closed_on_empty_value() -> TestResult {
    let default_py = resolve_networkx_python_from(None)?;
    if default_py != "python3" {
        return Err(format!("expected python3 fallback, got `{default_py}`"));
    }
    let explicit = resolve_networkx_python_from(Some("  /tmp/nx-venv/bin/python  "))?;
    if explicit != "/tmp/nx-venv/bin/python" {
        return Err(format!(
            "expected trimmed explicit interpreter path, got `{explicit}`"
        ));
    }
    for blank in ["", "   "] {
        let Err(message) = resolve_networkx_python_from(Some(blank)) else {
            return Err(format!(
                "blank {NETWORKX_PYTHON_ENV} value `{blank}` must fail closed"
            ));
        };
        if !message.contains(NETWORKX_PYTHON_ENV) {
            return Err(format!(
                "blank override error should name {NETWORKX_PYTHON_ENV}, got `{message}`"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fixture {
    nodes: Vec<String>,
    edges: Vec<(String, String)>,
}

fn networkx_fixture() -> Fixture {
    let nodes = (0..100)
        .map(|index| format!("n{index:03}"))
        .collect::<Vec<_>>();
    let mut edges = Vec::new();

    for index in 3..100 {
        edges.push((format!("n{index:03}"), "n000".to_owned()));
        edges.push(("n000".to_owned(), format!("n{index:03}")));
    }
    for index in 10..95 {
        edges.push((format!("n{index:03}"), "n001".to_owned()));
    }
    for index in 10..85 {
        edges.push(("n001".to_owned(), format!("n{index:03}")));
    }
    for index in 20..88 {
        edges.push((format!("n{index:03}"), "n002".to_owned()));
    }
    for index in 20..78 {
        edges.push(("n002".to_owned(), format!("n{index:03}")));
    }

    for index in 3..99 {
        edges.push((format!("n{index:03}"), format!("n{:03}", index + 1)));
    }
    for index in (3..96).step_by(3) {
        edges.push((format!("n{index:03}"), format!("n{:03}", index + 3)));
    }

    edges.sort();
    edges.dedup();
    Fixture { nodes, edges }
}

#[test]
fn networkx_fixture_contract_is_stable() -> TestResult {
    let fixture = networkx_fixture();
    if fixture.nodes.len() != 100 {
        return Err(format!(
            "NetworkX differential fixture must have exactly 100 nodes, got {}",
            fixture.nodes.len()
        ));
    }
    if fixture.edges.len() < 300 {
        return Err(format!(
            "NetworkX differential fixture should be dense enough to exercise ranking ties, got {} edges",
            fixture.edges.len()
        ));
    }
    if fixture
        .edges
        .iter()
        .any(|(source, target)| source == target)
    {
        return Err("NetworkX differential fixture must not contain self-loops".to_owned());
    }
    Ok(())
}

#[cfg(feature = "differential-networkx")]
#[derive(Debug, Deserialize)]
struct NetworkxReport {
    degree: Vec<RankedNode>,
    in_degree: Vec<RankedNode>,
    out_degree: Vec<RankedNode>,
}

#[cfg(feature = "differential-networkx")]
#[derive(Debug, Deserialize)]
struct RankedNode {
    node: String,
    score: f64,
}

#[cfg(feature = "differential-networkx")]
fn build_fnx_graph(fixture: &Fixture) -> TestResult<DiGraph> {
    let mut graph = DiGraph::strict();
    for node in &fixture.nodes {
        graph.add_node(node.as_str());
    }
    for (source, target) in &fixture.edges {
        graph
            .add_edge(source.as_str(), target.as_str())
            .map_err(|error| format!("failed to add fixture edge {source}->{target}: {error}"))?;
    }
    Ok(graph)
}

#[cfg(feature = "differential-networkx")]
fn networkx_centrality_report(fixture: &Fixture) -> TestResult<NetworkxReport> {
    let payload = serde_json::json!({
        "nodes": &fixture.nodes,
        "edges": &fixture.edges,
    });
    let script = r#"
import json
import sys

try:
    import networkx as nx
except Exception as exc:
    raise SystemExit(f"python networkx import failed: {exc}")

payload = json.load(sys.stdin)
graph = nx.DiGraph()
graph.add_nodes_from(payload["nodes"])
graph.add_edges_from(payload["edges"])

def top_scores(mapping):
    return [
        {"node": node, "score": score}
        for node, score in sorted(mapping.items(), key=lambda item: (-item[1], item[0]))[:10]
    ]

print(json.dumps({
    "degree": top_scores(nx.degree_centrality(graph)),
    "in_degree": top_scores(nx.in_degree_centrality(graph)),
    "out_degree": top_scores(nx.out_degree_centrality(graph)),
}, sort_keys=True))
"#;
    run_networkx(script, &payload)
}

/// Runs a NetworkX `script` under `EE_NETWORKX_PYTHON` (or `python3`) with
/// `payload` on stdin and parses its stdout. Fails closed when the interpreter
/// or `networkx` module is absent; never skips.
#[cfg(feature = "differential-networkx")]
fn run_networkx<T: DeserializeOwned>(script: &str, payload: &serde_json::Value) -> TestResult<T> {
    let python = resolve_networkx_python_env()?;
    let mut child = Command::new(&python)
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            format!("failed to spawn `{python}` for NetworkX differential: {error}")
        })?;
    child
        .stdin
        .take()
        .ok_or_else(|| format!("failed to open `{python}` stdin"))?
        .write_all(payload.to_string().as_bytes())
        .map_err(|error| format!("failed to write NetworkX fixture JSON: {error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("failed to wait for NetworkX differential: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "NetworkX differential command (`{python}`) failed with status {:?}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("NetworkX differential stdout was not JSON: {error}"))
}

#[cfg(feature = "differential-networkx")]
fn top_scores(mut scores: Vec<CentralityScore>) -> Vec<RankedNode> {
    scores.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.node.cmp(&right.node))
    });
    scores
        .into_iter()
        .take(10)
        .map(|score| RankedNode {
            node: score.node,
            score: score.score,
        })
        .collect()
}

#[cfg(feature = "differential-networkx")]
fn top_ids(scores: &[RankedNode], limit: usize) -> Vec<String> {
    scores
        .iter()
        .take(limit)
        .map(|score| score.node.clone())
        .collect()
}

#[cfg(feature = "differential-networkx")]
fn top10_rank_correlation(fnx: &[RankedNode], networkx: &[RankedNode]) -> f64 {
    let mut sum_squared_delta = 0.0;
    let mut count = 0.0;
    for (fnx_rank, fnx_node) in top_ids(fnx, 10).iter().enumerate() {
        if let Some(networkx_rank) = top_ids(networkx, 10)
            .iter()
            .position(|networkx_node| networkx_node == fnx_node)
        {
            let delta = fnx_rank as f64 - networkx_rank as f64;
            sum_squared_delta += delta * delta;
            count += 1.0;
        }
    }
    if count < 2.0 {
        return 0.0;
    }
    1.0 - (6.0 * sum_squared_delta) / (count * (count * count - 1.0))
}

#[cfg(feature = "differential-networkx")]
fn assert_top3_match(
    algorithm: &str,
    fnx_scores: &[RankedNode],
    networkx_scores: &[RankedNode],
) -> TestResult {
    let fnx_top3 = top_ids(fnx_scores, 3);
    let networkx_top3 = top_ids(networkx_scores, 3);
    let matching = fnx_top3
        .iter()
        .filter(|node| networkx_top3.contains(node))
        .count();
    let rank_correlation = top10_rank_correlation(fnx_scores, networkx_scores);
    let fnx_bad_score = fnx_scores
        .iter()
        .find(|score| !score.score.is_finite())
        .map(|score| format!("{}={}", score.node, score.score));
    let networkx_bad_score = networkx_scores
        .iter()
        .find(|score| !score.score.is_finite())
        .map(|score| format!("{}={}", score.node, score.score));
    if let Some(bad_score) = fnx_bad_score {
        return Err(format!(
            "fnx {algorithm} emitted a non-finite top-K score: {bad_score}"
        ));
    }
    if let Some(bad_score) = networkx_bad_score {
        return Err(format!(
            "NetworkX {algorithm} emitted a non-finite top-K score: {bad_score}"
        ));
    }
    println!(
        "networkx_differential algorithm={algorithm} fnx_top3={fnx_top3:?} networkx_top3={networkx_top3:?} top10_spearman={rank_correlation:.6}"
    );
    if fnx_top3 == networkx_top3 {
        return Ok(());
    }
    Err(format!(
        "CGSE-witness-divergence: {algorithm} top-3 IDs diverged; fnx={fnx_top3:?} networkx={networkx_top3:?} shared_ids={matching} top10_spearman={rank_correlation:.6}"
    ))
}

#[cfg(feature = "differential-networkx")]
#[test]
fn fnx_centrality_topk_matches_networkx_on_fixed_fixture() -> TestResult {
    let fixture = networkx_fixture();
    let graph = build_fnx_graph(&fixture)?;
    let networkx = networkx_centrality_report(&fixture)?;

    let fnx_degree = top_scores(degree_centrality_directed(&graph).scores);
    let fnx_in_degree = top_scores(in_degree_centrality(&graph));
    let fnx_out_degree = top_scores(out_degree_centrality(&graph));

    assert_top3_match("degree_centrality_directed", &fnx_degree, &networkx.degree)?;
    assert_top3_match("in_degree_centrality", &fnx_in_degree, &networkx.in_degree)?;
    assert_top3_match(
        "out_degree_centrality",
        &fnx_out_degree,
        &networkx.out_degree,
    )?;

    Ok(())
}

/// Seeds for the weighted personalized PageRank differential, unequal so the
/// personalization's normalization is exercised as well.
#[cfg(feature = "differential-networkx")]
const PPR_SEEDS: [(&str, f64); 2] = [("n005", 2.0), ("n040", 1.0)];

/// Edge weights cycle 0.5, 1.0, 1.5, 2.0 over the fixture's sorted edges.
#[cfg(feature = "differential-networkx")]
fn ppr_fixture_weight(edge_index: usize) -> f64 {
    0.5 * (1 + edge_index % 4) as f64
}

/// The fixture as memory links ee's PPR reads: `supports` (relation weight
/// 1.0) at confidence 1.0, so ee's ranking weight is exactly the stored weight
/// and NetworkX can be handed the same weighted graph.
#[cfg(feature = "differential-networkx")]
fn build_weighted_ppr_graph(fixture: &Fixture) -> TestResult<DiGraph> {
    let mut graph = DiGraph::strict();
    for node in &fixture.nodes {
        graph.add_node(node.as_str());
    }
    for (index, (source, target)) in fixture.edges.iter().enumerate() {
        let mut attrs = AttrMap::new();
        attrs.insert(
            "relation".to_owned(),
            CgseValue::String("supports".to_owned()),
        );
        attrs.insert(
            "weight".to_owned(),
            CgseValue::Float(ppr_fixture_weight(index)),
        );
        attrs.insert("confidence".to_owned(), CgseValue::Float(1.0));
        graph
            .add_edge_with_attrs(source.as_str(), target.as_str(), attrs)
            .map_err(|error| format!("failed to add fixture edge {source}->{target}: {error}"))?;
    }
    Ok(graph)
}

#[cfg(feature = "differential-networkx")]
fn networkx_ppr_scores(
    fixture: &Fixture,
    seeds: &BTreeMap<String, f64>,
    policy: PersonalizedPageRankPolicy,
) -> TestResult<Vec<RankedNode>> {
    let weights = (0..fixture.edges.len())
        .map(ppr_fixture_weight)
        .collect::<Vec<_>>();
    let payload = serde_json::json!({
        "nodes": &fixture.nodes,
        "edges": &fixture.edges,
        "weights": weights,
        "seeds": seeds,
        "alpha": policy.alpha,
        "max_iter": policy.max_iterations,
        "tol": policy.tolerance,
    });
    // networkx 3 computes pagerank through scipy; without scipy, its pure
    // Python power iteration applies the same |V| * tol stopping rule.
    let script = r#"
import json
import sys

try:
    import networkx as nx
except Exception as exc:
    raise SystemExit(f"python networkx import failed: {exc}")

payload = json.load(sys.stdin)
graph = nx.DiGraph()
graph.add_nodes_from(payload["nodes"])
for (source, target), weight in zip(payload["edges"], payload["weights"]):
    graph.add_edge(source, target, weight=weight)
options = dict(
    alpha=payload["alpha"],
    personalization=payload["seeds"],
    max_iter=payload["max_iter"],
    tol=payload["tol"],
    weight="weight",
)
try:
    scores = nx.pagerank(graph, **options)
except ImportError:
    from networkx.algorithms.link_analysis.pagerank_alg import _pagerank_python
    scores = _pagerank_python(graph, **options)
print(json.dumps([
    {"node": node, "score": score}
    for node, score in sorted(scores.items(), key=lambda item: (-item[1], item[0]))
]))
"#;
    run_networkx(script, &payload)
}

/// bd-reality-core-convergence-1azkt.82: ee's personalized PageRank, which
/// graph::ppr computes through fnx, agrees with NetworkX's pagerank on a
/// weighted graph with weighted seeds, node by node. Both run to a tolerance
/// of 1e-12, so each lands within 1e-10 (L1) of the same fixed point and a
/// gap above 1e-8 on any node is a real divergence, not iteration noise.
#[cfg(feature = "differential-networkx")]
#[test]
fn ee_weighted_personalized_pagerank_matches_networkx_on_fixed_fixture() -> TestResult {
    const MAX_SCORE_GAP: f64 = 1.0e-8;
    let fixture = networkx_fixture();
    let graph = build_weighted_ppr_graph(&fixture)?;
    let seeds = PPR_SEEDS
        .iter()
        .map(|(node, weight)| ((*node).to_owned(), *weight))
        .collect::<BTreeMap<_, _>>();
    let policy = PersonalizedPageRankPolicy {
        alpha: 0.85,
        max_iterations: 1000,
        tolerance: 1.0e-12,
    };

    let ee = compute_personalized_pagerank_result_with_policy(&graph, &seeds, policy)
        .map_err(|error| format!("ee personalized PageRank failed: {error}"))?;
    if !ee.converged {
        return Err("ee personalized PageRank did not converge within 1000 iterations".to_owned());
    }
    let networkx = networkx_ppr_scores(&fixture, &seeds, policy)?;
    if ee.scores.len() != fixture.nodes.len() || networkx.len() != fixture.nodes.len() {
        return Err(format!(
            "both sides must score every node: ee={} networkx={} nodes={}",
            ee.scores.len(),
            networkx.len(),
            fixture.nodes.len()
        ));
    }

    let networkx_by_node = networkx
        .iter()
        .map(|score| (score.node.as_str(), score.score))
        .collect::<BTreeMap<_, _>>();
    let mut max_gap = 0.0_f64;
    let mut worst = String::new();
    for score in &ee.scores {
        let other = networkx_by_node
            .get(score.node.as_str())
            .copied()
            .ok_or_else(|| format!("NetworkX has no score for {}", score.node))?;
        let gap = (score.score - other).abs();
        if !gap.is_finite() {
            return Err(format!(
                "non-finite score for {}: ee={} networkx={other}",
                score.node, score.score
            ));
        }
        if gap > max_gap {
            max_gap = gap;
            worst = score.node.clone();
        }
    }
    println!(
        "networkx_differential algorithm=personalized_pagerank seeds={seeds:?} max_abs_gap={max_gap:.3e} worst_node={worst}"
    );
    if max_gap > MAX_SCORE_GAP {
        return Err(format!(
            "CGSE-witness-divergence: personalized_pagerank scores diverged; max_abs_gap={max_gap:.3e} at {worst} (limit {MAX_SCORE_GAP:.0e})"
        ));
    }
    assert_top3_match("personalized_pagerank", &top_scores(ee.scores), &networkx)
}

// ---------------------------------------------------------------------------
// Louvain upstream NetworkX differential parity (valid, empty, edgeless,
// declined, and weighted-boundary inputs).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum LouvainEdgeWeight {
    Unweighted,
    Float(f64),
    Int(i64),
    Text(&'static str),
}

#[derive(Debug, Clone)]
struct LouvainFixture {
    name: &'static str,
    nodes: Vec<String>,
    edges: Vec<(String, String, LouvainEdgeWeight)>,
}

fn louvain_two_cliques_fixture(
    name: &'static str,
    core: LouvainEdgeWeight,
    bridge: LouvainEdgeWeight,
) -> LouvainFixture {
    LouvainFixture {
        name,
        nodes: ["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        edges: vec![
            ("a".to_owned(), "b".to_owned(), core.clone()),
            ("b".to_owned(), "c".to_owned(), core.clone()),
            ("a".to_owned(), "c".to_owned(), core.clone()),
            ("c".to_owned(), "d".to_owned(), bridge),
            ("d".to_owned(), "e".to_owned(), core.clone()),
            ("e".to_owned(), "f".to_owned(), core.clone()),
            ("d".to_owned(), "f".to_owned(), core),
        ],
    }
}

fn louvain_disconnected_fixture() -> LouvainFixture {
    LouvainFixture {
        name: "disconnected_three_components",
        nodes: [
            "c1_a", "c1_b", "c1_c", "c2_a", "c2_b", "c2_c", "c3_a", "c3_b",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        edges: vec![
            (
                "c1_a".to_owned(),
                "c1_b".to_owned(),
                LouvainEdgeWeight::Float(2.5),
            ),
            (
                "c1_b".to_owned(),
                "c1_c".to_owned(),
                LouvainEdgeWeight::Float(2.5),
            ),
            (
                "c1_a".to_owned(),
                "c1_c".to_owned(),
                LouvainEdgeWeight::Float(2.5),
            ),
            (
                "c2_a".to_owned(),
                "c2_b".to_owned(),
                LouvainEdgeWeight::Float(1.25),
            ),
            (
                "c2_b".to_owned(),
                "c2_c".to_owned(),
                LouvainEdgeWeight::Float(1.25),
            ),
            (
                "c3_a".to_owned(),
                "c3_b".to_owned(),
                LouvainEdgeWeight::Float(0.75),
            ),
        ],
    }
}

fn louvain_multi_community_30_fixture() -> LouvainFixture {
    // Three 10-node dense communities linked by sparse low-weight bridges.
    let mut nodes = Vec::with_capacity(30);
    let mut edges = Vec::new();
    for index in 0..30 {
        nodes.push(format!("m{index:02}"));
    }
    for cluster in 0..3 {
        let base = cluster * 10;
        for i in 0..10 {
            for j in (i + 1)..10 {
                if (i + j) % 2 == 0 || j == i + 1 {
                    let w = 1.0 + ((i + j + cluster) % 4) as f64 * 0.5;
                    edges.push((
                        format!("m{:02}", base + i),
                        format!("m{:02}", base + j),
                        LouvainEdgeWeight::Float(w),
                    ));
                }
            }
        }
    }
    edges.push((
        "m00".to_owned(),
        "m10".to_owned(),
        LouvainEdgeWeight::Float(0.25),
    ));
    edges.push((
        "m15".to_owned(),
        "m20".to_owned(),
        LouvainEdgeWeight::Float(0.25),
    ));
    edges.push((
        "m29".to_owned(),
        "m05".to_owned(),
        LouvainEdgeWeight::Float(0.25),
    ));
    LouvainFixture {
        name: "multi_community_30",
        nodes,
        edges,
    }
}

fn canonical_partition(
    communities: &[Vec<String>],
) -> std::collections::BTreeSet<std::collections::BTreeSet<String>> {
    communities
        .iter()
        .map(|community| community.iter().cloned().collect())
        .collect()
}

fn assert_louvain_partition_match(
    case_name: &str,
    ee_communities: &[Vec<String>],
    nx_communities: &[Vec<String>],
) -> TestResult {
    let ee_set = canonical_partition(ee_communities);
    let nx_set = canonical_partition(nx_communities);
    if ee_set == nx_set {
        Ok(())
    } else {
        Err(format!(
            "Louvain partition mismatch on {case_name}: ee={ee_set:?} networkx={nx_set:?}"
        ))
    }
}

#[test]
fn louvain_partition_comparator_catches_perturbed_community_membership() -> TestResult {
    let expected = vec![
        vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
        vec!["d".to_owned(), "e".to_owned(), "f".to_owned()],
    ];
    let reordered = vec![
        vec!["f".to_owned(), "d".to_owned(), "e".to_owned()],
        vec!["c".to_owned(), "a".to_owned(), "b".to_owned()],
    ];
    assert_louvain_partition_match("order_invariant", &expected, &reordered)?;

    let perturbed = vec![
        vec!["a".to_owned(), "b".to_owned()],
        vec![
            "c".to_owned(),
            "d".to_owned(),
            "e".to_owned(),
            "f".to_owned(),
        ],
    ];
    if assert_louvain_partition_match("negative_control", &expected, &perturbed).is_ok() {
        return Err(
            "negative control failed: comparator accepted a perturbed partition".to_owned(),
        );
    }
    Ok(())
}

fn build_louvain_fnx_graph(fixture: &LouvainFixture) -> TestResult<Graph> {
    let mut graph = Graph::new(CompatibilityMode::Strict);
    for node in &fixture.nodes {
        graph.add_node(node.as_str());
    }
    for (left, right, weight) in &fixture.edges {
        match weight {
            LouvainEdgeWeight::Unweighted => {
                graph
                    .add_edge(left.as_str(), right.as_str())
                    .map_err(|error| format!("add_edge {left}-{right} failed: {error}"))?;
            }
            LouvainEdgeWeight::Float(value) => {
                let attrs = AttrMap::from([("weight".to_owned(), CgseValue::Float(*value))]);
                graph
                    .add_edge_with_attrs(left.as_str(), right.as_str(), attrs)
                    .map_err(|error| {
                        format!("add_edge_with_attrs {left}-{right} failed: {error}")
                    })?;
            }
            LouvainEdgeWeight::Int(value) => {
                let attrs = AttrMap::from([("weight".to_owned(), CgseValue::Int(*value))]);
                graph
                    .add_edge_with_attrs(left.as_str(), right.as_str(), attrs)
                    .map_err(|error| {
                        format!("add_edge_with_attrs {left}-{right} failed: {error}")
                    })?;
            }
            LouvainEdgeWeight::Text(value) => {
                let attrs =
                    AttrMap::from([("weight".to_owned(), CgseValue::String((*value).to_owned()))]);
                graph
                    .add_edge_with_attrs(left.as_str(), right.as_str(), attrs)
                    .map_err(|error| {
                        format!("add_edge_with_attrs {left}-{right} failed: {error}")
                    })?;
            }
        }
    }
    Ok(graph)
}

#[test]
fn louvain_offline_fixtures_preserve_determinism_and_decline_contracts() -> TestResult {
    let valid_fixtures = [
        louvain_two_cliques_fixture(
            "offline_unweighted",
            LouvainEdgeWeight::Unweighted,
            LouvainEdgeWeight::Unweighted,
        ),
        louvain_two_cliques_fixture(
            "offline_weighted_int",
            LouvainEdgeWeight::Int(10),
            LouvainEdgeWeight::Int(1),
        ),
        louvain_disconnected_fixture(),
        louvain_multi_community_30_fixture(),
    ];
    for fixture in &valid_fixtures {
        let graph = build_louvain_fnx_graph(fixture)?;
        let first = louvain_partition(&graph, 1.0, 1.0e-7, None, Some(42));
        let second = louvain_partition(&graph, 1.0, 1.0e-7, None, Some(42));
        if first.declined || first != second {
            return Err(format!(
                "offline Louvain fixture {} failed admission/determinism: first={first:?} second={second:?}",
                fixture.name
            ));
        }
        let covered: BTreeSet<String> = first
            .communities
            .iter()
            .flat_map(|c| c.iter().cloned())
            .collect();
        let expected: BTreeSet<String> = fixture.nodes.iter().cloned().collect();
        if covered != expected {
            return Err(format!(
                "offline Louvain fixture {} partition lost nodes: covered={covered:?} expected={expected:?}",
                fixture.name
            ));
        }
    }

    let declined_fixture = LouvainFixture {
        name: "offline_non_numeric_weight",
        nodes: ["a", "b"].into_iter().map(str::to_owned).collect(),
        edges: vec![(
            "a".to_owned(),
            "b".to_owned(),
            LouvainEdgeWeight::Text("bad"),
        )],
    };
    let declined_graph = build_louvain_fnx_graph(&declined_fixture)?;
    let declined = louvain_partition(&declined_graph, 1.0, 1.0e-7, None, Some(0));
    if !declined.declined || declined.communities.len() != 2 {
        return Err(format!(
            "offline non-numeric weight must decline with 2 singletons, got {declined:?}"
        ));
    }
    Ok(())
}

#[cfg(feature = "differential-networkx")]
fn encode_louvain_weight(weight: &LouvainEdgeWeight) -> serde_json::Value {
    match weight {
        LouvainEdgeWeight::Unweighted => serde_json::json!({"kind": "none"}),
        LouvainEdgeWeight::Int(v) => serde_json::json!({"kind": "int", "value": v}),
        LouvainEdgeWeight::Text(s) => serde_json::json!({"kind": "str", "value": s}),
        LouvainEdgeWeight::Float(v) if v.is_nan() => {
            serde_json::json!({"kind": "special_float", "value": "nan"})
        }
        LouvainEdgeWeight::Float(v) if v.is_infinite() && v.is_sign_positive() => {
            serde_json::json!({"kind": "special_float", "value": "inf"})
        }
        LouvainEdgeWeight::Float(v) if v.is_infinite() => {
            serde_json::json!({"kind": "special_float", "value": "-inf"})
        }
        LouvainEdgeWeight::Float(v) => serde_json::json!({"kind": "float", "value": v}),
    }
}

#[cfg(feature = "differential-networkx")]
#[derive(Debug, Deserialize)]
struct NetworkxLouvainOutcome {
    python_version: String,
    networkx_version: String,
    ok: bool,
    communities: Option<Vec<Vec<String>>>,
    error_type: Option<String>,
    error_message: Option<String>,
}

#[cfg(feature = "differential-networkx")]
fn run_networkx_louvain(
    fixture: &LouvainFixture,
    resolution: f64,
    threshold: f64,
    max_level: Option<usize>,
    seed: Option<u64>,
) -> TestResult<NetworkxLouvainOutcome> {
    let encoded_edges = fixture
        .edges
        .iter()
        .map(|(u, v, w)| {
            serde_json::json!({
                "u": u,
                "v": v,
                "weight": encode_louvain_weight(w),
            })
        })
        .collect::<Vec<_>>();
    let payload = serde_json::json!({
        "nodes": &fixture.nodes,
        "edges": encoded_edges,
        "resolution": resolution,
        "threshold": threshold,
        "max_level": max_level,
        "seed": seed,
    });
    let script = r#"
import json
import math
import sys

try:
    import networkx as nx
except Exception as exc:
    raise SystemExit(f"python networkx import failed: {exc}")

payload = json.load(sys.stdin)
graph = nx.Graph()
graph.add_nodes_from(payload["nodes"])
for edge in payload["edges"]:
    w = edge["weight"]
    kind = w["kind"]
    if kind == "none":
        graph.add_edge(edge["u"], edge["v"])
    elif kind == "int":
        graph.add_edge(edge["u"], edge["v"], weight=int(w["value"]))
    elif kind == "float":
        graph.add_edge(edge["u"], edge["v"], weight=float(w["value"]))
    elif kind == "special_float":
        tag = w["value"]
        val = math.nan if tag == "nan" else (math.inf if tag == "inf" else -math.inf)
        graph.add_edge(edge["u"], edge["v"], weight=val)
    elif kind == "str":
        graph.add_edge(edge["u"], edge["v"], weight=str(w["value"]))
    else:
        raise ValueError(f"unknown weight kind: {kind}")

out = {
    "python_version": sys.version.split()[0],
    "networkx_version": nx.__version__,
    "ok": False,
    "communities": None,
    "error_type": None,
    "error_message": None,
}
try:
    comms = nx.community.louvain_communities(
        graph,
        weight="weight",
        resolution=payload["resolution"],
        threshold=payload["threshold"],
        max_level=payload["max_level"],
        seed=payload["seed"],
    )
    out["ok"] = True
    out["communities"] = sorted([sorted(list(c)) for c in comms])
except Exception as exc:
    out["error_type"] = type(exc).__name__
    out["error_message"] = str(exc)

print(json.dumps(out, sort_keys=True))
"#;
    run_networkx(script, &payload)
}

#[cfg(feature = "differential-networkx")]
#[test]
fn ee_louvain_valid_graphs_match_networkx_across_parameters() -> TestResult {
    let fixtures = vec![
        louvain_two_cliques_fixture(
            "valid_unweighted_two_cliques",
            LouvainEdgeWeight::Unweighted,
            LouvainEdgeWeight::Unweighted,
        ),
        louvain_two_cliques_fixture(
            "valid_weighted_float_two_cliques",
            LouvainEdgeWeight::Float(3.75),
            LouvainEdgeWeight::Float(0.25),
        ),
        louvain_two_cliques_fixture(
            "valid_weighted_int_two_cliques",
            LouvainEdgeWeight::Int(12),
            LouvainEdgeWeight::Int(1),
        ),
        louvain_disconnected_fixture(),
        louvain_multi_community_30_fixture(),
    ];

    let param_sets: &[(&str, f64, f64, Option<usize>, Option<u64>)] = &[
        ("default_seed0", 1.0, 1.0e-7, None, Some(0)),
        ("seed42_res0.5", 0.5, 1.0e-7, None, Some(42)),
        ("seed1337_res2.0", 2.0, 1.0e-7, None, Some(1337)),
        ("max_level_1", 1.0, 1.0e-7, Some(1), Some(0)),
        ("coarse_threshold", 1.0, 1.0e-1, None, Some(0)),
    ];

    for fixture in &fixtures {
        let graph = build_louvain_fnx_graph(fixture)?;
        for &(param_label, resolution, threshold, max_level, seed) in param_sets {
            let ee = louvain_partition(&graph, resolution, threshold, max_level, seed);
            let ee_repeat = louvain_partition(&graph, resolution, threshold, max_level, seed);
            if ee != ee_repeat {
                return Err(format!(
                    "ee louvain was non-deterministic on {}/{param_label}",
                    fixture.name
                ));
            }
            if ee.declined {
                return Err(format!(
                    "valid graph {}/{param_label} unexpectedly declined",
                    fixture.name
                ));
            }
            let nx = run_networkx_louvain(fixture, resolution, threshold, max_level, seed)?;
            if !nx.ok {
                return Err(format!(
                    "NetworkX failed on valid graph {}/{param_label}: {:?}: {:?}",
                    fixture.name, nx.error_type, nx.error_message
                ));
            }
            let nx_comms = nx
                .communities
                .ok_or_else(|| format!("NetworkX missing communities on {}", fixture.name))?;
            println!(
                "networkx_differential algorithm=louvain class=valid case={}/{param_label} python={} networkx={} ee_communities={} nx_communities={} declined=false",
                fixture.name,
                nx.python_version,
                nx.networkx_version,
                ee.communities.len(),
                nx_comms.len()
            );
            assert_louvain_partition_match(
                &format!("{}/{param_label}", fixture.name),
                &ee.communities,
                &nx_comms,
            )?;
        }
    }
    Ok(())
}

#[cfg(feature = "differential-networkx")]
#[test]
fn ee_louvain_empty_and_edgeless_graphs_match_networkx() -> TestResult {
    let empty = LouvainFixture {
        name: "empty_graph",
        nodes: Vec::new(),
        edges: Vec::new(),
    };
    let empty_graph = build_louvain_fnx_graph(&empty)?;
    let ee_empty = louvain_partition(&empty_graph, 1.0, 1.0e-7, None, Some(0));
    let nx_empty = run_networkx_louvain(&empty, 1.0, 1.0e-7, None, Some(0))?;
    if ee_empty.declined || !ee_empty.communities.is_empty() {
        return Err(format!(
            "empty graph must not decline and must be empty: {ee_empty:?}"
        ));
    }
    if !nx_empty.ok || nx_empty.communities.as_deref() != Some(&[]) {
        return Err(format!(
            "NetworkX empty graph unexpected outcome: {nx_empty:?}"
        ));
    }
    println!(
        "networkx_differential algorithm=louvain class=empty python={} networkx={} ee_communities=0 nx_communities=0 declined=false",
        nx_empty.python_version, nx_empty.networkx_version
    );

    let edgeless = LouvainFixture {
        name: "edgeless_5_nodes",
        nodes: ["n0", "n1", "n2", "n3", "n4"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        edges: Vec::new(),
    };
    let edgeless_graph = build_louvain_fnx_graph(&edgeless)?;
    let ee_edgeless = louvain_partition(&edgeless_graph, 1.0, 1.0e-7, None, Some(0));
    let nx_edgeless = run_networkx_louvain(&edgeless, 1.0, 1.0e-7, None, Some(0))?;
    if ee_edgeless.declined {
        return Err(format!("edgeless graph must not decline: {ee_edgeless:?}"));
    }
    let nx_comms = nx_edgeless
        .communities
        .ok_or_else(|| "NetworkX edgeless missing communities".to_owned())?;
    println!(
        "networkx_differential algorithm=louvain class=edgeless python={} networkx={} ee_communities={} nx_communities={} declined=false",
        nx_edgeless.python_version,
        nx_edgeless.networkx_version,
        ee_edgeless.communities.len(),
        nx_comms.len()
    );
    assert_louvain_partition_match("edgeless_5_nodes", &ee_edgeless.communities, &nx_comms)
}

#[cfg(feature = "differential-networkx")]
#[test]
fn ee_louvain_declined_inputs_report_typed_decline_and_compare_upstream_semantics() -> TestResult {
    // Expected upstream NetworkX 3.x outcomes per native-decline trigger:
    // - zero / cancelling / inf / nan: NetworkX returns singleton communities (same partition ee falls back to)
    // - squared_total_underflow (1e-170): NetworkX raises ZeroDivisionError
    // - squared_total_overflow (1e160): NetworkX raises OverflowError
    // - non_numeric_string: NetworkX raises TypeError
    // - int_magnitude_at_limit (1 << 25): NetworkX succeeds via bigint; fnx 0.4.1 declines natively to avoid 53-bit f64 precision drift
    #[derive(Clone, Copy)]
    enum ExpectedNx {
        Singletons,
        Error(&'static str),
        Partition,
    }

    let cases: Vec<(LouvainFixture, ExpectedNx)> = vec![
        (
            louvain_two_cliques_fixture(
                "declined_all_zero_float",
                LouvainEdgeWeight::Float(0.0),
                LouvainEdgeWeight::Float(0.0),
            ),
            ExpectedNx::Singletons,
        ),
        (
            LouvainFixture {
                name: "declined_cancelling_signed_float",
                nodes: ["a", "b", "c"].into_iter().map(str::to_owned).collect(),
                edges: vec![
                    (
                        "a".to_owned(),
                        "b".to_owned(),
                        LouvainEdgeWeight::Float(1.0),
                    ),
                    (
                        "b".to_owned(),
                        "c".to_owned(),
                        LouvainEdgeWeight::Float(-1.0),
                    ),
                ],
            },
            ExpectedNx::Singletons,
        ),
        (
            LouvainFixture {
                name: "declined_squared_total_underflow",
                nodes: ["a", "b", "c"].into_iter().map(str::to_owned).collect(),
                edges: vec![
                    (
                        "a".to_owned(),
                        "b".to_owned(),
                        LouvainEdgeWeight::Float(1e-170),
                    ),
                    (
                        "b".to_owned(),
                        "c".to_owned(),
                        LouvainEdgeWeight::Float(1e-170),
                    ),
                ],
            },
            ExpectedNx::Error("ZeroDivisionError"),
        ),
        (
            LouvainFixture {
                name: "declined_squared_total_overflow",
                nodes: ["a", "b", "c"].into_iter().map(str::to_owned).collect(),
                edges: vec![
                    (
                        "a".to_owned(),
                        "b".to_owned(),
                        LouvainEdgeWeight::Float(1e160),
                    ),
                    (
                        "b".to_owned(),
                        "c".to_owned(),
                        LouvainEdgeWeight::Float(1e160),
                    ),
                ],
            },
            ExpectedNx::Error("OverflowError"),
        ),
        (
            LouvainFixture {
                name: "declined_non_finite_inf",
                nodes: ["a", "b", "c"].into_iter().map(str::to_owned).collect(),
                edges: vec![
                    (
                        "a".to_owned(),
                        "b".to_owned(),
                        LouvainEdgeWeight::Float(f64::INFINITY),
                    ),
                    (
                        "b".to_owned(),
                        "c".to_owned(),
                        LouvainEdgeWeight::Float(1.0),
                    ),
                ],
            },
            ExpectedNx::Singletons,
        ),
        (
            LouvainFixture {
                name: "declined_non_finite_nan",
                nodes: ["a", "b", "c"].into_iter().map(str::to_owned).collect(),
                edges: vec![
                    (
                        "a".to_owned(),
                        "b".to_owned(),
                        LouvainEdgeWeight::Float(f64::NAN),
                    ),
                    (
                        "b".to_owned(),
                        "c".to_owned(),
                        LouvainEdgeWeight::Float(1.0),
                    ),
                ],
            },
            ExpectedNx::Singletons,
        ),
        (
            LouvainFixture {
                name: "declined_non_numeric_weight",
                nodes: ["a", "b"].into_iter().map(str::to_owned).collect(),
                edges: vec![(
                    "a".to_owned(),
                    "b".to_owned(),
                    LouvainEdgeWeight::Text("bad"),
                )],
            },
            ExpectedNx::Error("TypeError"),
        ),
        (
            LouvainFixture {
                name: "declined_int_magnitude_at_2_pow_25",
                nodes: ["a", "b"].into_iter().map(str::to_owned).collect(),
                edges: vec![(
                    "a".to_owned(),
                    "b".to_owned(),
                    LouvainEdgeWeight::Int(1_i64 << 25),
                )],
            },
            ExpectedNx::Partition,
        ),
    ];

    for (fixture, expected_nx) in cases {
        let graph = build_louvain_fnx_graph(&fixture)?;
        let ee = louvain_partition(&graph, 1.0, 1.0e-7, None, Some(0));
        if !ee.declined {
            return Err(format!(
                "case {} must decline natively in ee, got {ee:?}",
                fixture.name
            ));
        }
        let expected_singletons: BTreeSet<BTreeSet<String>> = fixture
            .nodes
            .iter()
            .map(|n| BTreeSet::from([n.clone()]))
            .collect();
        if canonical_partition(&ee.communities) != expected_singletons {
            return Err(format!(
                "declined case {} must return singleton communities, got {:?}",
                fixture.name, ee.communities
            ));
        }

        let nx = run_networkx_louvain(&fixture, 1.0, 1.0e-7, None, Some(0))?;
        let nx_summary = if nx.ok {
            format!(
                "ok(communities={})",
                nx.communities.as_ref().map_or(0, Vec::len)
            )
        } else {
            format!("error({})", nx.error_type.as_deref().unwrap_or("unknown"))
        };
        println!(
            "networkx_differential algorithm=louvain class=declined case={} python={} networkx={} ee=declined(singletons={}) nx={nx_summary}",
            fixture.name,
            nx.python_version,
            nx.networkx_version,
            ee.communities.len()
        );

        match expected_nx {
            ExpectedNx::Singletons => {
                if !nx.ok {
                    return Err(format!(
                        "case {}: expected NetworkX singletons, got error {:?}: {:?}",
                        fixture.name, nx.error_type, nx.error_message
                    ));
                }
                let nx_comms = nx.communities.unwrap_or_default();
                assert_louvain_partition_match(fixture.name, &ee.communities, &nx_comms)?;
            }
            ExpectedNx::Error(expected_err) => {
                if nx.ok || nx.error_type.as_deref() != Some(expected_err) {
                    return Err(format!(
                        "case {}: expected NetworkX {expected_err}, got {nx:?}",
                        fixture.name
                    ));
                }
            }
            ExpectedNx::Partition => {
                if !nx.ok || nx.communities.as_ref().is_none_or(Vec::is_empty) {
                    return Err(format!(
                        "case {}: expected NetworkX bigint partition, got {nx:?}",
                        fixture.name
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "differential-networkx")]
#[test]
fn ee_louvain_weighted_boundary_inputs_match_networkx() -> TestResult {
    let cases = vec![
        // 6 * 5_592_405 + 1 == 33_554_431 == (1 << 25) - 1 (exact upper native int boundary)
        louvain_two_cliques_fixture(
            "boundary_int_just_below_2_pow_25",
            LouvainEdgeWeight::Int(5_592_405),
            LouvainEdgeWeight::Int(1),
        ),
        // Small positive floats whose (2*m)^2 stays above f64::MIN_POSITIVE
        louvain_two_cliques_fixture(
            "boundary_tiny_above_m2_underflow",
            LouvainEdgeWeight::Float(1e-149),
            LouvainEdgeWeight::Float(1e-150),
        ),
        // Large positive floats whose (2*m)^2 stays finite below f64::MAX
        louvain_two_cliques_fixture(
            "boundary_large_below_m2_overflow",
            LouvainEdgeWeight::Float(1e150),
            LouvainEdgeWeight::Float(1e149),
        ),
        // High dynamic range floats exercising summation policy (PythonSum::Plain)
        louvain_two_cliques_fixture(
            "boundary_high_dynamic_range_1e12_vs_1",
            LouvainEdgeWeight::Float(1e12),
            LouvainEdgeWeight::Float(1.0),
        ),
        // Plain-summation ULP boundary (1e16 + 1.0 where Python 3.10/3.11 plain += absorbs 1.0)
        louvain_two_cliques_fixture(
            "boundary_plain_sum_ulp_1e16_vs_1",
            LouvainEdgeWeight::Float(1e16),
            LouvainEdgeWeight::Float(1.0),
        ),
    ];

    for fixture in cases {
        let graph = build_louvain_fnx_graph(&fixture)?;
        let ee = louvain_partition(&graph, 1.0, 1.0e-7, None, Some(0));
        if ee.declined {
            return Err(format!(
                "weighted boundary case {} must be admitted without decline, got {ee:?}",
                fixture.name
            ));
        }
        let nx = run_networkx_louvain(&fixture, 1.0, 1.0e-7, None, Some(0))?;
        if !nx.ok {
            return Err(format!(
                "NetworkX failed on weighted boundary {}: {:?}: {:?}",
                fixture.name, nx.error_type, nx.error_message
            ));
        }
        let nx_comms = nx
            .communities
            .ok_or_else(|| format!("NetworkX missing communities on {}", fixture.name))?;
        println!(
            "networkx_differential algorithm=louvain class=weighted_boundary case={} python={} networkx={} ee_communities={} nx_communities={} declined=false",
            fixture.name,
            nx.python_version,
            nx.networkx_version,
            ee.communities.len(),
            nx_comms.len()
        );
        assert_louvain_partition_match(fixture.name, &ee.communities, &nx_comms)?;
    }
    Ok(())
}
