use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use fnx_algorithms::{PythonSum, k_truss, louvain_communities};
use fnx_classes::Graph;
use serde::Serialize;

use crate::models::degradation::GRAPH_LOUVAIN_DECLINED_CODE;
use crate::util::radix_ulid_sort::sort_by_ulid_payload_or_lexical;

pub const HEALTH_STRUCTURAL_SCHEMA_V1: &str = "ee.health.structural.v1";
pub const DEFAULT_CONTRADICTION_DENSITY_THRESHOLD: f64 = 0.20;
const DEFAULT_LOUVAIN_RESOLUTION: f64 = 1.0;
const DEFAULT_LOUVAIN_THRESHOLD: f64 = 1.0e-7;
const DEFAULT_LOUVAIN_SEED: u64 = 0;
const LOUVAIN_WEIGHT_ATTR: &str = "weight";
const EXEMPLAR_LIMIT: usize = 3;
const MIN_CLUSTER_SIZE: usize = 3;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KTrussReport {
    pub schema: &'static str,
    pub max_k: usize,
    pub member_counts: BTreeMap<usize, usize>,
    pub top_memories_at_k: Vec<KTrussMemory>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KTrussMemory {
    pub memory_id: String,
    pub max_k: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContradictionCluster {
    pub louvain_id: usize,
    pub size: usize,
    pub internal_contradictions: usize,
    pub density: f64,
    pub severity: ContradictionSeverity,
    pub exemplar_memory_ids: Vec<String>,
    pub suggested_action: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContradictionSeverity {
    Inconsistent,
    Incoherent,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContradictionClusterPolicy {
    pub density_threshold: f64,
}

impl ContradictionClusterPolicy {
    #[must_use]
    pub fn from_optional_config(contradiction_threshold: Option<f64>) -> Self {
        Self {
            density_threshold: contradiction_threshold
                .unwrap_or(DEFAULT_CONTRADICTION_DENSITY_THRESHOLD),
        }
    }
}

impl Default for ContradictionClusterPolicy {
    fn default() -> Self {
        Self {
            density_threshold: DEFAULT_CONTRADICTION_DENSITY_THRESHOLD,
        }
    }
}

impl ContradictionSeverity {
    #[must_use]
    pub const fn suggested_action(self) -> &'static str {
        match self {
            Self::Inconsistent => "review",
            Self::Incoherent => "curate_urgent",
        }
    }
}

#[must_use]
pub fn compute_k_truss(graph: &Graph) -> KTrussReport {
    let mut member_counts = BTreeMap::new();
    let mut max_by_memory = BTreeMap::<String, usize>::new();

    for k in 3..=graph.edge_count().saturating_add(2) {
        let result = k_truss(graph, k);
        if result.nodes.is_empty() {
            if k > 3 {
                break;
            }
            continue;
        }

        member_counts.insert(k, result.nodes.len());
        for node in result.nodes {
            max_by_memory.insert(node, k);
        }
    }

    // The 3 floor is DELIBERATE and pinned by two tests below:
    // `k_truss_report_handles_empty_graph` and
    // `k_truss_report_does_not_promote_path_without_triangles` both assert
    // max_k == 3 with EMPTY member_counts and top_memories_at_k. The loop only
    // evaluates k >= 3, so 3 is the floor of the range it searched, and
    // emptiness -- not max_k -- is how this report says "no truss found".
    // Read those two fields together; max_k alone cannot distinguish "a real
    // 3-truss" from "nothing at or above k=3".
    let max_k = max_by_memory.values().copied().max().unwrap_or(3);
    let mut top_memories_at_k = max_by_memory
        .into_iter()
        .map(|(memory_id, max_k)| KTrussMemory { memory_id, max_k })
        .collect::<Vec<_>>();
    sort_by_ulid_payload_or_lexical(&mut top_memories_at_k, |memory| memory.memory_id.as_str());
    top_memories_at_k.sort_by_key(|memory| Reverse(memory.max_k));

    KTrussReport {
        schema: HEALTH_STRUCTURAL_SCHEMA_V1,
        max_k,
        member_counts,
        top_memories_at_k,
    }
}

/// A Louvain partition, and whether FrankenNetworkX declined to compute it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LouvainPartition {
    pub communities: Vec<Vec<String>>,
    /// fnx declined the graph, so `communities` holds every node alone.
    pub declined: bool,
}

#[must_use]
pub fn detect_louvain_communities(graph: &Graph) -> LouvainPartition {
    louvain_partition(
        graph,
        DEFAULT_LOUVAIN_RESOLUTION,
        DEFAULT_LOUVAIN_THRESHOLD,
        None,
        Some(DEFAULT_LOUVAIN_SEED),
    )
}

/// The FrankenNetworkX version in ee's dependency contract, the row
/// `linked_dependency_diagnostic_versions_match_cargo_lock` pins to Cargo.lock.
fn franken_networkx_version() -> &'static str {
    crate::core::doctor::DEPENDENCY_CONTRACT_ENTRIES
        .iter()
        .find(|entry| entry.name == "franken_networkx")
        .map_or("unrecorded", |entry| entry.source.version)
}

/// Louvain over the `weight` edge attribute, summing plainly as fnx 0.3.0 did.
///
/// fnx 0.4 returns `None` where networkx would raise. ee's edges carry float
/// weights or none (read as int 1), so for ee that means a total weight that
/// is zero (every link weighs 0, which the schema allows) or non-finite, or
/// 2^25 or more unweighted edges. Modularity is undefined or inexact there,
/// so every node stands alone, `declined` is set and one warning names
/// `graph_louvain_declined` for every caller.
#[must_use]
pub fn louvain_partition(
    graph: &Graph,
    resolution: f64,
    threshold: f64,
    max_level: Option<usize>,
    seed: Option<u64>,
) -> LouvainPartition {
    if let Some(communities) = louvain_communities(
        graph,
        resolution,
        LOUVAIN_WEIGHT_ATTR,
        threshold,
        max_level,
        seed,
        PythonSum::Plain,
    ) {
        return LouvainPartition {
            communities,
            declined: false,
        };
    }
    tracing::warn!(
        target: "ee::graph",
        algorithm = "louvain",
        fnx_version = franken_networkx_version(),
        declined = true,
        degraded_code = GRAPH_LOUVAIN_DECLINED_CODE,
        node_count = graph.node_count(),
        edge_count = graph.edge_count(),
        "FrankenNetworkX declined Louvain: the total edge weight leaves modularity undefined, so every node is its own community"
    );
    LouvainPartition {
        communities: graph
            .nodes_ordered()
            .into_iter()
            .map(|node| vec![node.to_owned()])
            .collect(),
        declined: true,
    }
}

#[must_use]
pub fn detect_contradiction_clusters(graph: &Graph) -> Vec<ContradictionCluster> {
    detect_contradiction_clusters_with_policy(graph, ContradictionClusterPolicy::default())
}

#[must_use]
pub fn detect_contradiction_clusters_with_policy(
    graph: &Graph,
    policy: ContradictionClusterPolicy,
) -> Vec<ContradictionCluster> {
    detect_contradiction_clusters_with_threshold(graph, policy.density_threshold)
}

#[must_use]
pub fn detect_contradiction_clusters_with_threshold(
    graph: &Graph,
    density_threshold: f64,
) -> Vec<ContradictionCluster> {
    let threshold = if density_threshold.is_nan() {
        DEFAULT_CONTRADICTION_DENSITY_THRESHOLD
    } else {
        density_threshold.clamp(0.0, 1.0)
    };
    let mut clusters = detect_louvain_communities(graph)
        .communities
        .into_iter()
        .enumerate()
        .filter_map(|(louvain_id, mut community)| {
            sort_by_ulid_payload_or_lexical(&mut community, String::as_str);
            let size = community.len();
            if size < MIN_CLUSTER_SIZE {
                return None;
            }

            let internal_contradictions = internal_edge_count(graph, &community);
            let possible_edges = size.saturating_mul(size.saturating_sub(1)) / 2;
            let density = if possible_edges == 0 {
                0.0
            } else {
                internal_contradictions as f64 / possible_edges as f64
            };
            if density < threshold {
                return None;
            }

            let severity = if density >= 0.50 {
                ContradictionSeverity::Incoherent
            } else {
                ContradictionSeverity::Inconsistent
            };
            let exemplar_memory_ids = community.iter().take(EXEMPLAR_LIMIT).cloned().collect();

            Some(ContradictionCluster {
                louvain_id,
                size,
                internal_contradictions,
                density,
                severity,
                exemplar_memory_ids,
                suggested_action: severity.suggested_action(),
            })
        })
        .collect::<Vec<_>>();

    sort_by_ulid_payload_or_lexical(&mut clusters, |cluster| {
        cluster
            .exemplar_memory_ids
            .first()
            .map_or("", String::as_str)
    });
    // Stable sort preserves radix exemplar order for equal-density clusters.
    clusters.sort_by(|left, right| {
        right.density.total_cmp(&left.density).then_with(|| {
            right
                .internal_contradictions
                .cmp(&left.internal_contradictions)
        })
    });
    clusters
}

fn internal_edge_count(graph: &Graph, community: &[String]) -> usize {
    let members = community
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut edges = BTreeSet::<(&str, &str)>::new();
    for node in community {
        let Some(neighbors) = graph.neighbors(node) else {
            continue;
        };
        for neighbor in neighbors {
            if !members.contains(neighbor) || node.as_str() == neighbor {
                continue;
            }
            let edge = if node.as_str() < neighbor {
                (node.as_str(), neighbor)
            } else {
                (neighbor, node.as_str())
            };
            edges.insert(edge);
        }
    }
    edges.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fnx_runtime::CompatibilityMode;

    const PUBLIC_ID_EARLY: &str = "note_01J0000000000000000000000A";
    const PUBLIC_ID_MIDDLE: &str = "rule_01J0000000000000000000000B";
    const PUBLIC_ID_LATE: &str = "mem_01J0000000000000000000000C";
    const PUBLIC_ID_D: &str = "rule_01J0000000000000000000000D";
    const PUBLIC_ID_E: &str = "mem_01J0000000000000000000000E";
    const PUBLIC_ID_F: &str = "rule_01J0000000000000000000000F";

    #[test]
    fn k_truss_report_finds_complete_graph_core() {
        let graph = Graph::complete_graph(CompatibilityMode::Strict, 4);

        let report = compute_k_truss(&graph);

        assert_eq!(report.max_k, 4);
        assert_eq!(report.member_counts.get(&4), Some(&4));
        assert_eq!(report.top_memories_at_k.len(), 4);
    }

    #[test]
    fn k_truss_report_handles_empty_graph() {
        let graph = Graph::new(CompatibilityMode::Strict);

        let report = compute_k_truss(&graph);

        assert_eq!(report.max_k, 3);
        assert!(report.member_counts.is_empty());
        assert!(report.top_memories_at_k.is_empty());
    }

    #[test]
    fn k_truss_report_tracks_triangle_as_k3_core() {
        let graph = Graph::complete_graph(CompatibilityMode::Strict, 3);

        let report = compute_k_truss(&graph);

        assert_eq!(report.max_k, 3);
        assert_eq!(report.member_counts.get(&3), Some(&3));
        assert_eq!(report.top_memories_at_k.len(), 3);
        assert!(
            report
                .top_memories_at_k
                .iter()
                .all(|memory| memory.max_k == 3)
        );
    }

    #[test]
    fn k_truss_report_same_k_ties_use_radix_public_id_payload_order() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([
            (PUBLIC_ID_LATE, PUBLIC_ID_EARLY),
            (PUBLIC_ID_MIDDLE, PUBLIC_ID_LATE),
            (PUBLIC_ID_EARLY, PUBLIC_ID_MIDDLE),
        ]);

        let report = compute_k_truss(&graph);

        assert_eq!(
            report
                .top_memories_at_k
                .iter()
                .map(|memory| memory.memory_id.as_str())
                .collect::<Vec<_>>(),
            vec![PUBLIC_ID_EARLY, PUBLIC_ID_MIDDLE, PUBLIC_ID_LATE]
        );
        assert!(
            report
                .top_memories_at_k
                .iter()
                .all(|memory| memory.max_k == 3)
        );
    }

    #[test]
    fn k_truss_report_does_not_promote_path_without_triangles() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([("a", "b"), ("b", "c"), ("c", "d"), ("d", "e")]);

        let report = compute_k_truss(&graph);

        assert_eq!(report.max_k, 3);
        assert!(report.member_counts.is_empty());
        assert!(report.top_memories_at_k.is_empty());
    }

    #[test]
    fn k_truss_report_tracks_k5_core() {
        let graph = Graph::complete_graph(CompatibilityMode::Strict, 5);

        let report = compute_k_truss(&graph);

        assert_eq!(report.max_k, 5);
        assert_eq!(report.member_counts.get(&5), Some(&5));
        assert_eq!(report.top_memories_at_k.len(), 5);
        assert!(
            report
                .top_memories_at_k
                .iter()
                .all(|memory| memory.max_k == 5)
        );
    }

    fn two_triangles_weighted(weight: f64) -> Result<Graph, String> {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        for (left, right) in [
            ("a", "b"),
            ("b", "c"),
            ("a", "c"),
            ("c", "d"),
            ("d", "e"),
            ("e", "f"),
            ("d", "f"),
        ] {
            let attrs = fnx_runtime::AttrMap::from([(
                LOUVAIN_WEIGHT_ATTR.to_owned(),
                fnx_runtime::CgseValue::Float(weight),
            )]);
            graph
                .add_edge_with_attrs(left, right, attrs)
                .map_err(|error| error.to_string())?;
        }
        Ok(graph)
    }

    /// Runs Louvain under the graph tests' event capture and returns the
    /// partition with the fields of every `ee::graph` event naming a degraded
    /// code.
    #[cfg(feature = "graph")]
    fn louvain_with_degradation_events(
        graph: &Graph,
    ) -> (
        LouvainPartition,
        Vec<std::collections::BTreeMap<String, String>>,
    ) {
        let (partition, events) =
            crate::graph::tests::capture_graph_events(|| detect_louvain_communities(graph));
        let degradations = events
            .into_iter()
            .filter(|event| {
                event.target == "ee::graph" && event.fields.contains_key("degraded_code")
            })
            .map(|event| event.fields)
            .collect();
        (partition, degradations)
    }

    /// bd-reality-core-convergence-1azkt.82, the admitted twin: a weighted
    /// graph partitions and is not marked declined. An edgeless graph is not a
    /// decline either, because networkx yields its singletons. Neither logs a
    /// degraded code.
    #[cfg(feature = "graph")]
    #[test]
    fn louvain_partition_admits_weighted_and_edgeless_graphs() -> Result<(), String> {
        let (partition, degradations) =
            louvain_with_degradation_events(&two_triangles_weighted(1.0)?);
        assert!(!partition.declined, "{partition:?}");
        assert!(degradations.is_empty(), "{degradations:?}");
        let mut communities = partition.communities;
        for community in &mut communities {
            community.sort();
        }
        communities.sort();
        assert_eq!(communities, vec![vec!["a", "b", "c"], vec!["d", "e", "f"]]);

        let mut edgeless = Graph::new(CompatibilityMode::Strict);
        edgeless.add_node("a");
        edgeless.add_node("b");
        let (partition, degradations) = louvain_with_degradation_events(&edgeless);
        assert!(!partition.declined, "{partition:?}");
        assert!(degradations.is_empty(), "{degradations:?}");
        assert_eq!(partition.communities, vec![vec!["a"], vec!["b"]]);
        Ok(())
    }

    /// The decline twin: when every link weighs 0, modularity divides by a
    /// zero m**2, so fnx declines and every node stands alone. Of the six
    /// callers only `graph louvain` reports the decline in its output; the
    /// rest have this one warning, so its fields are pinned here.
    #[cfg(feature = "graph")]
    #[test]
    fn louvain_partition_reports_a_decline_when_every_link_weighs_zero() -> Result<(), String> {
        let graph = two_triangles_weighted(0.0)?;
        let (partition, degradations) = louvain_with_degradation_events(&graph);
        assert!(partition.declined, "{partition:?}");
        let [fields] = degradations.as_slice() else {
            return Err(format!(
                "expected one decline warning, got {degradations:?}"
            ));
        };
        let field = |name: &str| fields.get(name).map(String::as_str);
        assert_eq!(field("algorithm"), Some("louvain"), "{fields:?}");
        assert_eq!(field("declined"), Some("true"), "{fields:?}");
        assert_eq!(
            field("degraded_code"),
            Some(GRAPH_LOUVAIN_DECLINED_CODE),
            "{fields:?}"
        );
        let node_count = graph.node_count().to_string();
        let edge_count = graph.edge_count().to_string();
        assert_eq!(field("node_count"), Some(node_count.as_str()), "{fields:?}");
        assert_eq!(field("edge_count"), Some(edge_count.as_str()), "{fields:?}");
        assert_eq!(
            field("fnx_version"),
            Some(franken_networkx_version()),
            "{fields:?}"
        );
        let singletons = graph
            .nodes_ordered()
            .into_iter()
            .map(|node| vec![node.to_owned()])
            .collect::<Vec<_>>();
        assert_eq!(singletons.len(), 6);
        assert_eq!(partition.communities, singletons);
        // The warning's fnx_version comes from the dependency contract row,
        // which the doctor tests pin to Cargo.lock.
        assert_ne!(franken_networkx_version(), "unrecorded");
        Ok(())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn louvain_partition_handles_empty_graph_without_decline() {
        let empty = Graph::new(CompatibilityMode::Strict);
        let (partition, degradations) = louvain_with_degradation_events(&empty);
        assert!(!partition.declined, "{partition:?}");
        assert!(partition.communities.is_empty(), "{partition:?}");
        assert!(degradations.is_empty(), "{degradations:?}");
    }

    #[cfg(feature = "graph")]
    #[test]
    fn louvain_partition_declines_all_native_boundary_triggers_with_singletons()
    -> Result<(), String> {
        let make_weighted =
            |edges: &[(&str, &str, fnx_runtime::CgseValue)]| -> Result<Graph, String> {
                let mut graph = Graph::new(CompatibilityMode::Strict);
                for (left, right, value) in edges {
                    let attrs = fnx_runtime::AttrMap::from([(
                        LOUVAIN_WEIGHT_ATTR.to_owned(),
                        value.clone(),
                    )]);
                    graph
                        .add_edge_with_attrs(*left, *right, attrs)
                        .map_err(|error| error.to_string())?;
                }
                Ok(graph)
            };

        let cases: Vec<(&str, Graph)> = vec![
            (
                "all_zero_float",
                make_weighted(&[
                    ("a", "b", fnx_runtime::CgseValue::Float(0.0)),
                    ("b", "c", fnx_runtime::CgseValue::Float(0.0)),
                ])?,
            ),
            (
                "cancelling_signed_float",
                make_weighted(&[
                    ("a", "b", fnx_runtime::CgseValue::Float(1.0)),
                    ("b", "c", fnx_runtime::CgseValue::Float(-1.0)),
                ])?,
            ),
            (
                "squared_total_underflow",
                make_weighted(&[
                    ("a", "b", fnx_runtime::CgseValue::Float(1e-170)),
                    ("b", "c", fnx_runtime::CgseValue::Float(1e-170)),
                ])?,
            ),
            (
                "squared_total_overflow",
                make_weighted(&[
                    ("a", "b", fnx_runtime::CgseValue::Float(1e160)),
                    ("b", "c", fnx_runtime::CgseValue::Float(1e160)),
                ])?,
            ),
            (
                "non_finite_inf",
                make_weighted(&[
                    ("a", "b", fnx_runtime::CgseValue::Float(f64::INFINITY)),
                    ("b", "c", fnx_runtime::CgseValue::Float(1.0)),
                ])?,
            ),
            (
                "non_finite_nan",
                make_weighted(&[
                    ("a", "b", fnx_runtime::CgseValue::Float(f64::NAN)),
                    ("b", "c", fnx_runtime::CgseValue::Float(1.0)),
                ])?,
            ),
            (
                "non_numeric_weight",
                make_weighted(&[("a", "b", fnx_runtime::CgseValue::String("bad".to_owned()))])?,
            ),
            (
                "int_magnitude_at_native_limit",
                make_weighted(&[("a", "b", fnx_runtime::CgseValue::Int(1_i64 << 25))])?,
            ),
        ];

        for (label, graph) in cases {
            let (partition, degradations) = louvain_with_degradation_events(&graph);
            assert!(
                partition.declined,
                "case {label} must decline: {partition:?}"
            );
            assert_eq!(
                degradations.len(),
                1,
                "case {label} must emit exactly one decline warning: {degradations:?}"
            );
            assert_eq!(
                degradations[0].get("degraded_code").map(String::as_str),
                Some(GRAPH_LOUVAIN_DECLINED_CODE),
                "case {label} warning code mismatch"
            );
            let expected_singletons = graph
                .nodes_ordered()
                .into_iter()
                .map(|node| vec![node.to_owned()])
                .collect::<Vec<_>>();
            assert!(
                !expected_singletons.is_empty(),
                "case {label} test graph must have nodes"
            );
            assert_eq!(
                partition.communities, expected_singletons,
                "case {label} must return singleton communities, never an empty partition"
            );
        }
        Ok(())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn louvain_partition_admits_weighted_boundaries_without_decline() -> Result<(), String> {
        let build_two_cliques = |core_weight: fnx_runtime::CgseValue,
                                 bridge_weight: fnx_runtime::CgseValue|
         -> Result<Graph, String> {
            let mut graph = Graph::new(CompatibilityMode::Strict);
            for (left, right, weight) in [
                ("a", "b", core_weight.clone()),
                ("b", "c", core_weight.clone()),
                ("a", "c", core_weight.clone()),
                ("c", "d", bridge_weight),
                ("d", "e", core_weight.clone()),
                ("e", "f", core_weight.clone()),
                ("d", "f", core_weight),
            ] {
                let attrs = fnx_runtime::AttrMap::from([(LOUVAIN_WEIGHT_ATTR.to_owned(), weight)]);
                graph
                    .add_edge_with_attrs(left, right, attrs)
                    .map_err(|error| error.to_string())?;
            }
            Ok(graph)
        };

        // Just below INT_MAGNITUDE_LIMIT (1 << 25 = 33_554_432): 6 * 5_592_405 + 1 = 33_554_431.
        let int_near_limit = build_two_cliques(
            fnx_runtime::CgseValue::Int(5_592_405),
            fnx_runtime::CgseValue::Int(1),
        )?;
        let tiny_above_underflow = build_two_cliques(
            fnx_runtime::CgseValue::Float(1e-149),
            fnx_runtime::CgseValue::Float(1e-150),
        )?;
        let large_below_overflow = build_two_cliques(
            fnx_runtime::CgseValue::Float(1e150),
            fnx_runtime::CgseValue::Float(1e149),
        )?;

        for (label, graph) in [
            ("int_just_below_2_pow_25", int_near_limit),
            ("tiny_above_m2_underflow", tiny_above_underflow),
            ("large_below_m2_overflow", large_below_overflow),
        ] {
            let (partition, degradations) = louvain_with_degradation_events(&graph);
            assert!(
                !partition.declined,
                "boundary case {label} should be admitted: {partition:?}"
            );
            assert!(
                degradations.is_empty(),
                "boundary case {label} must not emit decline warning: {degradations:?}"
            );
            let mut communities = partition.communities;
            for community in &mut communities {
                community.sort();
            }
            communities.sort();
            assert_eq!(
                communities,
                vec![vec!["a", "b", "c"], vec!["d", "e", "f"]],
                "boundary case {label} should recover both triangles"
            );
        }
        Ok(())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn louvain_downstream_consumers_preserve_determinism_and_decline_safety() -> Result<(), String>
    {
        let valid = two_triangles_weighted(1.0)?;
        let first = louvain_partition(&valid, 1.0, 1e-7, None, Some(42));
        let second = louvain_partition(&valid, 1.0, 1e-7, None, Some(42));
        assert_eq!(first, second);
        assert!(!first.declined);

        // Zero-weight declined graph yields singleton communities, so contradiction
        // cluster detection (MIN_CLUSTER_SIZE == 3) returns zero clusters cleanly
        // without panicking or dropping nodes into an empty partition.
        let declined_graph = two_triangles_weighted(0.0)?;
        let clusters = detect_contradiction_clusters(&declined_graph);
        assert!(
            clusters.is_empty(),
            "declined singleton graph must yield 0 clusters: {clusters:?}"
        );
        Ok(())
    }

    #[test]
    fn contradiction_clusters_filter_by_density_threshold() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([("a", "b"), ("a", "c"), ("b", "c"), ("d", "e")]);

        let clusters = detect_contradiction_clusters_with_threshold(&graph, 0.50);

        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].size, 3);
        assert_eq!(clusters[0].internal_contradictions, 3);
        assert_eq!(clusters[0].severity, ContradictionSeverity::Incoherent);
        assert_eq!(clusters[0].exemplar_memory_ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn contradiction_clusters_exemplars_use_radix_public_id_payload_order() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([
            (PUBLIC_ID_LATE, PUBLIC_ID_EARLY),
            (PUBLIC_ID_MIDDLE, PUBLIC_ID_LATE),
            (PUBLIC_ID_EARLY, PUBLIC_ID_MIDDLE),
        ]);

        let clusters = detect_contradiction_clusters_with_threshold(&graph, 0.50);

        assert_eq!(clusters.len(), 1);
        assert_eq!(
            clusters[0].exemplar_memory_ids,
            vec![PUBLIC_ID_EARLY, PUBLIC_ID_MIDDLE, PUBLIC_ID_LATE]
        );
    }

    #[test]
    fn contradiction_clusters_equal_metrics_tie_by_radix_exemplar_order() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([
            (PUBLIC_ID_EARLY, PUBLIC_ID_D),
            (PUBLIC_ID_D, PUBLIC_ID_F),
            (PUBLIC_ID_EARLY, PUBLIC_ID_F),
            (PUBLIC_ID_MIDDLE, PUBLIC_ID_LATE),
            (PUBLIC_ID_LATE, PUBLIC_ID_E),
            (PUBLIC_ID_MIDDLE, PUBLIC_ID_E),
        ]);

        let clusters = detect_contradiction_clusters_with_threshold(&graph, 0.50);

        assert_eq!(clusters.len(), 2);
        assert_eq!(
            clusters
                .iter()
                .map(|cluster| cluster.exemplar_memory_ids[0].as_str())
                .collect::<Vec<_>>(),
            vec![PUBLIC_ID_EARLY, PUBLIC_ID_MIDDLE]
        );
        assert!(
            clusters
                .iter()
                .all(|cluster| cluster.internal_contradictions == 3)
        );
    }

    #[test]
    fn contradiction_clusters_ignore_pairs_below_minimum_size() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([("a", "b")]);

        let clusters = detect_contradiction_clusters_with_threshold(&graph, 0.0);

        assert!(clusters.is_empty());
    }

    #[test]
    fn contradiction_clusters_ignore_scattered_contradictions() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([("a", "b"), ("c", "d"), ("e", "f")]);

        let clusters = detect_contradiction_clusters(&graph);

        assert!(clusters.is_empty());
    }

    #[test]
    fn contradiction_clusters_cap_exemplars_for_large_incoherent_cluster() {
        let graph = Graph::complete_graph(CompatibilityMode::Strict, 5);

        let clusters = detect_contradiction_clusters_with_threshold(&graph, 0.20);

        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].size, 5);
        assert_eq!(clusters[0].internal_contradictions, 10);
        assert_eq!(clusters[0].density, 1.0);
        assert_eq!(clusters[0].severity, ContradictionSeverity::Incoherent);
        assert_eq!(clusters[0].exemplar_memory_ids.len(), 3);
    }

    #[test]
    fn contradiction_clusters_include_density_at_threshold() {
        let graph = Graph::complete_graph(CompatibilityMode::Strict, 5);

        let clusters_at_boundary = detect_contradiction_clusters_with_threshold(&graph, 1.0);
        let clusters_above_boundary = detect_contradiction_clusters_with_threshold(&graph, 1.01);

        assert_eq!(clusters_at_boundary.len(), 1);
        assert_eq!(clusters_at_boundary[0].density, 1.0);
        assert_eq!(clusters_above_boundary.len(), 1);
    }

    #[test]
    fn contradiction_policy_uses_graph_config_override() {
        let mut graph = Graph::new(CompatibilityMode::Strict);
        let _ = graph.extend_edges_unrecorded([("a", "b"), ("b", "c")]);
        let permissive_policy = ContradictionClusterPolicy::from_optional_config(Some(0.50));
        let strict_policy = ContradictionClusterPolicy::from_optional_config(Some(0.75));

        assert_eq!(permissive_policy.density_threshold, 0.50);
        assert_eq!(
            detect_contradiction_clusters_with_policy(&graph, permissive_policy).len(),
            1
        );
        assert!(detect_contradiction_clusters_with_policy(&graph, strict_policy).is_empty());
    }
}
