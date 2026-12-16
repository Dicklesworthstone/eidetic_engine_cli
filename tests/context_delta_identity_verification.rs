//! End-to-end acceptance tests for recomputed context-delta pack identity
//! verification (issue #100).
//!
//! Covers all three acceptance criteria against real workspace SQLite stores
//! and real full-pack generation:
//! 1. Generate a full target pack and a delta from the same eligible records;
//!    applying the delta produces identical canonical bytes, ordering, and
//!    versioned BLAKE3 digest as a fresh build.
//! 2. Keep workspace, feature flags, prior digest, and generation valid while
//!    (a) changing only the claimed target digest and (b) changing the payload
//!    while retaining its original digest (or copying prior's digest); both
//!    fail with typed `DigestMismatch` / `requires_full_refresh() == true`
//!    without advancing the cached baseline.
//! 3. Exercise reordering, repeated deltas, removal, truncation (both digest
//!    and JSON wire), and unsupported digest versions, confirming diagnostic
//!    output contains no private record bytes.

use std::collections::BTreeMap;
use std::path::Path;

use ee::cli::context_delta_canonical_snapshot_from_response;
use ee::core::context::{ContextPackOptions, ContextPackOutputOptions, run_context_pack};
use ee::core::context_delta::{
    CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1, ContextDeltaEnvelope, ContextDeltaErrorKind,
    ContextDeltaFieldChange, ContextDeltaItemSnapshot, ContextDeltaModifiedItem,
    ContextDeltaOptions, ContextDeltaPackSnapshot, compute_context_delta,
};
use ee::core::init::{InitOptions, init_workspace};
use ee::core::memory::{RememberMemoryOptions, remember_memory};
use ee::models::{MemoryScope, QueryFilters, RedactionLevel};
use ee::search::SpeedMode;
use serde_json::json;

type TestResult<T = ()> = Result<T, String>;

const WORKSPACE_ID: &str = "wsp_delta_identity_acceptance";
const FLAGS_HASH: &str = "blake3:policy_flags_acceptance_v1";
const PRIVATE_CANARY: &str = "PRIVATE-RECORD-SECRET-CANARY-99142";

fn init_real_workspace(dir: &Path) -> TestResult {
    let report = init_workspace(&InitOptions {
        workspace_path: dir.to_path_buf(),
        dry_run: false,
        repair_plan: false,
        force: false,
        allow_symlink: false,
        skip_boilerplate: true,
    });
    if !report.status.is_success() {
        return Err(format!("init_workspace failed: {report:?}"));
    }
    Ok(())
}

fn remember(workspace: &Path, content: &str) -> TestResult {
    let opts = RememberMemoryOptions {
        workspace_path: workspace,
        database_path: None,
        content,
        workflow_id: None,
        level: "semantic",
        kind: "note",
        tags: Some("delta-identity,acceptance"),
        confidence: 0.9,
        source: None,
        allow_secret_mention: false,
        valid_from: None,
        valid_to: None,
        dry_run: false,
        auto_link: false,
        propose_candidates: false,
    };
    remember_memory(&opts).map_err(|err| format!("remember_memory failed: {err}"))?;
    Ok(())
}

fn build_real_canonical_pack(
    workspace: &Path,
    query: &str,
    db_generation: u64,
) -> TestResult<ContextDeltaPackSnapshot> {
    let opts = ContextPackOptions {
        no_global: true,
        task_paths: Vec::new(),
        workspace_path: workspace.to_path_buf(),
        database_path: Some(workspace.join(".ee").join("ee.db")),
        index_dir: Some(workspace.join(".ee").join("index")),
        query: query.to_owned(),
        bead_id: None,
        speed: SpeedMode::Instant,
        source_mode: ee::core::search::SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        filters: QueryFilters::default(),
        profile: None,
        max_tokens: Some(600),
        candidate_pool: Some(25),
        max_results: None,
        include_tombstoned: false,
        as_of: None,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: None,
        redaction_level: RedactionLevel::Minimal,
        memory_scope: MemoryScope::default(),
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: ee::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: ContextPackOutputOptions::default(),
        persist_pack: false,
        baseline_write: None,
        no_lod: false,
    };
    let response = run_context_pack(&opts).map_err(|err| format!("run_context_pack: {err}"))?;
    let rendered_json = ee::output::render_context_response_json(&response);
    let snapshot = context_delta_canonical_snapshot_from_response(
        &response,
        db_generation,
        rendered_json.len() as u64,
    );
    snapshot
        .verify_canonical_identity()
        .map_err(|err| format!("fresh pack failed canonical self-check: {err}"))?;
    Ok(snapshot)
}

fn scoped_delta_bytes(
    prior: &ContextDeltaPackSnapshot,
    target: &ContextDeltaPackSnapshot,
) -> TestResult<(ContextDeltaEnvelope, Vec<u8>)> {
    let mut delta = compute_context_delta(prior, target, ContextDeltaOptions::new(None))
        .map_err(|err| format!("compute_context_delta: {err}"))?;
    delta.data.workspace_id = Some(WORKSPACE_ID.to_owned());
    delta.data.prior_feature_flag_set_hash = Some(FLAGS_HASH.to_owned());
    delta.data.new_feature_flag_set_hash = Some(FLAGS_HASH.to_owned());
    let wire = serde_json::to_vec(&delta).map_err(|err| format!("serialize delta: {err}"))?;
    Ok((delta, wire))
}

fn flip_last_hex_digit(digest: &str) -> String {
    let mut mutated = digest.to_owned();
    let replacement = if mutated.ends_with('0') { '1' } else { '0' };
    mutated.pop();
    mutated.push(replacement);
    mutated
}

#[test]
fn acceptance_1_full_pack_and_applied_delta_produce_identical_bytes_ordering_and_digest()
-> TestResult {
    let dir = tempfile::tempdir().map_err(|err| format!("tempdir: {err}"))?;
    init_real_workspace(dir.path())?;

    remember(
        dir.path(),
        "scheduler checkpoint protocol requires monotonic epoch verification before commit",
    )?;
    let prior = build_real_canonical_pack(dir.path(), "scheduler checkpoint epoch", 1)?;
    if prior.items.is_empty() {
        return Err("expected at least one eligible record in prior full pack".to_owned());
    }
    if !prior
        .pack_hash
        .starts_with(CONTEXT_DELTA_SNAPSHOT_DIGEST_PREFIX_V1)
    {
        return Err(format!(
            "expected versioned canonical digest, got {}",
            prior.pack_hash
        ));
    }

    // Add a second eligible record, then generate BOTH a fresh full target pack
    // and a delta from the exact same eligible store state.
    remember(
        dir.path(),
        "scheduler checkpoint recovery replays verified WAL segments in epoch order",
    )?;
    let fresh_target = build_real_canonical_pack(dir.path(), "scheduler checkpoint epoch", 2)?;
    if fresh_target.items.len() <= prior.items.len() {
        return Err(format!(
            "expected additional eligible record in target pack: prior={} target={}",
            prior.items.len(),
            fresh_target.items.len()
        ));
    }

    let (delta, wire) = scoped_delta_bytes(&prior, &fresh_target)?;
    if !delta.emits_delta() {
        return Err("expected a real delta emission".to_owned());
    }

    let mut client_cache = prior;
    client_cache
        .apply_json_delta_scoped(&wire, WORKSPACE_ID, Some(FLAGS_HASH))
        .map_err(|err| format!("scoped delta apply failed: {err}"))?;

    if client_cache != fresh_target {
        return Err("applied delta snapshot differs from fresh full target pack".to_owned());
    }
    if client_cache.items != fresh_target.items {
        return Err("applied delta item ordering differs from fresh build".to_owned());
    }
    if client_cache.canonical_bytes() != fresh_target.canonical_bytes() {
        return Err("applied delta canonical bytes differ from fresh build".to_owned());
    }
    if client_cache.pack_hash != fresh_target.pack_hash {
        return Err("applied delta digest differs from fresh build".to_owned());
    }
    Ok(())
}

#[test]
fn acceptance_2_tampered_target_digest_and_tampered_payload_fail_without_advancing_cache()
-> TestResult {
    let dir = tempfile::tempdir().map_err(|err| format!("tempdir: {err}"))?;
    init_real_workspace(dir.path())?;
    remember(
        dir.path(),
        &format!("replication quorum invariant {PRIVATE_CANARY} phase one"),
    )?;
    let prior = build_real_canonical_pack(dir.path(), "replication quorum invariant", 10)?;

    remember(
        dir.path(),
        &format!("replication quorum invariant {PRIVATE_CANARY} phase two"),
    )?;
    let target = build_real_canonical_pack(dir.path(), "replication quorum invariant", 11)?;
    let (valid_delta, valid_wire) = scoped_delta_bytes(&prior, &target)?;

    // Case A: Workspace, flags, prior digest, and generations all correct; change ONLY claimed target digest.
    let mut wrong_digest = valid_delta.clone();
    wrong_digest.data.new_pack_hash = flip_last_hex_digit(&valid_delta.data.new_pack_hash);
    let wrong_digest_wire =
        serde_json::to_vec(&wrong_digest).map_err(|err| format!("serialize: {err}"))?;
    let mut cache = prior.clone();
    let err = cache
        .apply_json_delta_scoped(&wrong_digest_wire, WORKSPACE_ID, Some(FLAGS_HASH))
        .err()
        .ok_or_else(|| "tampered target digest unexpectedly succeeded".to_owned())?;
    if err.kind() != ContextDeltaErrorKind::DigestMismatch || !err.requires_full_refresh() {
        return Err(format!("unexpected error for tampered digest: {err:?}"));
    }
    if cache != prior {
        return Err("cache advanced despite tampered target digest".to_owned());
    }

    // Case B: Change payload while retaining original claimed target digest.
    let mut tampered_payload = valid_delta.clone();
    if let Some(added) = tampered_payload.data.items.added.first_mut() {
        added
            .fields
            .insert("tamperedField".to_owned(), json!(PRIVATE_CANARY));
    } else {
        tampered_payload.data.items.added.push(
            ContextDeltaItemSnapshot::new("mem_injected")
                .with_field("content", json!(PRIVATE_CANARY)),
        );
    }
    let tampered_payload_wire =
        serde_json::to_vec(&tampered_payload).map_err(|err| format!("serialize: {err}"))?;
    let err = cache
        .apply_json_delta_scoped(&tampered_payload_wire, WORKSPACE_ID, Some(FLAGS_HASH))
        .err()
        .ok_or_else(|| "tampered payload with original digest unexpectedly succeeded".to_owned())?;
    if err.kind() != ContextDeltaErrorKind::DigestMismatch || !err.requires_full_refresh() {
        return Err(format!("unexpected error for tampered payload: {err:?}"));
    }
    if err.to_string().contains(PRIVATE_CANARY) {
        return Err(format!("diagnostic leaked private record bytes: {err}"));
    }
    if cache != prior {
        return Err("cache advanced despite tampered payload".to_owned());
    }

    // Case C: Changed payload paired with copied prior digest must never succeed.
    let mut copied_prior = valid_delta;
    copied_prior.data.new_pack_hash = prior.pack_hash.clone();
    let copied_prior_wire =
        serde_json::to_vec(&copied_prior).map_err(|err| format!("serialize: {err}"))?;
    let err = cache
        .apply_json_delta_scoped(&copied_prior_wire, WORKSPACE_ID, Some(FLAGS_HASH))
        .err()
        .ok_or_else(|| "copied prior digest on changed payload succeeded".to_owned())?;
    if err.kind() != ContextDeltaErrorKind::DigestMismatch {
        return Err(format!("unexpected error for copied prior digest: {err:?}"));
    }
    if cache != prior {
        return Err("cache advanced on copied prior digest".to_owned());
    }

    // Prior generation remains completely usable for the genuine delta.
    cache
        .apply_json_delta_scoped(&valid_wire, WORKSPACE_ID, Some(FLAGS_HASH))
        .map_err(|err| format!("prior generation unusable after rejections: {err}"))?;
    if cache != target {
        return Err("retry of genuine delta did not match target pack".to_owned());
    }
    Ok(())
}

#[test]
fn acceptance_3_reordering_repeated_deltas_removal_truncation_unsupported_versions_and_privacy()
-> TestResult {
    let item_a = ContextDeltaItemSnapshot::new(format!("mem_a_{PRIVATE_CANARY}"))
        .with_field("content", json!(format!("alpha {PRIVATE_CANARY}")))
        .with_field("rank", json!(1));
    let item_b = ContextDeltaItemSnapshot::new(format!("mem_b_{PRIVATE_CANARY}"))
        .with_field("content", json!(format!("beta {PRIVATE_CANARY}")))
        .with_field("rank", json!(2));
    let item_c = ContextDeltaItemSnapshot::new(format!("mem_c_{PRIVATE_CANARY}"))
        .with_field("content", json!(format!("gamma {PRIVATE_CANARY}")))
        .with_field("rank", json!(3));

    let gen1 = ContextDeltaPackSnapshot::new_canonical(
        1,
        4096,
        150,
        vec![item_a.clone(), item_b.clone(), item_c.clone()],
        Some(FLAGS_HASH.to_owned()),
    );

    // 1. Reordering: swap order [c, a, b].
    let gen2_reordered = ContextDeltaPackSnapshot::new_canonical(
        2,
        4096,
        150,
        vec![item_c.clone(), item_a.clone(), item_b.clone()],
        Some(FLAGS_HASH.to_owned()),
    );
    if gen1.pack_hash == gen2_reordered.pack_hash {
        return Err("reordering items must change canonical pack digest".to_owned());
    }
    let (delta_1_to_2, wire_1_to_2) = scoped_delta_bytes(&gen1, &gen2_reordered)?;
    let mut cache = gen1.clone();
    cache
        .apply_json_delta_scoped(&wire_1_to_2, WORKSPACE_ID, Some(FLAGS_HASH))
        .map_err(|err| format!("reordering delta failed: {err}"))?;
    if cache != gen2_reordered || cache.canonical_bytes() != gen2_reordered.canonical_bytes() {
        return Err("reordered reconstruction diverged from fresh canonical pack".to_owned());
    }

    // 2. Repeated delta replay of gen1 -> gen2 after advancing must fail without rollback.
    let replay_err = cache
        .apply_json_delta_scoped(&wire_1_to_2, WORKSPACE_ID, Some(FLAGS_HASH))
        .err()
        .ok_or_else(|| "replayed delta unexpectedly succeeded".to_owned())?;
    if !replay_err.requires_full_refresh() || replay_err.to_string().contains(PRIVATE_CANARY) {
        return Err(format!("bad replay diagnostic: {replay_err}"));
    }
    if cache != gen2_reordered {
        return Err("replayed delta mutated cached generation".to_owned());
    }

    // 3. Removal + modification in gen2 -> gen3, then full removal to empty in gen3 -> gen4.
    let mut modified_a = item_a;
    modified_a.fields.insert(
        "content".to_owned(),
        json!(format!("updated {PRIVATE_CANARY}")),
    );
    let gen3_removed = ContextDeltaPackSnapshot::new_canonical(
        3,
        2048,
        80,
        vec![modified_a],
        Some(FLAGS_HASH.to_owned()),
    );
    let (_, wire_2_to_3) = scoped_delta_bytes(&gen2_reordered, &gen3_removed)?;
    cache
        .apply_json_delta_scoped(&wire_2_to_3, WORKSPACE_ID, Some(FLAGS_HASH))
        .map_err(|err| format!("removal+modification delta failed: {err}"))?;
    if cache != gen3_removed || cache.canonical_bytes() != gen3_removed.canonical_bytes() {
        return Err("removal reconstruction diverged from fresh build".to_owned());
    }

    let gen4_empty =
        ContextDeltaPackSnapshot::new_canonical(4, 512, 0, Vec::new(), Some(FLAGS_HASH.to_owned()));
    let (delta_3_to_4, wire_3_to_4) = scoped_delta_bytes(&gen3_removed, &gen4_empty)?;

    // 4. Truncation: both truncated JSON wire AND truncated digest fail without mutating cache.
    let truncated_wire = &wire_3_to_4[..wire_3_to_4.len() / 2];
    let trunc_wire_err = cache
        .apply_json_delta_scoped(truncated_wire, WORKSPACE_ID, Some(FLAGS_HASH))
        .err()
        .ok_or_else(|| "truncated wire JSON unexpectedly succeeded".to_owned())?;
    if !trunc_wire_err.requires_full_refresh()
        || trunc_wire_err.to_string().contains(PRIVATE_CANARY)
    {
        return Err(format!("bad truncated-wire diagnostic: {trunc_wire_err}"));
    }
    if cache != gen3_removed {
        return Err("truncated wire mutated cache".to_owned());
    }

    // 5. Truncated and unsupported digest versions fail closed with zero private bytes leaked.
    for bad_digest in [
        format!("blake3:v1:{}", "a".repeat(32)),
        format!("blake3:v1:{}", "a".repeat(63)),
        "blake3:v1:".to_owned(),
        format!("blake3:v2:{}", "b".repeat(64)),
        format!("blake3:v99:{}", "c".repeat(64)),
        format!("blake3:{}", "d".repeat(64)),
        format!("sha256:{}", "e".repeat(64)),
        format!("blake3:v2:{PRIVATE_CANARY}"),
    ] {
        let mut unsupported = delta_3_to_4.clone();
        unsupported.data.new_pack_hash = bad_digest.clone();
        let wire = serde_json::to_vec(&unsupported).map_err(|err| format!("serialize: {err}"))?;
        let err = cache
            .apply_json_delta_scoped(&wire, WORKSPACE_ID, Some(FLAGS_HASH))
            .err()
            .ok_or_else(|| format!("unsupported digest {bad_digest} unexpectedly succeeded"))?;
        if err.kind() != ContextDeltaErrorKind::UnsupportedDigestVersion
            || !err.requires_full_refresh()
        {
            return Err(format!(
                "wrong error kind for {bad_digest}: {:?} ({err})",
                err.kind()
            ));
        }
        if err.to_string().contains(PRIVATE_CANARY) || err.to_string().contains(&bad_digest) {
            return Err(format!(
                "unsupported-version diagnostic leaked private data: {err}"
            ));
        }
        if cache != gen3_removed {
            return Err("unsupported digest version mutated cache".to_owned());
        }
    }

    // Also verify edit-precondition failure never echoes private record bytes.
    let mut bad_edit = delta_1_to_2;
    bad_edit.data.items.modified.push(ContextDeltaModifiedItem {
        id: format!("mem_a_{PRIVATE_CANARY}"),
        field_changes: BTreeMap::from([(
            "content".to_owned(),
            ContextDeltaFieldChange::Pair([
                json!(format!("wrong {PRIVATE_CANARY}")),
                json!(format!("new {PRIVATE_CANARY}")),
            ]),
        )]),
    });
    let err = bad_edit
        .apply_to_snapshot(&gen1)
        .err()
        .ok_or_else(|| "invalid edit unexpectedly succeeded".to_owned())?;
    if err.to_string().contains(PRIVATE_CANARY) {
        return Err(format!("edit failure leaked private bytes: {err}"));
    }

    // Finally advance gen3 -> gen4 cleanly proving cache remained healthy.
    cache
        .apply_json_delta_scoped(&wire_3_to_4, WORKSPACE_ID, Some(FLAGS_HASH))
        .map_err(|err| format!("final removal delta failed: {err}"))?;
    if cache != gen4_empty || cache.canonical_bytes() != gen4_empty.canonical_bytes() {
        return Err("empty pack reconstruction diverged from fresh build".to_owned());
    }
    Ok(())
}
