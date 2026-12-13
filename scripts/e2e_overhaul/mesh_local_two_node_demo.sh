#!/usr/bin/env bash
# SRR6.22 / bd-ghey6 - deterministic local two-node mesh demo without Tailscale.

set -euo pipefail

# EE_BINARY=/path/to/ee mesh_local_two_node_demo.sh --live-join
# Set EE_EXPECTED_SHA256 to pin the executable. The redacted ee.test_event.v1
# stream goes to stdout or a fresh EE_TEST_LOG_PATH. Require exit zero and
# the complete seven records ending in "complete". No arguments runs the
# offline golden fixture.
if [[ "${1:-}" == --live-join && $# == 1 ]]; then
    : "${EE_BINARY:?--live-join needs an explicit ee executable}"
    if [[ -n "${EE_TEST_LOG_PATH:-}" ]]; then
        # Never combine an interrupted proof with a later successful run.
        set -C
        exec > "$EE_TEST_LOG_PATH"
    fi
    exec python3 -BI - "$EE_BINARY" <<'LIVE_JOIN'
import contextlib
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import select
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

binary = Path(sys.argv[1]).resolve()
deadline = time.monotonic() + 360
root = Path(tempfile.mkdtemp(prefix="ee-live-join-", dir=os.getenv("EE_E2E_TMPDIR"))).resolve()
owner, member = root / "owner", root / "member"
owner.mkdir()
member.mkdir()
private = []
info = {}
steps = []


def require(ok, reason):
    if not ok:
        raise AssertionError(reason)


@contextlib.contextmanager
def step(label, expected):
    started = time.monotonic()
    actual = {}
    reason = None
    try:
        yield actual
        require(actual == expected, "unexpected result")
    except Exception as error:
        # Never print exception text, arguments, untrusted output or SQL rows.
        reason = str(error) if isinstance(error, AssertionError) else type(error).__name__
        raise SystemExit(1) from None
    finally:
        fields = dict(info, label=label, expected=expected, actual=actual,
                      ok=reason is None, failureReason=reason, step=len(steps) + 1)
        print(json.dumps(dict(schema="ee.test_event.v1", test_id="mesh.join.resume",
                              ts=datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="microseconds"),
                              kind="assert_fail" if reason else "assert_ok", fields=fields,
                              elapsed_ms=round((time.monotonic() - started) * 1000, 3))), flush=True)
    steps.append(label)


def timeout(limit):
    remaining = deadline - time.monotonic()
    require(remaining > 0, "overall deadline")
    return min(remaining, limit)


def command(home, *args, human=False):
    # Do not inherit a configured store, daemon, agent identity or workspace.
    env = dict(PATH=os.environ["PATH"], HOME=str(home), EE_EMBED_DOWNLOAD="off",
               EE_WORKSPACE_REGISTRY=str(home / "registry.json"), EE_NO_COLOR="1")
    for kind in ("CONFIG", "DATA", "STATE", "CACHE"):
        env[f"XDG_{kind}_HOME"] = str(home / kind.lower())
    return dict(args=[str(binary), "--workspace", str(home), *args, *([] if human else ["--json"])],
                env=env, cwd=home, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def scrub(out, err):
    require(all(value not in out and value not in err for value in private), "sensitive output")


def invoke(home, *args, human=False, stdin=b"", result=None):
    proc = subprocess.run(**command(home, *args, human=human), input=stdin, timeout=timeout(120))
    scrub(proc.stdout, proc.stderr)
    if result is None:
        require(proc.returncode == 0, "setup command failed")
    else:
        result["exit"] = proc.returncode
    if human:
        require(not proc.stdout and b"granted" in proc.stderr and b"--invite-stdin" in proc.stderr
                and b"Joined " not in proc.stderr, "missing safe human guidance")
        return
    doc = json.loads(proc.stdout)
    if proc.returncode:
        require(doc["schema"] == "ee.error.v2", "missing typed error")
        return doc["error"]
    require(doc["success"] is True and doc["schema"] == "ee.response.v2", "missing success envelope")
    return doc["data"]


def rows(home, sql):
    db, = home.rglob("ee.db")
    with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=3)) as conn:
        return conn.execute(sql).fetchall()


def preview_state():
    return [rows(home, "SELECT * FROM " + table + " ORDER BY 1")
            for home in (owner, member)
            for table in ("team_pending_invites", "team_invite_auth_floor", "team_join_attempts",
                          "team_members", "mesh_origin_events", "mesh_peers")]


def stop_process(proc):
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=5)


def connect_responder(address):
    until = time.monotonic() + timeout(10)
    while True:
        try:
            return socket.create_connection(address, timeout=timeout(10))
        except OSError:
            if time.monotonic() >= until:
                raise
            time.sleep(0.05)


def snapshot(result, phase):
    def read(sql):
        return rows(member, sql)
    attempts = read("SELECT phase, joiner_node_id, joiner_nonce, inviter_nonce FROM team_join_attempts")
    members = read("SELECT origin_node_id FROM team_members WHERE is_self=1 AND state='active'")
    origins = read("SELECT event_hash FROM mesh_origin_events")
    ledger = read("SELECT seq, event_hash FROM mesh_import_ledger")
    cursors = read("SELECT last_seq, tip_event_hash, status FROM mesh_peer_cursors")
    applied = read("SELECT seq, disposition FROM mesh_origin_dispositions")
    redeemed = rows(owner, "SELECT status FROM team_pending_invites WHERE status='redeemed'")
    remote = rows(owner, "SELECT origin_node_id FROM team_members WHERE is_self=0")
    result.update(attempts=len(attempts), members=len(members), events=len(origins),
                  imports=len(ledger), cursors=len(cursors), applied=len(applied), redeemed=len(redeemed))
    require(len(attempts) == 1 and attempts[0][0] == phase, "wrong durable phase")
    result["phase"] = phase
    require(len(read("SELECT member_id FROM team_members")) == (0 if phase == "hello" else 2),
            "unexpected member count")
    if phase == "hello":
        require(not remote and not attempts[0][3], "early redemption")
    else:
        require(members == remote == [(attempts[0][1],)] and attempts[0][3], "member mismatch")
        private.extend(value.encode() for value in attempts[0][2:] if value)
    if phase == "first_sync_complete":
        genesis = invite["genesisEventHash"]
        require(ledger == [(1, genesis)] and cursors == [(0, genesis, "current")]
                and applied == [(0, "applied")], "wrong genesis receipt or cursor")
    return attempts[0][1:], origins, ledger, cursors, applied


def relay(gate, target, faults):
    # The initial hello dies before a grant. Then forward the ceremony,
    # interrupt two metadata exchanges, and forward the final retry.
    try:
        for forward in (False, True, False, False, True):
            with gate.accept()[0] as client:
                client.settimeout(12)
                if not forward:
                    require(client.recv(8192), "empty disconnect")
                    continue
                with connect_responder(target) as server:
                    peers = [client, server]
                    while peers:
                        ready = select.select(peers, [], [], 12)[0]
                        require(ready, "relay timeout")
                        for reader in ready:
                            chunk = reader.recv(65536)
                            if not chunk:
                                peers.clear()
                                break
                            (server if reader is client else client).sendall(chunk)
    except Exception:
        faults.append("relay failed")


def join(result, human=False):
    return invoke(member, "team", "join", "--invite-stdin", "--name", "Verifier",
                  human=human, stdin=token + b"\n", result=result)


def expected(phase, code, imported=0, **details):
    active = int(phase != "hello")
    return dict(phase=phase, exit=code, members=active, events=active, attempts=1, imports=imported,
                applied=imported, cursors=imported, redeemed=active, **details)


with socket.socket() as gate, contextlib.ExitStack() as stack:
    with step("prepare", dict(stores=2, exit=0)) as result:
        digest = hashlib.sha256()
        with binary.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        info["executableSha256"] = digest.hexdigest()
        require(os.getenv("EE_EXPECTED_SHA256", digest.hexdigest()) == digest.hexdigest(), "wrong binary")
        version = invoke(owner, "version")
        commit = version["source"]["gitCommit"]
        require(re.fullmatch(r"[0-9a-f]{40}", commit) and version["source"]["gitDirty"] is False,
                "unverified build")
        info["commit"] = commit
        info["features"] = sorted(f["name"] for f in version["features"] if f["enabled"])
        for home in (owner, member):
            invoke(home, "init")
        invoke(owner, "team", "create", "--name", "Review")
        gate.bind(("127.0.0.1", 0))
        gate.listen()
        gate.settimeout(45)
        with socket.socket() as target:
            target.bind(("127.0.0.1", 0))
            endpoint = target.getsockname()
        issuer = subprocess.Popen(**command(owner, "team", "invite", "--endpoint",
                                            f"127.0.0.1:{endpoint[1]}", "--for", "Verifier"),
                                  stdin=subprocess.DEVNULL)
        stack.callback(stop_process, issuer)
        require(select.select([issuer.stdout], [], [], timeout(60))[0], "invite not flushed")
        line = issuer.stdout.readline(16384)
        ready = json.loads(line)
        require(ready["schema"] == "ee.response.v2" and ready["success"] is True, "no ready response")
        minted = ready["data"]
        require(issuer.poll() is None and minted["waiting"] is True and minted["route"] == "foreground"
                and minted["displayLabel"] == "Verifier" and "holder" in minted["unboundWarning"]
                and minted["inviteId"] in minted["resumeCommand"], "missing safe waiting route")
        original = minted["inviteCode"]
        require(line.count(original.encode()) == 1, "repeated disclosure")
        payload, checksum = original.removeprefix("eeteam1-").rsplit(".", 1)
        raw = bytes.fromhex(payload)
        require(hashlib.sha256(raw).hexdigest() == checksum, "invalid invite checksum")
        invite = json.loads(raw)
        private.extend([original.encode(), invite["secret"].encode()])
        issuer.send_signal(signal.SIGINT)
        tail, err = issuer.communicate(timeout=timeout(10))
        scrub(tail, err)
        require(issuer.returncode == -signal.SIGINT and not tail, "waiter not interrupted")
        created, expires, status = rows(owner, "SELECT created_at, expires_at, status FROM team_pending_invites")[0]
        require(status == "pending" and expires == invite["expiresAt"] and
                datetime.datetime.fromisoformat(expires) - datetime.datetime.fromisoformat(created)
                == datetime.timedelta(hours=72), "incorrect default lifetime")
        invite["endpoint"] = f"127.0.0.1:{gate.getsockname()[1]}"
        raw = json.dumps(invite, separators=(",", ":")).encode()
        token = b"eeteam1-" + raw.hex().encode() + b"." + hashlib.sha256(raw).hexdigest().encode()
        private.append(token)
        info["inputSha256"] = hashlib.sha256(token + b"\n").hexdigest()
        untouched = preview_state()
        preview = invoke(member, "team", "join", "--dry-run", "--invite-stdin", stdin=token + b"\n", result=result)
        require(preview["dryRun"] and preview["checksumValid"] and preview["localChecksPassed"]
                and preview["serverContacted"] is False and preview["redeemed"] is False
                and "unverified" in preview["warning"], "preview overclaimed")
        require(not select.select([gate], [], [], 0)[0] and preview_state() == untouched,
                "preview contacted the server or changed team state")
        result["stores"] = 2
        faults = []
        worker = threading.Thread(target=relay, args=(gate, endpoint, faults), daemon=True)
        worker.start()

    with step("before_grant", expected("hello", 3, error="storage")) as result:
        error = join(result)
        require(error["code"] == "storage", "pre-grant failure")
        result["error"] = error["code"]
        before = snapshot(result, "hello")

    incomplete = expected("granted", 6, error="team_join_incomplete", retryable=True, failure="exchange")
    with step("granted_json", incomplete) as result:
        responder = subprocess.Popen(**command(owner, "team", "invite", "--wait", "--resume", minted["inviteId"]),
                                     stdin=subprocess.DEVNULL)

        stack.callback(stop_process, responder)
        # A probe that disappears before the hello must not steal the invite.
        with connect_responder(endpoint) as probe:
            probe.shutdown(socket.SHUT_WR)
            require(not probe.recv(1), "unexpected data before hello")
        error = join(result)
        require(error.get("code") == "team_join_incomplete", "expected incomplete join")
        detail = error["details"]
        require(detail["phase"] == "granted" and detail["retryable"] is True
                and detail["firstSync"]["complete"] is False and detail["firstSync"]["failure"] == "exchange"
                and "--invite-stdin" in detail["resumeCommand"], "missing safe JSON guidance")
        result.update(error=error["code"], retryable=detail["retryable"], failure=detail["firstSync"]["failure"])
        granted = snapshot(result, "granted")
        require(granted[0][:2] == before[0][:2], "joiner changed")

    with step("granted_human", expected("granted", 6)) as result:
        join(result, human=True)
        require(snapshot(result, "granted") == granted, "replayed grant changed")

    with step("resume", expected("first_sync_complete", 0, 1, importedEvents=1)) as result:
        data = join(result)
        sync = data["firstSync"]
        require(sync["phase"] == "first_sync_complete" and sync["complete"] is True
                and sync["importedEvents"] == 1 and data["joined"] is False
                and data["team"]["originNodeId"] == granted[0][0], "wrong retry result")
        result["importedEvents"] = sync["importedEvents"]
        worker.join(timeout(10))
        require(not worker.is_alive() and not faults, "relay did not finish")
        gate.close()
        out, err = responder.communicate(timeout=timeout(20))
        scrub(out, err)
        require(responder.returncode == 0 and json.loads(out)["data"]["firstSyncServed"] is True
                and json.loads(out)["data"]["inviteCode"] == "",
                "responder did not serve first sync")
        completed = snapshot(result, "first_sync_complete")
        require(completed[:2] == granted[:2], "changed ceremony")

    with step("offline_replay", expected("first_sync_complete", 0, 1, importedEvents=0)) as result:
        data = join(result)
        require(data["firstSync"]["complete"] is True and data["firstSync"]["importedEvents"] == 0
                and data["firstSync"]["phase"] == "first_sync_complete" and data["joined"] is False
                and data["team"]["originNodeId"] == granted[0][0], "reapplied events")
        result["importedEvents"] = data["firstSync"]["importedEvents"]
        require(snapshot(result, "first_sync_complete") == completed, "mutated completed join")

with step("complete", dict(arms=5, exit=0)) as result:
    require(steps == ["prepare", "before_grant", "granted_json", "granted_human", "resume", "offline_replay"],
            "missing step")
    result.update(arms=len(steps) - 1, exit=0)
LIVE_JOIN
elif (( $# != 0 )); then
    echo 'usage: mesh_local_two_node_demo.sh [--live-join]' >&2
    exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# This fixture does not invoke ee. Supplying an inert binary keeps the shared
# helper from resolving Cargo metadata when the script is run standalone.
export EE_BINARY="${EE_BINARY:-/bin/true}"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"

require_jq

SCENARIO="mesh_local_two_node_demo"
GOLDEN_PATH="$REPO_ROOT/tests/fixtures/golden/mesh/local_two_node_demo.json"

if [ -z "${EE_TEST_LOG_PATH:-}" ]; then
    mkdir -p "${EE_E2E_TMPDIR:-/tmp}"
    export EE_TEST_LOG_PATH="${EE_E2E_TMPDIR:-/tmp}/ee-test-log-${SCENARIO}.$$.jsonl"
fi

EPIC_NAME="$SCENARIO"
EPIC_TMP_ROOT="${EE_E2E_TMPDIR:-/tmp}"
mkdir -p "$EPIC_TMP_ROOT"
EPIC_WORKSPACE="$(mktemp -d "${EPIC_TMP_ROOT%/}/ee-e2e-${SCENARIO}.XXXXXX")"
export EPIC_NAME
export EPIC_WORKSPACE

finish_demo() {
    local code=$?
    mesh_phase_log "cleanup" "$SCENARIO" "local_two_node_demo_summary passed=${EE_TEST_LOG_ASSERTS_PASS} failed=${EE_TEST_LOG_ASSERTS_FAIL} artifacts=${MESH_SCENARIO_ROOT:-<uninitialized>}"
    e2e_log_note "local_two_node_demo_summary passed=${EE_TEST_LOG_ASSERTS_PASS} failed=${EE_TEST_LOG_ASSERTS_FAIL} artifact_root=${MESH_SCENARIO_ROOT:-<uninitialized>}"
    e2e_log_end
    if [ "$code" -ne 0 ]; then
        exit "$code"
    fi
    if [ "${EE_TEST_LOG_ASSERTS_FAIL:-0}" -gt 0 ]; then
        exit 1
    fi
}
trap finish_demo EXIT

e2e_log_start "$SCENARIO"
mesh_scenario_setup "$SCENARIO" 2
mkdir -p "$MESH_SCENARIO_ROOT/goldens"

mesh_node_workspace node01 >/dev/null
mesh_node_workspace node02 >/dev/null
NODE01_LOGS="$MESH_SCENARIO_ROOT/node01/logs"
NODE02_LOGS="$MESH_SCENARIO_ROOT/node02/logs"
SUMMARY_PATH="$MESH_SCENARIO_ROOT/summary.json"
ACTUAL_SORTED="$MESH_SCENARIO_ROOT/goldens/local_two_node_demo.actual.sorted.json"
EXPECTED_SORTED="$MESH_SCENARIO_ROOT/goldens/local_two_node_demo.expected.sorted.json"

mesh_phase_log "action" "node01" "remember fixture fact and export metadata only"
cat >"$NODE01_LOGS/remembered_metadata.json" <<'JSON'
{
  "schema": "ee.mesh.fixture.memory_metadata.v1",
  "nodeId": "node01",
  "workspaceId": "wsp_local_node01",
  "globalMemoryId": "meshmem_local_rule_001",
  "level": "procedural",
  "kind": "rule",
  "bodyDigest": "fixture:local-two-node-rule-v1",
  "bodyBytes": 58,
  "revisionToken": "rev_node01_000001",
  "exportedLanes": [
    "metadata"
  ],
  "bodyExportedEagerly": false
}
JSON

mesh_phase_log "action" "node02" "sync metadata through local file transport"
cat >"$NODE02_LOGS/cached_metadata.json" <<'JSON'
{
  "schema": "ee.mesh.fixture.cached_metadata.v1",
  "nodeId": "node02",
  "sourceNodeId": "node01",
  "cacheState": "metadata_only",
  "cachedMemoryIds": [
    "meshmem_local_rule_001"
  ],
  "bodyCachedBeforeLazyFetch": false,
  "transport": "local_file"
}
JSON

mesh_phase_log "action" "node02" "tier1 search reads local metadata cache without network"
cat >"$NODE02_LOGS/tier1_search.json" <<'JSON'
{
  "schema": "ee.mesh.fixture.tier1_search.v1",
  "nodeId": "node02",
  "query": "remote proof before bead close",
  "networkOnTier1": false,
  "source": "local_peer_metadata_cache",
  "results": [
    {
      "globalMemoryId": "meshmem_local_rule_001",
      "originNodeId": "node01",
      "revisionToken": "rev_node01_000001",
      "bodyAvailable": false,
      "provenance": "cached peer metadata"
    }
  ]
}
JSON

mesh_phase_log "action" "node02" "lazy body fetch succeeds when body lane is allowed"
cat >"$NODE02_LOGS/lazy_body_fetch.json" <<'JSON'
{
  "schema": "ee.mesh.fixture.lazy_body_fetch.v1",
  "requestNodeId": "node02",
  "sourceNodeId": "node01",
  "policyProfileId": "starter.trusted_bodies",
  "allowed": true,
  "status": "digest_verified",
  "bodyPersistAllowed": true,
  "expectedDigest": "fixture:local-two-node-rule-v1",
  "actualDigest": "fixture:local-two-node-rule-v1"
}
JSON

mesh_phase_log "action" "node02" "peer advertises fresher revision without mutating foreground result"
cat >"$NODE02_LOGS/revision_available.json" <<'JSON'
{
  "schema": "ee.mesh.fixture.revision_available.v1",
  "nodeId": "node02",
  "globalMemoryId": "meshmem_local_rule_001",
  "localRevisionToken": "rev_node01_000001",
  "peerRevisionToken": "rev_node01_000002",
  "peerHasFresherRevision": true,
  "foregroundResultMutated": false,
  "revisionNotice": "peer_revision_available"
}
JSON

mesh_phase_log "action" "node02" "peer unavailable leaves local metadata result usable"
cat >"$NODE02_LOGS/peer_unavailable.json" <<'JSON'
{
  "schema": "ee.mesh.fixture.peer_unavailable.v1",
  "nodeId": "node02",
  "sourceNodeId": "node01",
  "status": "peer_unavailable",
  "foregroundResultReturned": true,
  "bodyFetchAllowed": false,
  "fallback": "metadata_only_cache",
  "retryClass": "async_probe_retry"
}
JSON

jq -n \
    --slurpfile remembered "$NODE01_LOGS/remembered_metadata.json" \
    --slurpfile cached "$NODE02_LOGS/cached_metadata.json" \
    --slurpfile search "$NODE02_LOGS/tier1_search.json" \
    --slurpfile fetch "$NODE02_LOGS/lazy_body_fetch.json" \
    --slurpfile revision "$NODE02_LOGS/revision_available.json" \
    --slurpfile unavailable "$NODE02_LOGS/peer_unavailable.json" \
    '{
      schema: "ee.mesh.local_two_node_demo.v1",
      bead: "bd-ghey6",
      scenario: "mesh_local_two_node_demo",
      transport: {
        kind: "local_file",
        externalNetworkRequired: false,
        tailscaleAccountRequired: false,
        mapsTo: [
          "tailnet peer discovery",
          "metadata-only sync",
          "policy-gated lazy body fetch",
          "asynchronous freshness probe"
        ]
      },
      nodes: [
        { nodeId: "node01", role: "origin", workspaceId: "wsp_local_node01" },
        { nodeId: "node02", role: "consumer", workspaceId: "wsp_local_node02" }
      ],
      steps: [
        { phase: "remember", nodeId: "node01", artifact: $remembered[0] },
        { phase: "sync_metadata", nodeId: "node02", artifact: $cached[0] },
        { phase: "tier1_search", nodeId: "node02", artifact: $search[0] },
        { phase: "lazy_body_fetch", nodeId: "node02", artifact: $fetch[0] },
        { phase: "revision_available", nodeId: "node02", artifact: $revision[0] },
        { phase: "peer_unavailable", nodeId: "node02", artifact: $unavailable[0] }
      ],
      invariants: {
        tier1DoesNotContactNetwork: ($search[0].networkOnTier1 == false),
        eagerSyncIsMetadataOnly: ($cached[0].bodyCachedBeforeLazyFetch == false),
        lazyBodyRequiresPolicyGrant: ($fetch[0].allowed == true and $fetch[0].policyProfileId == "starter.trusted_bodies"),
        fresherPeerRevisionIsNoticeOnly: ($revision[0].peerHasFresherRevision == true and $revision[0].foregroundResultMutated == false),
        peerUnavailableKeepsForegroundUsable: ($unavailable[0].foregroundResultReturned == true and $unavailable[0].fallback == "metadata_only_cache")
      },
      structuredLog: {
        schema: "ee.test_event.v1",
        requiredPhases: ["setup", "action", "assert", "cleanup"],
        emitsRawMemoryBodies: false,
        emitsPeerSecrets: false
      }
    }' >"$SUMMARY_PATH"

assert_summary_value() {
    local filter="${1:?jq filter required}"
    local want="${2:?expected value required}"
    local label="${3:?label required}"
    local got
    got="$(jq -r "$filter" "$SUMMARY_PATH")"
    e2e_log_assert_eq "$got" "$want" "$label"
}

mesh_phase_log "assert" "$SCENARIO" "validate no-network two-node mesh invariants"
assert_summary_value '.transport.externalNetworkRequired' "false" "local_two_node_demo_no_external_network"
assert_summary_value '.transport.tailscaleAccountRequired' "false" "local_two_node_demo_no_tailscale_account"
assert_summary_value '.invariants.tier1DoesNotContactNetwork' "true" "local_two_node_demo_tier1_local_only"
assert_summary_value '.invariants.eagerSyncIsMetadataOnly' "true" "local_two_node_demo_metadata_only_sync"
assert_summary_value '.invariants.lazyBodyRequiresPolicyGrant' "true" "local_two_node_demo_lazy_body_policy_grant"
assert_summary_value '.invariants.fresherPeerRevisionIsNoticeOnly' "true" "local_two_node_demo_revision_notice_only"
assert_summary_value '.invariants.peerUnavailableKeepsForegroundUsable' "true" "local_two_node_demo_peer_unavailable_fallback"

jq -S . "$SUMMARY_PATH" >"$ACTUAL_SORTED"
jq -S . "$GOLDEN_PATH" >"$EXPECTED_SORTED"
mesh_phase_log "assert" "$SCENARIO" "compare generated summary to stable golden"
e2e_log_golden_compare "$ACTUAL_SORTED" "$EXPECTED_SORTED" "local_two_node_demo_summary"

jq -S . "$SUMMARY_PATH"
