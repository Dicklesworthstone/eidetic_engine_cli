use std::collections::{HashMap, HashSet};

use toml_edit::{DocumentMut, InlineTable, Table, Value};

const MANIFEST: &str = include_str!("readme_invariants/manifest.toml");
const README: &str = include_str!("../README.md");

#[derive(Debug)]
struct Invariant<'a> {
    id: String,
    readme_section: String,
    readme_line_anchor: usize,
    sentence_hash: String,
    classification: String,
    verify: &'a InlineTable,
}

fn trace_readme_invariant_harness(phase: &'static str, elapsed_ms: u64, degraded_codes: &[&str]) {
    tracing::info!(
        workspace_id = "repo",
        request_id = "readme_invariant_manifest_schema_contract",
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("bd-3usjw.22"),
        surface = "readme_invariant_harness",
        phase,
        elapsed_ms,
        degraded_codes = ?degraded_codes,
        "README invariant manifest schema checkpoint"
    );
}

fn with_manifest_invariants(check: impl FnOnce(&toml_edit::ArrayOfTables)) {
    let document = match MANIFEST.parse::<DocumentMut>() {
        Ok(document) => document,
        Err(error) => panic!("manifest TOML parses: {error}"),
    };
    assert_eq!(
        document.get("schema").and_then(|item| item.as_str()),
        Some("ee.readme_invariants.v1")
    );
    assert!(
        document
            .get("scrubber")
            .and_then(|item| item.get("denylist_regexes"))
            .and_then(|item| item.as_array())
            .is_some_and(|array| !array.is_empty()),
        "scrubber denylist must be explicit"
    );
    let invariants = match document
        .get("invariant")
        .and_then(|item| item.as_array_of_tables())
    {
        Some(invariants) => invariants,
        None => panic!("manifest has [[invariant]] entries"),
    };
    assert!(
        !invariants.is_empty(),
        "manifest must seed at least one invariant"
    );
    check(invariants);
}

/// Tracker-free authority test: validates manifest shape, IDs, classifications,
/// non-tracker verifier structure, and content-hash identity without reading
/// `.beads/issues.jsonl` so it passes on bundles that omit the tracker.
#[test]
fn readme_invariant_anchor_hashes_are_pinned() {
    trace_readme_invariant_harness("input", 0, &[]);
    with_manifest_invariants(|invariants| {
        let readme_lines: Vec<&str> = README.lines().collect();
        let hash_index = build_readme_hash_index(&readme_lines);
        let mut ids = HashSet::new();
        let mut failures = Vec::new();
        let mut advisories = Vec::new();

        for table in invariants {
            if let Some(entry) = parse_invariant(table, &mut failures) {
                validate_id(&entry, &mut ids, &mut failures);
                validate_classification(&entry, &mut failures);
                validate_anchor_hash(
                    &entry,
                    &readme_lines,
                    &hash_index,
                    &mut failures,
                    &mut advisories,
                );
                validate_verify_without_tracker(&entry, &mut failures);
            }
        }

        for note in &advisories {
            tracing::info!(
                surface = "readme_invariant_harness",
                advisory = %note,
                "README invariant anchor hint shifted with unchanged text"
            );
        }
        trace_readme_invariant_harness(
            "response",
            0,
            if failures.is_empty() {
                &[]
            } else {
                &["readme_invariant_manifest_schema_drift"]
            },
        );
        assert!(
            failures.is_empty(),
            "README invariant manifest failures:\n{}",
            failures.join("\n")
        );
    });
}

/// Tracker-bound defer-bead verification alongside the manifest invariants.
#[test]
fn readme_invariant_manifest_schema_is_pinned() {
    trace_readme_invariant_harness("input", 0, &[]);
    with_manifest_invariants(|invariants| {
        let readme_lines: Vec<&str> = README.lines().collect();
        let hash_index = build_readme_hash_index(&readme_lines);
        let beads_index = load_beads_index();
        let mut ids = HashSet::new();
        let mut failures = Vec::new();
        let mut advisories = Vec::new();

        for table in invariants {
            if let Some(entry) = parse_invariant(table, &mut failures) {
                validate_id(&entry, &mut ids, &mut failures);
                validate_classification(&entry, &mut failures);
                validate_anchor_hash(
                    &entry,
                    &readme_lines,
                    &hash_index,
                    &mut failures,
                    &mut advisories,
                );
                validate_verify(&entry, &beads_index, &mut failures);
            }
        }

        trace_readme_invariant_harness(
            "response",
            0,
            if failures.is_empty() {
                &[]
            } else {
                &["readme_invariant_manifest_schema_drift"]
            },
        );
        assert!(
            failures.is_empty(),
            "README invariant manifest failures:\n{}",
            failures.join("\n")
        );
    });
}

fn parse_invariant<'a>(table: &'a Table, failures: &mut Vec<String>) -> Option<Invariant<'a>> {
    let id = required_str(table, "id", "invariant", failures)?;
    Some(Invariant {
        readme_section: required_str(table, "readme_section", &id, failures)?,
        readme_line_anchor: required_usize(table, "readme_line_anchor", &id, failures)?,
        sentence_hash: required_str(table, "sentence_hash", &id, failures)?,
        classification: required_str(table, "classification", &id, failures)?,
        verify: table
            .get("verify")
            .and_then(|item| item.as_inline_table())
            .or_else(|| {
                failures.push(format!("{id} must define inline verify table"));
                None
            })?,
        id,
    })
}

fn required_str(
    table: &Table,
    key: &str,
    context: &str,
    failures: &mut Vec<String>,
) -> Option<String> {
    table
        .get(key)
        .and_then(|item| item.as_str())
        .map(str::to_owned)
        .or_else(|| {
            failures.push(format!("{context} missing string field {key}"));
            None
        })
}

fn required_usize(
    table: &Table,
    key: &str,
    context: &str,
    failures: &mut Vec<String>,
) -> Option<usize> {
    let value = table.get(key).and_then(|item| item.as_integer());
    match value.and_then(|raw| usize::try_from(raw).ok()) {
        Some(value) => Some(value),
        None => {
            failures.push(format!(
                "{context} missing non-negative integer field {key}"
            ));
            None
        }
    }
}

fn validate_id(entry: &Invariant<'_>, ids: &mut HashSet<String>, failures: &mut Vec<String>) {
    if entry.id.is_empty()
        || !entry
            .id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || !entry.id.as_bytes()[0].is_ascii_lowercase()
    {
        failures.push(format!("{} has an invalid stable slug", entry.id));
    }
    if !ids.insert(entry.id.clone()) {
        failures.push(format!("{} is duplicated", entry.id));
    }
}

fn validate_classification(entry: &Invariant<'_>, failures: &mut Vec<String>) {
    let allowed = ["quantitative", "invariant", "promise", "constraint"];
    if !allowed.contains(&entry.classification.as_str()) {
        failures.push(format!(
            "{} has unsupported classification {}",
            entry.id, entry.classification
        ));
    }
    if entry.readme_section.trim().is_empty() {
        failures.push(format!("{} has an empty README section", entry.id));
    }
}

fn build_readme_hash_index(readme_lines: &[&str]) -> HashMap<String, Vec<usize>> {
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx0, line) in readme_lines.iter().enumerate() {
        let canonical = canonical_anchor_text(line);
        if canonical.is_empty() {
            continue;
        }
        let digest = format!("blake3:{}", blake3::hash(canonical.as_bytes()).to_hex());
        index.entry(digest).or_default().push(idx0 + 1);
    }
    index
}

fn is_valid_sentence_hash(hash: &str) -> bool {
    let Some(hex) = hash.strip_prefix("blake3:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_anchor_hash(
    entry: &Invariant<'_>,
    readme_lines: &[&str],
    hash_index: &HashMap<String, Vec<usize>>,
    failures: &mut Vec<String>,
    advisories: &mut Vec<String>,
) {
    if entry.readme_line_anchor == 0 {
        failures.push(format!(
            "{} has invalid 1-based readme_line_anchor 0",
            entry.id
        ));
        return;
    }
    if !is_valid_sentence_hash(&entry.sentence_hash) {
        failures.push(format!(
            "{} has invalid sentence_hash format {:?}",
            entry.id, entry.sentence_hash
        ));
        return;
    }
    match hash_index.get(&entry.sentence_hash).map(Vec::as_slice) {
        Some([actual]) => {
            if *actual != entry.readme_line_anchor {
                advisories.push(format!(
                    "{} shifted from anchor {} to line {} (text unchanged; run scripts/check-readme-invariants.py --resync-anchors to refresh hint)",
                    entry.id, entry.readme_line_anchor, actual
                ));
            }
        }
        None | Some([]) => {
            let context = match entry
                .readme_line_anchor
                .checked_sub(1)
                .and_then(|idx| readme_lines.get(idx))
            {
                Some(line) => format!(
                    "; anchor line {} reads {:?}",
                    entry.readme_line_anchor,
                    canonical_anchor_text(line)
                ),
                None => format!(
                    "; anchor line {} is past README end ({} lines)",
                    entry.readme_line_anchor,
                    readme_lines.len()
                ),
            };
            failures.push(format!(
                "{} anchor {} hash mismatch (text changed — the pinned text is gone: re-read the claim against its verify test, then re-pin it){}",
                entry.id, entry.readme_line_anchor, context
            ));
        }
        Some(matches) => {
            let line_list = matches
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            failures.push(format!(
                "{} sentence_hash {} is ambiguous: matched {} README lines ({})",
                entry.id,
                entry.sentence_hash,
                matches.len(),
                line_list
            ));
        }
    }
}

fn canonical_anchor_text(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn validate_verify_without_tracker(entry: &Invariant<'_>, failures: &mut Vec<String>) {
    match inline_str(entry.verify, "type").as_deref() {
        Some("test") => match inline_str(entry.verify, "path") {
            Some(path) if path.starts_with("tests/") || path.starts_with("scripts/") => {
                if let Some(missing) = missing_verifier_file(&path) {
                    failures.push(format!(
                        "{} test verifier path does not exist on disk: {missing}",
                        entry.id
                    ));
                }
            }
            Some(path) => failures.push(format!(
                "{} test verifier path must live under tests/ or scripts/: {}",
                entry.id, path
            )),
            None => failures.push(format!("{} test verifier must set path", entry.id)),
        },
        Some("defer_bead") => {
            match inline_str(entry.verify, "id") {
                Some(id) if id.starts_with("bd-") => {}
                Some(id) => failures.push(format!(
                    "{} defer_bead verifier has invalid id {}",
                    entry.id, id
                )),
                None => failures.push(format!("{} defer_bead verifier must set id", entry.id)),
            }
            if inline_str(entry.verify, "defer_until").is_none() {
                failures.push(format!(
                    "{} defer_bead verifier must set defer_until",
                    entry.id
                ));
            }
        }
        Some(other) => failures.push(format!(
            "{} has unsupported verifier type {}",
            entry.id, other
        )),
        None => failures.push(format!("{} verifier must set type", entry.id)),
    }
}

fn validate_verify(entry: &Invariant<'_>, beads: &BeadsIndex, failures: &mut Vec<String>) {
    match inline_str(entry.verify, "type").as_deref() {
        Some("test") => match inline_str(entry.verify, "path") {
            Some(path) if path.starts_with("tests/") || path.starts_with("scripts/") => {
                if let Some(missing) = missing_verifier_file(&path) {
                    failures.push(format!(
                        "{} test verifier path does not exist on disk: {missing}",
                        entry.id
                    ));
                }
            }
            Some(path) => failures.push(format!(
                "{} test verifier path must live under tests/ or scripts/: {}",
                entry.id, path
            )),
            None => failures.push(format!("{} test verifier must set path", entry.id)),
        },
        Some("defer_bead") => {
            match inline_str(entry.verify, "id") {
                Some(id) if id.starts_with("bd-") => match beads.status_for(&id) {
                    Some("closed") => failures.push(format!(
                        "{} defer_bead {id} is closed — migrate this manifest entry to a real test path or a different open bead",
                        entry.id
                    )),
                    Some(_) => {}
                    None => failures.push(format!(
                        "{} defer_bead {id} not found in .beads/issues.jsonl — check the ID or sync beads",
                        entry.id
                    )),
                },
                Some(id) => failures.push(format!(
                    "{} defer_bead verifier has invalid id {}",
                    entry.id, id
                )),
                None => failures.push(format!("{} defer_bead verifier must set id", entry.id)),
            }
            if inline_str(entry.verify, "defer_until").is_none() {
                failures.push(format!(
                    "{} defer_bead verifier must set defer_until",
                    entry.id
                ));
            }
        }
        Some(other) => failures.push(format!(
            "{} has unsupported verifier type {}",
            entry.id, other
        )),
        None => failures.push(format!("{} verifier must set type", entry.id)),
    }
}

fn inline_str(table: &InlineTable, key: &str) -> Option<String> {
    table.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn missing_verifier_file(path: &str) -> Option<String> {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let file_only = path.split("::").next().unwrap_or(path);
    let absolute = std::path::Path::new(manifest_dir).join(file_only);
    if absolute.exists() {
        None
    } else {
        Some(absolute.display().to_string())
    }
}

#[derive(Debug, Default)]
struct BeadsIndex {
    by_id: HashMap<String, String>,
}

impl BeadsIndex {
    fn status_for(&self, id: &str) -> Option<&str> {
        self.by_id.get(id).map(String::as_str)
    }
}

fn load_beads_index() -> BeadsIndex {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let path = std::path::Path::new(manifest_dir).join(".beads/issues.jsonl");
    let content = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "the README-invariant gate requires {} to be readable: {err}",
            path.display()
        )
    });
    let mut by_id = HashMap::new();
    for (line_idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(trimmed).unwrap_or_else(|err| {
            panic!("{}:{} parses as JSON: {err}", path.display(), line_idx + 1)
        });
        if let (Some(id), Some(status)) = (
            value.get("id").and_then(|v| v.as_str()),
            value.get("status").and_then(|v| v.as_str()),
        ) {
            by_id.insert(id.to_owned(), status.to_owned());
        }
    }
    BeadsIndex { by_id }
}

#[test]
fn readme_invariant_anchor_hash_handles_shift_change_and_ambiguity() {
    let verify = InlineTable::new();
    let claim = "Every pack names its sources.";
    let digest = format!("blake3:{}", blake3::hash(claim.as_bytes()).to_hex());
    let entry_at = |anchor: usize, hash: &str| Invariant {
        id: "rfm-001-sources".to_owned(),
        readme_section: "Title".to_owned(),
        readme_line_anchor: anchor,
        sentence_hash: hash.to_owned(),
        classification: "invariant".to_owned(),
        verify: &verify,
    };

    // Exact match: 0 failures, 0 advisories.
    let base_readme = ["# Title", "", claim, "", "Plain prose."];
    let base_index = build_readme_hash_index(&base_readme);
    let mut failures = Vec::new();
    let mut advisories = Vec::new();
    validate_anchor_hash(
        &entry_at(3, &digest),
        &base_readme,
        &base_index,
        &mut failures,
        &mut advisories,
    );
    assert!(failures.is_empty(), "exact match failed: {failures:?}");
    assert!(advisories.is_empty(), "exact match shifted: {advisories:?}");

    // Pure line shift (one blank line inserted at line 1, landing stale hint on blank line):
    // passes cleanly with 1 advisory naming line 4.
    let shifted_blank = ["", "# Title", "", claim, "", "Plain prose."];
    let shifted_blank_index = build_readme_hash_index(&shifted_blank);
    failures.clear();
    advisories.clear();
    validate_anchor_hash(
        &entry_at(3, &digest),
        &shifted_blank,
        &shifted_blank_index,
        &mut failures,
        &mut advisories,
    );
    assert!(
        failures.is_empty(),
        "pure blank-line shift must not fail: {failures:?}"
    );
    assert_eq!(advisories.len(), 1);
    assert!(
        advisories[0].contains("anchor 3 to line 4"),
        "advisory should name old and new lines: {:?}",
        advisories[0]
    );

    // Pure line shift when stale anchor hint is past EOF (lines above were deleted):
    // passes cleanly with 1 advisory naming line 3.
    failures.clear();
    advisories.clear();
    validate_anchor_hash(
        &entry_at(99, &digest),
        &base_readme,
        &base_index,
        &mut failures,
        &mut advisories,
    );
    assert!(
        failures.is_empty(),
        "pure shift past EOF must not fail: {failures:?}"
    );
    assert_eq!(advisories.len(), 1);
    assert!(advisories[0].contains("anchor 99 to line 3"));

    // Edited claim text (0 matches): hard failure naming 'text changed'.
    let edited_readme = ["# Title", "", "Every pack names most of its sources."];
    let edited_index = build_readme_hash_index(&edited_readme);
    failures.clear();
    advisories.clear();
    validate_anchor_hash(
        &entry_at(3, &digest),
        &edited_readme,
        &edited_index,
        &mut failures,
        &mut advisories,
    );
    assert_eq!(failures.len(), 1);
    assert!(
        failures[0].contains("text changed"),
        "changed text failure must report text changed: {:?}",
        failures[0]
    );

    // Duplicated claim (ambiguous, even when original anchor matches one copy): hard failure.
    let dup_readme = ["# Title", "", claim, "", claim];
    let dup_index = build_readme_hash_index(&dup_readme);
    failures.clear();
    advisories.clear();
    validate_anchor_hash(
        &entry_at(3, &digest),
        &dup_readme,
        &dup_index,
        &mut failures,
        &mut advisories,
    );
    assert_eq!(failures.len(), 1);
    assert!(
        failures[0].contains("ambiguous"),
        "duplicate claim failure must report ambiguous: {:?}",
        failures[0]
    );

    // Invalid 0 anchor and malformed hash remain hard failures.
    failures.clear();
    advisories.clear();
    validate_anchor_hash(
        &entry_at(0, &digest),
        &base_readme,
        &base_index,
        &mut failures,
        &mut advisories,
    );
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("invalid 1-based readme_line_anchor"));

    failures.clear();
    advisories.clear();
    validate_anchor_hash(
        &entry_at(3, "blake3:not-a-digest"),
        &base_readme,
        &base_index,
        &mut failures,
        &mut advisories,
    );
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("invalid sentence_hash format"));
}
