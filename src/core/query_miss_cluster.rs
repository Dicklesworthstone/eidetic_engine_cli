//! bd-1n0np.6.4 — query-miss clustering into knowledge-gap candidates.
//!
//! Clusters low-utility/missed searches (from the query-miss ledger,
//! bd-1n0np.6.3) into knowledge-gap candidates: a tight cluster of repeated
//! misses on the same topic is an honest signal that the store lacks a memory
//! the swarm keeps reaching for. The result is REPORTING/ADVISORY only — tight
//! clusters become `knowledge_gap` curation candidates routed through the curate
//! pipeline and surfaced in `ee swarm brief`; nothing here writes memory.
//!
//! This core is pure and deterministic: misses are grouped by a normalized,
//! order-independent token-set key (so paraphrases collapse), and output is
//! sorted. A richer similarity clustering (fnx Louvain / DBSCAN over miss
//! embeddings) is a future enrichment over this reporting-first core; the
//! caller loads ledger rows and routes the candidates into `curate`.

use std::collections::{BTreeMap, BTreeSet};

/// Default minimum total misses in a cluster before it is proposed as a
/// knowledge-gap candidate (a one-off miss is noise, not a gap).
pub const KNOWLEDGE_GAP_MIN_CLUSTER_MISSES: u32 = 3;

/// One observed missed/low-utility query from the ledger (bd-1n0np.6.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueryMissObservation {
    pub query: String,
    pub miss_count: u32,
}

/// A proposed knowledge-gap candidate: a tight cluster of repeated misses.
/// Advisory only — the caller routes it into the curate pipeline for review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KnowledgeGapCandidate {
    /// Normalized cluster key (order-independent token set).
    pub cluster_key: String,
    /// A stable representative query (lexicographically smallest member).
    pub representative_query: String,
    /// Total misses across the cluster.
    pub miss_count: u32,
    /// Distinct member queries, sorted.
    pub member_queries: Vec<String>,
}

/// Order-independent normalized key for a query: lowercased, punctuation-split,
/// stopword-filtered, deduplicated, sorted token set. Paraphrases that differ
/// only by word order, casing, minor punctuation, or filler words collapse to
/// the same key. Empty for blank/whitespace-only queries.
#[must_use]
pub fn query_cluster_key(query: &str) -> String {
    let mut tokens: Vec<String> = crate::util::normalized_word_tokens(query)
        .into_iter()
        .filter(|token| !is_query_cluster_stopword(token))
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens.join(" ")
}

/// Versioned, opaque grouping identity for miss telemetry. The existing
/// `queryHash` remains the exact query identity used by audit joins. Only this
/// additional digest groups ordinary prose with equivalent normalized words;
/// neither the words nor an embedding are persisted.
pub(crate) fn query_miss_cluster_hash(query: &str) -> Option<String> {
    let key = query_cluster_key(query);
    if key.is_empty() {
        return None;
    }
    // A word set must not turn `deploy -production` into `deploy production`,
    // or make C++, C#, quoted phrases, field filters and paths interchangeable.
    // Preserve exact identity for syntax-bearing queries. This deliberately
    // prefers a missed grouping over inventing a shared technical need.
    let (kind, value) = if query_has_structured_syntax(query) {
        ("literal", query)
    } else {
        ("words", key.as_str())
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ee.query_miss_cluster.v1\0");
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(value.as_bytes());
    Some(format!("qmc:v1:blake3:{}", hasher.finalize().to_hex()))
}

fn query_has_structured_syntax(query: &str) -> bool {
    let mut chars = query.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_alphanumeric()
            || ch.is_whitespace()
            || unicode_normalization::char::is_combining_mark(ch)
            || matches!(ch, ',' | ';' | '!' | '?' | '，' | '；' | '！' | '？' | '。')
        {
            continue;
        }
        if ch == '.' && chars.peek().is_none_or(|next| next.is_whitespace()) {
            continue;
        }
        return true;
    }
    false
}

/// Accept only the current fingerprint format. Malformed or future-version
/// audit fields must fall back to exact query hashes, never become grouping
/// keys or leak arbitrary stored text into public reports.
pub(crate) fn validated_query_miss_cluster_hash(value: &str) -> Option<&str> {
    let digest = value.strip_prefix("qmc:v1:blake3:")?;
    (digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then_some(value)
}

/// Upgrade a retained exact query's older rows when the ledger contains one
/// unambiguous current fingerprint for that same identity. Conflicting valid
/// fingerprints force that exact query back to exact-only grouping; they must
/// not bridge otherwise unrelated groups through a malformed audit history.
pub(crate) fn resolved_query_miss_cluster_hashes<'a>(
    observations: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> BTreeMap<&'a str, Option<&'a str>> {
    let mut by_query: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (query_hash, cluster_hash) in observations {
        let query_hash = query_hash.trim();
        if query_hash.is_empty() {
            continue;
        }
        if let Some(hash) = cluster_hash.and_then(validated_query_miss_cluster_hash) {
            by_query.entry(query_hash).or_default().insert(hash);
        }
    }
    by_query
        .into_iter()
        .map(|(query_hash, hashes)| {
            let cluster_hash = if hashes.len() == 1 {
                hashes.first().copied()
            } else {
                None
            };
            (query_hash, cluster_hash)
        })
        .collect()
}

fn is_query_cluster_stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "and"
            | "are"
            | "for"
            | "how"
            | "i"
            | "in"
            | "is"
            | "of"
            | "on"
            | "the"
            | "to"
            | "what"
            | "why"
            | "with"
    )
}

/// Cluster query misses into knowledge-gap candidates (bd-1n0np.6.4).
/// Deterministic: misses are grouped by [`query_cluster_key`], blank queries are
/// dropped, clusters below `min_cluster_misses` are excluded, and both the
/// candidate list and each member list are sorted.
#[must_use]
pub fn cluster_query_misses(
    observations: &[QueryMissObservation],
    min_cluster_misses: u32,
) -> Vec<KnowledgeGapCandidate> {
    // cluster key -> (total miss count, distinct member queries)
    let mut clusters: BTreeMap<String, (u32, BTreeSet<String>)> = BTreeMap::new();
    for observation in observations {
        let query = observation.query.trim();
        if query.is_empty() {
            continue;
        }
        let key = query_cluster_key(query);
        if key.is_empty() {
            continue;
        }
        let entry = clusters.entry(key).or_insert((0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(observation.miss_count);
        entry.1.insert(query.to_string());
    }

    clusters
        .into_iter()
        .filter(|(_, (miss_count, _))| *miss_count >= min_cluster_misses)
        .map(|(cluster_key, (miss_count, members))| {
            let member_queries: Vec<String> = members.into_iter().collect();
            let representative_query = member_queries
                .first()
                .cloned()
                .unwrap_or_else(|| cluster_key.clone());
            KnowledgeGapCandidate {
                cluster_key,
                representative_query,
                miss_count,
                member_queries,
            }
        })
        .collect()
}

/// One missed search read back from the query-miss audit log (bd-1n0np.6.3).
///
/// Legacy 6.3 rows store `queryHash` only, without text or vectors. This API
/// retains exact-repeat grouping for those callers. Current producers add a
/// versioned hash-only normalization fingerprint consumed separately below.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissAuditObservation {
    /// Opaque blake3 query hash (the only surviving query identity).
    pub query_hash: String,
    /// Why the search was recorded as a miss (e.g. `no_relevant_results`).
    pub reason: String,
}

/// A knowledge-gap candidate from repeated identical misses, hash-clustered.
/// Advisory only — a query the swarm keeps issuing with no useful result is an
/// honest signal the store lacks a memory, even when the text is redacted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepeatedMissGap {
    pub query_hash: String,
    pub miss_count: u32,
    /// Distinct miss reasons observed for this hash, sorted.
    pub reasons: Vec<String>,
}

/// Hash-only audit input with an optional versioned normalization fingerprint.
/// Kept separate from the exact-only public observation API for old callers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HashOnlyMissObservation {
    pub query_hash: String,
    pub query_cluster_hash: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HashOnlyMissCluster {
    pub query_cluster_hash: Option<String>,
    pub query_hashes: Vec<String>,
    pub miss_count: u32,
    pub reasons: Vec<String>,
}

/// Group current hash-only telemetry without changing exact query identities.
/// Legacy and invalid fingerprints retain the original exact-hash behavior
/// unless that exact query has one unambiguous fingerprint elsewhere in the input.
pub(crate) fn cluster_hash_only_misses(
    observations: &[HashOnlyMissObservation],
    min_misses: u32,
) -> Vec<HashOnlyMissCluster> {
    let resolved = resolved_query_miss_cluster_hashes(observations.iter().map(|observation| {
        (
            observation.query_hash.as_str(),
            observation.query_cluster_hash.as_deref(),
        )
    }));
    let mut by_key: BTreeMap<String, HashOnlyMissCluster> = BTreeMap::new();
    for observation in observations {
        let query_hash = observation.query_hash.trim();
        if query_hash.is_empty() {
            continue;
        }
        let cluster_hash = resolved.get(query_hash).copied().flatten();
        let key = cluster_hash.map_or_else(
            || format!("hash:{query_hash}"),
            |hash| format!("cluster:{hash}"),
        );
        let cluster = by_key.entry(key).or_insert_with(|| HashOnlyMissCluster {
            query_cluster_hash: cluster_hash.map(str::to_owned),
            query_hashes: Vec::new(),
            miss_count: 0,
            reasons: Vec::new(),
        });
        cluster.query_hashes.push(query_hash.to_owned());
        cluster.miss_count = cluster.miss_count.saturating_add(1);
        let reason = observation.reason.trim();
        if !reason.is_empty() {
            cluster.reasons.push(reason.to_owned());
        }
    }
    let mut clusters = by_key
        .into_values()
        .filter(|cluster| cluster.miss_count >= min_misses)
        .map(|mut cluster| {
            cluster.query_hashes.sort();
            cluster.query_hashes.dedup();
            cluster.reasons.sort();
            cluster.reasons.dedup();
            cluster
        })
        .collect::<Vec<_>>();
    clusters.sort_by(|left, right| {
        right
            .miss_count
            .cmp(&left.miss_count)
            .then_with(|| left.query_hashes.cmp(&right.query_hashes))
            .then_with(|| left.query_cluster_hash.cmp(&right.query_cluster_hash))
    });
    clusters
}

/// Cluster query-miss audit observations by exact query hash into knowledge-gap
/// candidates (bd-1n0np.6.4). Deterministic: grouped by hash, blank hashes
/// dropped, hashes seen fewer than `min_misses` times excluded, output sorted by
/// descending miss count then hash so the most-reached-for gaps surface first.
#[must_use]
pub fn cluster_repeated_misses(
    observations: &[MissAuditObservation],
    min_misses: u32,
) -> Vec<RepeatedMissGap> {
    // query hash -> (miss count, distinct reasons)
    let mut by_hash: BTreeMap<String, (u32, BTreeSet<String>)> = BTreeMap::new();
    for observation in observations {
        let hash = observation.query_hash.trim();
        if hash.is_empty() {
            continue;
        }
        let entry = by_hash
            .entry(hash.to_string())
            .or_insert((0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(1);
        let reason = observation.reason.trim();
        if !reason.is_empty() {
            entry.1.insert(reason.to_string());
        }
    }

    let mut gaps: Vec<RepeatedMissGap> = by_hash
        .into_iter()
        .filter(|(_, (miss_count, _))| *miss_count >= min_misses)
        .map(|(query_hash, (miss_count, reasons))| RepeatedMissGap {
            query_hash,
            miss_count,
            reasons: reasons.into_iter().collect(),
        })
        .collect();
    gaps.sort_by(|left, right| {
        right
            .miss_count
            .cmp(&left.miss_count)
            .then_with(|| left.query_hash.cmp(&right.query_hash))
    });
    gaps
}

#[cfg(test)]
mod tests {
    use super::{
        HashOnlyMissObservation, KNOWLEDGE_GAP_MIN_CLUSTER_MISSES, MissAuditObservation,
        QueryMissObservation, cluster_hash_only_misses, cluster_query_misses,
        cluster_repeated_misses, query_cluster_key, query_miss_cluster_hash,
        validated_query_miss_cluster_hash,
    };

    fn miss_audit(query_hash: &str, reason: &str) -> MissAuditObservation {
        MissAuditObservation {
            query_hash: query_hash.to_string(),
            reason: reason.to_string(),
        }
    }

    fn miss(query: &str, count: u32) -> QueryMissObservation {
        QueryMissObservation {
            query: query.to_string(),
            miss_count: count,
        }
    }

    #[test]
    fn miss_fingerprints_group_unicode_prose_without_erasing_query_syntax() {
        for variants in [
            ["Ошибка памяти", "ПАМЯТИ ошибка!", "ошибка, памяти."],
            ["CAFÉ timeout", "timeout cafe\u{301}!", "café, timeout"],
            ["資料 復元", "復元 資料。", "資料，復元"],
        ] {
            let expected = query_miss_cluster_hash(variants[0]);
            assert!(expected.is_some());
            for query in variants {
                assert_eq!(query_miss_cluster_hash(query), expected);
            }
        }
        for (left, right) in [
            ("café timeout", "cafe timeout"),
            ("資料 復元", "資料 検索"),
            ("deploy production", "deploy -production"),
            ("deploy production", "do not deploy production"),
            ("C++ memory", "C# memory"),
            ("src/Foo.rs", "src/foo.rs"),
            ("title:release", "title release"),
            ("\"alpha beta\"", "\"beta alpha\""),
            ("foo_bar", "foo bar"),
        ] {
            assert_ne!(
                query_miss_cluster_hash(left),
                query_miss_cluster_hash(right)
            );
        }
        assert_eq!(query_miss_cluster_hash("   "), None);
        assert_eq!(query_miss_cluster_hash("!?"), None);
    }

    #[test]
    fn miss_fingerprint_validation_rejects_unknown_versions_and_arbitrary_text() {
        let valid = format!("qmc:v1:blake3:{}", "0123456789abcdef".repeat(4));
        assert_eq!(
            validated_query_miss_cluster_hash(&valid),
            Some(valid.as_str())
        );
        for invalid in [
            valid.replacen("v1", "v2", 1),
            valid.replacen('f', "F", 1),
            valid[..valid.len() - 1].to_owned(),
            format!("{valid}0"),
            "qmc:v1:blake3:secret query text".to_owned(),
            format!(" {valid}"),
            String::new(),
        ] {
            assert_eq!(validated_query_miss_cluster_hash(&invalid), None);
        }
    }

    #[test]
    fn hash_only_groups_keep_member_hashes_and_legacy_invalid_controls() {
        let mut observations = Vec::new();
        for (index, query) in ["Ошибка памяти", "ПАМЯТИ ошибка!", "ошибка, памяти"]
            .into_iter()
            .enumerate()
        {
            observations.push(HashOnlyMissObservation {
                query_hash: format!("exact_{index}"),
                query_cluster_hash: query_miss_cluster_hash(query),
                reason: "empty_results".to_owned(),
            });
            observations.push(HashOnlyMissObservation {
                query_hash: "legacy_exact".to_owned(),
                query_cluster_hash: None,
                reason: "weak_query_recall".to_owned(),
            });
            observations.push(HashOnlyMissObservation {
                query_hash: format!("invalid_{index}"),
                query_cluster_hash: Some("qmc:v1:blake3:invalid".to_owned()),
                reason: "empty_results".to_owned(),
            });
        }
        let forward = cluster_hash_only_misses(&observations, 3);
        observations.reverse();
        assert_eq!(forward, cluster_hash_only_misses(&observations, 3));
        assert_eq!(forward.len(), 2);
        assert_eq!(forward[0].query_hashes, ["exact_0", "exact_1", "exact_2"]);
        assert!(forward[0].query_cluster_hash.is_some());
        assert_eq!(forward[0].miss_count, 3);
        assert_eq!(forward[1].query_hashes, ["legacy_exact"]);
        assert!(forward[1].query_cluster_hash.is_none());
        assert_eq!(forward[1].miss_count, 3);
    }

    #[test]
    fn retained_misses_join_one_known_fingerprint_but_conflicts_never_bridge_groups() {
        let first = query_miss_cluster_hash("restore snapshots");
        let second = query_miss_cluster_hash("rotate credentials");
        let mut observations = [None, Some("invalid".to_owned()), first.clone()]
            .into_iter()
            .map(|query_cluster_hash| HashOnlyMissObservation {
                query_hash: "exact_retained".to_owned(),
                query_cluster_hash,
                reason: "empty_results".to_owned(),
            })
            .collect::<Vec<_>>();
        let mixed = cluster_hash_only_misses(&observations, 3);
        observations.reverse();
        assert_eq!(mixed, cluster_hash_only_misses(&observations, 3));
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].miss_count, 3);
        assert_eq!(mixed[0].query_cluster_hash, first);

        observations.push(HashOnlyMissObservation {
            query_hash: "exact_retained".to_owned(),
            query_cluster_hash: second.clone(),
            reason: "empty_results".to_owned(),
        });
        for (query_hash, query_cluster_hash) in [("other_first", first), ("other_second", second)] {
            observations.push(HashOnlyMissObservation {
                query_hash: query_hash.to_owned(),
                query_cluster_hash,
                reason: "empty_results".to_owned(),
            });
        }
        let conflicting = cluster_hash_only_misses(&observations, 3);
        observations.reverse();
        assert_eq!(conflicting, cluster_hash_only_misses(&observations, 3));
        assert_eq!(conflicting.len(), 1);
        assert_eq!(conflicting[0].query_hashes, ["exact_retained"]);
        assert_eq!(conflicting[0].miss_count, 4);
        assert!(conflicting[0].query_cluster_hash.is_none());
    }

    #[test]
    fn cluster_key_is_order_and_case_independent() {
        assert_eq!(
            query_cluster_key("Fix flaky Socket timeout"),
            query_cluster_key("socket TIMEOUT flaky fix")
        );
        assert_eq!(
            query_cluster_key("kubernetes pod eviction policy"),
            query_cluster_key("pod eviction policy for kubernetes"),
            "filler words should not split equivalent miss demand",
        );
        assert_eq!(
            query_cluster_key("cargo-build failure"),
            query_cluster_key("cargo build failure"),
            "minor punctuation should not split equivalent miss demand",
        );
        assert_eq!(query_cluster_key("   "), "");
    }

    #[test]
    fn multilingual_misses_keep_distinct_topics_and_accumulate_repeated_demand() {
        let observations = vec![
            miss("Ошибка памяти", 2),
            miss("ПАМЯТИ ошибка!", 1),
            miss("資料 復元", 2),
            miss("復元、資料", 1),
            miss("café timeout", 2),
            miss("TIMEOUT cafe\u{301}", 1),
            miss("cafe timeout", 3),
        ];
        let candidates = cluster_query_misses(&observations, 3);
        assert_eq!(candidates.len(), 4);
        assert!(candidates.iter().all(|candidate| candidate.miss_count == 3));
        for query in ["ошибка памяти", "資料 復元", "café timeout", "cafe timeout"]
        {
            assert!(
                candidates
                    .iter()
                    .any(|candidate| candidate.cluster_key == query_cluster_key(query)),
                "missing knowledge gap for {query}",
            );
        }
        assert_eq!(query_cluster_key("नमस्ते स्मृति"), "नमस्ते स्मृति");
        let mut reversed = observations;
        reversed.reverse();
        assert_eq!(candidates, cluster_query_misses(&reversed, 3));
    }

    #[test]
    fn paraphrased_misses_cluster_into_one_candidate() {
        let observations = vec![
            miss("fix flaky socket timeout", 2),
            miss("socket timeout flaky fix", 3),
            miss("unrelated cargo build error", 1),
        ];
        let candidates = cluster_query_misses(&observations, KNOWLEDGE_GAP_MIN_CLUSTER_MISSES);
        // The socket-timeout paraphrases (2+3=5 >= 3) cluster; the lone cargo
        // miss (1 < 3) is below threshold.
        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.miss_count, 5);
        assert_eq!(candidate.member_queries.len(), 2);
        assert_eq!(candidate.representative_query, "fix flaky socket timeout");
    }

    #[test]
    fn below_threshold_and_blank_are_excluded() {
        let observations = vec![miss("one off miss", 1), miss("   ", 9)];
        let candidates = cluster_query_misses(&observations, 3);
        assert!(candidates.is_empty());
    }

    #[test]
    fn clustering_is_deterministic_and_order_independent() {
        let forward = vec![
            miss("disk pressure cleanup", 2),
            miss("cleanup disk pressure", 2),
            miss("rch worker offline", 4),
        ];
        let mut reversed = forward.clone();
        reversed.reverse();

        let first = cluster_query_misses(&forward, 3);
        let second = cluster_query_misses(&reversed, 3);
        assert_eq!(first, second, "clustering is independent of input order");
        assert_eq!(first.len(), 2); // disk-pressure cluster (4) + rch cluster (4)
    }

    #[test]
    fn repeated_misses_below_threshold_are_excluded() {
        let observations = vec![
            miss_audit("blake3:aaa", "no_relevant_results"),
            miss_audit("blake3:aaa", "no_relevant_results"),
            miss_audit("blake3:aaa", "weak_query_recall"),
            miss_audit("blake3:bbb", "no_relevant_results"),
            miss_audit("   ", "no_relevant_results"),
        ];
        let gaps = cluster_repeated_misses(&observations, KNOWLEDGE_GAP_MIN_CLUSTER_MISSES);
        // aaa repeated 3x (>=3) is a gap; bbb (1) and the blank hash are excluded.
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].query_hash, "blake3:aaa");
        assert_eq!(gaps[0].miss_count, 3);
        // Distinct reasons are collected and sorted.
        assert_eq!(
            gaps[0].reasons,
            vec![
                "no_relevant_results".to_string(),
                "weak_query_recall".to_string()
            ]
        );
    }

    #[test]
    fn repeated_misses_rank_by_count_then_hash_deterministically() {
        let observations = vec![
            miss_audit("blake3:zzz", "no_relevant_results"),
            miss_audit("blake3:zzz", "no_relevant_results"),
            miss_audit("blake3:zzz", "no_relevant_results"),
            miss_audit("blake3:aaa", "no_relevant_results"),
            miss_audit("blake3:aaa", "no_relevant_results"),
            miss_audit("blake3:aaa", "no_relevant_results"),
            miss_audit("blake3:aaa", "no_relevant_results"),
        ];
        let mut reversed = observations.clone();
        reversed.reverse();
        let first = cluster_repeated_misses(&observations, 3);
        let second = cluster_repeated_misses(&reversed, 3);
        assert_eq!(
            first, second,
            "hash clustering is independent of input order"
        );
        // aaa (4 misses) outranks zzz (3 misses) despite the lexical order.
        assert_eq!(first[0].query_hash, "blake3:aaa");
        assert_eq!(first[0].miss_count, 4);
        assert_eq!(first[1].query_hash, "blake3:zzz");
    }
}
