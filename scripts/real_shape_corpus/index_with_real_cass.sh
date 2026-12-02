#!/usr/bin/env bash
# Index the real-shape CASS corpus with a REAL cass binary, in isolation.
#
# bd-reality-core-convergence-1azkt.43 deliverable 3: "Script how the fixture is
# indexed by an actual `cass` binary into a private CASS_DATA_DIR (pinned cass
# version recorded). Unit-level tests may keep the existing stub path, but must
# log 'stub'. R-gate (.50) must use real cass."
#
# WHY THIS EXISTS SEPARATELY FROM probe.py. probe.py serves the corpus through
# scripts/real_shape_corpus/cass_fixture.py, an emulator whose every line is
# prefixed `stub` so a gate cannot mistake it for the real thing. That is the
# right default for unit-level work and it proves nothing about whether real
# cass can READ these shapes. This script is the opposite trade: slower, needs a
# binary, and answers the only question the emulator cannot.
#
# WHAT IT PROVES, and it is the bead's central claim: that the AUTHORED
# transcripts are schema-faithful enough for the shipped tool. A corpus the
# generator validates against its own table but real cass silently skips would
# be a measuring stick measuring nothing.
#
# ISOLATION. cass discovers sessions from HOME (~/.claude, ~/.codex) and writes
# its database under XDG_DATA_HOME. Both are redirected into --data-dir, and the
# corpus is COPIED there first, because cass writes a raw mirror and we will not
# have it writing into a git-tracked fixture.
#
# NOTE: no `set -e`. Each phase reports and the script decides the exit code, so
# a failed assertion cannot stop the summary from being printed.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# The pin the bead asks to be RECORDED. A measuring stick read by a different
# indexer is a different measuring stick, so a mismatch is reported loudly and
# exits nonzero unless the caller opts out deliberately.
# The digest is not optional either: --allow-version-drift records a different
# version, and it still has to name the exact executable bytes.
EXPECTED_CASS_VERSION="0.8.0"

CORPUS="$REPO_ROOT/tests/fixtures/real_shape_cass"
DATA_DIR=""
CASS_BIN="cass"
ALLOW_VERSION_DRIFT="false"
SHA256=""
SELF_TEST="false"
SMOKE_QUERY="cargo publish"

usage() {
    cat >&2 <<'USAGE'
usage: index_with_real_cass.sh --data-dir DIR [options]

  --data-dir DIR         Private root for the copied corpus and the cass index.
                         Required: it is written to, so it must not be the fixture.
  --corpus DIR           Corpus to index (default: tests/fixtures/real_shape_cass).
  --smoke-query STR      Query that must return >0 hits (default: "cargo publish").
  --cass PATH            Run this cass executable for every phase (default: cass on PATH).
                         The path basename must be cass and no component may be a symlink.
  --sha256 HEX           SHA-256 of that executable. Required. Compared before any index.
  --allow-version-drift  Report a cass version other than the pin instead of failing.
                         Does not skip --sha256.
  --self-test            Run the pin, digest and path-policy refusals. Does not index.
USAGE
}

while [ $# -gt 0 ]; do
    case "$1" in
        --data-dir) DATA_DIR="${2:?--data-dir requires a path}"; shift 2 ;;
        --corpus) CORPUS="${2:?--corpus requires a path}"; shift 2 ;;
        --smoke-query) SMOKE_QUERY="${2:?--smoke-query requires a string}"; shift 2 ;;
        --cass) CASS_BIN="${2:?--cass requires a path}"; shift 2 ;;
        --sha256) SHA256="${2:?--sha256 requires 64 hex digits}"; shift 2 ;;
        --allow-version-drift) ALLOW_VERSION_DRIFT="true"; shift ;;
        --self-test) SELF_TEST="true"; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'index_with_real_cass: unknown argument %s\n' "$1" >&2; usage; exit 2 ;;
    esac
done

fail() { printf 'index_with_real_cass: %s\n' "$1" >&2; exit "${2:-1}"; }

# Same component walk as probe.py assert_no_symlink_component. ee refuses an
# import binary whose path contains a symlink, so this script refuses first.
assert_cass_path_policy() {
    python3 - "$1" <<'PY'
import os, sys
path = os.path.abspath(sys.argv[1])
if os.path.basename(path) != "cass":
    sys.stderr.write(
        f"basename is {os.path.basename(path)!r}, expected 'cass'\n"
    )
    raise SystemExit(1)
current = os.sep
for part in [component for component in path.split(os.sep) if component]:
    current = os.path.join(current, part)
    if os.path.islink(current):
        sys.stderr.write(f"symlink component {current}\n")
        raise SystemExit(1)
PY
}

file_sha256() {
    python3 -c 'import hashlib,sys
digest = hashlib.sha256()
with open(sys.argv[1], "rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)
print(digest.hexdigest())' "$1"
}

self_test() {
    local tmp fake digest err rc arms=0
    tmp="$(mktemp -d "${TMPDIR:-/tmp}/ee-real-cass-selftest.XXXXXX")"
    tmp="$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$tmp")"
    mkdir -p "$tmp/bin"
    printf '%s\n' '#!/bin/sh' 'echo "cass 9.9.9"' >"$tmp/bin/cass"
    chmod 755 "$tmp/bin/cass"
    digest="$(file_sha256 "$tmp/bin/cass")"
    err="$tmp/err"

    run_arm() {
        local name="$1" want="$2"
        shift 2
        arms=$((arms + 1))
        set +e
        "$@" >"$err.out" 2>"$err"
        rc=$?
        set -e
        if [ "$rc" != "$want" ]; then
            printf 'index_with_real_cass_self_test FAIL %s: rc=%s want=%s\n' "$name" "$rc" "$want" >&2
            cat "$err" >&2
            exit 1
        fi
    }

    set -e
    run_arm missing-sha256 2 "$0" --data-dir "$tmp/data"
    run_arm bad-sha256 2 "$0" --data-dir "$tmp/data" --sha256 notahex
    run_arm digest-mismatch 8 "$0" --data-dir "$tmp/data" --cass "$tmp/bin/cass" \
        --sha256 0000000000000000000000000000000000000000000000000000000000000000
    mkdir -p "$tmp/linkdir"
    ln -s "$tmp/bin/cass" "$tmp/linkdir/cass"
    run_arm symlink-path 9 "$0" --data-dir "$tmp/data" --cass "$tmp/linkdir/cass" --sha256 "$digest"
    run_arm version-pin 4 "$0" --data-dir "$tmp/data" --cass "$tmp/bin/cass" --sha256 "$digest"
    if grep -q 're-pin deliberately' "$err"; then
        : # the version-pin arm must name the pin failure
    else
        printf 'index_with_real_cass_self_test FAIL version-pin: missing pin message\n' >&2
        exit 1
    fi
    run_arm drift-still-checksums 1 "$0" --data-dir "$tmp/data" \
        --corpus "$tmp/missing-corpus" --cass "$tmp/bin/cass" \
        --sha256 "$digest" --allow-version-drift
    if ! grep -q 'version drift ALLOWED' "$err"; then
        printf 'index_with_real_cass_self_test FAIL drift-still-checksums: drift was not recorded\n' >&2
        exit 1
    fi
    if grep -q 're-pin deliberately' "$err"; then
        printf 'index_with_real_cass_self_test FAIL drift-still-checksums: drift still hard-failed the pin\n' >&2
        exit 1
    fi
    printf 'index_with_real_cass_self_test: %s/%s ok\n' "$arms" "$arms"
}

if [ "$SELF_TEST" = "true" ]; then
    self_test
    exit 0
fi

[ -n "$DATA_DIR" ] || { usage; fail "--data-dir is required" 2; }
[ -n "$SHA256" ] || fail "--sha256 is required; a version string does not identify the executable" 2
printf '%s' "$SHA256" | grep -Eq '^[0-9a-fA-F]{64}$' \
    || fail "--sha256 must be 64 hexadecimal digits" 2
SHA256="$(printf '%s' "$SHA256" | tr '[:upper:]' '[:lower:]')"

# Identity is checked before the corpus is touched. A wrong binary must not
# copy transcripts, and a self-test must not depend on the committed fixture.
command -v "$CASS_BIN" >/dev/null 2>&1 || fail "cass is not on PATH; this script will not fall back to the stub emulator" 3
assert_cass_path_policy "$CASS_BIN" \
    || fail "cass path violates the import policy (basename cass, no symlink component)" 9
ACTUAL_SHA256="$(file_sha256 "$CASS_BIN")"
[ "$ACTUAL_SHA256" = "$SHA256" ] \
    || fail "cass sha256 $ACTUAL_SHA256 does not match --sha256 $SHA256" 8

CASS_VERSION="$("$CASS_BIN" --version 2>&1 | head -1 | awk '{print $NF}')"
printf 'index_with_real_cass: cass_version=%s pinned=%s\n' "$CASS_VERSION" "$EXPECTED_CASS_VERSION" >&2
if [ "$CASS_VERSION" != "$EXPECTED_CASS_VERSION" ]; then
    if [ "$ALLOW_VERSION_DRIFT" = "true" ]; then
        printf 'index_with_real_cass: version drift ALLOWED by flag; measurements are not comparable to the pin\n' >&2
    else
        fail "cass $CASS_VERSION is not the pinned $EXPECTED_CASS_VERSION; re-pin deliberately or pass --allow-version-drift" 4
    fi
fi

[ -d "$CORPUS/home" ] || fail "no corpus at $CORPUS (expected a home/ subtree)"
[ -f "$CORPUS/manifest.json" ] || fail "no manifest.json under $CORPUS"

mkdir -p "$DATA_DIR/home" "$DATA_DIR/xdg/config" "$DATA_DIR/xdg/data" \
         "$DATA_DIR/xdg/cache" "$DATA_DIR/xdg/state" \
    || fail "cannot create the private data dir under $DATA_DIR"

cp -R "$CORPUS/home/." "$DATA_DIR/home/" || fail "could not copy the corpus into $DATA_DIR"

EXPECTED_SESSIONS="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["sessions"]))' "$CORPUS/manifest.json")"
COPIED_SESSIONS="$(find "$DATA_DIR/home" -name '*.jsonl' | wc -l | tr -d ' ')"
printf 'index_with_real_cass: sessions manifest=%s copied=%s\n' "$EXPECTED_SESSIONS" "$COPIED_SESSIONS" >&2
[ "$COPIED_SESSIONS" = "$EXPECTED_SESSIONS" ] \
    || fail "copied $COPIED_SESSIONS sessions but the manifest lists $EXPECTED_SESSIONS"

run_cass() {
    env HOME="$DATA_DIR/home" \
        XDG_CONFIG_HOME="$DATA_DIR/xdg/config" \
        XDG_DATA_HOME="$DATA_DIR/xdg/data" \
        XDG_CACHE_HOME="$DATA_DIR/xdg/cache" \
        XDG_STATE_HOME="$DATA_DIR/xdg/state" \
        "$CASS_BIN" "$@"
}

printf 'index_with_real_cass: indexing with REAL cass (not the stub emulator)\n' >&2
run_cass index --full >"$DATA_DIR/index.log" 2>&1
INDEX_RC=$?
if [ "$INDEX_RC" -ne 0 ]; then
    tail -20 "$DATA_DIR/index.log" >&2
    fail "cass index exited $INDEX_RC; see $DATA_DIR/index.log" 5
fi

# INGEST COUNTS ARE THE LOAD-BEARING ASSERTION. `index completed` with zero
# conversations processed is the silent-zero this corpus is built to expose, so
# read the counts rather than the exit code.
STATS_JSON="$(run_cass stats --json 2>/dev/null)"
CONVERSATIONS="$(printf '%s' "$STATS_JSON" | python3 -c 'import json,sys
try: d=json.load(sys.stdin)
except Exception: print(-1); raise SystemExit
for k in ("conversations","total_conversations"):
    if k in d: print(d[k]); raise SystemExit
t=d.get("totals") or {}
print(t.get("conversations", -1))' 2>/dev/null)"
MESSAGES="$(printf '%s' "$STATS_JSON" | python3 -c 'import json,sys
try: d=json.load(sys.stdin)
except Exception: print(-1); raise SystemExit
for k in ("messages","total_messages"):
    if k in d: print(d[k]); raise SystemExit
t=d.get("totals") or {}
print(t.get("messages", -1))' 2>/dev/null)"

printf 'index_with_real_cass: indexed conversations=%s messages=%s\n' "$CONVERSATIONS" "$MESSAGES" >&2
[ "$CONVERSATIONS" = "$EXPECTED_SESSIONS" ] \
    || fail "real cass indexed $CONVERSATIONS conversations, expected $EXPECTED_SESSIONS -- the corpus shapes are not being read" 6

# And it must be RETRIEVABLE, not merely ingested. An index that accepts every
# record and answers nothing is the other half of the same failure.
HITS="$(run_cass search "$SMOKE_QUERY" --json 2>/dev/null | python3 -c 'import json,sys
try: d=json.load(sys.stdin)
except Exception: print(0); raise SystemExit
print(d.get("total_matches", d.get("count", len(d.get("hits") or []))))' 2>/dev/null)"
printf 'index_with_real_cass: smoke query %s -> hits=%s\n' "$SMOKE_QUERY" "$HITS" >&2
[ "${HITS:-0}" -gt 0 ] 2>/dev/null \
    || fail "smoke query '$SMOKE_QUERY' returned $HITS hits from a populated index" 7

VERSION_DRIFT="false"
[ "$CASS_VERSION" = "$EXPECTED_CASS_VERSION" ] || VERSION_DRIFT="true"
python3 - "$CASS_VERSION" "$EXPECTED_CASS_VERSION" "$CORPUS" "$DATA_DIR" \
    "$EXPECTED_SESSIONS" "$CONVERSATIONS" "$MESSAGES" "$SMOKE_QUERY" "$HITS" \
    "$SHA256" "$VERSION_DRIFT" <<'PY'
import json, sys

(version, pin, corpus, data, sessions, conversations, messages, query, hits,
 digest, drifted) = sys.argv[1:]
print(json.dumps({
    "schema": "ee.real_shape_cass.real_index.v1",
    "cass_version": version,
    "pinned_cass_version": pin,
    "version_drift": drifted == "true",
    "binary_sha256": digest,
    "path_policy": "basename_cass_no_symlink",
    "corpus": corpus,
    "data_dir": data,
    "sessions": int(sessions),
    "conversations": int(conversations),
    "messages": int(messages),
    "smoke_query": query,
    "hits": int(hits),
    "indexer": "real",
}))
PY
