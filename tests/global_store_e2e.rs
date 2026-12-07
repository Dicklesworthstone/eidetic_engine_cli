//! E2E: the user-global memory tier (bd-1pq3c, ADR 0083) is a REAL separate
//! on-disk store, not policy-only.
//!
//! Proves that `open_or_create_global_store` + `read_global_store_memories`
//! persist a memory and read it back across **independent** connections
//! (simulating separate `ee` process invocations against
//! `~/.local/share/ee/global`), and that two different store roots are
//! isolated — the core contract a `remember --global` write / global-tier read
//! depends on.

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code may unwrap/expect
use ee::core::global_store::{
    GlobalStorePaths, global_workspace_id, open_or_create_global_store, read_global_store_memories,
};
use ee::db::CreateMemoryInput;
use std::path::Path;
use std::process::{Command, Output};

type TestResult = Result<(), String>;

fn global_memory_input(workspace_id: &str, content: &str) -> CreateMemoryInput {
    CreateMemoryInput {
        workspace_id: workspace_id.to_owned(),
        level: "semantic".to_owned(),
        kind: "rule".to_owned(),
        content: content.to_owned(),
        workflow_id: None,
        confidence: 0.95,
        utility: 0.0,
        importance: 0.0,
        provenance_uri: None,
        trust_class: "agent_assertion".to_owned(),
        trust_subclass: None,
        tags: vec!["global".to_owned()],
        valid_from: None,
        valid_to: None,
    }
}

#[test]
fn global_store_persists_across_independent_opens_and_isolates_roots() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let paths = GlobalStorePaths::from_root(&tempdir.path().join("global"));

    // A read before any write returns empty (the store does not exist yet),
    // so a global-tier read needs no separate pre-existence check.
    assert!(
        read_global_store_memories(&paths, false)
            .expect("read empty global store")
            .is_empty()
    );

    // Invocation 1: create the separate store and write a user-global memory.
    {
        let (connection, workspace_id) =
            open_or_create_global_store(&paths).expect("create global store");
        assert!(paths.database_path.exists(), "global ee.db materialized");
        assert_eq!(workspace_id, global_workspace_id(&paths));
        connection
            .insert_memory(
                "mem_00000000000000000000000001",
                &global_memory_input(&workspace_id, "prefer X over Y across all repos"),
            )
            .expect("insert global memory");
    }

    // Invocation 2: a fresh open of the same on-disk store reads it back.
    let memories = read_global_store_memories(&paths, false).expect("read global store");
    assert_eq!(memories.len(), 1, "global memory persisted across opens");
    assert_eq!(memories[0].id, "mem_00000000000000000000000001");
    assert_eq!(memories[0].trust_class, "agent_assertion");
    assert_eq!(memories[0].content, "prefer X over Y across all repos");

    // Re-opening is idempotent: the stable global workspace id is unchanged.
    let (_again, workspace_id_again) =
        open_or_create_global_store(&paths).expect("reopen global store");
    assert_eq!(workspace_id_again, global_workspace_id(&paths));

    // Separate-store isolation: a different root is its own empty store.
    let other = GlobalStorePaths::from_root(&tempdir.path().join("other-global"));
    assert!(
        read_global_store_memories(&other, false)
            .expect("read isolated store")
            .is_empty(),
        "separate global store roots are isolated"
    );
}

fn run_ee(workspace: &Path, xdg_data_home: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new(env!("CARGO_BIN_EXE_ee"))
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .env("XDG_DATA_HOME", xdg_data_home)
        .env("HOME", xdg_data_home.join("home"))
        .env_remove("EE_WORKSPACE")
        .env_remove("EE_WORKSPACE_REGISTRY")
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

fn stdout_json(output: Output, context: &str) -> Result<serde_json::Value, String> {
    if !output.status.success() {
        return Err(format!(
            "{context} failed: exit={:?} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("{context}: stdout was not UTF-8: {error}"))?;
    serde_json::from_str(&stdout)
        .map_err(|error| format!("{context}: stdout was not JSON: {error}\nstdout: {stdout}"))
}

fn assert_global_lane_exclusion(
    envelope: &serde_json::Value,
    expected_reason: Option<&str>,
) -> TestResult {
    let degraded = envelope["degraded"]
        .as_array()
        .ok_or("degraded array missing")?;
    let excluded = degraded
        .iter()
        .filter(|entry| entry["code"] == "global_lane_disabled")
        .collect::<Vec<_>>();
    if let Some(reason) = expected_reason {
        assert_eq!(excluded.len(), 1, "{envelope}");
        assert_eq!(excluded[0]["severity"], "info", "{envelope}");
        assert_eq!(
            excluded[0]["message"],
            format!("Global memory lane did not contribute to this search: {reason}."),
            "{envelope}"
        );
        assert!(
            excluded[0]["repair"]
                .as_str()
                .is_some_and(|repair| !repair.is_empty()),
            "{envelope}"
        );
        assert!(
            degraded.iter().all(|entry| !matches!(
                entry["code"].as_str(),
                Some(
                    "scope_metadata_unavailable"
                        | "global_index_unavailable"
                        | "global_lane_migration_required"
                )
            )),
            "a disabled lane must not probe its store: {envelope}"
        );
    } else {
        assert!(excluded.is_empty(), "{envelope}");
    }
    Ok(())
}

#[test]
fn global_memory_policy_errors_never_enable_promotion_or_retrieval() -> TestResult {
    let retained = tempfile::Builder::new()
        .prefix("ee-global-policy-")
        .tempdir()
        .map_err(|error| error.to_string())?
        .keep();
    let root = std::fs::canonicalize(retained).map_err(|error| error.to_string())?;
    let workspace = root.join("workspace");
    let data = root.join("data");
    std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&data).map_err(|error| error.to_string())?;
    eprintln!("retained global privacy policy fixture: {}", root.display());
    let run = |label: &str, args: &[&str]| -> Result<(i32, serde_json::Value), String> {
        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .current_dir(&workspace)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--json")
            .args(args)
            .env("XDG_DATA_HOME", &data)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env_remove("EE_WORKSPACE")
            .env_remove("EE_WORKSPACE_REGISTRY")
            .env_remove("EE_DATABASE_PATH")
            .env_remove("EE_INDEX_DIR")
            .env_remove("EE_EMBED_MODEL_DIR")
            .env_remove("EE_EMBED_MODEL_PATH")
            .env_remove("FRANKENSEARCH_MODEL_DIR")
            .output()
            .map_err(|error| format!("{label}: {error}"))?;
        std::fs::write(root.join(format!("{label}.stdout.json")), &output.stdout)
            .map_err(|error| error.to_string())?;
        std::fs::write(root.join(format!("{label}.stderr")), &output.stderr)
            .map_err(|error| error.to_string())?;
        assert!(output.stderr.is_empty(), "{label}: {:?}", output);
        let value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("{label}: {error}; output={output:?}"))?;
        Ok((output.status.code().ok_or("CLI killed by signal")?, value))
    };
    let (code, initialized) = run("init", &["init"])?;
    assert_eq!(code, 0, "{initialized}");
    let (code, local) = run(
        "remember-local",
        &[
            "remember",
            "Local promotion policy fixture.",
            "--level",
            "procedural",
            "--kind",
            "rule",
        ],
    )?;
    assert_eq!(code, 0, "{local}");
    let local_id = local["data"]["memory_id"]
        .as_str()
        .ok_or("missing local ID")?;
    let (code, global) = run(
        "remember-global",
        &[
            "remember",
            "Globalpolicysentinel applies across projects.",
            "--global",
            "--level",
            "procedural",
            "--kind",
            "rule",
        ],
    )?;
    assert_eq!(code, 0, "{global}");
    let global_id = global["data"]["memory_id"]
        .as_str()
        .ok_or("missing global ID")?;
    let (code, indexed) = run("index-local", &["index", "rebuild"])?;
    assert_eq!(code, 0, "{indexed}");

    let promotion = ["memory", "promote-global", local_id, "--dry-run"];
    let search = [
        "search",
        "Globalpolicysentinel",
        "--source-mode",
        "lexical-only",
    ];
    let pack = [
        "pack",
        "Local promotion policy fixture",
        "--source-mode",
        "lexical-only",
        "--read-only",
        "--max-tokens",
        "4000",
    ];
    let why_not = [
        "why-not",
        local_id,
        "--task",
        "Local promotion policy fixture",
        "--max-tokens",
        "4000",
    ];
    let check_local_retrieval = |label: &str, exclusion_reason: Option<&str>| -> TestResult {
        let (code, packed) = run(&format!("{label}-pack"), &pack)?;
        assert_eq!(code, 0, "{packed}");
        assert_eq!(packed["success"], true, "{packed}");
        assert_global_lane_exclusion(&packed, exclusion_reason)?;
        let item = packed
            .pointer("/data/pack/items")
            .and_then(serde_json::Value::as_array)
            .and_then(|items| items.iter().find(|item| item["memoryId"] == local_id))
            .ok_or_else(|| format!("local memory missing from pack: {packed}"))?;
        assert_eq!(item["content"], "Local promotion policy fixture.");
        assert!(
            item["why"]
                .as_str()
                .is_some_and(|why| !why.trim().is_empty()),
            "{item}"
        );
        let (code, explained) = run(&format!("{label}-why-not"), &why_not)?;
        assert_eq!(code, 0, "{explained}");
        assert_eq!(explained["success"], true, "{explained}");
        assert_eq!(explained["data"]["memoryId"], local_id);
        assert_eq!(explained["data"]["selected"], true, "{explained}");
        assert_eq!(explained["data"]["reasonSource"], "authoritative");
        Ok(())
    };
    let config = workspace.join(".ee/config.toml");
    if config.exists() {
        std::fs::rename(&config, root.join("initial-config.retained.toml"))
            .map_err(|error| error.to_string())?;
    }
    let (code, allowed) = run("missing-policy-promotion", &promotion)?;
    assert_eq!(code, 0, "{allowed}");
    assert_eq!(allowed["data"]["report"]["plan"]["verdict"], "allow");
    assert_eq!(allowed["data"]["report"]["executed"], false);
    let (code, found) = run("missing-policy-search", &search)?;
    assert_eq!(code, 0, "{found}");
    assert!(
        found["data"]["results"]
            .as_array()
            .ok_or("results missing")?
            .iter()
            .any(|hit| hit["memoryId"] == global_id),
        "{found}"
    );
    assert_global_lane_exclusion(&found, None)?;
    for daemon in [false, true] {
        let mut args = search.to_vec();
        args.push("--no-global");
        if daemon {
            args.push("--use-daemon");
        }
        let (code, excluded) = run(&format!("flag-search-daemon-{daemon}"), &args)?;
        assert_eq!(code, 0, "{excluded}");
        assert_global_lane_exclusion(&excluded, Some("disabled_by_flag"))?;
        assert!(
            excluded["data"]["results"]
                .as_array()
                .ok_or("results missing")?
                .iter()
                .all(|hit| hit["memoryId"] != global_id),
            "{excluded}"
        );
    }
    let (code, local_only) = run(
        "flag-search-local",
        &[
            "search",
            "Local promotion policy fixture",
            "--no-global",
            "--source-mode",
            "lexical-only",
        ],
    )?;
    assert_eq!(code, 0, "{local_only}");
    assert!(
        local_only["data"]["results"]
            .as_array()
            .ok_or("results missing")?
            .iter()
            .any(|hit| hit["memoryId"] == local_id),
        "{local_only}"
    );
    check_local_retrieval("missing-policy", None)?;

    let query_text = "Globalpolicysentinel Local promotion policy fixture";
    let query_file = root.join("local-pack.eeq.json");
    std::fs::write(
        &query_file,
        serde_json::json!({"version": "ee.query.v1", "query": {"text": query_text}}).to_string(),
    )
    .map_err(|error| error.to_string())?;
    let query_file = query_file.to_str().ok_or("non-UTF8 query fixture path")?;
    for (label, mut args, expected_global) in [
        ("pack-flag-control", vec!["pack", query_text], true),
        ("pack-flag", vec!["pack", query_text, "--no-global"], false),
        (
            "context-flag",
            vec!["context", query_text, "--no-global", "--use-daemon"],
            false,
        ),
        (
            "query-file-flag",
            vec!["pack", "--query-file", query_file, "--no-global"],
            false,
        ),
        (
            "build-flag",
            vec!["pack", "build", "--query-file", query_file, "--no-global"],
            false,
        ),
    ] {
        args.extend([
            "--read-only",
            "--source-mode",
            "lexical-only",
            "--relevance-floor",
            "0",
        ]);
        let (code, packed) = run(label, &args)?;
        assert_eq!(code, 0, "{packed}");
        let ids = pack_item_memory_ids(&packed);
        assert!(ids.iter().any(|id| id == local_id), "{packed}");
        assert_eq!(
            ids.iter().any(|id| id == global_id),
            expected_global,
            "{packed}"
        );
        assert_global_lane_exclusion(&packed, (!expected_global).then_some("disabled_by_flag"))?;
    }

    // Warm a mixed-store primer, opt out for one invocation, then read the
    // ordinary primer again. Cache hits must respect the selected source set.
    for (label, args, include_global) in [
        ("primer-mixed", &["primer"][..], true),
        ("primer-local", &["primer", "--no-global"][..], false),
        ("primer-mixed-again", &["primer"][..], true),
    ] {
        let (code, primer) = run(label, args)?;
        assert_eq!(code, 0, "{primer}");
        let rules = primer["data"]["sections"]
            .as_array()
            .ok_or("missing primer sections")?
            .iter()
            .find(|section| section["name"] == "rules")
            .and_then(|section| section["items"].as_array())
            .ok_or("missing primer rules")?;
        assert!(
            rules.iter().any(|item| item["memory_id"] == local_id),
            "{primer}"
        );
        assert_eq!(
            rules.iter().any(|item| item["memory_id"] == global_id),
            include_global,
            "{primer}"
        );
    }

    let check_excluded_search = |label: &str, reason: Option<&str>| -> TestResult {
        let (code, excluded) = run(label, &search)?;
        assert_eq!(code, 0, "{excluded}");
        assert!(
            excluded["data"]["results"]
                .as_array()
                .ok_or("results missing")?
                .iter()
                .all(|hit| hit["memoryId"] != global_id),
            "{excluded}"
        );
        assert_global_lane_exclusion(&excluded, reason)
    };
    // A real, previously retrievable global row is withheld by this one
    // opt-out. Ordinary workspace search and pack must explain the exclusion.
    std::fs::write(
        &config,
        "[memory]\ninclude_global = false\nparticipate = true\n",
    )
    .map_err(|error| error.to_string())?;
    check_excluded_search("include-disabled-search", Some("disabled_by_config"))?;
    check_local_retrieval("include-disabled", Some("disabled_by_config"))?;

    // Store absence is a different state: optional retrieval stays quiet and
    // must not create a store, while an explicit global request still reports
    // store_absent. Rename retains the real fixture without deleting files.
    let paths = GlobalStorePaths::from_data_root(&data.join("ee"));
    let retained_global = root.join("global-store.retained");
    std::fs::rename(&paths.root, &retained_global).map_err(|error| error.to_string())?;
    check_excluded_search("absent-global-search", None)?;
    check_local_retrieval("absent-global", None)?;
    let (code, missing_global) = run(
        "explicit-absent-global-search",
        &[
            "search",
            "Globalpolicysentinel",
            "--source-mode",
            "lexical-only",
            "--memory-scope",
            "global",
        ],
    )?;
    assert_eq!(code, 0, "{missing_global}");
    assert_global_lane_exclusion(&missing_global, Some("store_absent"))?;
    assert!(!paths.root.exists(), "retrieval created an absent store");

    // Presence is enough to explain the opt-out. Invalid database bytes make
    // accidental content probing fail observably, even when run as root.
    std::fs::create_dir(&paths.root).map_err(|error| error.to_string())?;
    let unreadable_database = b"disabled-global-store-is-not-a-database";
    std::fs::write(&paths.database_path, unreadable_database).map_err(|error| error.to_string())?;
    check_excluded_search(
        "unreadable-disabled-global-search",
        Some("disabled_by_config"),
    )?;
    check_local_retrieval("unreadable-disabled-global", Some("disabled_by_config"))?;
    assert_eq!(
        std::fs::read(&paths.database_path).map_err(|error| error.to_string())?,
        unreadable_database
    );
    assert_eq!(
        std::fs::read_dir(&paths.root)
            .map_err(|error| error.to_string())?
            .count(),
        1,
        "disabled global retrieval created store sidecars"
    );
    std::fs::rename(&paths.root, root.join("unreadable-global-store.retained"))
        .map_err(|error| error.to_string())?;
    std::fs::rename(&retained_global, &paths.root).map_err(|error| error.to_string())?;

    std::fs::write(
        &config,
        "[memory]\ninclude_global = false\nparticipate = false\n",
    )
    .map_err(|error| error.to_string())?;
    let (code, denied) = run("disabled-policy-promotion", &promotion)?;
    assert_eq!(code, 7, "{denied}");
    assert_eq!(denied["error"]["code"], "policy_denied");
    assert_eq!(
        denied["error"]["details"]["plan"]["detail"]["code"],
        "global_lane_unavailable"
    );
    assert_eq!(denied["error"]["details"]["executed"], false);
    check_excluded_search("disabled-policy-search", Some("not_participating"))?;
    check_local_retrieval("disabled-policy", Some("not_participating"))?;
    std::fs::rename(&config, root.join("disabled-config.retained.toml"))
        .map_err(|error| error.to_string())?;

    let check_refusal = |label: &str| -> TestResult {
        for (operation, args) in [
            ("promotion", promotion.as_slice()),
            ("search", search.as_slice()),
            ("pack", pack.as_slice()),
            ("why-not", why_not.as_slice()),
        ] {
            let (code, error) = run(&format!("{label}-{operation}"), args)?;
            assert_eq!(code, 2, "{error}");
            assert_eq!(error["schema"], "ee.error.v2");
            assert_eq!(error["error"]["code"], "configuration");
            assert!(
                error["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("memory privacy policy")),
                "{error}"
            );
            assert!(
                error["error"]["repair"]
                    .as_str()
                    .is_some_and(|repair| repair.contains("config.toml")),
                "{error}"
            );
            assert!(error.get("data").is_none(), "{error}");
            assert!(!error.to_string().contains(local_id), "{error}");
            assert!(!error.to_string().contains(global_id), "{error}");
            assert!(
                !error.to_string().contains("private-policy-value"),
                "{error}"
            );
        }
        Ok(())
    };
    std::fs::write(&config, "[memory]\ninclude_global = false\nparticipate = false\ninvalid = [\"private-policy-value\"\n")
        .map_err(|error| error.to_string())?;
    check_refusal("malformed-policy")?;
    std::fs::rename(&config, root.join("malformed-config.retained.toml"))
        .map_err(|error| error.to_string())?;
    // A real bounded file read fails for invalid UTF-8 even when tests run as
    // root, unlike permission-bit fixtures that root can still read.
    std::fs::write(&config, [0xff, 0xfe]).map_err(|error| error.to_string())?;
    check_refusal("unreadable-policy")?;
    std::fs::rename(&config, root.join("unreadable-config.retained.toml"))
        .map_err(|error| error.to_string())?;
    std::fs::create_dir(&config).map_err(|error| error.to_string())?;
    check_refusal("nonfile-policy")?;
    #[cfg(unix)]
    {
        std::fs::rename(&config, root.join("nonfile-config.retained"))
            .map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(root.join("disabled-config.retained.toml"), &config)
            .map_err(|error| error.to_string())?;
        check_refusal("symlink-policy")?;
    }

    let paths = GlobalStorePaths::from_data_root(&data.join("ee"));
    let memories = read_global_store_memories(&paths, false)?;
    assert_eq!(
        memories.len(),
        1,
        "dry-run must never promote the local memory"
    );
    assert_eq!(memories[0].id, global_id);
    Ok(())
}

#[test]
fn global_migration_and_workspace_scope_read_failures_remain_distinct() -> TestResult {
    let root = tempfile::Builder::new()
        .prefix("ee-scope-read-boundaries-")
        .tempdir_in("/tmp")
        .map_err(|error| error.to_string())?
        .keep();
    let workspace = root.join("workspace");
    let data = root.join("data");
    let home = root.join("home");
    for path in [&workspace, &data, &home] {
        std::fs::create_dir_all(path).map_err(|error| error.to_string())?;
    }
    eprintln!("retained scope boundary workspace: {}", root.display());
    let run = |label: &str, args: &[&str]| -> Result<serde_json::Value, String> {
        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .current_dir(&workspace)
            .args(args)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--json")
            .env("HOME", &home)
            .env("XDG_DATA_HOME", &data)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env_remove("EE_WORKSPACE")
            .env_remove("EE_WORKSPACE_REGISTRY")
            .env_remove("EE_DATABASE_PATH")
            .env_remove("EE_INDEX_DIR")
            .env_remove("EE_EMBED_MODEL_DIR")
            .env_remove("EE_EMBED_MODEL_PATH")
            .env_remove("FRANKENSEARCH_MODEL_DIR")
            .output()
            .map_err(|error| error.to_string())?;
        std::fs::write(root.join(format!("{label}.stdout.json")), &output.stdout)
            .map_err(|error| error.to_string())?;
        std::fs::write(root.join(format!("{label}.stderr")), &output.stderr)
            .map_err(|error| error.to_string())?;
        let value = stdout_json(output, label)?;
        assert_eq!(value["schema"], "ee.response.v2", "{label}");
        assert_eq!(value["success"], true, "{label}");
        Ok(value)
    };
    let search = [
        "search",
        "Scoped metadata fixture",
        "--source-mode",
        "lexical-only",
    ];
    run("init", &["init"])?;
    let remembered = run(
        "remember",
        &[
            "remember",
            "Scoped metadata fixture.",
            "--level",
            "semantic",
            "--kind",
            "fact",
        ],
    )?;
    let memory_id = remembered["data"]["memoryId"]
        .as_str()
        .ok_or("remember must return a memory ID")?;
    run("index", &["index", "rebuild"])?;
    let baseline = run("baseline", &search)?;
    assert_eq!(baseline["data"]["resultCount"], 1);
    assert_eq!(baseline["data"]["results"][0]["memoryId"], memory_id);

    // A real uninitialized global database needs migration, but must not
    // make the independently verified workspace result look untrustworthy.
    let global = GlobalStorePaths::from_data_root(&data.join("ee"));
    std::fs::create_dir_all(&global.root).map_err(|error| error.to_string())?;
    let connection = ee::db::DbConnection::open_file(&global.database_path)
        .map_err(|error| error.to_string())?;
    connection
        .execute_raw("CREATE TABLE scope_migration_fixture (id INTEGER PRIMARY KEY)")
        .map_err(|error| error.to_string())?;
    assert!(
        connection
            .needs_migration()
            .map_err(|error| error.to_string())?
    );
    connection.close().map_err(|error| error.to_string())?;
    let pending = run("global-pending", &search)?;
    assert_eq!(pending["data"]["resultCount"], 1);
    assert_eq!(pending["data"]["results"][0]["memoryId"], memory_id);
    let codes = pending["degraded"]
        .as_array()
        .ok_or("degraded array missing")?;
    assert!(
        codes
            .iter()
            .all(|entry| entry["code"] != "scope_metadata_unavailable")
    );
    let migration = codes
        .iter()
        .filter(|entry| entry["code"] == "global_lane_migration_required")
        .collect::<Vec<_>>();
    assert_eq!(migration.len(), 1);
    assert_eq!(migration[0]["severity"], "info");
    let database = global
        .database_path
        .to_str()
        .ok_or("global path is not UTF-8")?;
    assert_eq!(
        migration[0]["repair"],
        format!("ee migrate run --database {database}")
    );
    let empty_repair = run("global-repair", &["migrate", "run", "--database", database])?;
    assert_eq!(
        empty_repair["data"]["postMigrationIndexRebuild"]["status"],
        "skipped_no_workspaces"
    );
    assert!(empty_repair["data"]["postMigrationIndexRebuild"]["auditId"].is_string());
    // GH #35: migrations land a batch of frames in the WAL sidecar, and the
    // automatic checkpoint threshold is a flat 64 MB that a small store never
    // reaches. Left there, every later connection open replays them.
    assert!(
        empty_repair["data"]["walCheckpoint"].is_string(),
        "migrate run must report what it did about the WAL: {:?}",
        empty_repair["data"]["walCheckpoint"]
    );
    let wal_path = global.database_path.with_extension("db-wal");
    let wal_bytes = std::fs::metadata(&wal_path).map_or(0, |meta| meta.len());
    let db_bytes = std::fs::metadata(&global.database_path)
        .map_err(|error| error.to_string())?
        .len();
    assert!(
        wal_bytes <= db_bytes,
        "migrate run left a WAL larger than the database it describes: \
         wal={wal_bytes} db={db_bytes}"
    );
    let connection = ee::db::DbConnection::open_file_read_only(&global.database_path)
        .map_err(|error| error.to_string())?;
    let audits = connection
        .list_audit_by_action(ee::db::audit_actions::MIGRATION_INDEX_REBUILD, None)
        .map_err(|error| error.to_string())?;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].workspace_id, None);
    connection.close().map_err(|error| error.to_string())?;
    let repaired = run("global-repaired", &search)?;
    assert_eq!(repaired["data"]["resultCount"], 1);
    assert_eq!(repaired["data"]["results"][0]["memoryId"], memory_id);
    assert!(
        repaired["degraded"]
            .as_array()
            .ok_or("degraded array missing")?
            .iter()
            .all(|entry| entry["code"] != "global_lane_migration_required"
                && entry["code"] != "scope_metadata_unavailable")
    );

    // Also migrate a populated historical store. The repair must target
    // global/indexes even though the invoking workspace has its own index.
    std::fs::rename(&global.root, root.join("migrated-empty-global"))
        .map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&global.root).map_err(|error| error.to_string())?;
    let connection = ee::db::DbConnection::open_file(&global.database_path)
        .map_err(|error| error.to_string())?;
    connection
        .ensure_migration_table()
        .map_err(|error| error.to_string())?;
    for migration in ee::db::MIGRATIONS.iter().take(11) {
        connection
            .execute_raw(migration.sql())
            .map_err(|error| error.to_string())?;
        let record = ee::db::MigrationRecord::new(
            migration.version(),
            migration.name(),
            migration.checksum_label(),
            "2026-05-01T00:00:00Z",
        )
        .map_err(|error| error.to_string())?;
        connection
            .record_migration(&record)
            .map_err(|error| error.to_string())?;
    }
    let global_workspace = global_workspace_id(&global);
    let global_path = global
        .root
        .canonicalize()
        .map_err(|error| error.to_string())?
        .to_string_lossy()
        .replace('\'', "''");
    let global_memory = "mem_00000000000000000000000031";
    connection.execute_raw(&format!(
        "INSERT INTO workspaces (id, path, created_at, updated_at) VALUES ('{global_workspace}', '{global_path}', '2026-05-01T00:00:00Z', '2026-05-01T00:00:00Z')"
    )).map_err(|error| error.to_string())?;
    connection.execute_raw(&format!(
        "INSERT INTO memories (id, workspace_id, level, kind, content, confidence, utility, importance, created_at, updated_at, trust_class, trust_subclass) VALUES ('{global_memory}', '{global_workspace}', 'procedural', 'rule', 'Scoped metadata fixture from legacy global store.', 0.8, 0.7, 0.6, '2026-05-01T00:00:00Z', '2026-05-01T00:00:00Z', 'human_explicit', 'test')"
    )).map_err(|error| error.to_string())?;
    connection.close().map_err(|error| error.to_string())?;
    let legacy_pending = run("legacy-global-pending", &search)?;
    assert_eq!(legacy_pending["data"]["resultCount"], 1);
    assert_eq!(legacy_pending["data"]["results"][0]["memoryId"], memory_id);
    assert!(
        legacy_pending["degraded"]
            .as_array()
            .ok_or("degraded array missing")?
            .iter()
            .any(|entry| entry["code"] == "global_lane_migration_required"
                && entry["severity"] == "info")
    );
    let legacy_repair = run(
        "legacy-global-repair",
        &["migrate", "run", "--database", database],
    )?;
    let rebuild = &legacy_repair["data"]["postMigrationIndexRebuild"];
    assert_eq!(rebuild["status"], "success");
    assert_eq!(rebuild["indexDir"], global.index_dir.display().to_string());
    assert_eq!(rebuild["memoriesIndexed"], 1);
    let connection = ee::db::DbConnection::open_file_read_only(&global.database_path)
        .map_err(|error| error.to_string())?;
    let audits = connection
        .list_audit_by_action(ee::db::audit_actions::MIGRATION_INDEX_REBUILD, None)
        .map_err(|error| error.to_string())?;
    assert_eq!(audits.len(), 1);
    assert_eq!(
        audits[0].workspace_id.as_deref(),
        Some(global_workspace.as_str())
    );
    connection.close().map_err(|error| error.to_string())?;
    let legacy_repaired = run("legacy-global-repaired", &search)?;
    let results = legacy_repaired["data"]["results"]
        .as_array()
        .ok_or("results missing")?;
    assert_eq!(results.len(), 2);
    for id in [memory_id, global_memory] {
        assert!(results.iter().any(|result| result["memoryId"] == id));
    }
    assert!(
        legacy_repaired["degraded"]
            .as_array()
            .ok_or("degraded array missing")?
            .iter()
            .all(|entry| entry["code"] != "global_lane_migration_required"
                && entry["code"] != "scope_metadata_unavailable")
    );

    // Preserve the row and migration history while making its trust column
    // unavailable. An empty database fails earlier, before scope admission.
    let mut scoped_args = search.to_vec();
    scoped_args.extend(["--memory-scope", "verified"]);
    let verified = run("workspace-scope-baseline", &scoped_args)?;
    assert_eq!(verified["data"]["resultCount"], 1);
    assert_eq!(verified["data"]["results"][0]["memoryId"], memory_id);
    let connection = ee::db::DbConnection::open_file(&workspace.join(".ee/ee.db"))
        .map_err(|error| error.to_string())?;
    connection
        .execute_raw("ALTER TABLE memories RENAME COLUMN trust_class TO retained_trust_class_probe")
        .map_err(|error| error.to_string())?;
    connection.close().map_err(|error| error.to_string())?;
    let scoped = run("workspace-scope-unavailable", &scoped_args)?;
    assert_eq!(scoped["data"]["resultCount"], 0);
    assert_eq!(scoped["data"]["scopeStats"]["candidatesTotal"], 1);
    assert_eq!(scoped["data"]["scopeStats"]["candidatesExcludedByScope"], 1);
    assert_eq!(
        scoped["data"]["scopeStats"]["excludedMemoryIds"],
        serde_json::json!([memory_id])
    );
    let codes = scoped["degraded"]
        .as_array()
        .ok_or("degraded array missing")?;
    assert!(
        codes
            .iter()
            .all(|entry| entry["code"] != "global_lane_migration_required")
    );
    let scope = codes
        .iter()
        .filter(|entry| entry["code"] == "scope_metadata_unavailable")
        .collect::<Vec<_>>();
    assert_eq!(scope.len(), 1);
    assert_eq!(scope[0]["severity"], "medium");
    assert_eq!(scope[0]["repair"], "ee doctor --json");
    assert!(
        scope[0]["message"]
            .as_str()
            .ok_or("scope message missing")?
            .contains("trust_class")
    );
    Ok(())
}

fn pack_item_memory_ids(envelope: &serde_json::Value) -> Vec<String> {
    envelope
        .pointer("/data/pack/items")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.pointer("/memoryId")
                        .and_then(serde_json::Value::as_str)
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn global_cross_wire_validation_precedes_bootstrap_and_keyed_replay() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    let xdg_data_home = tempdir.path().join("xdg-data");
    std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&xdg_data_home).map_err(|error| error.to_string())?;
    let global_paths = GlobalStorePaths::from_data_root(&xdg_data_home.join("ee"));

    let invalid = run_ee(
        &workspace,
        &xdg_data_home,
        &[
            "remember",
            "--global",
            "Global keyed replay must validate first.",
            "--kind",
            "episodic",
            "--idempotency-key",
            "global-cross-wire",
            "--json",
        ],
    )?;
    if invalid.status.code() != Some(1) {
        return Err(format!(
            "initial global cross-wire exit={:?}, stdout={}, stderr={}",
            invalid.status.code(),
            String::from_utf8_lossy(&invalid.stdout),
            String::from_utf8_lossy(&invalid.stderr)
        ));
    }
    let invalid_json: serde_json::Value = serde_json::from_slice(&invalid.stdout)
        .map_err(|error| format!("initial global cross-wire stdout was not JSON: {error}"))?;
    if invalid_json
        .pointer("/error/code")
        .and_then(serde_json::Value::as_str)
        != Some("remember_kind_is_level")
    {
        return Err(format!(
            "initial global cross-wire returned wrong envelope: {invalid_json}"
        ));
    }
    if global_paths.root.exists() {
        return Err(format!(
            "invalid global remember bootstrapped {}",
            global_paths.root.display()
        ));
    }

    stdout_json(
        run_ee(&workspace, &xdg_data_home, &["init", "--json"])?,
        "ee init",
    )?;
    let content = "Global keyed replay must validate first.";
    stdout_json(
        run_ee(
            &workspace,
            &xdg_data_home,
            &[
                "remember",
                "--global",
                content,
                "--kind",
                "fact",
                "--idempotency-key",
                "global-cross-wire",
                "--json",
            ],
        )?,
        "valid keyed global remember",
    )?;

    let replay = run_ee(
        &workspace,
        &xdg_data_home,
        &[
            "remember",
            "--global",
            content,
            "--kind",
            "semantic",
            "--idempotency-key",
            "global-cross-wire",
            "--json",
        ],
    )?;
    if replay.status.code() != Some(1) {
        return Err(format!(
            "cross-wired global replay exit={:?}, stdout={}, stderr={}",
            replay.status.code(),
            String::from_utf8_lossy(&replay.stdout),
            String::from_utf8_lossy(&replay.stderr)
        ));
    }
    let replay_json: serde_json::Value = serde_json::from_slice(&replay.stdout)
        .map_err(|error| format!("global replay stdout was not JSON: {error}"))?;
    if replay_json
        .pointer("/error/code")
        .and_then(serde_json::Value::as_str)
        != Some("remember_kind_is_level")
    {
        return Err(format!(
            "cross-wired global replay returned wrong envelope: {replay_json}"
        ));
    }
    let memories = read_global_store_memories(&global_paths, false)
        .map_err(|error| format!("read global store after cross-wired replay: {error}"))?;
    if memories.len() != 1 {
        return Err(format!(
            "cross-wired global replay mutated row count: {}",
            memories.len()
        ));
    }

    Ok(())
}

#[test]
fn remember_global_then_pack_reads_from_global_store() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    let xdg_data_home = tempdir.path().join("xdg-data");
    std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&xdg_data_home).map_err(|error| error.to_string())?;

    stdout_json(
        run_ee(&workspace, &xdg_data_home, &["init", "--json"])?,
        "ee init",
    )?;
    let remembered = stdout_json(
        run_ee(
            &workspace,
            &xdg_data_home,
            &[
                "remember",
                "--global",
                "Always include the bd-29xmb global caller regression rule in packs.",
                "--level",
                "procedural",
                "--kind",
                "rule",
                "--json",
            ],
        )?,
        "ee remember --global",
    )?;
    let memory_id = remembered
        .pointer("/data/memory_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("remember response missing memory_id: {remembered}"))?
        .to_owned();

    let global_paths = GlobalStorePaths::from_data_root(&xdg_data_home.join("ee"));
    let global_memories = read_global_store_memories(&global_paths, false)
        .map_err(|error| format!("read global store after CLI remember: {error}"))?;
    if !global_memories.iter().any(|memory| memory.id == memory_id) {
        return Err(format!(
            "remember --global did not persist {memory_id} in {}",
            global_paths.database_path.display()
        ));
    }

    let pack = stdout_json(
        run_ee(
            &workspace,
            &xdg_data_home,
            &[
                "pack",
                "bd-29xmb global caller regression",
                "--read-only",
                "--candidate-pool",
                "20",
                "--max-tokens",
                "1000",
                "--json",
            ],
        )?,
        "ee pack",
    )?;
    let item_ids = pack_item_memory_ids(&pack);
    if !item_ids.iter().any(|id| id == &memory_id) {
        return Err(format!(
            "pack did not include global memory {memory_id}; item ids: {item_ids:?}; envelope: {pack}"
        ));
    }

    Ok(())
}

fn remember_global(
    workspace: &Path,
    xdg_data_home: &Path,
    content: &str,
) -> Result<String, String> {
    let envelope = stdout_json(
        run_ee(
            workspace,
            xdg_data_home,
            &[
                "remember", "--global", content, "--level", "semantic", "--kind", "rule", "--json",
            ],
        )?,
        "ee remember --global",
    )?;
    envelope
        .pointer("/data/memory_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("remember response missing memory_id: {envelope}"))
}

/// GH#23: the memory curation verbs (`list`, `show`, `expire`, `revise`,
/// `history`, ...) must reach the user-global store via `--global`, from any
/// workspace — previously the store was write-only through the normal verbs
/// (`remember --global` worked, but list/expire/revise could not resolve the
/// global workspace and reported "memory not found" / 0 memories).
#[test]
fn memory_curation_verbs_reach_global_store() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace_a = tempdir.path().join("workspace-a");
    let workspace_b = tempdir.path().join("workspace-b");
    let xdg_data_home = tempdir.path().join("xdg-data");
    for dir in [&workspace_a, &workspace_b, &xdg_data_home] {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }

    stdout_json(
        run_ee(&workspace_a, &xdg_data_home, &["init", "--json"])?,
        "ee init",
    )?;
    let expire_target = remember_global(
        &workspace_a,
        &xdg_data_home,
        "GH-23 expire target: global curation must reach this memory.",
    )?;
    let revise_target = remember_global(
        &workspace_a,
        &xdg_data_home,
        "GH-23 revise target: global curation must reach this memory.",
    )?;

    // `--global` list reaches the global store even from an unrelated,
    // never-initialized workspace.
    let list = stdout_json(
        run_ee(
            &workspace_b,
            &xdg_data_home,
            &["memory", "list", "--global", "--json"],
        )?,
        "ee memory list --global",
    )?;
    let listed_ids: Vec<String> = list
        .pointer("/data/memories")
        .and_then(serde_json::Value::as_array)
        .map(|memories| {
            memories
                .iter()
                .filter_map(|memory| {
                    memory
                        .pointer("/id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    for id in [&expire_target, &revise_target] {
        if !listed_ids.iter().any(|listed| listed == id) {
            return Err(format!(
                "memory list --global did not return {id}; listed ids: {listed_ids:?}; envelope: {list}"
            ));
        }
    }

    // The workspace lane stays isolated: a plain workspace list must NOT
    // contain the global memories ...
    let workspace_list = stdout_json(
        run_ee(&workspace_a, &xdg_data_home, &["memory", "list", "--json"])?,
        "ee memory list (workspace lane)",
    )?;
    let workspace_listed = workspace_list.to_string();
    if workspace_listed.contains(&expire_target) || workspace_listed.contains(&revise_target) {
        return Err(format!(
            "workspace memory list leaked global memories: {workspace_list}"
        ));
    }

    // ... and a workspace-scoped expire still cannot reach a global memory
    // (the workspace-id guard is intact).
    let guarded = run_ee(
        &workspace_a,
        &xdg_data_home,
        &["memory", "expire", &expire_target, "--json"],
    )?;
    if guarded.status.success() {
        return Err(format!(
            "workspace-scoped expire unexpectedly reached global memory {expire_target}: {}",
            String::from_utf8_lossy(&guarded.stdout)
        ));
    }

    // `show --global` resolves the memory.
    let shown = stdout_json(
        run_ee(
            &workspace_b,
            &xdg_data_home,
            &["memory", "show", &expire_target, "--global", "--json"],
        )?,
        "ee memory show --global",
    )?;
    if !shown.to_string().contains(&expire_target) {
        return Err(format!(
            "memory show --global did not return {expire_target}: {shown}"
        ));
    }

    // `revise --global` writes an immutable revision into the global store.
    let revised = stdout_json(
        run_ee(
            &workspace_b,
            &xdg_data_home,
            &[
                "memory",
                "revise",
                &revise_target,
                "--content",
                "GH-23 revise target: revised in the global store.",
                "--global",
                "--json",
            ],
        )?,
        "ee memory revise --global",
    )?;
    let revised_id = revised
        .pointer("/data/new_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("memory revise --global returned no new_id: {revised}"))?
        .to_owned();
    let global_paths = GlobalStorePaths::from_data_root(&xdg_data_home.join("ee"));
    let global_memories = read_global_store_memories(&global_paths, true)
        .map_err(|error| format!("read global store after revise: {error}"))?;
    if !global_memories.iter().any(|memory| memory.id == revised_id) {
        return Err(format!(
            "revision {revised_id} did not land in the global store {}",
            global_paths.database_path.display()
        ));
    }

    // `expire --global` tombstone-expires the global memory.
    let expired = stdout_json(
        run_ee(
            &workspace_b,
            &xdg_data_home,
            &[
                "memory",
                "expire",
                &expire_target,
                "--global",
                "--reason",
                "GH-23 e2e curation",
                "--json",
            ],
        )?,
        "ee memory expire --global",
    )?;
    let status = expired
        .pointer("/data/status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if status != "expired" {
        return Err(format!(
            "memory expire --global reported status {status:?}, expected \"expired\": {expired}"
        ));
    }

    // `history --global` reads the audit trail of a global memory.
    stdout_json(
        run_ee(
            &workspace_b,
            &xdg_data_home,
            &["memory", "history", &expire_target, "--global", "--json"],
        )?,
        "ee memory history --global",
    )?;

    Ok(())
}

/// GH #57: a persisting pack that selects a user-global memory must still be
/// recorded. The global memory has no row in the workspace database, so it
/// stays out of the workspace ledger (reported as
/// `context_pack_global_items_not_persisted`), while the workspace's own item
/// keeps its rank and is gradeable through `ee outcome --pack/--item`.
#[test]
fn persisting_pack_with_global_memory_records_workspace_ledger() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    let xdg_data_home = tempdir.path().join("xdg-data");
    std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&xdg_data_home).map_err(|error| error.to_string())?;
    stdout_json(
        run_ee(&workspace, &xdg_data_home, &["init", "--json"])?,
        "ee init",
    )?;

    let global_id = remember_global(
        &workspace,
        &xdg_data_home,
        "Always run cargo fmt check before tagging a gh57 release.",
    )?;
    let local = stdout_json(
        run_ee(
            &workspace,
            &xdg_data_home,
            &[
                "remember",
                "Release checklist for gh57: tag only after the cargo fmt check passes.",
                "--level",
                "procedural",
                "--kind",
                "rule",
                "--json",
            ],
        )?,
        "ee remember (workspace)",
    )?;
    let local_id = local
        .pointer("/data/memory_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("remember response missing memory_id: {local}"))?
        .to_owned();

    let pack = stdout_json(
        run_ee(
            &workspace,
            &xdg_data_home,
            &[
                "pack",
                "gh57 cargo fmt check before tagging a release",
                "--candidate-pool",
                "20",
                "--max-tokens",
                "1000",
                "--json",
            ],
        )?,
        "ee pack (persisting)",
    )?;
    let degraded_codes = pack
        .pointer("/data/degraded")
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("code").and_then(serde_json::Value::as_str))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if degraded_codes
        .iter()
        .any(|code| code == "context_pack_persist_failed")
    {
        return Err(format!("persisting pack was not recorded: {pack}"));
    }
    let items = pack
        .pointer("/data/pack/items")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("pack response missing items: {pack}"))?;
    let item_for = |id: &str| {
        items
            .iter()
            .find(|item| item.get("memoryId").and_then(serde_json::Value::as_str) == Some(id))
    };
    let global_item =
        item_for(&global_id).ok_or_else(|| format!("pack omitted global {global_id}: {pack}"))?;
    let local_item =
        item_for(&local_id).ok_or_else(|| format!("pack omitted local {local_id}: {pack}"))?;
    let global_notes = global_item
        .get("provenance")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("note").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .unwrap_or_default();
    if !global_notes.contains("lane=global") {
        return Err(format!(
            "global pack item must carry lane=global provenance, got notes: {global_notes}"
        ));
    }
    if !degraded_codes
        .iter()
        .any(|code| code == "context_pack_global_items_not_persisted")
    {
        return Err(format!(
            "pack must report that its global items are not in the workspace ledger: {pack}"
        ));
    }

    let hash = pack
        .pointer("/data/pack/hash")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("pack response missing hash: {pack}"))?
        .to_owned();
    let rank_of = |item: &serde_json::Value| {
        item.get("rank")
            .and_then(serde_json::Value::as_u64)
            .map(|rank| rank.to_string())
            .ok_or_else(|| format!("pack item missing rank: {item}"))
    };
    let local_rank = rank_of(local_item)?;
    let global_rank = rank_of(global_item)?;

    let graded = stdout_json(
        run_ee(
            &workspace,
            &xdg_data_home,
            &[
                "outcome",
                "--pack",
                &hash,
                "--item",
                &local_rank,
                "--signal",
                "helpful",
                "--json",
            ],
        )?,
        "ee outcome --pack/--item on the workspace item",
    )?;
    let graded_text = graded.to_string();
    if !graded_text.contains(&local_id) {
        return Err(format!(
            "outcome --pack/--item did not resolve to workspace memory {local_id}: {graded}"
        ));
    }

    let global_grade = run_ee(
        &workspace,
        &xdg_data_home,
        &[
            "outcome",
            "--pack",
            &hash,
            "--item",
            &global_rank,
            "--signal",
            "helpful",
            "--json",
        ],
    )?;
    if global_grade.status.success() {
        return Err(format!(
            "outcome --pack/--item must not resolve the unledgered global rank {global_rank}: exit={:?} stdout={} stderr={}",
            global_grade.status.code(),
            String::from_utf8_lossy(&global_grade.stdout),
            String::from_utf8_lossy(&global_grade.stderr)
        ));
    }
    Ok(())
}

struct CountingSemanticEmbedder {
    hash: ee::search::HashEmbedder,
    embeds: std::sync::atomic::AtomicUsize,
}

impl CountingSemanticEmbedder {
    fn new(dimension: usize) -> Self {
        Self {
            hash: ee::search::HashEmbedder::new(
                dimension,
                frankensearch::HashAlgorithm::FnvModular,
            ),
            embeds: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn embeds(&self) -> usize {
        self.embeds.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl ee::search::Embedder for CountingSemanticEmbedder {
    fn embed<'a>(
        &'a self,
        cx: &'a asupersync::Cx,
        text: &'a str,
    ) -> frankensearch::SearchFuture<'a, Vec<f32>> {
        self.embeds
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.hash.embed(cx, text)
    }

    fn identity(
        &self,
    ) -> frankensearch::SearchResult<&frankensearch::core::generation::EmbeddingIdentityBundleV1>
    {
        self.hash.identity()
    }

    fn id(&self) -> &str {
        self.hash.id()
    }

    fn model_name(&self) -> &str {
        self.hash.model_name()
    }

    fn dimension(&self) -> usize {
        self.hash.dimension()
    }

    fn is_ready(&self) -> bool {
        true
    }

    fn is_semantic(&self) -> bool {
        true
    }

    fn category(&self) -> frankensearch::core::traits::ModelCategory {
        self.hash.category()
    }
}

/// Verifies README invariant `rfm-037-global-lane-loads-no-second-model` (bd-1blfb):
/// "Reading the global lane never loads a second model."
///
/// Runs inside a clean child process so process-wide embedder resolution and
/// model-load telemetry starts at zero without interference from sibling tests,
/// then exercises:
/// 1. strict semantic-only & strict hybrid with compatible global vectors;
/// 2. best-effort hybrid with compatible global vectors;
/// 3. strict semantic-only, strict hybrid, and best-effort hybrid with
///    mismatched global vectors (512-dim global vs 256-dim request model);
/// 4. lexical-only `run_search` (no explicit embedder override); and
/// 5. a positive control (`run_search` with `Hybrid` and no override, comparing
///    `no_global = true` vs `no_global = false`) proving the telemetry counters
///    fire on real workspace resolution while the global lane adds zero extra
///    model resolutions or loads.
#[test]
fn global_lane_never_loads_a_second_model() -> TestResult {
    const CHILD_MARKER: &str = "EE_TEST_GLOBAL_LANE_SINGLE_MODEL_CHILD";
    if std::env::var_os(CHILD_MARKER).is_none() {
        let root_dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = std::fs::canonicalize(root_dir.path()).map_err(|error| error.to_string())?;
        let module_suffix = module_path!()
            .split_once("::")
            .map_or("", |(_, suffix)| suffix);
        let test_filter = if module_suffix.is_empty() {
            "global_lane_never_loads_a_second_model".to_owned()
        } else {
            format!("{module_suffix}::global_lane_never_loads_a_second_model")
        };
        let output = Command::new(std::env::current_exe().map_err(|error| error.to_string())?)
            .arg("--exact")
            .arg(&test_filter)
            .arg("--nocapture")
            .env(CHILD_MARKER, "1")
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("LOCALAPPDATA", root.join("data"))
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env_remove("EE_WORKSPACE")
            .env_remove("EE_WORKSPACE_REGISTRY")
            .env_remove("EE_DATABASE_PATH")
            .env_remove("EE_INDEX_DIR")
            .env_remove("EE_EMBED_MODEL_DIR")
            .env_remove("EE_EMBED_MODEL_PATH")
            .env_remove("EE_EMBED_BACKEND")
            .env_remove("EE_EMBED_ENDPOINT")
            .env_remove("FRANKENSEARCH_MODEL_DIR")
            .env_remove("EE_OFFLINE")
            .env_remove("FRANKENSEARCH_OFFLINE")
            .output()
            .map_err(|error| format!("failed to spawn isolated child test: {error}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() || !stdout.contains("1 passed") {
            return Err(format!(
                "isolated global_lane_never_loads_a_second_model child failed (exit={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
                output.status.code()
            ));
        }
        return Ok(());
    }

    let zero_loads = ee::core::index::EmbedderLoadTelemetry::default();
    assert_eq!(
        ee::core::index::embedder_load_telemetry(),
        zero_loads,
        "isolated child process must start with zero embedder loads"
    );

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let canonical_temp =
        std::fs::canonicalize(tempdir.path()).map_err(|error| error.to_string())?;
    let workspace = canonical_temp.join("workspace");
    std::fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;

    let init_report = ee::core::init::init_workspace(&ee::core::init::InitOptions {
        workspace_path: workspace,
        dry_run: false,
        repair_plan: false,
        force: false,
        allow_symlink: true,
        skip_boilerplate: true,
    });
    assert_eq!(
        init_report.status,
        ee::core::init::InitStatus::Created,
        "workspace init must succeed: {:?}",
        init_report.action_errors
    );
    std::fs::write(
        init_report.ee_dir.join("config.toml"),
        "[memory]\ninclude_global = true\n",
    )
    .map_err(|error| error.to_string())?;

    let local_workspace_id = ee::core::workspace::stable_workspace_id(&init_report.workspace);
    let local_id = "mem_00000000000000000000000101";
    let local_db =
        ee::db::DbConnection::open_file(&init_report.database_path).map_err(|e| e.to_string())?;
    let mut local_input = global_memory_input(
        &local_workspace_id,
        "local cobalt single model invariant workspace note",
    );
    local_input.tags.clear();
    local_db
        .insert_memory(local_id, &local_input)
        .map_err(|e| e.to_string())?;
    drop(local_db);

    let global_paths = ee::core::global_store::default_global_store_paths_from_env()?;
    let (global_db, global_ws_id) =
        open_or_create_global_store(&global_paths).map_err(|e| e.to_string())?;
    let global_id = "mem_00000000000000000000000202";
    global_db
        .insert_memory(
            global_id,
            &global_memory_input(
                &global_ws_id,
                "global cobalt single model invariant sentinel",
            ),
        )
        .map_err(|e| e.to_string())?;
    drop(global_db);

    let model_256 = std::sync::Arc::new(CountingSemanticEmbedder::new(256));
    let model_512 = std::sync::Arc::new(CountingSemanticEmbedder::new(512));

    let local_rebuild = ee::core::index::rebuild_index_with_embedder(
        &ee::core::index::IndexRebuildOptions {
            workspace_path: init_report.workspace.clone(),
            database_path: Some(init_report.database_path.clone()),
            index_dir: Some(init_report.index_dir.clone()),
            dry_run: false,
        },
        model_256.clone(),
    )
    .map_err(|e| e.to_string())?;
    assert_eq!(
        local_rebuild.status,
        ee::core::index::IndexRebuildStatus::Success
    );

    let publish_global = |embedder: std::sync::Arc<CountingSemanticEmbedder>| -> TestResult {
        let report = ee::core::index::rebuild_index_with_embedder(
            &ee::core::index::IndexRebuildOptions {
                workspace_path: global_paths.root.clone(),
                database_path: Some(global_paths.database_path.clone()),
                index_dir: Some(global_paths.index_dir.clone()),
                dry_run: false,
            },
            embedder,
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(report.status, ee::core::index::IndexRebuildStatus::Success);
        Ok(())
    };
    publish_global(model_256.clone())?;
    assert_eq!(
        ee::core::index::embedder_load_telemetry(),
        zero_loads,
        "explicit-embedder fixture builds must not load process default or registry models"
    );

    let mut options = ee::core::search::SearchOptions {
        no_global: false,
        workspace_path: init_report.workspace.clone(),
        database_path: Some(init_report.database_path.clone()),
        index_dir: Some(init_report.index_dir.clone()),
        query: "global cobalt single model invariant sentinel".to_owned(),
        limit: 10,
        speed: ee::search::SpeedMode::Default,
        explain: false,
        as_of: None,
        include_tombstoned: false,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: Some(0.0),
        dedup_mode: ee::core::search::SearchDedupMode::DocId,
        source_mode: ee::core::search::SearchSourceMode::SemanticOnly,
        strict_source_mode: true,
        memory_scope: ee::models::MemoryScope::Workspace,
        strict_scope: false,
    };

    // Arms 1 & 2: strict semantic-only, strict hybrid, and best-effort hybrid
    // with compatible 256-dim published global vectors. Every arm must score
    // the global hit using ONLY the request's own producer and trigger zero
    // process-default or registry model loads.
    for (mode, strict) in [
        (ee::core::search::SearchSourceMode::SemanticOnly, true),
        (ee::core::search::SearchSourceMode::Hybrid, true),
        (ee::core::search::SearchSourceMode::Hybrid, false),
    ] {
        options.source_mode = mode;
        options.strict_source_mode = strict;
        let embeds_before = model_256.embeds();
        let report = ee::core::search::run_search_with_embedder(&options, model_256.clone())
            .map_err(|e| format!("mode={mode:?} strict={strict}: {e}"))?;
        assert_eq!(report.source_mode_applied, mode);
        assert!(!report.source_mode_fallback);
        assert!(
            model_256.embeds() > embeds_before,
            "request producer must execute query embedding for mode={mode:?} strict={strict}"
        );
        let hit = report
            .results
            .iter()
            .find(|hit| hit.doc_id == global_id)
            .ok_or_else(|| {
                format!("missing global vector hit for mode={mode:?} strict={strict}")
            })?;
        assert!(
            hit.fast_score.is_some(),
            "compatible global vector must be scored by the request producer"
        );
        assert_eq!(
            hit.metadata
                .as_ref()
                .and_then(|meta| meta.get("storeLane"))
                .and_then(serde_json::Value::as_str),
            Some(ee::core::global_store::GLOBAL_PROVENANCE_LANE)
        );
        assert_eq!(
            ee::core::index::embedder_load_telemetry(),
            zero_loads,
            "global lane loaded/resolved an extra model under mode={mode:?} strict={strict}"
        );
    }

    // Arm 3: advance the global store's source generation so no retained
    // 256-dim generation can satisfy the new watermark, then republish the
    // global index with a mismatched 512-dim model. Strict modes must withhold
    // global hits with `global_index_unavailable`, best-effort hybrid must
    // downgrade the global lane to lexical with `source_mode_fallback`, and
    // NONE of them may load a second model.
    let (global_db_next, global_ws_id_next) =
        open_or_create_global_store(&global_paths).map_err(|e| e.to_string())?;
    global_db_next
        .insert_memory(
            "mem_00000000000000000000000203",
            &global_memory_input(
                &global_ws_id_next,
                "global cobalt generation bump for mismatched producer arm",
            ),
        )
        .map_err(|e| e.to_string())?;
    drop(global_db_next);
    publish_global(model_512.clone())?;
    let model_512_embeds_after_build = model_512.embeds();
    assert_eq!(ee::core::index::embedder_load_telemetry(), zero_loads);

    for mode in [
        ee::core::search::SearchSourceMode::SemanticOnly,
        ee::core::search::SearchSourceMode::Hybrid,
    ] {
        options.source_mode = mode;
        options.strict_source_mode = true;
        let report = ee::core::search::run_search_with_embedder(&options, model_256.clone())
            .map_err(|e| format!("mismatched strict {mode:?}: {e}"))?;
        assert!(
            !report.results.iter().any(|hit| hit.doc_id == global_id),
            "strict {mode:?} must withhold mismatched global vectors"
        );
        assert!(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == "global_index_unavailable"),
            "strict {mode:?} must emit global_index_unavailable"
        );
        assert_eq!(
            ee::core::index::embedder_load_telemetry(),
            zero_loads,
            "strict mismatched global lane must not load a second model"
        );
    }

    options.source_mode = ee::core::search::SearchSourceMode::Hybrid;
    options.strict_source_mode = false;
    let mismatched_hybrid = ee::core::search::run_search_with_embedder(&options, model_256.clone())
        .map_err(|e| format!("mismatched best-effort hybrid: {e}"))?;
    let fallback_hit = mismatched_hybrid
        .results
        .iter()
        .find(|hit| hit.doc_id == global_id)
        .ok_or("best-effort hybrid must still return mismatched global hit lexically")?;
    assert!(fallback_hit.lexical_score.is_some());
    assert!(fallback_hit.fast_score.is_none() && fallback_hit.quality_score.is_none());
    assert!(
        mismatched_hybrid
            .degraded
            .iter()
            .any(|entry| entry.code == "source_mode_fallback"),
        "best-effort hybrid must emit source_mode_fallback for mismatched global vectors"
    );
    assert_eq!(model_512.embeds(), model_512_embeds_after_build);
    assert_eq!(
        ee::core::index::embedder_load_telemetry(),
        zero_loads,
        "best-effort hybrid mismatched global lane must not load a second model"
    );

    // Arm 4: public lexical-only `run_search` (no explicit embedder override)
    // must retrieve both local and global memories with zero embedder loads.
    options.source_mode = ee::core::search::SearchSourceMode::LexicalOnly;
    options.strict_source_mode = false;
    options.query = "cobalt single model invariant".to_owned();
    let lexical = ee::core::search::run_search(&options).map_err(|e| e.to_string())?;
    assert!(lexical.results.iter().any(|hit| hit.doc_id == local_id));
    let lexical_global = lexical
        .results
        .iter()
        .find(|hit| hit.doc_id == global_id)
        .ok_or("lexical-only search must return global hit")?;
    assert!(lexical_global.lexical_score.is_some());
    assert!(lexical_global.fast_score.is_none() && lexical_global.quality_score.is_none());
    assert_eq!(
        ee::core::index::embedder_load_telemetry(),
        zero_loads,
        "lexical-only global search must construct zero embedders"
    );

    // Arm 5 (positive telemetry control): public `run_search` in Hybrid mode
    // without an explicit override exercises the real workspace embedder
    // resolution path. Comparing `no_global = true` vs `no_global = false`
    // proves the counters fire on workspace resolution and the global lane adds
    // zero extra workspace-registry resolutions, default initializations, or
    // disk model loads.
    options.source_mode = ee::core::search::SearchSourceMode::Hybrid;
    options.strict_source_mode = false;
    options.no_global = true;
    let _workspace_only = ee::core::search::run_search(&options).map_err(|e| e.to_string())?;
    let after_workspace_only = ee::core::index::embedder_load_telemetry();
    assert_eq!(
        after_workspace_only.default_stack_initializations, 1,
        "positive control: public hybrid search must initialize the process default stack once"
    );
    assert!(
        after_workspace_only.default_stack_accesses >= 1,
        "positive control: default stack access counter must increment"
    );
    let workspace_registry_delta_without_global =
        after_workspace_only.workspace_registry_resolutions;
    assert_eq!(
        workspace_registry_delta_without_global, 1,
        "positive control: public hybrid search must evaluate the workspace registry once"
    );

    options.no_global = false;
    let with_global = ee::core::search::run_search(&options).map_err(|e| e.to_string())?;
    assert!(
        with_global
            .results
            .iter()
            .any(|hit| hit.doc_id == global_id),
        "public hybrid search with global enabled must return global hit"
    );
    let after_with_global = ee::core::index::embedder_load_telemetry();
    assert_eq!(
        after_with_global.default_stack_initializations,
        after_workspace_only.default_stack_initializations,
        "including the global lane must not initialize a second default embedder"
    );
    assert_eq!(
        after_with_global.workspace_registry_resolutions
            - after_workspace_only.workspace_registry_resolutions,
        workspace_registry_delta_without_global,
        "including the global lane must not add an extra workspace registry model resolution"
    );
    assert_eq!(
        after_with_global.model2vec_disk_loads, after_workspace_only.model2vec_disk_loads,
        "including the global lane must not load a second model from disk"
    );

    Ok(())
}
