use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

type TestResult = Result<(), String>;

fn run_ee(args: &[&str]) -> Result<Output, String> {
    let temp = tempfile::tempdir().map_err(|error| format!("isolated tempdir: {error}"))?;
    crate::isolated_ee::isolated_ee_command(temp.path())?
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

// Stream regressions must fail promptly when delivery loses an invalidation or
// sleeps despite known backlog. These fixtures produce only a few JSON lines.
fn run_stream(args: &[&str]) -> Result<Output, String> {
    let temp = tempfile::tempdir().map_err(|error| format!("isolated tempdir: {error}"))?;
    let mut child = crate::isolated_ee::isolated_ee_command(temp.path())?
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to start stream: {error}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child
                    .wait_with_output()
                    .map_err(|error| format!("failed to collect stream output: {error}"));
            }
            Ok(None) if started.elapsed() < Duration::from_secs(30) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let output = child
                    .wait_with_output()
                    .map_err(|error| format!("failed to collect timed-out stream: {error}"))?;
                return Err(format!(
                    "stream did not finish within 30 seconds: {}\nstdout:\n{}\nstderr:\n{}",
                    args.join(" "),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed to wait for stream: {error}"));
            }
        }
    }
}

fn stream_frames(output: &Output) -> Result<Vec<serde_json::Value>, String> {
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|error| format!("stream stdout was not UTF-8: {error}"))?;
    ensure(
        stdout.is_empty() || stdout.ends_with('\n'),
        "successful stream must end at a complete JSON line",
    )?;
    stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|error| format!("stream line was not JSON: {error}\n{line}"))
        })
        .collect()
}

fn poll_cursor(workspace: &str) -> Result<u64, String> {
    let output = run_ee(&["--workspace", workspace, "subscribe", "poll", "--json"])?;
    expect_success(&output, "poll current cursor")?;
    stdout_json(&output, "poll current cursor")?["data"]["nextCursor"]
        .as_u64()
        .ok_or_else(|| "poll cursor must be u64".to_owned())
}

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn stdout_json(output: &Output, label: &str) -> Result<serde_json::Value, String> {
    let stdout = String::from_utf8(output.stdout.clone())
        .map_err(|error| format!("{label}: stdout was not UTF-8: {error}"))?;
    serde_json::from_str(&stdout)
        .map_err(|error| format!("{label}: stdout was not JSON: {error}\n{stdout}"))
}

fn expect_success(output: &Output, label: &str) -> TestResult {
    ensure(
        output.status.success(),
        format!(
            "{label} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

fn log_event(suite: &str, test: &str, phase: &str, event: &str, data: serde_json::Value) {
    eprintln!(
        "{}",
        serde_json::json!({
            "schema": "ee.test_event.v1",
            "suite": suite,
            "test": test,
            "phase": phase,
            "event": event,
            "data": data,
        })
    );
}

fn remember(workspace: &str, index: usize, tags: &str) -> Result<String, String> {
    let content = format!("Subscribe e2e procedural rule {index}.");
    let output = run_ee(&[
        "--workspace",
        workspace,
        "remember",
        &content,
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--tags",
        tags,
        "--no-auto-link",
        "--no-propose-candidates",
        "--json",
    ])?;
    expect_success(&output, "remember")?;
    stdout_json(&output, "remember")?["data"]["memory_id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "remember must return data.memory_id".to_owned())
}

#[test]
fn subscribe_poll_and_stream_replay_memory_deltas() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    expect_success(&init, "init")?;

    for index in 0..5 {
        remember(&workspace, index, "release,subscribe")?;
    }

    let first = run_ee(&[
        "--workspace",
        &workspace,
        "subscribe",
        "poll",
        "--cursor",
        "0",
        "--filter",
        "LEVEL=procedural,TAG=release",
        "--json",
    ])?;
    expect_success(&first, "subscribe poll")?;
    let first_json = stdout_json(&first, "subscribe poll")?;
    ensure(
        first_json["data"]["deltaCount"] == serde_json::json!(5),
        "poll should return five matching deltas",
    )?;
    let next_cursor = first_json["data"]["nextCursor"]
        .as_u64()
        .ok_or_else(|| "poll nextCursor must be u64".to_string())?;

    let second = run_ee(&[
        "--workspace",
        &workspace,
        "subscribe",
        "poll",
        "--cursor",
        &next_cursor.to_string(),
        "--filter",
        "LEVEL=procedural,TAG=release",
        "--json",
    ])?;
    expect_success(&second, "subscribe second poll")?;
    let second_json = stdout_json(&second, "subscribe second poll")?;
    ensure(
        second_json["data"]["deltaCount"] == serde_json::json!(0),
        "second poll should not replay deltas",
    )?;

    let stream = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        "0",
        "--filter",
        "LEVEL=procedural,TAG=release",
        "--max-events",
        "5",
        "--json",
    ])?;
    expect_success(&stream, "subscribe stream")?;
    let stdout = String::from_utf8(stream.stdout).map_err(|error| error.to_string())?;
    let mut cursors = Vec::new();
    for line in stdout.lines() {
        let event: serde_json::Value =
            serde_json::from_str(line).map_err(|error| format!("stream line JSON: {error}"))?;
        ensure(
            event["schema"] == serde_json::json!("ee.memory.delta.v1"),
            "stream event schema",
        )?;
        cursors.push(
            event["cursor"]
                .as_u64()
                .ok_or_else(|| "stream event cursor must be u64".to_string())?,
        );
    }
    ensure(cursors.len() == 5, "stream should emit five events")?;
    ensure(
        cursors.windows(2).all(|window| window[0] < window[1]),
        "stream cursors must be strictly monotonic",
    )
}

#[test]
fn subscribe_poll_filters_and_paginates_real_audit_deltas() -> TestResult {
    let suite = "subscribe_e2e";
    let test = "subscribe_poll_filters_and_paginates_real_audit_deltas";
    let started = Instant::now();
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    log_event(
        suite,
        test,
        "setup",
        "workspace_created",
        serde_json::json!({ "workspace": workspace }),
    );
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    expect_success(&init, "init")?;

    for (index, tags) in ["release,ci", "audit,ops", "release,audit"]
        .iter()
        .enumerate()
    {
        remember(&workspace, index, tags)?;
        log_event(
            suite,
            test,
            "setup",
            "memory_seeded",
            serde_json::json!({ "index": index, "tags": tags }),
        );
    }

    let all_match_first_page = run_ee(&[
        "--workspace",
        &workspace,
        "subscribe",
        "poll",
        "--cursor",
        "0",
        "--filter",
        "LEVEL=procedural,KIND=rule,TAG=release+audit,TAG_MODE=any,CHANGED_FIELDS=tags",
        "--limit",
        "2",
        "--json",
    ])?;
    expect_success(&all_match_first_page, "subscribe paginated poll")?;
    let first_page = stdout_json(&all_match_first_page, "subscribe paginated poll")?;
    log_event(
        suite,
        test,
        "act",
        "first_page",
        serde_json::json!({
            "deltaCount": first_page["data"]["deltaCount"],
            "nextCursor": first_page["data"]["nextCursor"],
        }),
    );
    ensure(
        first_page["data"]["deltaCount"] == serde_json::json!(2),
        "first page should inspect two matching real audit rows",
    )?;

    let first_page_deltas = first_page["data"]["deltas"]
        .as_array()
        .ok_or_else(|| "first page deltas should be an array".to_string())?;
    for delta in first_page_deltas {
        ensure(
            delta["schema"] == serde_json::json!("ee.memory.delta.v1"),
            "delta schema should be stable",
        )?;
        ensure(
            delta["kind"] == serde_json::json!("created"),
            "remembered memories should surface created deltas",
        )?;
        let changed_fields = delta["changedFields"]
            .as_array()
            .ok_or_else(|| "changedFields should be an array".to_string())?;
        ensure(
            changed_fields
                .iter()
                .any(|field| field == &serde_json::json!("tags")),
            "created deltas should expose tags as a changed field",
        )?;
    }

    let next_cursor = first_page["data"]["nextCursor"]
        .as_u64()
        .ok_or_else(|| "first page nextCursor must be u64".to_string())?;
    let all_match_second_page = run_ee(&[
        "--workspace",
        &workspace,
        "subscribe",
        "poll",
        "--cursor",
        &next_cursor.to_string(),
        "--filter",
        "LEVEL=procedural,KIND=rule,TAG=release+audit,TAG_MODE=any,CHANGED_FIELDS=tags",
        "--limit",
        "2",
        "--json",
    ])?;
    expect_success(&all_match_second_page, "subscribe paginated second poll")?;
    let second_page = stdout_json(&all_match_second_page, "subscribe paginated second poll")?;
    log_event(
        suite,
        test,
        "act",
        "second_page",
        serde_json::json!({
            "deltaCount": second_page["data"]["deltaCount"],
            "nextCursor": second_page["data"]["nextCursor"],
        }),
    );
    ensure(
        second_page["data"]["deltaCount"] == serde_json::json!(1),
        "second page should continue from nextCursor without replay",
    )?;

    let all_tags = run_ee(&[
        "--workspace",
        &workspace,
        "subscribe",
        "poll",
        "--cursor",
        "0",
        "--filter",
        "TAG=release+audit,TAG_MODE=all",
        "--json",
    ])?;
    expect_success(&all_tags, "subscribe all-tags poll")?;
    let all_tags_json = stdout_json(&all_tags, "subscribe all-tags poll")?;
    log_event(
        suite,
        test,
        "assert",
        "all_tags_filter",
        serde_json::json!({
            "deltaCount": all_tags_json["data"]["deltaCount"],
            "elapsedMs": started.elapsed().as_millis(),
        }),
    );
    ensure(
        all_tags_json["data"]["deltaCount"] == serde_json::json!(1),
        "TAG_MODE=all should keep only the memory carrying both tags",
    )
}

#[test]
fn subscribe_poll_reports_stale_cursor_with_real_database() -> TestResult {
    let suite = "subscribe_e2e";
    let test = "subscribe_poll_reports_stale_cursor_with_real_database";
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    log_event(
        suite,
        test,
        "setup",
        "workspace_created",
        serde_json::json!({ "workspace": workspace }),
    );
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    expect_success(&init, "init")?;
    remember(&workspace, 0, "release,subscribe")?;

    let stale = run_ee(&[
        "--workspace",
        &workspace,
        "subscribe",
        "poll",
        "--cursor",
        "999999",
        "--filter",
        "LEVEL=procedural",
        "--json",
    ])?;
    expect_success(&stale, "subscribe stale cursor poll")?;
    let stale_json = stdout_json(&stale, "subscribe stale cursor poll")?;
    log_event(
        suite,
        test,
        "assert",
        "stale_cursor_degradation",
        serde_json::json!({
            "deltaCount": stale_json["data"]["deltaCount"],
            "nextCursor": stale_json["data"]["nextCursor"],
            "degraded": stale_json["data"]["degraded"],
        }),
    );

    ensure(
        stale_json["data"]["deltaCount"] == serde_json::json!(0),
        "stale cursor should not replay existing audit deltas",
    )?;
    let degraded = stale_json["data"]["degraded"]
        .as_array()
        .ok_or_else(|| "degraded should be an array".to_string())?;
    let top_level_degraded = stale_json["degraded"]
        .as_array()
        .ok_or_else(|| "top-level degraded should be an array".to_string())?;
    ensure(
        degraded
            .iter()
            .any(|entry| entry["code"] == serde_json::json!("subscribe_cursor_stale")),
        "stale cursor should emit subscribe_cursor_stale degradation",
    )?;
    ensure(
        top_level_degraded
            .iter()
            .any(|entry| entry["code"] == serde_json::json!("subscribe_cursor_stale")),
        "stale cursor degradation should be mirrored at the response top level",
    )?;

    let stream = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        "999999",
        "--max-events",
        "1",
        "--json",
    ])?;
    ensure(!stream.status.success(), "stale stream must fail")?;
    ensure(
        stream.stdout.is_empty(),
        "stale stream must acknowledge nothing",
    )?;
    let error: serde_json::Value = serde_json::from_slice(&stream.stderr)
        .map_err(|error| format!("stale stream stderr must contain JSON: {error}"))?;
    ensure(
        error["schema"] == "ee.error.v2"
            && error["error"]["code"] == "subscribe_stream_resync_required",
        "stale stream must require reconciliation on stderr",
    )
}

#[test]
fn subscribe_stream_keeps_link_endpoints_atomic_and_resumes_next_change() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    expect_success(
        &run_ee(&["--workspace", &workspace, "init", "--json"])?,
        "init",
    )?;
    let left = remember(&workspace, 1, "release")?;
    let right = remember(&workspace, 2, "release")?;
    let before = poll_cursor(&workspace)?;
    let link = run_ee(&[
        "--workspace",
        &workspace,
        "memory",
        "link",
        &right,
        &left,
        "--relation",
        "supports",
        "--actor",
        "PRIVATE_SUBSCRIBE_ACTOR",
        "--metadata",
        "{\"annotation\":\"PRIVATE_SUBSCRIBE_LINK\"}",
        "--json",
    ])?;
    expect_success(&link, "create link")?;
    let following = remember(&workspace, 3, "release")?;

    let output = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        &before.to_string(),
        "--limit",
        "1",
        "--max-events",
        "1",
        "--json",
    ])?;
    expect_success(&output, "stream link")?;
    let frames = stream_frames(&output)?;
    ensure(
        frames.len() == 1,
        "one link must consume one change-frame slot",
    )?;
    let frame = &frames[0];
    ensure(
        frame["schema"] == "ee.subscribe.change.v1",
        "link change schema",
    )?;
    let cursor = frame["cursor"]
        .as_u64()
        .ok_or_else(|| "link cursor must be u64".to_owned())?;
    ensure(cursor > before, "link cursor must advance")?;
    let events = frame["events"]
        .as_array()
        .ok_or_else(|| "link frame must contain events".to_owned())?;
    ensure(events.len() == 2, "both link endpoints must share one frame")?;
    let mut identities = Vec::new();
    for event in events {
        ensure(
            event["schema"] == "ee.memory.invalidation.v1"
                && event["reason"] == "memory_link_changed"
                && event["cursor"] == frame["cursor"]
                && event["workspaceId"] == frame["workspaceId"]
                && event["changedFields"] == serde_json::json!(["links"]),
            "link endpoint must be an identity invalidation at the outer cursor",
        )?;
        identities.push(
            event["memoryId"]
                .as_str()
                .ok_or_else(|| "link endpoint must have memoryId".to_owned())?
                .to_owned(),
        );
        for field in ["content", "tags", "agentName", "metadata", "relation"] {
            ensure(event.get(field).is_none(), format!("link leaked {field}"))?;
        }
    }
    identities.sort();
    let mut expected = vec![left, right];
    expected.sort();
    ensure(
        identities == expected,
        "link must evict the two actual endpoints",
    )?;
    ensure(
        !String::from_utf8_lossy(&output.stdout).contains("PRIVATE_SUBSCRIBE"),
        "link delivery must not leak actor or annotations",
    )?;

    let resumed = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        &cursor.to_string(),
        "--max-events",
        "1",
        "--json",
    ])?;
    expect_success(&resumed, "resume after link")?;
    let frames = stream_frames(&resumed)?;
    ensure(
        frames.len() == 1
            && frames[0]["schema"] == "ee.memory.delta.v1"
            && frames[0]["memoryId"] == following
            && frames[0]["kind"] == "created",
        "resuming a complete link frame must preserve the next change",
    )?;
    ensure(
        frames[0]["cursor"].as_u64().is_some_and(|next| next > cursor),
        "resumed change must advance past the link",
    )
}

#[test]
fn subscribe_stream_delivers_revision_pair_and_subsequent_filter_exit() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    expect_success(
        &run_ee(&["--workspace", &workspace, "init", "--json"])?,
        "init",
    )?;
    let original = remember(&workspace, 1, "release")?;
    let before = poll_cursor(&workspace)?;
    let revision = run_ee(&[
        "--workspace",
        &workspace,
        "memory",
        "revise",
        &original,
        "--content",
        "Revised subscription delivery rule.",
        "--reason",
        "correction",
        "--json",
    ])?;
    expect_success(&revision, "revise memory")?;
    let revision_json = stdout_json(&revision, "revise memory")?;
    let successor = revision_json["data"]["new_id"]
        .as_str()
        .ok_or_else(|| "revision must return data.new_id".to_owned())?;
    let output = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        &before.to_string(),
        "--filter",
        "TAG=release",
        "--limit",
        "1",
        "--max-events",
        "1",
        "--json",
    ])?;
    expect_success(&output, "stream revision")?;
    let frames = stream_frames(&output)?;
    ensure(
        frames.len() == 1 && frames[0]["schema"] == "ee.subscribe.change.v1",
        "revision must be one complete change frame",
    )?;
    let events = frames[0]["events"]
        .as_array()
        .ok_or_else(|| "revision frame must contain events".to_owned())?;
    ensure(
        events.len() == 2,
        "revision must retire old identity and deliver new one",
    )?;
    ensure(
        events[0]["schema"] == "ee.memory.invalidation.v1"
            && events[0]["reason"] == "revision_superseded"
            && events[0]["memoryId"] == original
            && events[1]["schema"] == "ee.memory.delta.v1"
            && events[1]["memoryId"] == successor,
        "retirement must precede the successor within the revision frame",
    )?;
    for event in events {
        ensure(
            event["cursor"] == frames[0]["cursor"],
            "both revision identities must use the outer cursor",
        )?;
    }
    let cursor = frames[0]["cursor"]
        .as_u64()
        .ok_or_else(|| "revision cursor must be u64".to_owned())?;

    let tags = run_ee(&[
        "--workspace",
        &workspace,
        "memory",
        "tags",
        successor,
        "--remove",
        "release",
        "--actor",
        "PRIVATE_FILTER_ACTOR",
        "--json",
    ])?;
    expect_success(&tags, "remove matching tag")?;
    let output = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        &cursor.to_string(),
        "--filter",
        "TAG=release",
        "--max-events",
        "1",
        "--json",
    ])?;
    expect_success(&output, "stream filter exit")?;
    let frames = stream_frames(&output)?;
    ensure(
        frames.len() == 1
            && frames[0]["schema"] == "ee.memory.invalidation.v1"
            && frames[0]["memoryId"] == successor
            && frames[0]["reason"] == "prior_filter_membership_unknown"
            && frames[0]["affectedFilters"] == serde_json::json!(["tags"])
            && frames[0]["cursor"].as_u64().is_some_and(|next| next > cursor),
        "a filter exit must evict the identity even without any matching delta",
    )?;
    for field in ["content", "tags", "levels", "kinds", "trustClass", "agentName"] {
        ensure(
            frames[0].get(field).is_none(),
            format!("filter invalidation leaked {field}"),
        )?;
    }
    ensure(
        !String::from_utf8_lossy(&output.stdout).contains("PRIVATE_FILTER_ACTOR"),
        "filter invalidation must omit private actor metadata",
    )
}

#[test]
fn subscribe_stream_checkpoints_filtered_pages_and_drains_backlog_without_sleep() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    expect_success(
        &run_ee(&["--workspace", &workspace, "init", "--json"])?,
        "init",
    )?;
    let before = poll_cursor(&workspace)?;
    remember(&workspace, 1, "excluded")?;
    let wanted = remember(&workspace, 2, "wanted")?;
    let output = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--cursor",
        &before.to_string(),
        "--filter",
        "TAG=wanted",
        "--limit",
        "1",
        "--interval-ms",
        "600000",
        "--max-events",
        "1",
        "--json",
    ])?;
    expect_success(&output, "drain filtered backlog")?;
    let frames = stream_frames(&output)?;
    ensure(frames.len() >= 2, "filtered page must produce a checkpoint")?;
    let mut previous = before;
    for (index, frame) in frames.iter().enumerate() {
        let cursor = frame["cursor"]
            .as_u64()
            .ok_or_else(|| "each frame must contain a cursor".to_owned())?;
        ensure(
            cursor > previous,
            "checkpoints and changes must advance monotonically",
        )?;
        previous = cursor;
        if index + 1 < frames.len() {
            ensure(
                frame["schema"] == "ee.subscribe.checkpoint.v1",
                "filtered history must advance through checkpoint frames",
            )?;
        } else {
            ensure(
                frame["schema"] == "ee.memory.delta.v1" && frame["memoryId"] == wanted,
                "checkpoints must not consume the one-change maximum",
            )?;
        }
    }
    Ok(())
}

#[test]
fn subscribe_rejects_empty_filter_lists_before_opening_a_store() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    for filter in [
        "TAG=|+",
        "LEVEL=;",
        "WORKSPACE_ID=|",
        "CHANGED_FIELDS=+;",
        ",,",
    ] {
        for command in ["poll", "stream"] {
            let mut args = vec![
                "--workspace",
                workspace.as_str(),
                "subscribe",
                command,
                "--filter",
                filter,
                "--json",
            ];
            if command == "stream" {
                args.extend(["--max-events", "0"]);
            }
            let output = run_ee(&args)?;
            ensure(
                !output.status.success(),
                format!("{command} accepted {filter}"),
            )?;
            let error = stdout_json(&output, "invalid subscription filter")?;
            ensure(
                error["schema"] == "ee.error.v2"
                    && error["error"]["code"] == "subscribe_filter_invalid",
                format!("{command} must reject {filter} before accessing the store"),
            )?;
        }
    }
    let zero = run_stream(&[
        "--workspace",
        &workspace,
        "subscribe",
        "stream",
        "--filter",
        "TAG=release",
        "--max-events",
        "0",
        "--json",
    ])?;
    expect_success(&zero, "zero-event stream without store")?;
    ensure(
        zero.stdout.is_empty() && zero.stderr.is_empty(),
        "zero-event stream must emit nothing",
    )?;
    ensure(
        !tempdir.path().join(".ee").join("ee.db").exists(),
        "filter validation and zero-event delivery must not create a database",
    )
}
