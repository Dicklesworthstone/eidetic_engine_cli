#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ "${1:-}" == --live-cache && $# == 1 ]]; then
  : "${EE_BINARY:?supply the candidate executable}"
  : "${EE_EXPECTED_COMMIT:?supply the full candidate commit}"
  : "${EE_EXPECTED_SHA256:?supply the candidate executable digest}"
  if [[ -n "${EE_TEST_LOG_PATH:-}" ]]; then
    set -C
    exec > "$EE_TEST_LOG_PATH"
  fi
  exec python3 -BI - "$EE_BINARY" <<'LIVE_CACHE'
import contextlib
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time

os.umask(0o077)
binary = Path(sys.argv[1]).resolve(strict=True)
root = Path(tempfile.mkdtemp(prefix="ee-cache-", dir=os.getenv("EE_E2E_TMPDIR"))).resolve()
# No agent store, external helper, service discovery or model download.
env = dict(PATH=str(root / "no-helpers"), HOME=str(root), EE_EMBED_DOWNLOAD="off",
           XDG_RUNTIME_DIR=str(root / "RUNTIME"),
           EE_MESH_ENABLED="true", EE_WORKSPACE_REGISTRY=str(root / "registry.json"))
for name in ("CONFIG", "DATA", "CACHE", "STATE"):
    env["XDG_" + name + "_HOME"] = str(root / name)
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
        print(json.dumps(dict(schema="ee.test_event.v1", test_id="mesh.cache.live",
                              ts=datetime.datetime.now(datetime.timezone.utc).isoformat(),
                              elapsed_ms=round((time.monotonic() - started) * 1000, 3),
                              kind="assert_fail" if reason else "assert_ok", fields=fields)), flush=True)
    steps.append(label)


def invoke(*args, stdin=b"", result=None):
    proc = subprocess.run([binary, "--workspace", root, *args, "--json"], input=stdin,
                          cwd=root, env=env, capture_output=True, timeout=150)
    if result is not None:
        result["exit"] = proc.returncode
    require(proc.returncode == 0 and (not stdin or stdin.strip() not in proc.stdout + proc.stderr),
            "command failed or echoed approval")
    doc = json.loads(proc.stdout)
    require(doc["schema"] == "ee.response.v2" and doc["success"] is True, "bad envelope")
    return doc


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
    invoke("remember", body.decode(), "--level", "semantic", "--kind", "note")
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
  echo 'usage: e2e_mesh_cache_retention.sh [--live-cache]' >&2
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
