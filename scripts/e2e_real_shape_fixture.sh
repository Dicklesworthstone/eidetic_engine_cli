#!/usr/bin/env bash
# bd-reality-core-convergence-1azkt.43 - real-shape CASS corpus end-to-end.
#
# "scripts/e2e_real_shape_fixture.sh imports through real cass and emits
# ee.test_event.v1 lines: sessions, spans, admitted/quarantined, durations."
#
# This is the whole chain on real tools: index the committed corpus with a REAL
# cass binary, import it through `ee import cass` with explicit trust, then
# assert the numbers the bead wants as a baseline. Nothing here uses
# scripts/real_shape_corpus/cass_fixture.py -- that emulator prefixes every line
# `stub` precisely so a run like this cannot be confused with one, and it is the
# right default for unit-level work and useless for this question.
#
# verify.sh runs this as an opt-in stage. The import alone takes minutes.
#
# THREE GATES MUST BE ALIGNED OR THIS REPORTS SUCCESS HAVING IMPORTED NOTHING,
# and two of them fail silently. Each cost a dispatch to find:
#   1. TRUST. `ee import cass` refuses a cass outside its allowlist with exit 5
#      and a `cass_unavailable` degraded entry. There is no --trust flag; the
#      mechanism is EE_CASS_BINARY (one process) or `[cass] binary` in config.
#   2. --limit DEFAULTS TO 10. "Import every session" without it covers 10.
#   3. DISCOVERY FILTERS BY WORKSPACE. Bind the private copy's cwd to the
#      fresh workspace that owns the store and its authentication key.
#
# NOTE: no `set -e` -- the harness assert_* helpers accumulate failures and
# harness_summary decides the exit code.
set -uo pipefail

E2E_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_lib.sh
# shellcheck disable=SC1091
source "$E2E_DIR/e2e_lib.sh"

harness_init "real_shape_fixture"

CORPUS="$REPO_ROOT/tests/fixtures/real_shape_cass"
MANIFEST="$CORPUS/manifest.json"
JUDGMENTS="$CORPUS/judgments.json"

step "preflight: corpus, judgments and a real cass"

if [ ! -f "$MANIFEST" ] || [ ! -f "$JUDGMENTS" ]; then
    log_drop 1 "corpus not present at $CORPUS; generate it with scripts/real_shape_corpus/generate.py"
    harness_summary
    exit "$?"
fi

if ! CASS_BIN="$(type -P cass)"; then
    # A DROP, not a failure: a host without cass cannot answer this question,
    # and pretending otherwise by reaching for the emulator is the exact
    # substitution this script exists to refuse.
    log_drop 1 "cass is not on PATH; the real-indexer arms cannot run and this script will NOT fall back to cass_fixture.py"
    harness_summary
    exit "$?"
fi
CASS_SHA256="$(python3 -c 'import hashlib,sys
digest = hashlib.sha256()
with open(sys.argv[1], "rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)
print(digest.hexdigest())' "$CASS_BIN")" || exit 1

# Never initialize a directory inferred from a transcript or reuse a store.
ROOT="$(e2e_temp_root)" || exit 3
ROOT="$(ee_storage_root "$ROOT")" || exit 3
DATA_DIR="$(mktemp -d "$ROOT/ee-real-shape.XXXXXXXX")" || exit 3
WORKSPACE="$(ee_storage_root "${EE_REAL_SHAPE_WORKSPACE:-$DATA_DIR/workspace}")" || exit 3
if ! mkdir -m 700 "$WORKSPACE"; then
    _harness_fail "a fresh real-shape workspace is required"
    harness_summary
    exit 1
fi

EXPECTED_SESSIONS="$(jq -er '.sessions | length | select(. > 0)' "$MANIFEST")" || exit 1
EXPECTED_RECORDS="$(jq -er '.total_records' "$MANIFEST")" || exit 1
CLAUDE_VERSION="$(jq -er '.claude_code_version' "$MANIFEST")" || exit 1
e2e_log_note "real_shape_corpus sessions=$EXPECTED_SESSIONS records=$EXPECTED_RECORDS claude_code_version=$CLAUDE_VERSION workspace=$WORKSPACE"

step "index the corpus with real cass"

INDEX_START="$(_harness_now_ns)"
INDEX_JSON="$LOG_DIR/real-index.json"
if "$E2E_DIR/real_shape_corpus/index_with_real_cass.sh" \
        --corpus "$CORPUS" --data-dir "$DATA_DIR" --workspace "$WORKSPACE" \
        --cass "$CASS_BIN" --sha256 "$CASS_SHA256" \
        --allow-version-drift \
        >"$INDEX_JSON" 2>"$LOG_DIR/real-index.err"; then
    INDEX_MS=$(( ( $(_harness_now_ns) - INDEX_START ) / 1000000 ))
    INDEX_PAYLOAD="$(cat "$INDEX_JSON")"
    CASS_VERSION="$(jq -er '.cass_version' "$INDEX_JSON")" || exit 1
    e2e_log_note "real_cass binary=$CASS_BIN version=$CASS_VERSION sha256=$CASS_SHA256"
    e2e_log_note "real_cass_index elapsed_ms=$INDEX_MS payload=$INDEX_JSON"
    assert_jq "$INDEX_PAYLOAD" \
        "(.conversations == $EXPECTED_SESSIONS) and (.indexer == \"real\") and (.binary_sha256 == \"$CASS_SHA256\") and (.path_policy == \"basename_cass_no_symlink\")" \
        "real cass indexed every session in the corpus and recorded the executable digest"
    assert_jq "$INDEX_PAYLOAD" '(.messages | type == "number") and .messages >= 3000' \
        "indexing through real cass yields at least 3k messages"
    assert_jq "$INDEX_PAYLOAD" '.hits > 0' \
        "the index answers a smoke query, so it is retrievable and not merely populated"
else
    INDEX_MS=$(( ( $(_harness_now_ns) - INDEX_START ) / 1000000 ))
    e2e_log_note "real_cass_index FAILED elapsed_ms=$INDEX_MS stderr=$LOG_DIR/real-index.err"
    assert_eq "index_failed" "index_ok" "real cass indexing must succeed before importing"
    harness_summary
    exit "$?"
fi

step "import through ee with explicit trust"

# Keep the importer on the exact archive that passed the indexing checks.
# CASS_DB_PATH and connector-specific overrides must not cross this boundary.
fixture_ee() {
    env -i PATH="$PATH" HOME="$DATA_DIR/home" USERPROFILE="$DATA_DIR/home" \
        XDG_CONFIG_HOME="$DATA_DIR/xdg/config" XDG_DATA_HOME="$DATA_DIR/xdg/data" \
        XDG_CACHE_HOME="$DATA_DIR/xdg/cache" XDG_STATE_HOME="$DATA_DIR/xdg/state" \
        XDG_RUNTIME_DIR="$DATA_DIR/xdg/run" TMPDIR="$DATA_DIR" \
        CASS_DATA_DIR="$DATA_DIR/cass-data" CASS_IGNORE_SOURCES_CONFIG=1 \
        EE_EMBED_DOWNLOAD=off EE_CASS_BINARY="$CASS_BIN" "$EE_BIN" "$@"
}
if ! fixture_ee init --workspace "$WORKSPACE" --json >"$LOG_DIR/init.json" 2>"$LOG_DIR/init.err" ||
    ! jq -e --arg db "$WORKSPACE/.ee/ee.db" '.success and .data.databasePath == $db' "$LOG_DIR/init.json" >/dev/null; then
    _harness_fail "ee init failed to create the isolated corpus store"
    harness_summary
    exit 1
fi

IMPORT_START="$(_harness_now_ns)"
IMPORT_JSON="$LOG_DIR/import.json"
# EE_CASS_BINARY is the explicit trust. Without it this is exit 5 with
# cass_unavailable, which is the product behaving correctly, not a bug.
fixture_ee import cass --workspace "$WORKSPACE" \
        --limit "$(( EXPECTED_SESSIONS + 50 ))" --json \
        >"$IMPORT_JSON" 2>"$LOG_DIR/import.err"
IMPORT_RC=$?
IMPORT_MS=$(( ( $(_harness_now_ns) - IMPORT_START ) / 1000000 ))
IMPORT_PAYLOAD="$(cat "$IMPORT_JSON" 2>/dev/null)"
if [ -z "$IMPORT_PAYLOAD" ]; then
    _harness_fail "ee import cass produced no JSON"
    harness_summary
    exit 1
fi
e2e_log_note "ee_import_cass rc=$IMPORT_RC elapsed_ms=$IMPORT_MS payload=$IMPORT_JSON"

# assert_eq, not assert_exit: assert_exit RUNS the command itself, and this rc
# comes from an invocation that had to carry a bespoke env block. Arg order is
# (actual, expected, label).
assert_eq "$IMPORT_RC" "0" "ee import cass succeeds with explicit trust via EE_CASS_BINARY"
assert_json "$IMPORT_PAYLOAD" '.data.databasePath' "$WORKSPACE/.ee/ee.db" "import uses the initialized store"
assert_jq "$IMPORT_PAYLOAD" '.schema == "ee.response.v2" and .success == true' \
    "the import returns a success envelope"
assert_jq "$IMPORT_PAYLOAD" \
    "(.data.sessionsDiscovered == $EXPECTED_SESSIONS) and (.data.sessionsImported == $EXPECTED_SESSIONS) and (.data.sessionsSkipped == 0)" \
    "every session is discovered and imported, none skipped"
assert_jq "$IMPORT_PAYLOAD" "(.data.spansImported | type == \"number\") and (.data.spansImported >= 3000)" \
    "at least 3k spans are imported"

step "record the admitted and quarantined baseline"

# THE RECONCILIATION IS THE POINT. A quarantine total that does not add up with
# the admitted total against spansImported is how dropped records hide, so
# assert the sum rather than the parts.
assert_jq "$IMPORT_PAYLOAD" \
    '((.data.evidenceAdmission.admitted + .data.evidenceAdmission.quarantined) == .data.spansImported)' \
    "admitted plus quarantined reconciles exactly with spansImported"
assert_jq "$IMPORT_PAYLOAD" '.data.evidenceAdmission.admitted > 0' \
    "some evidence is admitted, so admission is not refusing everything"
assert_jq "$IMPORT_PAYLOAD" \
    '((.data.evidenceAdmission.quarantineReasons | keys | length) > 0)' \
    "quarantine decisions carry reasons rather than a bare count"

ADMITTED="$(printf '%s' "$IMPORT_PAYLOAD" | jq -r '.data.evidenceAdmission.admitted' 2>/dev/null)"
QUARANTINED="$(printf '%s' "$IMPORT_PAYLOAD" | jq -r '.data.evidenceAdmission.quarantined' 2>/dev/null)"
REASONS="$(printf '%s' "$IMPORT_PAYLOAD" | jq -c '.data.evidenceAdmission.quarantineReasons' 2>/dev/null)"
SPANS="$(printf '%s' "$IMPORT_PAYLOAD" | jq -r '.data.spansImported' 2>/dev/null)"
e2e_log_note "evidence_admission_baseline admitted=$ADMITTED quarantined=$QUARANTINED spans=$SPANS reasons=$REASONS"

step "judgments integrity against the manifest"

# Every label a judgment references must resolve to a manifest locator whose
# session file exists. This is the static half of "every referenced span id
# exists after import"; the post-import half needs a store query and is not
# claimed here.
# The manifest path goes in as argv, not as an exported variable: an env
# assignment on the assert line would have arrived after this pipeline had
# already run, and the python would have read an unset MANIFEST.
BROKEN="$(python3 - "$MANIFEST" "$JUDGMENTS" <<'PY'
import json, sys
labels = set(json.load(open(sys.argv[1]))["labels"])
jud = json.load(open(sys.argv[2]))
referenced = set()
for query in jud.get("retrieval") or []:
    referenced.update((query.get("relevant") or {}).keys())
    referenced.update(query.get("distractors") or [])
print(len(referenced - labels))
PY
)"
assert_eq "${BROKEN:-unknown}" "0" \
    "every judgment label resolves to a manifest locator"

harness_summary
