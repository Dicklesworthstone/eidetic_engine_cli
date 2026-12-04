//! Write-immune advisory-quarantine tests (bd-1n0np.8.8) over the landed pure
//! logic in `ee::core::write_owner`: `compute_source_write_stats` +
//! `evaluate_write_immune_quarantine`.
//!
//! `write_owner.rs` already unit-tests stats determinism, threshold trips, and
//! whitelist bypass. These cover the remaining 8.8 invariants:
//! - the GENEROUS-THRESHOLD FALSE-POSITIVE GUARD (a legit, evidenced source is
//!   never falsely held);
//! - NEVER A GLOBAL WRITE STALL: decisions are strictly per-source, so an
//!   abusive source's quarantine does not affect a clean source;
//! - high-trust-without-evidence abuse trips the dedicated reason.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use ee::core::write_owner::{
    WriteImmuneQuarantineConfig, WriteStreamObservation, WriteStreamStatsConfig,
    build_write_immune_quarantine_input, compute_source_write_stats,
    evaluate_write_immune_quarantine,
};

fn obs(
    source: &str,
    content: &str,
    trust_class: &str,
    evidence: bool,
    at_ms: u64,
) -> WriteStreamObservation {
    WriteStreamObservation::memory_create(
        source.to_string(),
        content,
        trust_class,
        if evidence {
            Some("file://AGENTS.md#L1")
        } else {
            None
        },
        at_ms,
    )
}

fn window() -> WriteStreamStatsConfig {
    WriteStreamStatsConfig::new(0, 1_000_000, 3)
}

#[test]
fn clean_source_under_defaults_is_not_falsely_quarantined() {
    // Distinct content + full evidence + low count -> every ratio is 0 and the
    // count is well under any generous default. Must NOT be held.
    let config = WriteImmuneQuarantineConfig::default();
    let observations = vec![
        obs(
            "legit",
            "alpha release checklist item one",
            "agent_assertion",
            true,
            10,
        ),
        obs(
            "legit",
            "beta rollout verification step two",
            "agent_assertion",
            true,
            20,
        ),
        obs(
            "legit",
            "gamma migration sequencing note three",
            "agent_assertion",
            true,
            30,
        ),
    ];
    let stats = compute_source_write_stats(&observations, window());
    let row = stats
        .iter()
        .find(|stats| stats.source_id == "legit")
        .expect("legit stats present");
    let decision = evaluate_write_immune_quarantine(row, &config);
    assert_eq!(
        decision.action, "allow",
        "a clean evidenced source must not be falsely quarantined; reasons={:?}",
        decision.reasons
    );
    assert!(decision.reasons.is_empty());
    assert!(!decision.whitelisted);
}

#[test]
fn per_source_decisions_are_isolated_never_a_global_stall() {
    // One abusive source (count over the generous write limit) alongside a clean
    // source. The abusive source is held; the clean source is unaffected — the
    // hold is per-source advisory, never a global write lock.
    let config = WriteImmuneQuarantineConfig::default();
    let mut observations = Vec::new();
    for i in 0..(config.max_writes_per_window + 5) {
        observations.push(obs(
            "spammer",
            "identical duplicated burst content",
            "agent_assertion",
            false,
            u64::from(i),
        ));
    }
    observations.push(obs(
        "legit",
        "distinct evidenced write one",
        "agent_assertion",
        true,
        5,
    ));
    observations.push(obs(
        "legit",
        "distinct evidenced write two",
        "agent_assertion",
        true,
        6,
    ));

    let stats = compute_source_write_stats(&observations, window());
    let spammer = stats
        .iter()
        .find(|stats| stats.source_id == "spammer")
        .expect("spammer stats present");
    let legit = stats
        .iter()
        .find(|stats| stats.source_id == "legit")
        .expect("legit stats present");

    assert_eq!(
        evaluate_write_immune_quarantine(spammer, &config).action,
        "quarantine",
        "the abusive burst source must trip advisory quarantine"
    );
    assert_eq!(
        evaluate_write_immune_quarantine(legit, &config).action,
        "allow",
        "a clean source must be unaffected by another source's quarantine (no global write stall)"
    );
}

#[test]
fn high_trust_writes_without_evidence_trip_the_dedicated_reason() {
    // Few distinct writes (under the write-count limit) claiming a high-trust
    // class with no evidence. With an explicit low high-trust threshold this must
    // trip the dedicated high-trust-missing-evidence reason.
    let config = WriteImmuneQuarantineConfig {
        max_high_trust_missing_evidence_ratio: 0.5,
        max_missing_evidence_ratio: 0.5,
        ..WriteImmuneQuarantineConfig::default()
    };
    let observations = vec![
        obs(
            "forger",
            "asserted fact one distinct",
            "human_explicit",
            false,
            10,
        ),
        obs(
            "forger",
            "asserted fact two distinct",
            "human_explicit",
            false,
            20,
        ),
        obs(
            "forger",
            "asserted fact three distinct",
            "human_explicit",
            false,
            30,
        ),
    ];
    let stats = compute_source_write_stats(&observations, window());
    let row = stats
        .iter()
        .find(|stats| stats.source_id == "forger")
        .expect("forger stats present");
    let decision = evaluate_write_immune_quarantine(row, &config);
    assert_eq!(decision.action, "quarantine");
    assert!(
        decision
            .reasons
            .iter()
            .any(|reason| reason.code == "high_trust_missing_evidence_ratio_exceeded"),
        "high-trust writes without evidence must trip the dedicated reason; reasons={:?}",
        decision.reasons
    );
}

#[test]
fn high_trust_missing_evidence_ratio_uses_high_trust_denominator() {
    // A single unsupported high-trust write should not be diluted by many
    // low-trust evidenced writes from the same source.
    let config = WriteImmuneQuarantineConfig {
        max_writes_per_window: 100,
        max_near_duplicate_ratio: 1.0,
        max_missing_evidence_ratio: 1.0,
        max_high_trust_missing_evidence_ratio: 0.5,
        ..WriteImmuneQuarantineConfig::default()
    };
    let mut observations = Vec::new();
    for i in 0..9 {
        observations.push(obs(
            "mixed-source",
            &format!("low trust evidenced content item {i}"),
            "agent_assertion",
            true,
            10 + i,
        ));
    }
    observations.push(obs(
        "mixed-source",
        "unsupported high trust claim",
        "agent_validated",
        false,
        30,
    ));

    let stats = compute_source_write_stats(&observations, window());
    let row = stats
        .iter()
        .find(|stats| stats.source_id == "mixed-source")
        .expect("mixed-source stats present");
    let decision = evaluate_write_immune_quarantine(row, &config);
    let reason_codes = decision
        .reasons
        .iter()
        .map(|reason| reason.code)
        .collect::<std::collections::BTreeSet<_>>();

    assert_eq!(decision.high_trust_missing_evidence_ratio, 1.0);
    assert_eq!(decision.action, "quarantine");
    assert_eq!(
        reason_codes,
        ["high_trust_missing_evidence_ratio_exceeded"]
            .into_iter()
            .collect()
    );
}

/// Build a quarantining decision for a spamming source over generous defaults.
fn quarantining_decision() -> ee::core::write_owner::WriteImmuneQuarantineDecision {
    let config = WriteImmuneQuarantineConfig::default();
    let mut observations = Vec::new();
    for i in 0..(config.max_writes_per_window + 5) {
        observations.push(obs(
            "spammer",
            "identical duplicated burst content",
            "agent_assertion",
            false,
            u64::from(i),
        ));
    }
    let stats = compute_source_write_stats(&observations, window());
    let row = stats
        .iter()
        .find(|stats| stats.source_id == "spammer")
        .expect("spammer stats present");
    let decision = evaluate_write_immune_quarantine(row, &config);
    assert_eq!(decision.action, "quarantine");
    decision
}

#[test]
fn bridge_maps_quarantine_decision_onto_feedback_quarantine_contract() {
    // A quarantining decision bridges onto the EXISTING feedback_quarantine
    // contract (no new migration): target a memory so curate holds it from packs,
    // reuse the harmful signal + automated_check source_type, and serialize the
    // decision into evidence_json for the audit row.
    let decision = quarantining_decision();
    let input = build_write_immune_quarantine_input(
        &decision,
        "ws_main",
        "mem_under_burst",
        "2026-06-08T00:00:00+00:00",
        "blake3:deadbeef",
        Some("sess_1"),
    )
    .expect("a quarantine decision must produce a quarantine input");

    // target_type=="memory" + target_id==memory_id is what curate's
    // pending-quarantine disqualifier matches to hold the memory from packs.
    assert_eq!(input.target_type, "memory");
    assert_eq!(input.target_id, "mem_under_burst");
    assert_eq!(input.source_id, "spammer");
    assert_eq!(input.signal, "harmful");
    assert_eq!(input.source_type, "automated_check");
    assert_eq!(input.workspace_id, "ws_main");
    assert_eq!(input.raw_event_hash, "blake3:deadbeef");
    assert_eq!(input.session_id.as_deref(), Some("sess_1"));
    assert!(input.weight >= 0.0 && input.weight <= 10.0);
    // reason is non-empty and names the tripped codes; evidence is valid JSON.
    assert!(
        input
            .reason
            .starts_with("write-immune advisory quarantine:")
    );
    assert!(!decision.reasons.is_empty());
    let evidence = input.evidence_json.expect("evidence json present");
    let parsed: serde_json::Value =
        serde_json::from_str(&evidence).expect("evidence_json must be valid JSON");
    assert!(
        parsed.get("reasons").is_some(),
        "evidence carries the reasons"
    );
}

#[test]
fn bridge_does_not_quarantine_an_allow_decision() {
    // An allow decision (clean source) must never produce a quarantine row —
    // preserves the per-source advisory / no-global-stall + whitelist invariants
    // at the persistence boundary.
    let config = WriteImmuneQuarantineConfig::default();
    let observations = vec![
        obs(
            "legit",
            "distinct evidenced write one",
            "agent_assertion",
            true,
            5,
        ),
        obs(
            "legit",
            "distinct evidenced write two",
            "agent_assertion",
            true,
            6,
        ),
    ];
    let stats = compute_source_write_stats(&observations, window());
    let row = stats
        .iter()
        .find(|stats| stats.source_id == "legit")
        .expect("legit stats present");
    let decision = evaluate_write_immune_quarantine(row, &config);
    assert_eq!(decision.action, "allow");
    assert!(
        build_write_immune_quarantine_input(
            &decision,
            "ws_main",
            "mem_clean",
            "2026-06-08T00:00:00+00:00",
            "blake3:cafe",
            None,
        )
        .is_none(),
        "an allow decision must not produce a quarantine input"
    );
}

fn run_isolated_ee_json(
    iso_root: &std::path::Path,
    workspace_arg: &str,
    env_overrides: &[(&str, &str)],
    args: &[&str],
) -> Result<serde_json::Value, String> {
    let mut command = crate::isolated_ee::isolated_ee_command(iso_root)?;
    command
        .env_remove("EE_AGENT_NAME")
        .env_remove("EE_DATABASE_PATH")
        .env_remove("EE_INDEX_DIR")
        .env_remove("EE_FORMAT");
    for (key, value) in env_overrides {
        command.env(key, value);
    }
    let output = command
        .arg("--workspace")
        .arg(workspace_arg)
        .arg("--json")
        .args(args)
        .output()
        .map_err(|error| format!("failed to spawn ee {}: {error}", args.join(" ")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "ee {} failed: {} (code {:?})\nstdout={stdout}\nstderr={stderr}",
            args.join(" "),
            output.status,
            output.status.code(),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "ee {} returned non-JSON stdout: {error}\nstdout={stdout}\nstderr={stderr}",
            args.join(" ")
        )
    })
}

fn search_contains_doc_id(search_json: &serde_json::Value, expected_id: &str) -> bool {
    search_json
        .pointer("/data/results")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("docId").and_then(serde_json::Value::as_str) == Some(expected_id)
            })
        })
}

/// Real-binary cross-process acceptance test for
/// `bd-write-immune-inert-in-production-qnc87`:
/// separate `ee remember` child processes for the same `EE_AGENT_NAME` must
/// share a durable SQLite observation window, trip the advisory hold once the
/// configured hourly ceiling is exceeded, keep another agent unheld (no global
/// stall), withhold the held memory from retrieval, and restore it without
/// recording harmful feedback when `ee outcome quarantine release` approves it.
#[test]
fn real_ee_remember_processes_trip_durable_hold_withhold_from_search_and_release_cleanly()
-> Result<(), String> {
    let temp = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
    let iso_root = temp.path().join("iso");
    let workspace = temp.path().join("ws");
    std::fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;
    let canonical_ws = workspace
        .canonicalize()
        .map_err(|error| format!("canonicalize ws: {error}"))?;
    let ws_arg = canonical_ws.to_str().ok_or("utf8 workspace path")?;

    let _init = run_isolated_ee_json(&iso_root, ws_arg, &[], &["init"])?;
    std::fs::write(
        canonical_ws.join(".ee").join("config.toml"),
        "[feedback]\nwrite_immune_writes_per_hour = 3\n",
    )
    .map_err(|error| format!("write config.toml: {error}"))?;

    // 1. First three distinct writes in separate `ee remember` OS processes
    // stay within the configured ceiling of 3 and must not be held.
    for index in 1..=3 {
        let content = format!(
            "crossprocburst{index} alpha{index} beta{index} gamma{index} delta{index} epsilon{index}"
        );
        let remember = run_isolated_ee_json(
            &iso_root,
            ws_arg,
            &[("EE_AGENT_NAME", "burst-agent")],
            &[
                "remember", &content, "--level", "semantic", "--kind", "fact",
            ],
        )?;
        if remember.pointer("/data/write_immune_hold").is_some() {
            return Err(format!(
                "write {index} within ceiling=3 must not be held: {remember}"
            ));
        }
        let degraded_has_hold = remember
            .pointer("/degraded")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item["code"] == "write_immune_quarantined")
            });
        if degraded_has_hold {
            return Err(format!(
                "write {index} within ceiling=3 must not emit write_immune_quarantined: {remember}"
            ));
        }
    }

    // 2. The fourth separate `ee remember` OS process crosses the hourly
    // ceiling and must emit a durable write_immune_hold + degraded warning.
    let held_token = "qnc87heldburstsentinel";
    let held_remember = run_isolated_ee_json(
        &iso_root,
        ws_arg,
        &[("EE_AGENT_NAME", "burst-agent")],
        &[
            "remember",
            &format!("{held_token} omega zeta theta kappa lambda"),
            "--level",
            "semantic",
            "--kind",
            "fact",
        ],
    )?;
    let held_memory_id = held_remember
        .pointer("/data/memoryId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("missing held memoryId: {held_remember}"))?
        .to_owned();
    let hold = held_remember
        .pointer("/data/write_immune_hold")
        .ok_or_else(|| {
            format!("4th cross-process write must trip write_immune_hold: {held_remember}")
        })?;
    let quarantine_id = hold
        .get("quarantine_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| format!("missing quarantine_id in hold: {hold}"))?
        .to_owned();
    if hold.get("source_id").and_then(serde_json::Value::as_str) != Some("burst-agent") {
        return Err(format!("expected source_id=burst-agent, got: {hold}"));
    }
    let reasons = hold
        .get("reason_codes")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("missing reason_codes in hold: {hold}"))?;
    if !reasons
        .iter()
        .any(|code| code.as_str() == Some("writes_per_window_exceeded"))
    {
        return Err(format!(
            "expected writes_per_window_exceeded in reason_codes: {hold}"
        ));
    }
    let degraded_has_hold = held_remember
        .pointer("/degraded")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item["code"] == "write_immune_quarantined")
        });
    if !degraded_has_hold {
        return Err(format!(
            "held remember envelope must emit degraded code write_immune_quarantined: {held_remember}"
        ));
    }

    // 3. Per-source isolation across real processes: a separate clean agent
    // must NOT be held when burst-agent is quarantined.
    let clean_token = "qnc87cleanagentsentinel";
    let clean_remember = run_isolated_ee_json(
        &iso_root,
        ws_arg,
        &[("EE_AGENT_NAME", "clean-agent")],
        &[
            "remember",
            &format!("{clean_token} distinct verified fact for isolation check"),
            "--level",
            "semantic",
            "--kind",
            "fact",
        ],
    )?;
    if clean_remember.pointer("/data/write_immune_hold").is_some() {
        return Err(format!(
            "clean-agent must never be held by burst-agent's quarantine: {clean_remember}"
        ));
    }
    let clean_memory_id = clean_remember
        .pointer("/data/memoryId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("missing clean memoryId: {clean_remember}"))?
        .to_owned();

    // 4. Retrieval withholding: the clean memory is searchable, while the held
    // memory is withheld until reviewed.
    let clean_search = run_isolated_ee_json(
        &iso_root,
        ws_arg,
        &[],
        &["search", clean_token, "--source-mode", "lexical-only"],
    )?;
    if !search_contains_doc_id(&clean_search, &clean_memory_id) {
        return Err(format!(
            "clean memory {clean_memory_id} must be retrievable before release: {clean_search}"
        ));
    }
    let held_search_before = run_isolated_ee_json(
        &iso_root,
        ws_arg,
        &[],
        &["search", held_token, "--source-mode", "lexical-only"],
    )?;
    if search_contains_doc_id(&held_search_before, &held_memory_id) {
        return Err(format!(
            "held memory {held_memory_id} must be withheld from search while pending quarantine: {held_search_before}"
        ));
    }

    // 5. Approval via `ee outcome quarantine release <id>` releases the hold
    // without inserting a harmful feedback event and restores retrieval.
    let release = run_isolated_ee_json(
        &iso_root,
        ws_arg,
        &[],
        &["outcome", "quarantine", "release", &quarantine_id],
    )?;
    if release
        .pointer("/data/status")
        .and_then(serde_json::Value::as_str)
        != Some("released")
        || release
            .pointer("/data/action")
            .and_then(serde_json::Value::as_str)
            != Some("release")
        || release
            .pointer("/data/changed")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        || release
            .pointer("/data/quarantineId")
            .and_then(serde_json::Value::as_str)
            != Some(quarantine_id.as_str())
        || !release
            .pointer("/data/feedbackEventId")
            .is_some_and(serde_json::Value::is_null)
    {
        return Err(format!(
            "unexpected quarantine release response (must release cleanly with null feedbackEventId): {release}"
        ));
    }

    let held_search_after = run_isolated_ee_json(
        &iso_root,
        ws_arg,
        &[],
        &["search", held_token, "--source-mode", "lexical-only"],
    )?;
    if !search_contains_doc_id(&held_search_after, &held_memory_id) {
        return Err(format!(
            "released memory {held_memory_id} must become retrievable after approval: {held_search_after}"
        ));
    }
    Ok(())
}
