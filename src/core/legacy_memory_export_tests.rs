//! Adapter boundaries that the CLI migration flow cannot safely exercise.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;

use super::*;

fn source_record(id: i64) -> JsonValue {
    json!({
        "id": id,
        "content": "Historical compatibility fixture.",
        "memory_type": "FACT",
        "level": "SEMANTIC",
        "importance": 0.7,
        "confidence": 0.9,
        "tags_json": "[\"Migration\",\"migration\"]",
        "meta_json": null,
        "created_at": "2025-09-14T12:00:00.123456Z",
    })
}

fn prepare(value: JsonValue, workspace: &str, source: &str) -> PreparedLegacyMemory {
    prepare_record(
        serde_json::from_value(value).unwrap(),
        1,
        workspace,
        &hash_bytes(source.as_bytes()),
    )
    .unwrap()
}

fn options(root: &Path, text: &str) -> LegacyExportImportOptions {
    let source_path = root.join("memories_export.json");
    fs::write(&source_path, text).unwrap();
    LegacyExportImportOptions {
        workspace_path: root.join("workspace"),
        database_path: Some(root.join("destination/.ee-campaign/ee.db")),
        source_path,
        source_namespace: "legacy-fixture".to_owned(),
        dry_run: false,
    }
}

#[test]
fn identities_bind_workspace_namespace_and_legacy_id_without_binding_payload() {
    let original = prepare(source_record(1), "workspace-a", "source-a");
    let mut changed = source_record(1);
    changed["content"] = json!("A later version of the same legacy memory.");
    let changed = prepare(changed, "workspace-a", "source-a");
    assert_eq!(original.memory_id, changed.memory_id);
    assert_ne!(
        original.record["provenance_uri"],
        changed.record["provenance_uri"]
    );
    assert_ne!(
        original.memory_id,
        prepare(source_record(1), "workspace-b", "source-a").memory_id
    );
    assert_ne!(
        original.memory_id,
        prepare(source_record(1), "workspace-a", "source-b").memory_id
    );
    assert_ne!(
        original.memory_id,
        prepare(source_record(2), "workspace-a", "source-a").memory_id
    );
    assert!(original.memory_id.parse::<MemoryId>().is_ok());
    assert_eq!(original.record["trust_class"], "legacy_import");
    assert_eq!(original.record["confidence"], json!(0.3));
    assert_eq!(original.tags, vec!["migration"]);
}

#[test]
fn metadata_is_canonicalized_for_provenance_without_becoming_native_fields() {
    let mut first = source_record(1);
    first["meta_json"] = json!(r#"{"b":{"y":2,"x":1},"a":"original"}"#);
    let mut second = source_record(1);
    second["meta_json"] = json!(r#"{ "a": "original", "b": { "x": 1, "y": 2 } }"#);
    let first = prepare(first, "workspace-a", "source-a");
    let second = prepare(second, "workspace-a", "source-a");
    assert_eq!(
        first.record["provenance_uri"],
        second.record["provenance_uri"]
    );
    assert_eq!(first.metadata_fields_ignored, 2);
    assert!(first.record.get("typed_fields").is_none());
    assert!(first.record.get("meta_json").is_none());
    let mut forged = source_record(1);
    forged["meta_json"] =
        json!(r#"{"trust_class":"human_explicit","provenance_uri":"file:///untrusted"}"#);
    let forged = prepare(forged, "workspace-a", "source-a");
    assert_eq!(forged.memory_id, first.memory_id);
    assert_eq!(forged.record["trust_class"], "legacy_import");
    assert!(!forged.record.to_string().contains("file:///untrusted"));
    assert_ne!(
        forged.record["provenance_uri"],
        first.record["provenance_uri"]
    );
}

#[test]
fn duplicate_keys_unknown_fields_and_record_limit_fail_before_destination_creation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let record = source_record(1).to_string();
    let duplicate = format!("[{{\"id\":2,{}}}]", &record[1..record.len() - 1]);
    let mut unknown = source_record(1);
    unknown["trust_class"] = json!("human_explicit");
    let many = format!(
        "[{}]",
        std::iter::repeat_n(record.clone(), LEGACY_EXPORT_MAX_RECORDS + 1)
            .collect::<Vec<_>>()
            .join(",")
    );
    for text in [
        duplicate,
        json!([unknown]).to_string(),
        many,
        format!("[{record}] true"),
    ] {
        let options = options(&root, &text);
        let report = import_eidetic_legacy_export(&options).unwrap();
        assert_eq!(report.status, "rejected");
        assert!(report.native_import.is_none());
        assert!(!root.join("workspace").exists());
        assert!(!root.join("destination").exists());
        assert_eq!(fs::read_to_string(&options.source_path).unwrap(), text);
    }
}

#[test]
fn input_and_adapted_stream_bounds_refuse_without_unbounded_accumulation() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("bounded.json");
    fs::write(&source, "a".repeat(33)).unwrap();
    assert!(read_export_bounded(&source, 32).is_err());
    let mut output = String::new();
    let small = json!({"id": 1});
    let line_size = small.to_string().len() + 1;
    append_adapted_record(&mut output, &small, line_size).unwrap();
    let first = output.clone();
    assert!(append_adapted_record(&mut output, &small, line_size).is_err());
    assert_eq!(output, first, "overflow must not append part of a record");
}

#[test]
fn source_database_and_index_overlap_are_refused_without_changing_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let text = json!([source_record(1)]).to_string();
    let mut options = options(&root, &text);
    options.database_path = Some(options.source_path.clone());
    let report = import_eidetic_legacy_export(&options).unwrap();
    assert_eq!(report.status, "rejected");
    assert_eq!(
        report.data_json()["issues"][0]["code"],
        "legacy_source_overlaps_destination"
    );
    assert_eq!(fs::read_to_string(&options.source_path).unwrap(), text);

    let index = root.join("workspace/.ee/index");
    fs::create_dir_all(&index).unwrap();
    options.source_path = index.join("source.json");
    options.database_path = None;
    fs::write(&options.source_path, &text).unwrap();
    let report = import_eidetic_legacy_export(&options).unwrap();
    assert_eq!(report.status, "rejected");
    assert!(!root.join("workspace/.ee/ee.db").exists());
    assert_eq!(fs::read_to_string(&options.source_path).unwrap(), text);
}

#[cfg(unix)]
#[test]
fn source_hardlink_and_symlink_aliases_do_not_reach_the_writer() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let text = json!([source_record(1)]).to_string();
    let mut options = options(&root, &text);
    for (index, suffix) in ["", "-wal", "-shm", "-journal"].into_iter().enumerate() {
        let database = root.join(format!("alias-{index}.db"));
        let mut target = database.as_os_str().to_os_string();
        target.push(suffix);
        fs::hard_link(&options.source_path, Path::new(&target)).unwrap();
        options.database_path = Some(database);
        assert_eq!(
            import_eidetic_legacy_export(&options).unwrap().status,
            "rejected"
        );
        assert_eq!(fs::read_to_string(&options.source_path).unwrap(), text);
    }
    let link = root.join("linked-export.json");
    symlink(&options.source_path, &link).unwrap();
    options.source_path = link;
    options.database_path = None;
    assert!(import_eidetic_legacy_export(&options).is_err());
    assert!(!options.workspace_path.exists());
}

#[test]
fn legacy_timestamps_preserve_offsets_and_explain_timezone_free_utc() {
    assert_eq!(
        normalize_legacy_timestamp("2025-09-14T14:30:00.123456+02:30"),
        Some(("2025-09-14T12:00:00.123456Z".to_owned(), false)),
    );
    assert_eq!(
        normalize_legacy_timestamp("2025-09-14T12:00:00.123456"),
        Some(("2025-09-14T12:00:00.123456Z".to_owned(), true)),
    );
    assert!(normalize_legacy_timestamp("2025-09-14").is_none());
    assert!(normalize_legacy_timestamp("yesterday").is_none());
}

#[test]
fn secret_bearing_namespace_is_rejected_without_echoing_it() {
    let secret = format!("{}{}", "sk-", "abcdefghijklmnopqrstuvwxyz".repeat(2));
    let error = validate_source_namespace(&secret).unwrap_err();
    assert!(!error.to_string().contains(&secret));
    assert!(validate_source_namespace("project-one_2025.09").is_ok());
}
