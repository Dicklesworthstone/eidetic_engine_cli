#![allow(clippy::expect_used)]

use ee::db::StoredMemory;
use ee::policy::{
    MemoryDecayHalfLives, MemoryDecaySettings, MemoryDecayThresholds,
    evaluate_memory_decay_with_settings, memory_decay_freshness_score,
};

fn memory_fixture(level: &str, kind: &str) -> StoredMemory {
    StoredMemory {
        id: "mem_decaycompute000000000001".to_owned(),
        workspace_id: "wsp_decaycompute000000000001".to_owned(),
        level: level.to_owned(),
        kind: kind.to_owned(),
        content: "decay compute fixture".to_owned(),
        workflow_id: None,
        confidence: 0.9,
        utility: 0.9,
        importance: 0.8,
        provenance_uri: None,
        trust_class: "human_explicit".to_owned(),
        trust_subclass: None,
        provenance_chain_hash: None,
        provenance_chain_hash_version: "ee.memory.provenance_chain.v1".to_owned(),
        provenance_verification_status: "verified".to_owned(),
        provenance_verified_at: None,
        provenance_verification_note: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        updated_at: "2026-01-01T00:00:00Z".to_owned(),
        tombstoned_at: None,
        valid_from: None,
        valid_to: None,
    }
}

#[test]
fn freshness_function_pins_half_life_boundaries() {
    assert_eq!(memory_decay_freshness_score(0.0, 30.0), 1.0);
    assert_eq!(memory_decay_freshness_score(30.0, 30.0), 0.5);
    assert_eq!(memory_decay_freshness_score(60.0, 30.0), 0.25);
    assert_eq!(memory_decay_freshness_score(f64::INFINITY, 30.0), 0.0);
}

#[test]
fn default_half_lives_are_the_documented_learn_decay_defaults() {
    // README "Memory Model" says its half-lives are the `[learn.decay]`
    // defaults shown under Configuration, so hold that block to the code.
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))
        .expect("README.md should be readable");
    let block = readme
        .split("\n[learn.decay]\n")
        .nth(1)
        .expect("README should show a [learn.decay] block");
    let documented = |key: &str| -> f32 {
        block
            .lines()
            .take_while(|line| !line.trim().is_empty())
            .find_map(|line| {
                let (name, value) = line.split_once('=')?;
                (name.trim() == key).then(|| value.split('#').next().unwrap_or_default().trim())
            })
            .unwrap_or_else(|| panic!("README [learn.decay] should set {key}"))
            .parse()
            .unwrap_or_else(|error| {
                panic!("README [learn.decay] {key} should be a number: {error}")
            })
    };
    let defaults = MemoryDecayHalfLives::default();
    for (key, value) in [
        ("working_half_life_days", defaults.working),
        ("episodic_event_half_life_days", defaults.episodic_event),
        ("episodic_failure_half_life_days", defaults.episodic_failure),
        ("semantic_fact_half_life_days", defaults.semantic_fact),
        ("procedural_rule_half_life_days", defaults.procedural_rule),
        ("default_half_life_days", defaults.default),
    ] {
        assert_eq!(documented(key), value, "{key}");
    }

    // "The half-lives" are the ones in the Memory Model level table, so hold
    // its cells to the same defaults.
    for cell in [
        format!("| fastest ({}-day half-life) |", defaults.working),
        format!(
            "| medium ({} days for events, {} for failures) |",
            defaults.episodic_event, defaults.episodic_failure
        ),
        format!("| slow ({} days) |", defaults.semantic_fact),
        format!("| slowest ({} days) |", defaults.procedural_rule),
    ] {
        assert!(
            readme.contains(&cell),
            "README Memory Model table should carry the default half-life cell {cell:?}"
        );
    }
}

#[test]
fn configured_half_life_is_deterministic() {
    let as_of = "2026-01-11T00:00:00Z".parse().expect("as_of should parse");
    let reference = "2026-01-01T00:00:00Z"
        .parse()
        .expect("reference should parse");
    let settings = MemoryDecaySettings {
        thresholds: MemoryDecayThresholds {
            demote: 0.3,
            forget: 0.001,
        },
        half_lives: MemoryDecayHalfLives {
            procedural_rule: 1.0,
            ..MemoryDecayHalfLives::default()
        },
    };

    let first = evaluate_memory_decay_with_settings(
        &memory_fixture("procedural", "rule"),
        reference,
        as_of,
        settings,
    );
    let second = evaluate_memory_decay_with_settings(
        &memory_fixture("procedural", "rule"),
        reference,
        as_of,
        settings,
    );

    assert_eq!(first, second);
    assert_eq!(first.half_life_days, 1.0);
}
