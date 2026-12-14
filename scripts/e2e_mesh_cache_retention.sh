#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ ( "${1:-}" == --live-cache || "${1:-}" == --live-peer-cache ) && $# == 1 ]]; then
  : "${EE_BINARY:?supply the candidate executable}"
  : "${EE_EXPECTED_COMMIT:?supply the full candidate commit}"
  : "${EE_EXPECTED_SHA256:?supply the candidate executable digest}"
  if [[ -n "${EE_TEST_LOG_PATH:-}" ]]; then
    set -C
    exec > "$EE_TEST_LOG_PATH"
  fi
  exec python3 -BI - "$EE_BINARY" "$1" <<'LIVE_CACHE'
import contextlib
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import select
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time

os.umask(0o077)
binary = Path(sys.argv[1]).resolve(strict=True)
peer_case = sys.argv[2] == "--live-peer-cache"
root = Path(tempfile.mkdtemp(prefix="ee-cache-", dir=os.getenv("EE_E2E_TMPDIR"))).resolve()
# No agent store, external helper, service discovery or model download.
env = dict(PATH=str(root / "no-helpers"), HOME=str(root), EE_EMBED_DOWNLOAD="off",
           XDG_CONFIG_HOME=str(root / "CONFIG"), XDG_DATA_HOME=str(root / "DATA"),
           XDG_CACHE_HOME=str(root / "CACHE"), XDG_STATE_HOME=str(root / "STATE"),
           XDG_RUNTIME_DIR=str(root / "RUNTIME"),
           EE_MESH_ENABLED="true", EE_WORKSPACE_REGISTRY=str(root / "registry.json"))
(root / "RUNTIME").mkdir()
body = b"Synthetic mesh cache integrity observation."
code = "mesh_cached_body_hash_mismatch"
repair = ("Quarantine the cached peer body, re-sync from the peer, and verify "
          "the advertised content hash before using body material.")
info = dict(inputSha256=hashlib.sha256(body).hexdigest())
steps = []


def require(value, message):
    if not value:
        raise AssertionError(message)


@contextlib.contextmanager
def step(label, **expected):
    started = time.monotonic()
    actual = {}
    reason = None
    try:
        yield actual
        require(json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True),
                "unexpected result")
    except Exception as error:
        # Never include a command, path, exception detail or raw row.
        reason = str(error) if isinstance(error, AssertionError) else type(error).__name__
        raise SystemExit(1) from None
    finally:
        fields = dict(info, step=len(steps) + 1, label=label, expected=expected, actual=actual,
                      ok=reason is None, failureReason=reason)
        print(json.dumps(dict(schema="ee.test_event.v1",
                              test_id="mesh.cache.peer" if peer_case else "mesh.cache.live",
                              ts=datetime.datetime.now(datetime.timezone.utc).isoformat(),
                              elapsed_ms=round((time.monotonic() - started) * 1000, 3),
                              kind="assert_fail" if reason else "assert_ok", fields=fields)), flush=True)
    steps.append(label)


def invoke(*args, stdin=b"", result=None, home=root, environment=env):
    proc = subprocess.run([binary, "--workspace", home, *args, "--json"], input=stdin,
                          cwd=home, env=environment, capture_output=True, timeout=150)
    if result is not None:
        result["exit"] = proc.returncode
    require(proc.returncode == 0 and (not stdin or stdin.strip() not in proc.stdout + proc.stderr),
            "command failed or echoed approval")
    doc = json.loads(proc.stdout)
    require(doc["schema"] == "ee.response.v2" and doc["success"] is True, "bad envelope")
    return doc


def loopback_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return str(listener.getsockname()[1])


def snapshot():
    with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        names = conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()
        tables = {name: sorted(map(repr, conn.execute('SELECT * FROM "' + name.replace('"', '""') + '"')))
                  for name, in names}
    return tables, objects()


def objects():
    return {p.name: (p.stat().st_mode, p.read_bytes()) for p in cache.iterdir()}


def metadata():
    with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        return {key: (status, instant) for key, status, instant in conn.execute(
            "SELECT body_cache_key, cache_status, cached_at FROM mesh_body_cache_metadata")}


def diagnostics(label, expected):
    for surface, args in (("status", ("mesh", "status")), ("doctor", ("doctor", "--full"))):
        with step(label + "_" + surface, exit=0, mismatches=expected, unchanged=True) as out:
            before = snapshot()
            doc = invoke(*args, result=out)
            data = doc["data"]
            surfaces = ([doc["degraded"], data["degraded"], data["autoEnrollment"]["degraded"]]
                        if surface == "status" else [data["meshAutoEnrollment"]["degraded"]])
            for entries in surfaces:
                found = [item for item in entries if item["code"] == code]
                require(len(found) == expected and all(item["severity"] == "high" and
                        item["repair"] == repair for item in found), "wrong diagnostic")
            out.update(mismatches=len(found), unchanged=before == snapshot())


with step("publish", exit=0, published=1, salted=True) as out:
    if peer_case:
        env["EE_MESH_HELLO_PORT"] = loopback_port()
    digest = hashlib.sha256()
    with binary.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    info["executableSha256"] = digest.hexdigest()
    require(info["executableSha256"] == os.environ["EE_EXPECTED_SHA256"], "wrong binary")
    version = invoke("version")["data"]
    info["commit"] = version["source"]["gitCommit"]
    require(re.fullmatch("[a-f0-9]{40}", info["commit"]) and
            info["commit"] == os.environ["EE_EXPECTED_COMMIT"] and
            version["source"]["gitDirty"] is False, "wrong build")
    info["features"] = sorted(f["name"] for f in version["features"] if f["enabled"])
    invoke("init")
    invoke("team", "create", "--name", "Synthetic")
    invoke("remember", body.decode(), "--level", "episodic" if peer_case else "semantic", "--kind", "note")
    share = ("team", "share", "bodies")
    token = invoke(*share, "--issue-token")["data"]["approvalToken"]
    require(token.startswith("eeap1_"), "missing approval")
    report = invoke(*share, "--confirm", "--token-stdin", stdin=token.encode() + b"\n", result=out)["data"]
    db, = root.rglob("ee.db")
    require(db.resolve().is_relative_to(root), "unexpected database")
    cache = root / ".ee" / "mesh-body-cache"
    with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        (original, commitment, local, stamp), = conn.execute(
            "SELECT body_cache_key, content_hash, local_body_hash, cached_at FROM mesh_body_cache_metadata")
    require(metadata() == {original: ("available", stamp)} and stamp and
            (cache / original).read_bytes() == body, "missing published source")
    out.update(published=report["publishedCount"], salted=bool(local) and local != commitment)


if peer_case:
    # Real invite and signed import, followed by a synthetic crash at staging.
    # Only the two fresh fixtures below may supply bytes or database paths.
    source_id = report["items"][0]["memoryId"]
    peer = Path(tempfile.mkdtemp(prefix="ee-receiver-", dir=root.parent)).resolve()
    peer_env = dict(env, HOME=str(peer), EE_WORKSPACE_REGISTRY=str(peer / "registry.json"),
                    XDG_RUNTIME_DIR=str(peer / "RUNTIME"), EE_MESH_HELLO_PORT=loopback_port())
    for name in ("CONFIG", "DATA", "CACHE", "STATE"):
        peer_env["XDG_" + name + "_HOME"] = str(peer / name)
    (peer / "RUNTIME").mkdir()

    def receive(*args, **opts):
        return invoke(*args, home=peer, environment=peer_env, **opts)["data"]

    with step("join", exit=0, imported=1, placeholder=True) as out:
        receive("init")
        address = "127.0.0.1:" + env["EE_MESH_HELLO_PORT"]
        with subprocess.Popen(
            [binary, "--workspace", root, "team", "invite", "--endpoint", address, "--ttl", "10m", "--json"],
            cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as issuer:
            try:
                require(select.select([issuer.stdout], [], [], 60)[0], "invite not ready")
                offer = json.loads(issuer.stdout.readline(16384))["data"]
                require(offer["route"] == "foreground" and offer["waiting"] is True, "wrong route")
                invite = offer["inviteCode"].encode()
                joined = receive("team", "join", "--invite-stdin", stdin=invite + b"\n", result=out)
                require(joined["joined"] and joined["firstSync"]["complete"], "incomplete join")
                stdout, stderr = issuer.communicate(timeout=60)
                require(issuer.returncode == 0 and not stdout and invite not in stderr, "issuer failed")
            finally:
                if issuer.poll() is None:
                    issuer.kill()
                    issuer.communicate(timeout=10)
        db, = peer.rglob("ee.db")
        require(db.resolve().is_relative_to(peer), "unexpected receiver database")
        with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
            (peer_id,), = conn.execute("SELECT id FROM memories WHERE trust_class='peer_human_attested'")
            (state, bound), = conn.execute(
                "SELECT cache_status, content_hash FROM mesh_body_cache_metadata WHERE body_cache_key=?", (original,))
        out.update(imported=int(peer_id != source_id), placeholder=state == "metadata_only" and bound == commitment)

    with step("recover_staging", exit=0, hydrated=True) as out:
        # Keep the receiver nonempty even when its only peer is withheld.
        # An empty corpus can take a different path from live lexical recall.
        control = receive("remember", "Heliotrope calibration is local to this workspace.",
                          "--level", "episodic", "--kind", "note")["memoryId"]
        require(control != peer_id, "local control aliases the peer")
        cache = peer / ".ee" / "mesh-body-cache"
        cache.mkdir(mode=0o700, exist_ok=True)
        require(cache.resolve().is_relative_to(peer) and re.fullmatch(r"body_[a-zA-Z0-9_]+", original),
                "invalid fixture location")
        with (cache / original).open("xb") as stream:
            stream.write(body)
        with contextlib.closing(sqlite3.connect(db)) as conn, conn:
            require(conn.execute(
                "UPDATE mesh_body_cache_metadata SET cache_status='staging', local_body_hash=?, size_bytes=? "
                "WHERE body_cache_key=? AND cache_status='metadata_only' AND content_hash=?",
                (local, len(body), original, commitment)).rowcount == 1, "staging failed")
        receive("team", "steward", "once", result=out)
        delivered = receive("team", "fetch", "body", "--key", original)
        out.update(hydrated=metadata()[original][0] == delivered["cacheStatus"] == "available"
                   and bytes.fromhex(delivered["bodyHex"]) == body)

    def recall(label, visible, *index, daemon=None):
        with step(label, exit=0, search=visible, pack=visible, searchText=visible, packText=visible) as out:
            if label in ("indexed", "stale_index", "rebuilt"):
                resumed = receive("resume")["report"]
                require(resumed["schema"] == "ee.resume.v1", "wrong resume schema")
                entries = {item["memoryId"]: item["content"]
                           for session in resumed["sessions"] for item in session["items"]}
                require(control in entries and (peer_id in entries) == visible and
                        (entries.get(peer_id) == body.decode()) == visible and
                        (body.decode() in json.dumps(resumed)) == visible, "wrong resumed body")
                if visible:
                    require(receive("why", peer_id)["content"] == body.decode(), "missing explanation body")
                else:
                    why = subprocess.run([binary, "--workspace", peer, "why", peer_id, "--json"],
                                         cwd=peer, env=peer_env, capture_output=True, timeout=150)
                    error = json.loads(why.stdout)
                    require(why.returncode != 0 and error["schema"] == "ee.error.v2" and
                            error["error"]["code"] == "not_found" and body not in why.stdout + why.stderr,
                            "explanation still admits unavailable peer")
            args = ("mesh cache integrity", "--no-global", "--relevance-floor", "0", *index)
            if daemon is not None:
                require(daemon.poll() is None, "reader exited")
                args += ("--use-daemon", "--daemon-socket", endpoint, "--speed", "instant")
            if index == missing:
                require(not Path(index[1]).exists(), "fallback index already exists")
            search = invoke("search", *args, home=peer, environment=peer_env, result=out)
            pack = invoke("pack", *args, "--read-only", "--max-tokens", "4000", home=peer, environment=peer_env)
            for name, doc in (("search", search), ("pack", pack)):
                if daemon is not None:
                    require(doc["data"]["retrievalPath"] == "daemon" and
                            doc["data"]["fallbackReason"] is None, "reader fallback for " + name)
                codes = {item["code"] for item in doc.get("degraded", [])}
                fallback = bool({"search_live_snapshot_lexical", "context_lexical_fallback"} & codes)
                require(fallback == (index == missing), "unexpected retrieval path for " + name)
            hits = search["data"]["results"]
            items = pack["data"]["pack"]["items"]
            if index == missing:
                require(not Path(index[1]).exists(), "unexpected fallback publication")
            out.update(search=any(r["docId"] == peer_id for r in hits),
                       pack=any(r["memoryId"] == peer_id for r in items),
                       searchText=body.decode() in json.dumps(hits), packText=body.decode() in json.dumps(items))

    missing = ("--index-dir", str(peer / "never-built"))
    recall("indexed", True)
    recall("fallback", True, *missing)
    # The daemon requires an absolute socket under a private parent. Leave
    # room for the temporary bind name even under a long build directory.
    # Keep all store data in the receiver, including its runtime directory.
    endpoint = str(Path(tempfile.mkdtemp(prefix="ee-reader-", dir="/tmp")) / "read.sock")
    peer_env["EE_DAEMON_SEARCH_TIMEOUT_MS"] = "75000"
    with subprocess.Popen(
        [binary, "--workspace", peer, "daemon", "start", "--foreground", "--socket", endpoint, "--json"],
        cwd=peer, env=peer_env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as reader:
        try:
            with step("reader_start", exit=0, ready=True) as out:
                deadline = time.monotonic() + 60
                while reader.poll() is None and not Path(endpoint).is_socket() and time.monotonic() < deadline:
                    time.sleep(0.05)
                require(reader.poll() is None and Path(endpoint).is_socket(), "reader did not start")
                socket_id = Path(endpoint).stat().st_ino
                status = receive("daemon", "status", "--socket", endpoint, result=out)
                out.update(ready=status["running"])
            recall("reader_live", True, daemon=reader)
            with step("expire", exit=0, withheld=True, retained=True) as out:
                with contextlib.closing(sqlite3.connect(db)) as conn, conn:
                    require(conn.execute(
                        "UPDATE mesh_body_cache_metadata SET expires_at='2000-01-01T00:00:00Z' "
                        "WHERE body_cache_key=? AND cache_status='available'", (original,)).rowcount == 1,
                        "fixture expiry failed")
                result = receive("team", "fetch", "body", "--key", original, result=out)
                out.update(withheld=result["cacheStatus"] == "expired" and not {"bodyHex", "nonceHex"} & result.keys(),
                           retained=(cache / original).read_bytes() == body)
            recall("reader_expired", False, daemon=reader)
            with step("reader_stop", exit=0, sameReader=True) as out:
                out.update(sameReader=reader.poll() is None and Path(endpoint).stat().st_ino == socket_id)
                reader.terminate()
                out.update(exit=reader.wait(timeout=20))
        finally:
            if reader.poll() is None:
                reader.kill()
                reader.wait(timeout=10)
    recall("stale_index", False)
    recall("stale_fallback", False, *missing)
    for label in ("repair", "restart"):
        with step(label, exit=0, status="expired", stub=True, stable=True) as out:
            receive("team", "steward", "once", result=out)
            with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                (content, updated), = conn.execute("SELECT content, updated_at FROM memories WHERE id=?", (peer_id,))
            observed = metadata(), updated
            if label == "repair":
                repaired = observed
            out.update(status=metadata()[original][0], stub=content == "[ee.team.history] note " + commitment,
                       stable=observed == repaired and (cache / original).read_bytes() == body)
    rebuilt = ("--index-dir", str(peer / "rebuilt"))
    with step("rebuild", exit=0, published=True, controlSearch=True, controlPack=True) as out:
        receive("index", "rebuild", *rebuilt, result=out)
        hits = receive("search", "heliotrope calibration", *rebuilt)["results"]
        items = receive("pack", "heliotrope calibration", *rebuilt)["pack"]["items"]
        out.update(published=(peer / "rebuilt" / "meta.json").is_file(),
                   controlSearch=any(r["docId"] == control for r in hits),
                   controlPack=any(r["memoryId"] == control for r in items))
    recall("rebuilt", False, *rebuilt)
    with step("owner", exit=0, searchable=True, packed=True) as out:
        hits = invoke("search", "mesh cache integrity", result=out)["data"]["results"]
        items = invoke("pack", "mesh cache integrity")["data"]["pack"]["items"]
        out.update(searchable=any(r["docId"] == source_id for r in hits),
                   packed=any(r["memoryId"] == source_id for r in items))
    with step("complete", exit=0, arms=17) as out:
        require(steps == ["publish", "join", "recover_staging", "indexed", "fallback",
                          "reader_start", "reader_live", "expire", "reader_expired", "reader_stop",
                          "stale_index", "stale_fallback", "repair", "restart", "rebuild", "rebuilt", "owner"],
                "incomplete peer run")
        out.update(exit=0, arms=len(steps))
    sys.exit(0)


# Add independent fixtures to the fresh synthetic store. No source row or
# object is overwritten. Keep the exact stored timestamp and commitment.
def seed(key, state, content):
    with contextlib.closing(sqlite3.connect(db)) as conn, conn:
        cursor = conn.execute("""
            INSERT INTO mesh_body_cache_metadata(
                workspace_id, body_cache_key, origin_node_id, origin_workspace_id, logical_memory_id,
                content_hash, body_ref_json, size_bytes, cache_status, local_body_hash, cached_at)
            SELECT workspace_id, ?, origin_node_id, origin_workspace_id, ?, content_hash,
                   body_ref_json, size_bytes, ?, local_body_hash, cached_at
            FROM mesh_body_cache_metadata WHERE body_cache_key=?""",
            (key, "mem_" + key[5:], state, original))
        require(cursor.rowcount == 1, "fixture missing")
    if content is not None:
        with (cache / key).open("xb") as stream:
            stream.write(content)
    require(metadata()[key] == (state, stamp), "timestamp drift")


absent, staged, wrong = "body_no_file_0001", "body_staged_0001", "body_changed_0001"
with step("controls", exit=0, rows=3) as out:
    seed(absent, "quarantined", None)
    seed(staged, "staging", body)
    out.update(exit=0, rows=len(metadata()))
diagnostics("clean", 0)
with step("change", exit=0, rows=4) as out:
    seed(wrong, "available", b"D" + body[1:])
    objects_before = objects()
    out.update(exit=0, rows=len(metadata()))
diagnostics("changed", 1)
for label in ("reconcile", "retry"):
    with step(label, exit=0, available=2, quarantined=2, stable=True) as out:
        invoke("team", "steward", "once", result=out)
        current = metadata()
        require(current[original] == ("available", stamp) and current[absent] == ("quarantined", stamp)
                and current[staged][0] == "available" and current[wrong][0] == "quarantined",
                "wrong cache transition")
        if label == "reconcile":
            first = current
        else:
            require(current == first, "retry changed cache metadata")
        states = [status for status, _ in current.values()]
        out.update(available=states.count("available"), quarantined=states.count("quarantined"),
                   stable=objects() == objects_before)
diagnostics("quarantine", 1)
with step("complete", exit=0, arms=11) as out:
    require(steps == ["publish", "controls", "clean_status", "clean_doctor", "change",
                      "changed_status", "changed_doctor", "reconcile", "retry",
                      "quarantine_status", "quarantine_doctor"], "incomplete run")
    out.update(exit=0, arms=len(steps))
LIVE_CACHE
elif (( $# )); then
  echo 'usage: e2e_mesh_cache_retention.sh [--live-cache | --live-peer-cache]' >&2
  exit 2
fi

# shellcheck source=scripts/lib/mesh_e2e_outcomes.sh
source "$SCRIPT_DIR/lib/mesh_e2e_outcomes.sh"

surface="mesh_cache_retention"
scenarios=(
  peer_body_sync_until_global_quota
  per_peer_quota_eviction
  body_lane_quota_preserves_metadata
  expired_body_evicted_first
  content_hash_mismatch_quarantine
  eager_replication_warning
  local_source_truth_protected
)

mesh_e2e_emit_note "$surface" "matrix" "mesh cache retention fixture loaded"
for scenario in "${scenarios[@]}"; do
  mesh_e2e_emit_scheduled "$surface" "$scenario"
done

missing_terms=()
for required in \
  derived_peer_cache \
  local_source_truth \
  cache_bytes_before \
  cache_bytes_after \
  evicted_count \
  mesh.cache.evict
do
  if ! grep -Fq "$required" docs/mesh/cache_retention.md; then
    missing_terms+=("$required")
  fi
done
if [ "${#missing_terms[@]}" -gt 0 ]; then
  mesh_e2e_emit_failed "$surface" "mesh cache retention docs missing required terms: ${missing_terms[*]}" "${scenarios[@]}"
  exit 1
fi

rch_bin="${RCH_BIN:-rch}"
if ! command -v "$rch_bin" >/dev/null 2>&1; then
  mesh_e2e_emit_skipped "$surface" "RCH binary not found; refusing to run mesh cache retention cargo test locally" "${scenarios[@]}"
  exit 2
fi

mesh_e2e_run_with_outcomes "$surface" "${scenarios[@]}" -- \
  env RCH_REQUIRE_REMOTE=1 "$rch_bin" exec -- cargo test --locked --test integration_g_m mesh_cache:: -- --nocapture
