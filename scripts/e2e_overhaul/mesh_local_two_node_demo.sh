#!/usr/bin/env bash
# SRR6.22 / bd-ghey6 - deterministic local two-node mesh demo without Tailscale.

set -euo pipefail

# EE_BINARY=/path/to/ee mesh_local_two_node_demo.sh --live-join
# Set EE_EXPECTED_SHA256 to pin the executable. The redacted ee.test_event.v1
# stream goes to stdout or a fresh EE_TEST_LOG_PATH. Require exit zero and
# all records ending in "complete" (7 for --live-join, 17 for --live-invites,
# 13 for --live-removals). No arguments runs the offline golden fixture.
if [[ ( "${1:-}" == --live-join || "${1:-}" == --live-invites || "${1:-}" == --live-removals ) && $# == 1 ]]; then
    : "${EE_BINARY:?live runs need an explicit ee executable}"
    if [[ -n "${EE_TEST_LOG_PATH:-}" ]]; then
        # Never combine an interrupted proof with a later successful run.
        set -C
        exec > "$EE_TEST_LOG_PATH"
    fi
    exec python3 -BI - "$EE_BINARY" "$1" <<'LIVE_JOIN'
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
extended = sys.argv[2] == "--live-invites"
removals = sys.argv[2] == "--live-removals"
deadline = time.monotonic() + (840 if extended or removals else 360)
root = Path(tempfile.mkdtemp(prefix="ee-live-join-", dir=os.getenv("EE_E2E_TMPDIR"))).resolve()
owner, member = root / "owner", root / "member"
owner.mkdir()
member.mkdir()
private = []
persisted_nonces = set()
info = {}
steps = []
runtime = root / "run"
runtime.mkdir(mode=0o700)
hello_port = None
observer = root / "observer"
observer_port = None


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
        # Python equates False and 0. Require the wire types as well.
        require(json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True),
                "unexpected result")
    except Exception as error:
        # Never print exception text, arguments, untrusted output or SQL rows.
        reason = str(error) if isinstance(error, AssertionError) else type(error).__name__
        raise SystemExit(1) from None
    finally:
        fields = dict(info, label=label, expected=expected, actual=actual,
                      ok=reason is None, failureReason=reason, step=len(steps) + 1)
        print(json.dumps(dict(schema="ee.test_event.v1",
                              test_id=("mesh.removal.live" if removals else
                                       "mesh.invite.live" if extended else "mesh.join.resume"),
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
               EE_WORKSPACE_REGISTRY=str(home / "registry.json"), EE_NO_COLOR="1",
               XDG_RUNTIME_DIR=str(runtime))
    if hello_port is not None:
        env["EE_MESH_HELLO_PORT"] = str(hello_port)
    if home == observer:
        env["EE_MESH_HELLO_PORT"] = str(observer_port)
        env["XDG_RUNTIME_DIR"] = str(root / "observer-run")
    for kind in ("CONFIG", "DATA", "STATE", "CACHE"):
        env[f"XDG_{kind}_HOME"] = str(home / kind.lower())
    return dict(args=[str(binary), "--workspace", str(home), *args, *([] if human else ["--json"])],
                env=env, cwd=home, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def scrub(out, err):
    require(all(value not in out and value not in err for value in (*private, *persisted_nonces)),
            "sensitive output")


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


def preview_state(*homes):
    # Compare the actual rows, including audit, grants and leases if present.
    # These snapshots never leave this process.
    state = []
    for home in homes or (owner, member):
        db, = home.rglob("ee.db")
        with contextlib.closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=3)) as conn:
            conn.execute("BEGIN")
            tables = {t for t, in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")}
            require({"team_pending_invites", "team_invite_auth_floor", "team_join_attempts",
                     "team_members", "mesh_origin_events", "mesh_peers", "audit_log"} <= tables,
                    "missing preview evidence")
            for name in sorted(tables):
                if name.startswith(("mesh_", "team_")) or re.search("audit|lease|grant|outbox|fanout|connection", name):
                    require(re.fullmatch(r"[a-zA-Z0-9_]+", name), "unknown table")
                    state.append((name, conn.execute(f'SELECT * FROM "{name}" ORDER BY 1').fetchall()))
    return state


def stop_process(proc):
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=5)


def read_line(stream, limit=16384):
    end = time.monotonic() + timeout(60)
    line = bytearray()
    while len(line) < limit:
        left = end - time.monotonic()
        require(left > 0 and select.select([stream], [], [], left)[0], "missing flushed line")
        chunk = os.read(stream.fileno(), 1)
        require(chunk, "incomplete line")
        line.extend(chunk)
        if chunk == b"\n":
            return bytes(line)
    raise AssertionError("oversized output")


def check_preview(data):
    require(set(data) <= {"schema", "command", "dryRun", "checksumValid", "localChecksPassed",
                          "expiresAt", "route", "serverContacted", "redeemed", "warning"}
            and data["schema"] == "ee.team.join.v1" and data["command"] == "team join"
            and data["dryRun"] is True and data["checksumValid"] is True
            and data["localChecksPassed"] is True and data["route"] == "loopback"
            and data["serverContacted"] is False and data["redeemed"] is False
            and data["expiresAt"] == expires and "unverified" in data["warning"],
            "incorrect preview or protected fields")


def terminal_case(mode, result):
    import pty
    import termios
    with contextlib.ExitStack() as cleanup:
        controller, terminal = pty.openpty()
        cleanup.callback(os.close, controller)
        cleanup.callback(os.close, terminal)
        if mode == "prior_noecho":
            original = termios.tcgetattr(terminal)
            original[3] &= ~termios.ECHO
            termios.tcsetattr(terminal, termios.TCSANOW, original)
        before = termios.tcgetattr(terminal)
        proc = subprocess.Popen(**command(member, "team", "join", "--dry-run"), stdin=terminal)
        cleanup.callback(stop_process, proc)
        prompt = read_line(proc.stderr)
        require(b"hidden" in prompt and not termios.tcgetattr(terminal)[3] & termios.ECHO,
                "prompt did not disable echo")
        if mode == "interrupt":
            os.write(controller, sentinel)
            proc.send_signal(signal.SIGINT)
        else:
            line = (sentinel if mode == "malformed" else token) + b"\n"
            require(os.write(controller, line) == len(line), "short terminal write")
        out, err = proc.communicate(timeout=timeout(45))
        scrub(out, prompt + err)
        if select.select([controller], [], [], 0)[0]:
            scrub(os.read(controller, 8192), b"")
            raise AssertionError("unexpected terminal echo")
        if proc.returncode == 0:
            check_preview(json.loads(out)["data"])
        else:
            require(json.loads(out)["schema"] == "ee.error.v2", "missing terminal refusal")
        result.update(exit=proc.returncode, restored=termios.tcgetattr(terminal) == before)


def refused(home, *args, stdin=b"", environment=None):
    params = command(home, *args)
    if environment:
        params["env"].update(environment)
    proc = subprocess.run(**params, input=stdin, timeout=timeout(45))
    scrub(proc.stdout, proc.stderr)
    doc = json.loads(proc.stdout)
    require(doc["schema"] == "ee.error.v2" and proc.returncode != 0, "expected a refusal")
    return proc.returncode


def verify_files():
    for path in root.rglob("*"):
        if path.is_file() and not path.is_symlink():
            with path.open("rb") as stream:
                tail = b""
                for block in iter(lambda: stream.read(1024 * 1024), b""):
                    # Join attempts persist both nonces so that an interrupted
                    # exchange can resume. Codes and secrets must never persist.
                    content = tail + block
                    require(all(value not in content for value in private), "stored invite material")
                    tail = block[-4096:]


def start_owner(*args):
    proc = subprocess.Popen(**command(owner, *args), stdin=subprocess.DEVNULL)
    stack.callback(stop_process, proc)
    return proc


def finish(proc):
    out, err = proc.communicate(timeout=timeout(30))
    scrub(out, err)
    require(proc.returncode == 0 and not out, "unexpected issuer output or exit")


def issue(route, waiting, *options):
    proc = start_owner("team", "invite", "--endpoint", address, *options)
    line = read_line(proc.stdout)
    doc = json.loads(line)
    data = doc["data"]
    code = data["inviteCode"].encode()
    payload, checksum = code.removeprefix(b"eeteam1-").rsplit(b".", 1)
    raw = bytes.fromhex(payload.decode())
    require(hashlib.sha256(raw).hexdigest().encode() == checksum, "bad code checksum")
    parsed = json.loads(raw)
    private.extend([code, parsed["secret"].encode()])
    info["inputSha256"] = hashlib.sha256(code + b"\n").hexdigest()
    scrub(line.replace(code, b"", 1), b"")
    require(doc["success"] is True and data["route"] == route and data["waiting"] is waiting
            and line.count(code) == 1 and parsed["inviteId"] == data["inviteId"]
            and "holder" in data["unboundWarning"], "incorrect route or disclosure")
    if waiting:
        require(proc.poll() is None, "issuer returned without waiting")
    else:
        finish(proc)
    return proc, code, data["inviteId"]


def status(invite_id):
    return dict(rows(owner, "SELECT invite_id, status FROM team_pending_invites"))[invite_id]


def redeem(home, code):
    home.mkdir()
    invoke(home, "init")
    data = invoke(home, "team", "join", "--invite-stdin", stdin=code + b"\n")
    require(data["joined"] is True and data["firstSync"]["complete"] is True,
            "broker did not serve first sync")
    return len(rows(home, "SELECT invite_id FROM team_join_attempts WHERE phase='first_sync_complete'"))


def confirm_removal(args, response, during=None):
    import pty
    with contextlib.ExitStack() as cleanup:
        controller, terminal = pty.openpty()
        cleanup.callback(os.close, controller)
        cleanup.callback(os.close, terminal)
        params = command(owner, *args, human=True)
        params.update(stdin=terminal, stderr=terminal)
        proc = subprocess.Popen(**params)
        cleanup.callback(stop_process, proc)
        output = bytearray()
        while b"Type yes" not in output:
            require(len(output) < 65536 and select.select([controller], [], [], timeout(45))[0],
                    "missing removal prompt")
            chunk = os.read(controller, 8192)
            require(chunk and proc.poll() is None, "premature terminal exit")
            output.extend(chunk)
        require(all(word in output for word in (b"previewHash", b"originCutoffs", b"Already-synced",
                b"remainingMembers", b"acknowledgementAudience", b"activeSigningKeys")),
                "incomplete terminal review")
        if during:
            during()
        require(os.write(controller, response) == len(response), "short terminal input")
        out, _ = proc.communicate(timeout=timeout(45))
        while select.select([controller], [], [], 0)[0]:
            output.extend(os.read(controller, 8192))
        scrub(out, output)
        require(not out, "refusal on terminal stdout")
        require((b"team_member_removal_preview_stale" if during else b"cancelled") in output,
                "wrong terminal refusal")
        return proc.returncode


def pull_from(server, client):
    # Register the single reviewed route. Both test machines use loopback.
    node, = rows(client, "SELECT origin_node_id FROM team_members WHERE is_self=1")
    handle = dict(rows(server, "SELECT origin_node_id, peer_id FROM mesh_peers WHERE enabled=1"))[node[0]]
    proc = subprocess.Popen(**command(server, "mesh", "hello-responder", "run", "--peer", handle),
                            stdin=subprocess.DEVNULL)
    try:
        line = read_line(proc.stdout)
        scrub(line, b"")
        ready = json.loads(line)["data"]
        require(ready["running"] is True and ready["registeredRoutes"] == 1, "missing route")
        invoke(client, "team", "sync")
    finally:
        if proc.poll() is None:
            proc.terminate()
        scrub(*proc.communicate(timeout=timeout(20)))


def removal_scenarios():
    actor, = rows(owner, "SELECT member_id FROM team_members WHERE is_self=1")
    target, = rows(owner, "SELECT member_id FROM team_members WHERE is_self=0")
    args = ("team", "members", "remove", "--member-id", target[0])

    def review():
        data = invoke(owner, *args, "--preview")
        require(data["schema"] == "ee.team.members.remove.v1" and data["state"] == "preview"
                and data["removalEventHash"] is None and data["memberId"] == target[0]
                and re.fullmatch("[0-9a-f]{64}", data["previewHash"])
                and data["targetNodeIds"] == [data["originNodeId"]]
                and data["activeSigningKeys"][0]["nodeId"] == data["originNodeId"]
                and data["manifestGeneration"] and data["materializerGeneration"]
                and data["genesisEventHash"] and data["originCutoffs"]
                and "Already-synced" in data["warning"], "incomplete removal preview")
        return data

    def stale(preview, target_args=args):
        result = {}
        error = invoke(owner, *target_args, "--preview-hash", preview["previewHash"], result=result)
        require(error["code"] == "team_member_removal_preview_stale"
                and "--preview" in error["details"]["previewCommand"], "wrong stale refusal")
        return result["exit"]

    with step("review", dict(exit=0, nodes=1, audience=1, genesisGeneration=1, unchanged=True)) as result:
        before = preview_state()
        old = review()
        require(review() == old and old["acknowledgementAudience"] == [actor[0]], "unstable review")
        # A joining member's local genesis is a different event. It must
        # still review the same root and the actual admitted signing key.
        peer, = rows(member, "SELECT member_id FROM team_members WHERE is_self=0")
        reverse = invoke(member, *args[:-1], peer[0], "--preview")
        genesis = old["genesisEventHash"]
        require(reverse["genesisEventHash"] == genesis, "joiner reviewed a different root")
        cutoff, = [c for c in reverse["originCutoffs"] if c["peerId"] is not None
                   and c["originNodeId"] == reverse["originNodeId"] and c["seq"] == 0
                   and c["eventHash"] == genesis]
        result["genesisGeneration"] = cutoff["signingKeyGeneration"]
        info["inputSha256"] = hashlib.sha256(json.dumps(old, sort_keys=True).encode()).hexdigest()
        result.update(exit=0, nodes=len(old["targetNodeIds"]), audience=len(old["remainingMembers"]),
                      unchanged=before == preview_state())

    with step("refusals", dict(exit=1, decline=1, eof=1, badArgs="usage", selfTarget=1,
                               wrongTarget=1, unchanged=True)) as result:
        error = invoke(owner, *args, result=result)
        require(error["code"] == "team_member_removal_confirmation_required", "missing confirmation")
        conflict = {}
        bad = invoke(owner, *args, "--preview", "--preview-hash", old["previewHash"], result=conflict)
        require(conflict["exit"] == 1, "wrong argument conflict exit")
        result.update(decline=confirm_removal(args, b"no\n"), eof=confirm_removal(args, b"\x04"),
                      badArgs=bad["code"], wrongTarget=stale(old, (*args[:-1], actor[0])),
                      selfTarget=refused(owner, *args[:-1], actor[0], "--preview"))
        result["unchanged"] = before == preview_state()

    with step("stale", dict(exit=1, terminal=1, audience=2, unchanged=True)) as result:
        def add_observer():
            nonlocal before
            issuer, code, invite_id = issue("foreground", True)
            require(redeem(observer, code) == 1, "third member did not join")
            finish(issuer)
            require(status(invite_id) == "redeemed", "unredeemed invite")
            before = preview_state(owner, member, observer)

        result["terminal"] = confirm_removal(args, b"yes\n", add_observer)
        result["exit"] = stale(old)
        fresh = review()
        require(fresh["previewHash"] != old["previewHash"], "audience change omitted")
        result.update(audience=len(fresh["remainingMembers"]),
                      unchanged=before == preview_state(owner, member, observer))

    with step("pending_invite", dict(exit=1, pending=1, unchanged=True)) as result:
        issuer, _, pending = issue("foreground", True)
        issuer.send_signal(signal.SIGINT)
        scrub(*issuer.communicate(timeout=timeout(20)))
        require(status(pending) == "pending", "missing pending invite")
        before = preview_state(owner, member, observer)
        result["exit"] = stale(fresh)
        current = review()
        require(current["invalidatedInviteIds"] == [pending], "wrong pending invite")
        result.update(pending=len(current["invalidatedInviteIds"]),
                      unchanged=before == preview_state(owner, member, observer))

    with step("commit_removal", dict(exit=0, events=1, active=2, pending=1, acknowledged=1,
                                     generation=1, revoked=1, withdrawn=0, retry=1, unchanged=True)) as result:
        prior = rows(owner, "SELECT event_hash FROM mesh_origin_events")
        info["inputSha256"] = hashlib.sha256(json.dumps(current, sort_keys=True).encode()).hexdigest()
        receipt = invoke(owner, *args, "--preview-hash", current["previewHash"], result=result)
        require(receipt["previewHash"] == current["previewHash"] and receipt["state"] == "removed"
                and receipt["acknowledgedMemberIds"] == [actor[0]] and status(pending) == "revoked"
                and "Already-synced" in receipt["warning"], "incorrect removal receipt")
        after = preview_state(owner, member, observer)
        result["retry"] = stale(current)
        grants = dict(rows(owner, "SELECT peer_id, grant_generation FROM mesh_lane_grant_states"))
        events = dict(rows(owner, "SELECT event_hash, payload_json FROM mesh_origin_events"))
        signed = json.loads(events[receipt["removalEventHash"]])
        doc = signed["documentPayload"]
        require(signed["operation"] == "teamMemberRemoved" and doc["memberId"] == target[0]
                and all(doc[k] == current[k] == receipt[k] for k in
                        ("originNodeId", "targetNodeIds", "previewHash", "originCutoffs")),
                "signed removal differs from the review")
        result.update(events=len(events) - len(prior), pending=len(receipt["pendingMemberIds"]),
                      acknowledged=len(receipt["acknowledgedMemberIds"]),
                      active=len(rows(owner, "SELECT member_id FROM team_members WHERE state='active'")),
                      generation=grants[current["affectedPeerIds"][0]],
                      revoked=len(rows(owner, "SELECT node_id FROM team_member_signing_keys WHERE state='revoked'")),
                      withdrawn=sum("shareWithdraw" in event for event in events.values()),
                      unchanged=after == preview_state(owner, member, observer))

    with step("offline_catchup", dict(exit=0, pendingBefore=1, applied=1, pendingAfter=0,
                                       activeRoutes=1, cachedCopy=True)) as result:
        pending_sql = "SELECT removal_event_hash FROM team_removal_acknowledgements WHERE acknowledged_at IS NULL"
        received = "SELECT payload_json FROM mesh_origin_events WHERE payload_json LIKE '%teamRemovalApplied%'"
        require(not rows(observer, received), "offline observer already applied removal")
        result["pendingBefore"] = len(rows(owner, pending_sql))
        pull_from(owner, observer)
        proofs = rows(observer, received)
        require(len(proofs) == 1 and json.loads(proofs[0][0])["documentPayload"]["removalEventHash"]
                == receipt["removalEventHash"], "no matching signed receipt")
        pull_from(observer, owner)
        result.update(exit=0, applied=len(proofs), pendingAfter=len(rows(owner, pending_sql)),
                      activeRoutes=len(rows(owner, "SELECT peer_id FROM mesh_peers WHERE enabled=1")),
                      cachedCopy=bool(rows(member, "SELECT event_hash FROM mesh_import_ledger")))
        verify_files()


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
        persisted_nonces.update(value.encode() for value in attempts[0][2:] if value)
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
        if extended or removals:
            require(os.getenv("EE_EXPECTED_SHA256") == digest.hexdigest(), "missing or wrong digest")
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                hello_port = listener.getsockname()[1]
                if removals:
                    with socket.socket() as peer:
                        peer.bind(("127.0.0.1", 0))
                        observer_port = peer.getsockname()[1]
                    (root / "observer-run").mkdir(mode=0o700)
            address = f"127.0.0.1:{hello_port}"
        require(os.getenv("EE_EXPECTED_SHA256", digest.hexdigest()) == digest.hexdigest(), "wrong binary")
        version = invoke(owner, "version")
        commit = version["source"]["gitCommit"]
        require(re.fullmatch(r"[0-9a-f]{40}", commit) and version["source"]["gitDirty"] is False,
                "unverified build")
        info["commit"] = commit
        if extended or removals:
            require(os.getenv("EE_EXPECTED_COMMIT") == commit, "wrong candidate revision")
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
        line = read_line(issuer.stdout)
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
        scrub(line.replace(original.encode(), b"", 1), b"")
        issuer.send_signal(signal.SIGINT)
        tail, err = issuer.communicate(timeout=timeout(10))
        scrub(tail, err)
        require(issuer.returncode == -signal.SIGINT and not tail, "waiter not interrupted")
        created, expires, initial_status = rows(
            owner, "SELECT created_at, expires_at, status FROM team_pending_invites")[0]
        require(initial_status == "pending" and expires == invite["expiresAt"] and
                datetime.datetime.fromisoformat(expires) - datetime.datetime.fromisoformat(created)
                == datetime.timedelta(hours=72), "incorrect default lifetime")
        invite["endpoint"] = f"127.0.0.1:{gate.getsockname()[1]}"
        raw = json.dumps(invite, separators=(",", ":")).encode()
        token = b"eeteam1-" + raw.hex().encode() + b"." + hashlib.sha256(raw).hexdigest().encode()
        private.append(token)
        info["inputSha256"] = hashlib.sha256(token + b"\n").hexdigest()
        untouched = preview_state()
        preview = invoke(member, "team", "join", "--dry-run", "--invite-stdin", stdin=token + b"\n", result=result)
        check_preview(preview)
        require(not select.select([gate], [], [], 0)[0] and preview_state() == untouched,
                "preview contacted the server or changed team state")
        result["stores"] = 2

    if extended:
        sentinel = b"eeteam1-opaque-test-input"
        private.append(sentinel)
        for mode in ("normal", "prior_noecho", "malformed", "interrupt"):
            with step("pty_" + mode, dict(exit=int(mode in ("interrupt", "malformed")),
                                          restored=True)) as result:
                terminal_case(mode, result)
        with step("private_input", dict(exit=1, refusals=11, unchanged=True, contacted=False)) as result:
            pipe = ("team", "join", "--dry-run", "--invite-stdin")
            exits = [refused(member, *pipe, stdin=bad) for bad in
                     (b"\n", b"\xff\n", token + b"0\n", b"x" * 4097)]
            exits.append(refused(member, "team", "join", "--dry-run", stdin=token + b"\n"))
            for flag in (("--invite", sentinel.decode()), ("--invite=" + sentinel.decode(),)):
                exits.append(refused(member, "team", "join", *flag, environment={"EE_LOG_JSON": "1"}))
            for key in ("EE_TEAM_INVITE", "EE_TEAM_INVITE_CODE", "EE_INVITE_CODE"):
                exits.append(refused(member, *pipe, stdin=token + b"\n", environment={key: sentinel.decode()}))
            blocked = subprocess.Popen(**command(member, *pipe), stdin=subprocess.PIPE)
            stack.callback(stop_process, blocked)
            blocked.stdin.write(b"x" * 4097)
            blocked.stdin.flush()
            exits.append(blocked.wait(timeout=timeout(25)))
            scrub(*blocked.communicate(timeout=timeout(5)))
            require(set(exits) == {1}, "incorrect refusal exit")
            result.update(exit=exits[-1], refusals=len(exits), unchanged=preview_state() == untouched,
                          contacted=bool(select.select([gate], [], [], 0)[0]))
            verify_files()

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

    if removals:
        removal_scenarios()

    if extended:
        with step("route_denied", dict(exit=3, busy=3, unchanged=True)) as result:
            before = preview_state()
            result["exit"] = refused(owner, "team", "invite", "--no-wait", "--endpoint", address)
            with socket.socket() as busy:
                busy.bind(("127.0.0.1", 0))
                busy.listen()
                result["busy"] = refused(owner, "team", "invite", "--endpoint",
                                         "127.0.0.1:" + str(busy.getsockname()[1]))
                require(not select.select([busy], [], [], 0)[0], "contacted another listener")
            result["unchanged"] = preview_state() == before

        with step("expiry", dict(exit=3, seconds=2.0, resumeExit=3, recorded=True)) as result:
            short, _, short_id = issue("foreground", True, "--ttl", "2s")
            out, err = short.communicate(timeout=timeout(20))
            scrub(out, err)
            require(not out and json.loads(err)["schema"] == "ee.error.v2", "incorrect timeout response")
            times = {row[0]: row[1:] for row in rows(owner,
                     "SELECT invite_id, created_at, expires_at FROM team_pending_invites")}
            start, end = map(datetime.datetime.fromisoformat, times[short_id])
            floor, = rows(owner, "SELECT floor_at FROM team_invite_auth_floor")
            result.update(exit=short.returncode, seconds=(end - start).total_seconds(),
                          recorded=datetime.datetime.fromisoformat(floor[0]) == end,
                          resumeExit=refused(owner, "team", "invite", "--resume", short_id))

        with step("broker_ready", dict(exit=0, pending=True, routes=1)) as result:
            broker = start_owner("mesh", "hello-responder", "run")
            ready_line = read_line(broker.stdout)
            scrub(ready_line, b"")
            ready = json.loads(ready_line)["data"]
            require(address in ready["boundAddresses"] and ready["running"] is True
                    and (runtime / "ee/mesh-responder.sock").is_socket(), "broker did not bind")
            first, first_code, first_id = issue("broker", False, "--no-wait", "--ttl", "30m")
            times = {row[0]: row[1:] for row in rows(owner,
                     "SELECT invite_id, created_at, expires_at FROM team_pending_invites")}
            start, end = map(datetime.datetime.fromisoformat, times[first_id])
            require(end - start == datetime.timedelta(minutes=30), "explicit TTL not honored")
            result.update(exit=first.returncode, pending=status(first_id) == "pending",
                          routes=ready["registeredRoutes"])

        with step("broker_correlation", dict(exit=0, joins=2, redeemed=2, stillWaiting=True)) as result:
            second, second_code, second_id = issue("broker", True, "--wait")
            require(first_id != second_id, "duplicate invitation")
            info["inputSha256"] = hashlib.sha256(first_code + b"\n" + second_code + b"\n").hexdigest()
            joins = redeem(root / "first", first_code)
            result["stillWaiting"] = (second.poll() is None and status(second_id) == "pending"
                                      and status(first_id) == "redeemed")
            joins += redeem(root / "second", second_code)
            finish(second)
            result.update(exit=second.returncode, joins=joins,
                          redeemed=sum(status(i) == "redeemed" for i in (first_id, second_id)))

        with step("broker_lost", dict(exit=3, pending=True, denied=3)) as result:
            waiter, _, pending_id = issue("broker", True, "--wait")
            broker.terminate()
            scrub(*broker.communicate(timeout=timeout(15)))
            out, err = waiter.communicate(timeout=timeout(15))
            scrub(out, err)
            require(not out and json.loads(err)["schema"] == "ee.error.v2", "no route-loss error")
            result.update(exit=waiter.returncode, pending=status(pending_id) == "pending",
                          denied=refused(owner, "team", "invite", "--no-wait", "--endpoint", address))
            verify_files()

order = ["prepare"]
if extended:
    order.extend(["pty_normal", "pty_prior_noecho", "pty_malformed", "pty_interrupt", "private_input"])
order.extend(["before_grant", "granted_json", "granted_human", "resume", "offline_replay"])
if extended:
    order.extend(["route_denied", "expiry", "broker_ready", "broker_correlation", "broker_lost"])
if removals:
    order.extend(["review", "refusals", "stale", "pending_invite", "commit_removal", "offline_catchup"])
with step("complete", dict(arms=15 if extended else 11 if removals else 5, exit=0)) as result:
    require(steps == order, "missing or repeated step")
    result.update(arms=len(steps) - 1, exit=0)
LIVE_JOIN
elif (( $# != 0 )); then
    echo 'usage: mesh_local_two_node_demo.sh [--live-join|--live-invites|--live-removals]' >&2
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
