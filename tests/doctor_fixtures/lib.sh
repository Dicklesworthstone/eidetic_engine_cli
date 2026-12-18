#!/usr/bin/env bash
set -euo pipefail

# The individual setup, assertion and condition scripts also run directly.
# Use the same path checks and private storage as their suite drivers.
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$(dirname "${BASH_SOURCE[0]}")/../../scripts/lib/e2e_tmproot.sh"

# A witness may change directory or narrow PATH before running the selected
# binary. Pin it while relative names still refer to the caller's directory.
doctor_fixture_pin_binary() {
    local selected
    selected="$(type -P -- "${1:-${EE_DOCTOR_FIXTURE_BINARY:-ee}}")" || return 3
    if [[ "$selected" != /* ]]; then selected="$PWD/$selected"; fi
    [ -f "$selected" ] && [ -x "$selected" ] || return 3
    export EE_DOCTOR_FIXTURE_BINARY="$selected"
}

# The counting scripts source ee_binary_resolution.sh first. Use its checked
# temp root for both child processes and retained evidence. Never reuse a
# per-fixture workspace, even when a caller supplies the parent directory.
doctor_fixture_start_suite() {
    local src="${1:?fixture source required}" path
    doctor_fixture_pin_binary "$EE_BIN" || return 3
    EE_BIN="$EE_DOCTOR_FIXTURE_BINARY"
    local -a ids=()
    for path in "$src"/fm-*; do
        [ -d "$path" ] || { printf 'Expected a fixture directory at %s\n' "$path" >&2; return 1; }
        ids+=("${path##*/}")
    done
    # Iterating only the disk would silently drop missing fixtures. Comparing
    # sorted arrays also rejects duplicate ids and unlisted directories.
    if ! jq -es --args '
        length == 1 and (.[0].fixtures |
            type == "array" and length > 0 and
            (map(.id) | sort) == ($ARGS.positional | sort) and
            all(.[]; (.id | test("^fm-[A-Za-z0-9_.-]+$")) and
                (.label | IN("REPAIR", "GUIDANCE-ONLY", "NOT-DETECTED", "PINNED-DEFECT",
                             "UNCLASSIFIED", "UNRESOLVED", "OUT-OF-SCOPE"))))
    ' "${ids[@]}" < "$src/manifest.json" >/dev/null; then
        printf 'Invalid fixture manifest or directory mismatch under %s\n' "$src" >&2
        return 1
    fi
    umask 077
    TMPDIR="$(e2e_temp_root)" || return 3
    export TMPDIR
    RUNTIME_ROOT="$(mktemp -d "$TMPDIR/ee-doctor-suite.XXXXXX")" || return 3
    FIXTURE_ROOT="$(ee_storage_root "${EE_DOCTOR_FIXTURE_ROOT:-$RUNTIME_ROOT/fixtures}")" || return 3
    mkdir -p "$FIXTURE_ROOT" || return 3
    printf 'doctor fixtures: workspace root=%s runtime=%s\n' "$FIXTURE_ROOT" "$RUNTIME_ROOT" >&2
}

doctor_fixture_target() {
    local target
    if [ -z "${EE_DOCTOR_FIXTURE_TARGET:-}" ]; then
        printf 'EE_DOCTOR_FIXTURE_TARGET is required\n' >&2
        return 2
    fi
    target="$(ee_storage_root "$EE_DOCTOR_FIXTURE_TARGET")" || return 2
    if [ -L "$target/.fixture_baseline" ] || [ -L "$target/.ee" ] ||
       [ -L "$target/.ee/doctor-fixtures" ]; then
        printf 'fixture refuses linked metadata under %s\n' "$target" >&2
        return 2
    fi
    printf '%s\n' "$target"
}

# Run in the entry script's shell. Exports made inside $(doctor_fixture_target)
# would disappear before the first CLI call. Apply deliberate faults afterwards.
doctor_fixture_isolate() {
    local target="${1:?target required}"
    if [ ! -d "$target/.fixture_baseline" ]; then
        printf 'missing fixture baseline under %s\n' "$target" >&2
        return "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED"
    fi
    umask 077
    export EE_DOCTOR_FIXTURE_TARGET="$target"
    unset EE_SHARD_FANOUT_ENABLED
    ee_isolate_data_dirs "$target/.fixture_baseline"
}

doctor_fixture_marker_dir() {
    local target="${1:?target required}"
    printf '%s\n' "$target/.ee/doctor-fixtures"
}

doctor_fixture_content_digest() {
    local target="${1:?target required}"
    # Exclude the doctor's own audit trail, the fixture's baseline directory,
    # the test wrapper's assert.* capture files, and macOS HFS+/ExFAT resource
    # fork sidecars (the `._*` files that appear on non-HFS volumes).
    #
    # Two runtime files are CLASSIFIED rather than byte-compared (bd-2oh15,
    # orchestrator decision on c9818). A real doctor fix + undo changed exactly
    # these two outside .doctor/:
    # - `ee.db-shm` is excluded: a transient SQLite shared-memory index derived
    #   from the WAL and rewritten by readers. It holds no source of truth.
    # - `ee.write.lock` is excluded from the BYTES but checked by its semantics
    #   (doctor_fixture_assert_write_lock_monotonic): a monotonic epoch counter
    #   that no honest undo can restore.
    # - `.doctor.lock` joins that class as of 2026-10-20 (bd-ooj2h). It is
    #   excluded from the BYTES and checked by its semantics
    #   (doctor_fixture_assert_doctor_lock_persistent).
    # Everything else, including ee.db and ee.db-wal, stays byte-compared.
    #
    # WHY `.doctor.lock` MOVED, because this line used to say the opposite.
    # The c9818 decision byte-compared it on the observation that "a real doctor
    # fix + undo changed exactly these two outside .doctor/". That observation no
    # longer holds, and the product documents why it cannot:
    #
    #   src/core/doctor_runtime.rs:9     "an OS advisory lock on the persistent
    #                                     <workspace>/.ee/.doctor.lock file"
    #   src/core/doctor_runtime.rs:82    DOCTOR_LOCK_FILE_MARKER =
    #                                     "ee.doctor.persistent_lock.v1\n"
    #   src/core/doctor_runtime.rs:3643  "The `.doctor.lock` pathname is
    #                                     persistent and may now name a peer
    #                                     replacement, so teardown must never
    #                                     inspect, unlink, overwrite, or rename
    #                                     it."
    #
    # So a baseline captured before any doctor run cannot contain the lock, the
    # first `--fix` creates it, and `--undo` is FORBIDDEN from removing it --
    # unlinking it could destroy a concurrent peer's replacement lock. A
    # byte-identical assertion over it therefore demands behaviour the product
    # is explicitly designed never to perform. Measured 2026-10-20 on an RCH
    # worker against ee 0.18.0: both of this bead's COVERAGE failures were this
    # one file, same digest 812ab0a5, and nothing else differed:
    #
    #   verify-undo[fm-state_files-merge-conflict-markers]:   14a15 > .ee/.doctor.lock
    #   verify-undo[fm-workspace_config-config-toml-malformed]: 22a23 > .ee/.doctor.lock
    #
    # This is a correction, NOT a relaxation: the file is still asserted, by the
    # contract it actually has. Do not "restore" the byte comparison without
    # first changing doctor_runtime's persistence contract.
    doctor_fixture_content_manifest "$target" | shasum -a 256
}

# The PER-FILE listing the digest above rolls up. Same exclusions, same sort,
# emitted one `<hash>  <path>` line per file instead of a single aggregate.
#
# bd-2oh15: the digest is a single rollup, so a failed `cmp` of two digests can
# say THAT the tree differs and never WHICH file differs -- the information is
# destroyed by the final shasum. That is why this bead's two COVERAGE failures
# ("undo contents differ from the baseline" for
# fm-state_files-merge-conflict-markers and
# fm-workspace_config-config-toml-malformed) stayed unnamed across runs, each
# costing a fresh fleet dispatch to re-learn nothing new.
#
# Keeping both means the cheap aggregate stays the assertion while the manifest
# makes a failure self-explaining.
doctor_fixture_content_manifest() (
    local target="${1:?target required}"
    # An ancestor named .doctor or .fixture_baseline must never hide the
    # entire store. Only workspace-owned metadata has these exclusions.
    CDPATH='' cd -- "$target" || exit 1
    find . -type f \
        -not -path './.doctor/*' \
        -not -path './.fixture_baseline/*' \
        -not -path './.ee/doctor-fixtures/*' \
        -not -path './.ee/ee.db-shm' \
        -not -path './.ee/ee.db-fsqlite-ns-use' \
        -not -path './.ee/ee.db-fsqlite-ns-gate' \
        -not -path './.ee/ee.write.lock' \
        -not -path './.ee/.doctor.lock' \
        -not -path './.assert.stdout' \
        -not -path './.assert.stderr' \
        -not -name '._*' \
        -exec shasum -a 256 -- {} + | LC_ALL=C sort
)

# Print the flock-gate epoch stored in an ee.write.lock file, or fail. Format
# (src/db/mod.rs read_flock_gate_epoch): exactly 21 bytes, 20 ASCII digits,
# then a newline; a zero-padded decimal u64. Anything else is unreadable.
doctor_fixture_write_lock_epoch() {
    local lock="${1:?lock path required}"
    [ -f "$lock" ] && [ ! -L "$lock" ] || return 1
    [ "$(wc -c < "$lock" | tr -d ' ')" = "21" ] || return 1
    local digits LC_ALL=C
    # read requires a newline. Command substitution would silently drop a
    # trailing NUL and accept an epoch the storage layer cannot decode.
    IFS= read -r digits < "$lock" || return 1
    [[ "$digits" =~ ^[0-9]{20}$ ]] || return 1
    # Fixed-width byte ordering avoids the shell's signed arithmetic limit.
    # shellcheck disable=SC2071
    [[ "$digits" > "18446744073709551615" ]] && return 1
    printf '%s\n' "$digits"
}

doctor_fixture_record_write_lock() {
    local target="${1:?target required}"
    local lock="$target/.ee/ee.write.lock"
    if [ -e "$lock" ] || [ -L "$lock" ]; then
        if ! doctor_fixture_write_lock_epoch "$lock" > "$target/.fixture_baseline/write-lock.before"; then
            printf 'fixture corrupt: baseline ee.write.lock is unreadable: %s\n' "$lock" >&2
            return 1
        fi
    else
        printf 'absent\n' > "$target/.fixture_baseline/write-lock.before"
    fi
}

# ee.write.lock is a monotonic epoch: after undo it must still exist and its
# epoch must be >= the baseline. The fixed-width 20-digit encoding makes a string
# comparison exact. A lock absent at the baseline must stay absent: a created
# lock is a new path the byte digest no longer sees.
doctor_fixture_assert_write_lock_monotonic() {
    local fm_id="${1:?fm id required}"
    local target="${2:?target required}"
    local lock="$target/.ee/ee.write.lock"
    local baseline="$target/.fixture_baseline/write-lock.before" before after LC_ALL=C
    if [[ ! -f "$baseline" || -L "$baseline" ]]; then
        printf 'fixture assert: missing or unsafe write-lock baseline for %s\n' "$fm_id" >&2
        return 1
    fi
    if printf 'absent\n' | cmp -s - "$baseline"; then
        if [ -e "$lock" ] || [ -L "$lock" ]; then
            printf 'fixture assert: ee.write.lock was absent at the baseline but exists after undo for %s\n' \
                "$fm_id" >&2
            return 1
        fi
        return 0
    fi
    if ! before="$(doctor_fixture_write_lock_epoch "$baseline")"; then
        printf 'fixture assert: invalid write-lock baseline for %s\n' "$fm_id" >&2
        return 1
    fi
    if ! after="$(doctor_fixture_write_lock_epoch "$lock")"; then
        printf 'fixture assert: ee.write.lock is missing or unreadable after undo for %s\n' "$fm_id" >&2
        return 1
    fi
    if [[ "$after" < "$before" ]]; then
        printf 'fixture assert: ee.write.lock epoch went backwards (%s -> %s) for %s\n' \
            "$before" "$after" "$fm_id" >&2
        return 1
    fi
}

# `.doctor.lock` replaces its byte comparison with this (bd-ooj2h). It is
# excluded from the digest because the product documents it as PERSISTENT and
# forbids teardown from touching it (src/core/doctor_runtime.rs:3643), so a
# byte-identical assertion over it demanded behaviour `ee doctor --undo` is
# designed never to perform. See the exclusion comment in
# doctor_fixture_content_digest for the measurement.
#
# This is the stronger assertion, not the weaker one. The byte comparison only
# said "same as the pre-fix baseline", and the baseline has NO lock at all, so
# it could only ever fail. This checks the contract the file actually has:
# after a fix + undo round trip the lock MUST still exist, and its contents MUST
# be exactly DOCTOR_LOCK_FILE_MARKER (src/core/doctor_runtime.rs:82).
#
# Verified 2026-10-20: the single file both COVERAGE failures reported had
# digest 812ab0a5..., and sha256 of the marker text is that same digest, so the
# residue is the marker byte for byte and nothing else differed.
#
# A marker version bump (v1 -> v2) SHOULD red this. That is a doctor runtime
# contract change and the fixture is the right place to notice it.
DOCTOR_LOCK_EXPECTED_MARKER='ee.doctor.persistent_lock.v1'

# Retain the original presence for diagnostics. Every successful repair and
# undo must leave the persistent marker, even when the first fix created it.
doctor_fixture_record_doctor_lock() {
    local target="${1:?target required}"
    local lock="$target/.ee/.doctor.lock"
    if [ -e "$lock" ] || [ -L "$lock" ]; then
        printf 'present\n' > "$target/.fixture_baseline/doctor-lock.before"
    else
        printf 'absent\n' > "$target/.fixture_baseline/doctor-lock.before"
    fi
}

doctor_fixture_assert_doctor_lock_persistent() {
    local fm_id="${1:?fm id required}"
    local target="${2:?target required}"
    local lock="$target/.ee/.doctor.lock"
    if [ -L "$lock" ] || [ ! -f "$lock" ]; then
        printf 'fixture assert: missing or unsafe .doctor.lock after undo for %s (see %s)\n' \
            "$fm_id" "$target/.fixture_baseline/doctor-lock.before" >&2
        return 1
    fi
    if ! printf '%s\n' "$DOCTOR_LOCK_EXPECTED_MARKER" | cmp -s - "$lock"; then
        printf 'fixture assert: .doctor.lock does not match %s after undo for %s\n' \
            "$DOCTOR_LOCK_EXPECTED_MARKER" "$fm_id" >&2
        return 1
    fi
}

doctor_fixture_corrupt() {
    local fm_id="${1:?fm id required}"
    local severity="${2:?severity required}"
    local subsystem="${3:?subsystem required}"
    local target
    target="$(doctor_fixture_target)"
    local marker_dir
    marker_dir="$(doctor_fixture_marker_dir "$target")"
    mkdir -p "$marker_dir" "$target/.fixture_baseline"
    # Hash each regular file's bytes AND its pathname, then hash the sorted
    # manifest. A same-name content change must not survive undo unnoticed.
    doctor_fixture_content_digest "$target" > "$target/.fixture_baseline/before.sha256"
    # bd-2oh15: keep the per-file listing beside the rollup so a later mismatch
    # can name the file instead of only reporting that one exists.
    doctor_fixture_content_manifest "$target" > "$target/.fixture_baseline/before.manifest"
    doctor_fixture_record_write_lock "$target"
    doctor_fixture_record_doctor_lock "$target"
    printf '{"schema":"ee.doctor_fixture_marker.v1","fmId":"%s","severity":"%s","subsystem":"%s","state":"corrupt"}\n' \
        "$fm_id" "$severity" "$subsystem" > "$marker_dir/$fm_id.json"
    printf 'corrupt fixture prepared: %s\n' "$fm_id" >&2
}

# Match doctor_fix_success_json. A single applied fixer can publish many
# actions, so its last action sequence, not the fixer count, bounds the log.
doctor_fixture_fix_receipt() {
    local receipt="${1:?fix receipt required}" rc="${2:?exit code required}"
    jq -es --argjson rc "$rc" '
        length == 1 and (.[0] |
            .schema == "ee.response.v2" and .success == true and (has("error") | not) and
            (.data |
                .schema == "ee.doctor.fix_summary.v1" and
                (.runId | type == "string" and test("^[^[:space:]/]+$")) and
                (.unresolvedCoreChecks | type == "array") and
                .unresolvedCoreCheckCount == (.unresolvedCoreChecks | length) and
                (($rc == 0 and .status == "completed_ok" and .fixerDispatchPending == false
                    and .unresolvedCoreCheckCount == 0) or
                 ($rc == 6 and .status == "completed_partial" and .fixerDispatchPending == true
                    and .unresolvedCoreCheckCount > 0)) and
                (.fixerResults | type == "array") and
                .fixerResultCount == (.fixerResults | length) and
                .attemptedFixerCount == .fixerResultCount and
                .failedFixerCount == 0 and .skippedFixerCount == 0 and
                .guidanceOnlyFixerCount ==
                    ([.fixerResults[] | select(.outcome == "guidance_recorded")] | length) and
                all(.fixerResults[];
                    (.findingCode | type == "string" and length > 0) and
                    (if .outcome == "idempotent_noop" then .actionSequence == null
                     else (.outcome == "applied" or .outcome == "guidance_recorded") and
                         (.actionSequence | type == "number" and . > 0 and floor == .)
                     end)) and
                ([.fixerResults[].actionSequence | select(. != null)] as $seq |
                    $seq == ($seq | unique) and .actionCount == ($seq[-1] // 0))))
    ' "$receipt" >/dev/null
}

doctor_fixture_assert_health_report() {
    local fm_id="${1:?fm id required}"
    local report="${2:?report required}"
    # success means the command ran, not that the workspace is healthy.
    # The default JSON renderer exposes coreChecks (the full renderer uses
    # checks). Reject missing/empty populations and multiple JSON documents
    # as well as non-ok health, even when the process exits successfully.
    if ! jq -es '
        length == 1 and (.[0] |
            .schema == "ee.response.v2" and .success == true and (has("error") | not) and
            .data.command == "doctor" and .data.posture == "ok" and
            .data.healthy == true and
            (.data.coreChecks | type == "array" and length > 0 and
                all(.[]; .tier == "core" and .severity == "ok")) and
            (.data.actionable | type == "array" and length == 0))
    ' "$report" >/dev/null; then
        printf 'fixture assert: post-fix health not established for %s; see %s\n' \
            "$fm_id" "$report" >&2
        return 1
    fi
}

# Guidance-only failure modes (bd-2oh15, orchestrator decision C): doctor's
# repair for these is not implemented or cannot safely run on the damaged
# source, so doctor records guidance instead of repairing. The contract is
# honesty, not repair: --fix must report the finding as guidance_recorded and
# never as applied, the finding must still be reported afterwards, and the path
# the real repair would create must still be absent.
doctor_fixture_assert_guidance_only() {
    local fm_id="${1:?fm id required}"
    local finding_code="${2:?finding code required}"
    local check_name="${3:?check name required}"
    local error_code="${4:?error code required}"
    local absent_rel="${5:?path that must stay absent required}"
    local target
    target="$(doctor_fixture_target)"
    test -f "$(doctor_fixture_marker_dir "$target")/$fm_id.json"
    if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != "1" ]; then
        printf 'fixture assert: %s requires EE_DOCTOR_FIXTURE_RUN_EE=1; marker-only checks are insufficient\n' \
            "$fm_id" >&2
        return 2
    fi
    local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
    local fix_exit=0
    "$ee_bin" doctor --workspace "$target" --fix --json > "$target/.fixture_baseline/doctor-fix.json" || fix_exit=$?
    if [ "$fix_exit" -ne 6 ]; then
        printf 'fixture assert: %s unresolved core guidance must exit 6, got %s\n' "$fm_id" "$fix_exit" >&2
        if [ "$fix_exit" -eq 0 ]; then return 1; fi
        return "$fix_exit"
    fi
    if ! doctor_fixture_fix_receipt "$target/.fixture_baseline/doctor-fix.json" "$fix_exit" ||
       ! jq -e --arg code "$finding_code" --arg check "$check_name" --arg error "$error_code" '
        any(.data.unresolvedCoreChecks[]; .name == $check and .errorCode == $error) and
        any(.data.fixerResults[]; .findingCode == $code and .outcome == "guidance_recorded") and
        all(.data.fixerResults[]; .findingCode != $code or .outcome == "guidance_recorded")
    ' "$target/.fixture_baseline/doctor-fix.json" >/dev/null; then
        printf 'fixture assert: %s fix did not record %s as guidance_recorded; see %s\n' \
            "$fm_id" "$finding_code" "$target/.fixture_baseline/doctor-fix.json" >&2
        return 1
    fi
    "$ee_bin" doctor --workspace "$target" --json > "$target/.fixture_baseline/doctor-after.json"
    if ! jq -es --arg check "$check_name" --arg error "$error_code" '
        length == 1 and (.[0] |
            .schema == "ee.response.v2" and .success == true and (has("error") | not) and
            .data.command == "doctor" and .data.healthy == false and
            any(.data.actionable[]; .name == $check and .errorCode == $error))
    ' "$target/.fixture_baseline/doctor-after.json" >/dev/null; then
        printf 'fixture assert: %s after guidance, doctor no longer reports %s %s; a real repair happened or the report is unreadable; see %s\n' \
            "$fm_id" "$check_name" "$error_code" "$target/.fixture_baseline/doctor-after.json" >&2
        return 1
    fi
    if [ -e "$target/$absent_rel" ] || [ -L "$target/$absent_rel" ]; then
        printf 'fixture assert: %s guidance-only fix created %s\n' "$fm_id" "$absent_rel" >&2
        return 1
    fi
    printf 'guidance-only fixture confirmed: %s (%s guidance_recorded, %s %s unchanged)\n' \
        "$fm_id" "$finding_code" "$check_name" "$error_code" >&2
}

# Invalid TOML blocks database selection during the initial inspection.
# Quarantine repairs the file, but the same receipt must keep both unchecked
# probes pending. Only a new inspection can establish the store's health.
doctor_fixture_config_quarantine() {
    local receipt="${1:?fix receipt required}"
    jq -e '.data |
        .status == "completed_partial" and .actionCount == 2 and
        ([.fixerResults[] | [.findingCode, .operation, .outcome, .actionSequence]] == [
            ["workspace_config_malformed_toml", "quarantine_by_rename", "applied", 1],
            ["database_unavailable", "manual", "guidance_recorded", 2]
        ]) and
        ([.unresolvedCoreChecks[] | [.name, .errorCode, .fixMode, .fixFinding]] | sort) == [
            ["database", "EE-E207", "auto_guidance", "database_unavailable"],
            ["search_index", "EE-E207", "manual", null]
        ]' "$receipt" >/dev/null
}

doctor_fixture_assert() {
    local fm_id="${1:?fm id required}"
    local severity="${2:?severity required}"
    local subsystem="${3:?subsystem required}"
    local target
    target="$(doctor_fixture_target)"
    local marker_dir
    marker_dir="$(doctor_fixture_marker_dir "$target")"
    test -f "$marker_dir/$fm_id.json"

    if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" = "1" ]; then
        doctor_fixture_isolate "$target"
        local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
        # The fixture ID is not a doctor check selector. Verify the full
        # core health report so a repair cannot hide a second broken check.
        local run_id fix="$target/.fixture_baseline/doctor-fix.json" rc=0
        "$ee_bin" doctor --workspace "$target" --fix --json > "$fix" || rc=$?
        if [ "${4:-}" = quarantine_by_rename ]; then
            if [ "$rc" -ne 6 ] || ! doctor_fixture_config_quarantine "$fix" ||
               [ -e "$target/.ee/config.toml" ] || [ -L "$target/.ee/config.toml" ]; then
                printf 'fixture assert: invalid config quarantine for %s (exit %s), see %s\n' "$fm_id" "$rc" "$fix" >&2
                return 1
            fi
        elif [ "$rc" -ne 0 ]; then
            printf 'fixture assert: repair failed for %s (exit %s), see %s\n' "$fm_id" "$rc" "$fix" >&2
            return "$rc"
        fi
        if ! doctor_fixture_fix_receipt "$fix" "$rc" ||
           ! run_id="$(jq -er 'select(any(.data.fixerResults[]; .outcome == "applied")) | .data.runId' "$fix")"; then
            printf 'fixture assert: missing completed fix receipt for %s\n' "$fm_id" >&2
            return 1
        fi
        "$ee_bin" doctor --workspace "$target" --json > "$target/.fixture_baseline/doctor-after.json"
        doctor_fixture_assert_health_report "$fm_id" "$target/.fixture_baseline/doctor-after.json"
        "$ee_bin" doctor --workspace "$target" --undo "$run_id" --json > "$target/.fixture_baseline/doctor-undo.json"
        if ! jq -es --slurpfile fix "$fix" '
            length == 1 and (.[0] |
                .schema == "ee.response.v2" and .success == true and (has("error") | not) and
                .data.schema == "ee.doctor.undo_summary.v1" and .data.status == "undone" and
                .data.runId == $fix[0].data.runId and .data.actionsUndone == $fix[0].data.actionCount and
                .data.actionsSkipped == 0 and .data.firstError == null and .data.firstErrorCode == null)
        ' "$target/.fixture_baseline/doctor-undo.json" >/dev/null; then
            printf 'fixture assert: invalid undo receipt for %s, run %s\n' "$fm_id" "$run_id" >&2
            return 1
        fi
        doctor_fixture_content_digest "$target" > "$target/.fixture_baseline/after-undo.sha256"
        doctor_fixture_content_manifest "$target" > "$target/.fixture_baseline/after-undo.manifest"
        if ! cmp "$target/.fixture_baseline/before.sha256" "$target/.fixture_baseline/after-undo.sha256"; then
            printf 'fixture assert: undo contents differ from the baseline for %s\n' "$fm_id" >&2
            # bd-2oh15: NAME THE FILES. The digests above are rollups, so the
            # line before this one can only report that something differs. The
            # manifests are the same data pre-aggregation, so diffing them says
            # which paths changed and in which direction:
            #   `<` only in the pre-fix baseline, so undo failed to restore it
            #   `>` only after undo, so undo left something behind
            # A path on BOTH sides changed content rather than existence.
            printf 'fixture assert: differing entries (< baseline, > after undo):\n' >&2
            diff "$target/.fixture_baseline/before.manifest" \
                 "$target/.fixture_baseline/after-undo.manifest" >&2 || true
            return 1
        fi
        doctor_fixture_assert_write_lock_monotonic "$fm_id" "$target" || return 1
        doctor_fixture_assert_doctor_lock_persistent "$fm_id" "$target" || return 1
    fi

    printf 'assert fixture ready: %s %s %s\n' "$fm_id" "$severity" "$subsystem" >&2
}

# ---------------------------------------------------------------------------
# Real-corruption building blocks (bd-2oh15 P0 tranche). MOVES ONLY: an original
# is moved into .fixture_baseline before a damaged version is written as a NEW
# file. Nothing is deleted, and nothing is overwritten in place.
# ---------------------------------------------------------------------------

# Refuse a symlink or non-empty target rather than touching somebody's state.
doctor_fixture_prepare_target() {
    local target existing
    target="$(ee_storage_root "${1:?target required}")" || return 2
    umask 077
    mkdir -p "$target" || return 2
    existing="$(find "$target" -mindepth 1 -maxdepth 1 -print -quit)" || return 2
    if [ -n "$existing" ]; then
        printf 'fixture requires an empty target: %s\n' "$target" >&2
        return 2
    fi
    mkdir "$target/.fixture_baseline" || return 2
    doctor_fixture_isolate "$target"
}

# A real store with one source memory and a populated index, asserted healthy
# before any damage. A failure mode is only meaningful against a real baseline.
doctor_fixture_healthy_store() {
    local fm_id="${1:?fm id required}"
    local target="${2:?target required}"
    local ee_bin="${3:?ee binary required}"
    local base="$target/.fixture_baseline"
    "$ee_bin" --workspace "$target" init --skip-boilerplate --json > "$base/init.json"
    "$ee_bin" remember "Preserve this source memory while $fm_id is exercised." \
        --workspace "$target" --level procedural --kind rule --json > "$base/remember.json"
    "$ee_bin" index rebuild --workspace "$target" --json > "$base/index-healthy.json"
    jq -e '.schema == "ee.response.v2" and .success == true and .data.memories_indexed >= 1' \
        "$base/index-healthy.json" >/dev/null
    "$ee_bin" doctor --workspace "$target" --json > "$base/doctor-healthy.json"
    doctor_fixture_assert_health_report "$fm_id" "$base/doctor-healthy.json"
}

# A single advisory can record guidance while core health stays green.
doctor_fixture_assert_advisory_receipt() {
    local receipt="${1:?receipt required}" finding="${2:?finding required}" op="${3:?operation required}"
    doctor_fixture_fix_receipt "$receipt" 0 || return 1
    jq -e --arg finding "$finding" --arg op "$op" '
        .data | .fixerResultCount == 1 and .actionCount == 1 and
            (.fixerResults[0] | .findingCode == $finding and
                .operation == $op and .outcome == "guidance_recorded")
    ' "$receipt" >/dev/null
}

# A missing snapshot is healthy until there are visible links. For the stale
# case publish the one-link snapshot before adding a second link.
doctor_fixture_graph_source() {
    local fm_id="${1:?fm id required}" state="${2:?snapshot state required}"
    local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}" target base first next n
    target="$(doctor_fixture_target)"
    doctor_fixture_prepare_target "$target"
    base="$target/.fixture_baseline"
    doctor_fixture_healthy_store "$fm_id" "$target" "$ee_bin"
    first="$(jq -er '.data.memoryId' "$base/remember.json")"
    "$ee_bin" doctor --workspace "$target" --full --json > "$base/empty.json"
    jq -es 'length == 1 and .[0].success == true and any(.[0].data.checks[];
        .name == "graph_snapshot" and .severity == "ok" and
        (.message | contains("No visible memory links")))' "$base/empty.json" >/dev/null

    local notes=("Check the backup manifest before marking it complete.")
    case "$state" in
        not_found) ;;
        stale) notes+=("Use owner-only access for private scratch directories.") ;;
        *) return 2 ;;
    esac
    for n in "${!notes[@]}"; do
        "$ee_bin" remember "${notes[$n]}" --level procedural --kind rule \
            --workspace "$target" --json > "$base/memory-$n.json"
        next="$(jq -er '.data.memoryId' "$base/memory-$n.json")"
        "$ee_bin" link "$first" "$next" --relation supports --workspace "$target" --json > "$base/link-$n.json"
        jq -es 'length == 1 and .[0].success == true and .[0].data.persisted == true
            and .[0].data.changed == true' "$base/link-$n.json" >/dev/null
        if [ "$state" = stale ] && [ "$n" = 0 ]; then
            "$ee_bin" graph centrality-refresh --workspace "$target" --json > "$base/refresh.json"
            jq -es 'length == 1 and .[0].success == true and (.[0].data |
                .status == "refreshed" and .graph.edgeCount == 1 and .snapshot.status == "valid"
                and .snapshot.sourceGeneration == 1)' "$base/refresh.json" >/dev/null
        fi
    done
    "$ee_bin" index rebuild --workspace "$target" --json > "$base/index.json"
    doctor_fixture_corrupt "$fm_id" P1 graph_subsystem
}

doctor_fixture_assert_graph_guidance() {
    local fm_id="${1:?fm id required}" state="${2:?snapshot state required}"
    local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}" target base expected phase
    target="$(doctor_fixture_target)"
    base="$target/.fixture_baseline"
    doctor_fixture_isolate "$target"
    test -f "$(doctor_fixture_marker_dir "$target")/$fm_id.json"
    case "$state" in
        not_found) expected="1|0|0" ;;
        stale) expected="2|1|1" ;;
        *) return 2 ;;
    esac
    test "$(sqlite3 -readonly "$target/.ee/ee.db" "
        SELECT (SELECT count(*) FROM memory_links), count(*), coalesce(max(source_generation),0)
        FROM graph_snapshots WHERE graph_type='memory_links';")" = "$expected"
    for phase in before after; do
        "$ee_bin" doctor --workspace "$target" --full --json > "$base/graph-$phase.json"
        jq -es --arg state "$state" '
            length == 1 and (.[0] | .schema == "ee.response.v2" and .success == true and
                (has("error") | not) and .data.command == "doctor" and .data.healthy == true and
                any(.data.checks[]; .name == "graph_snapshot" and .tier == "advisory" and
                    .severity == "warning" and .errorCode == "EE-E304" and
                    (.message | contains("snapshot is " + $state + ".")) and
                    .repair == "ee graph centrality-refresh --workspace . --json"))
        ' "$base/graph-$phase.json" >/dev/null
        doctor_fixture_content_digest "$target" | cmp "$base/before.sha256" -
        if [ "$phase" = before ]; then
            "$ee_bin" doctor --workspace "$target" --fix --json > "$base/graph-fix.json"
            doctor_fixture_assert_advisory_receipt "$base/graph-fix.json" graph_snapshot_stale run_graph_refresh
            doctor_fixture_content_digest "$target" | cmp "$base/before.sha256" -
        fi
    done
}

# Keep the healthy database outside the selected path. This allows a fixture
# to expose a single new main file or a lone WAL without editing the original.
doctor_fixture_seed_image() (
    local fm_id="${1:?fm id required}" workspace="${2:?source workspace required}"
    local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
    local base="$workspace/.fixture_baseline"
    export EE_DATABASE_PATH="$base/seed.db"
    doctor_fixture_healthy_store "$fm_id" "$workspace" "$ee_bin"
    if [ "${3:-}" = wal ]; then
        test "$(wc -c < "$EE_DATABASE_PATH-wal")" -gt 32
        return
    fi
    "$ee_bin" maintenance wal-checkpoint --workspace "$workspace" --database "$EE_DATABASE_PATH" \
        --mode truncate --json > "$base/checkpoint.json"
    jq -es 'length == 1 and .[0].success == true' "$base/checkpoint.json" >/dev/null
    if [ -s "$EE_DATABASE_PATH-wal" ]; then
        test "$(wc -c < "$EE_DATABASE_PATH-wal")" -le 32
    fi
)

# A missing, invalid or foreign database blocks derived index repairs.
# Check both sides of --fix so a change in remediation cannot hide behind
# an unchanged error code.
doctor_fixture_assert_store_blocked() {
    local code="${1:?error code required}" repair="${2:?repair command required}"
    local report
    shift 2
    [ "$#" -eq 2 ] && [ "$1" != "$2" ] || return 1
    for report in "$@"; do
        # Bind before the conjunction. jq 1.8.1 otherwise binds the entire
        # boolean expression and tries to iterate over true.
        if ! jq -es --arg code "$code" --arg repair "$repair" '
            def findings:
                map(select(.name == "database" or .name == "search_index")) | sort_by(.name);
            length == 1 and (.[0] |
                (.data.actionable | findings) as $checks |
                .schema == "ee.response.v2" and .success == true and (has("error") | not) and
                .data.command == "doctor" and .data.healthy == false and
                ($checks | map(.name)) == ["database", "search_index"] and
                all($checks[]; .tier == "core" and .errorCode == $code and
                    (.severity == "warning" or .severity == "error")) and
                $checks[0].repair == $repair and $checks[1].repair == null and
                (.data.coreChecks | findings | map({name, tier, severity})) ==
                    ($checks | map({name, tier, severity})))
        ' "$report" >/dev/null; then
            printf 'fixture assert: invalid blocked store report for %s in %s\n' "$code" "$report" >&2
            return 1
        fi
    done
}

# Invalidate one live secondary index page in a new copy. The registry,
# database header and all memory records remain readable.
doctor_fixture_damaged_copy() {
    python3 -I - "${1:?source required}" "${2:?destination required}" <<'PY'
import sqlite3
import sys
from pathlib import Path

source, target = map(Path, sys.argv[1:])
db = sqlite3.connect(source.resolve().as_uri() + "?immutable=1&mode=ro", uri=True)
if db.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
    raise SystemExit("the original database failed integrity_check")
page, = db.execute("SELECT rootpage FROM sqlite_master WHERE type='index' AND name='idx_memories_kind'").fetchone()
size, = db.execute("PRAGMA page_size").fetchone()
db.close()
offset = (page - 1) * size
image = bytearray(source.read_bytes())
if page <= 1 or offset >= len(image) or image[offset] not in (2, 10):
    raise SystemExit("the fixture needs a live SQLite index page")
image[offset] = 0xff
with target.open("xb") as out:
    out.write(image)
print(page)
PY
}

# An absent tool, an empty result or an unrelated I/O error proves nothing.
doctor_fixture_verify_damaged_page() {
    python3 -I - "${1:?database required}" "${2:?page required}" <<'PY'
import re
import sqlite3
import sys
from pathlib import Path

db = sqlite3.connect(Path(sys.argv[1]).resolve().as_uri() + "?immutable=1&mode=ro", uri=True)
page = int(sys.argv[2])
try:
    report = "\n".join(row[0] for row in db.execute("PRAGMA integrity_check"))
except sqlite3.DatabaseError as error:
    # Python before 3.11 does not expose SQLite result codes.
    code = getattr(error, "sqlite_errorname", None)
    if code != "SQLITE_CORRUPT" and not (code is None and str(error) == "database disk image is malformed"):
        raise
    report = str(error)
else:
    if not re.search(rf"\bpage\s+{page}\b", report, re.IGNORECASE):
        raise SystemExit(f"expected corruption on page {page}, got {report!r}")
print(report)
PY
}

doctor_fixture_sha256() {
    shasum -a 256 -- "${1:?path required}" | cut -d' ' -f1
}

# NOT-DETECTED contract (orchestrator decision, bd-2oh15): a PINNED GAP.
# doctor reports the damaged workspace healthy, --fix takes no action, and the
# damaged artifact is byte-identical afterwards. The fixture's own assert.sh
# must separately prove the damage is real with an independent witness. The day
# doctor starts detecting this FM, this assertion FAILS on purpose: upgrade the
# spec label and the fixture together (spec rule V6). Pinned gaps never count
# toward coverage; the harness reports them as a separate GAPS count.
# <artifact_rel> may be '-' when the damage is not a single file.
doctor_fixture_assert_pinned_gap() {
    local fm_id="${1:?fm id required}"
    local artifact_rel="${2:?artifact path or - required}"
    shift 2
    local target
    target="$(doctor_fixture_target)"
    local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
    local base="$target/.fixture_baseline"
    local before=""
    if [ "$artifact_rel" != "-" ]; then
        before="$(doctor_fixture_sha256 "$target/$artifact_rel")"
    fi
    "$ee_bin" doctor --workspace "$target" "$@" --json > "$base/gap-doctor.json"
    if ! doctor_fixture_assert_health_report "$fm_id" "$base/gap-doctor.json"; then
        printf 'fixture assert: %s is a PINNED GAP but doctor now reports something; upgrade the spec and fixture (V6); see %s\n' \
            "$fm_id" "$base/gap-doctor.json" >&2
        return 1
    fi
    "$ee_bin" doctor --workspace "$target" --fix --json > "$base/gap-fix.json"
    if ! doctor_fixture_fix_receipt "$base/gap-fix.json" 0 ||
       ! jq -e '.data.fixerResultCount == 0' "$base/gap-fix.json" >/dev/null; then
        printf 'fixture assert: %s is a PINNED GAP but --fix acted; upgrade the spec and fixture (V6); see %s\n' \
            "$fm_id" "$base/gap-fix.json" >&2
        return 1
    fi
    if [ -n "$before" ] && [ "$(doctor_fixture_sha256 "$target/$artifact_rel")" != "$before" ]; then
        printf 'fixture assert: %s damaged artifact %s changed during doctor/--fix\n' \
            "$fm_id" "$artifact_rel" >&2
        return 1
    fi
    printf 'pinned gap confirmed: %s (doctor healthy, --fix 0 actions, damage intact) -- NOT coverage\n' \
        "$fm_id" >&2
}

# REPORT-ONLY contract: doctor detects the FM (check + error code), but the
# dispatch table has no entry for it, so --fix takes no action and records no
# fixer result. The damage is untouched and still reported afterwards.
# <view> is 'concise' (actionable[]) or 'full' (every check, --full).
doctor_fixture_assert_report_only() {
    local fm_id="${1:?fm id required}"
    local check_name="${2:?check name required}"
    local error_code="${3:?error code required}"
    local view="${4:?concise or full required}"
    local artifact_rel="${5:?artifact path or - required}"
    local target
    target="$(doctor_fixture_target)"
    local ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
    local base="$target/.fixture_baseline"
    local before="" doctor_args=(--json) filter fix_exit=0
    if [ "$view" = "full" ]; then
        doctor_args=(--full --json)
        # Limited CASS is a healthy advisory. The CLI retains its code and
        # skips dispatch because the check is healthy.
        filter='any(.data.checks[]; .name == $check and .errorCode == $code and
            (if $check == "cass" and $code == "EE-E507" then .severity == "ok" and .tier == "advisory"
             else .severity == "warning" or .severity == "error" end))'
    else
        filter='any(.data.actionable[]?; .name == $check and .errorCode == $code)'
    fi
    if [ "$artifact_rel" != "-" ]; then
        before="$(doctor_fixture_sha256 "$target/$artifact_rel")"
    fi
    local phase
    for phase in before after; do
        "$ee_bin" doctor --workspace "$target" "${doctor_args[@]}" > "$base/report-$phase.json"
        if ! jq -es --arg check "$check_name" --arg code "$error_code" \
            "length == 1 and (.[0] | .schema == \"ee.response.v2\" and .success == true and
                (has(\"error\") | not) and .data.command == \"doctor\" and ($filter))" \
            "$base/report-$phase.json" >/dev/null; then
            printf 'fixture assert: %s: doctor (%s) did not report %s %s %s --fix; see %s\n' \
                "$fm_id" "$view" "$check_name" "$error_code" "$phase" "$base/report-$phase.json" >&2
            return 1
        fi
        if [ "$phase" = before ]; then
            "$ee_bin" doctor --workspace "$target" --fix --json > "$base/report-fix.json" || fix_exit=$?
            # An advisory permits completion. A core finding with no fixer
            # must still be present in the partial result at exit 6.
            if ! doctor_fixture_fix_receipt "$base/report-fix.json" "$fix_exit" ||
               ! jq -e --arg view "$view" --arg check "$check_name" --arg code "$error_code" '
                    .data.fixerResultCount == 0 and
                    (if $view == "full" then .data.status == "completed_ok"
                     else any(.data.unresolvedCoreChecks[];
                         .name == $check and .errorCode == $code and
                         .fixMode == "manual" and .fixFinding == null)
                     end)
               ' "$base/report-fix.json" >/dev/null; then
                printf 'fixture assert: %s is REPORT-ONLY but --fix acted; upgrade the spec and fixture (V6); see %s\n' \
                    "$fm_id" "$base/report-fix.json" >&2
                return 1
            fi
        fi
    done
    if [ -n "$before" ] && [ "$(doctor_fixture_sha256 "$target/$artifact_rel")" != "$before" ]; then
        printf 'fixture assert: %s artifact %s changed during a report-only --fix\n' \
            "$fm_id" "$artifact_rel" >&2
        return 1
    fi
    printf 'report-only fixture confirmed: %s (%s %s reported, --fix 0 actions, still reported)\n' \
        "$fm_id" "$check_name" "$error_code" >&2
}

# Some damage is not in the store's bytes: an environment variable (the
# fixture's .fixture_baseline/env.sh) or a live process (a lock holder). Such a
# fixture ships a condition.sh next to corrupt.sh. It applies the condition to
# $EE_DOCTOR_FIXTURE_TARGET, checks that the condition took, runs the command
# it was given, and exits with that command's status. It exits
# DOCTOR_FIXTURE_CONDITION_NOT_APPLIED instead when the condition could not be
# applied (bd-2oh15 ruling t2250 R2). A harness that runs doctor on a fixture
# target must run it through doctor_fixture_under_condition, and must count a
# CONDITION_NOT_APPLIED run as neither a pass nor a skip that is silently
# forgiven: a run that did not exercise the condition proves nothing.
DOCTOR_FIXTURE_CONDITION_NOT_APPLIED=97

# Treat the saved environment as a receipt. Derive the paths independently
# before a witness can open another workspace or a shard.
doctor_fixture_other_workspace() {
    local base="${1:?target required}/.fixture_baseline"
    local other="$base/other-workspace"
    [[ -f "$base/env.sh" && ! -L "$base/env.sh" && ! -L "$other" &&
       -d "$other/.ee" && ! -L "$other/.ee" && ! -L "$other/.ee/ee.db" ]] || return 1
    LC_ALL=C printf 'export EE_WORKSPACE=%q\n' "$other" | cmp -s - "$base/env.sh" || return 1
    printf '%s\n' "$other"
}

doctor_fixture_check_resolution() {
    local report="${1:?resolution report required}" target="${2:?target required}"
    jq -es --arg target "$target" --arg other "${3:-}" --arg source "${4:-explicit}" '
        length == 1 and (.[0] | .schema == "ee.response.v2" and .success == true and
        (has("error") | not) and (.data |
            .schema == "ee.workspace.resolve.v1" and .command == "workspace resolve" and
            .source == $source and .root == $target and
            ($source == "explicit" or ($source == "discovered" and .markerPresent == true)) and
            if $other == "" then .diagnostics == []
            else (.diagnostics | type == "array" and length == 1 and (.[0] |
                .selectedSource == $source and .selectedRoot == $target and .conflictingRoot == $other and
                if $source == "discovered" then
                    .code == "workspace_nested_markers" and .conflictingSource == "discovered" and
                    .markerRoots == [$target, $other]
                else
                    .code == "workspace_explicit_environment_conflict" and .conflictingSource == "environment"
                end))
            end))
    ' "$report" >/dev/null
}

# Derive the child search path from the caller on every invocation. A saved
# path can confirm the setup, but must never supply executable directories.
doctor_fixture_path_without_cass() {
    local dir filtered="" tool
    local -a entries
    [[ -n "$PATH" && "$PATH" != *$'\n'* ]] || return 1
    IFS=: read -r -a entries <<< "$PATH" || return 1
    for dir in "${entries[@]}"; do
        [[ "$dir" == /* && ! -x "$dir/cass" ]] || continue
        filtered="${filtered:+$filtered:}$dir"
    done
    [[ -n "$filtered" ]] || return 1
    for tool in jq shasum; do
        PATH="$filtered" type -P "$tool" >/dev/null || return 1
    done
    if [ "$#" -gt 0 ]; then
        [[ -f "$1" && ! -L "$1" ]] || return 1
        printf '%s\n' "$filtered" | cmp -s - "$1" || return 1
    fi
    printf '%s\n' "$filtered"
}

doctor_fixture_damaged_shard() {
    local target="${1:?target required}"
    local base="$target/.fixture_baseline"
    local dir="$base/shard-root/shards"
    [[ -f "$base/env.sh" && ! -L "$base/env.sh" && ! -L "$base/shard-root" &&
       ! -L "$base/shard-root/catalog.db" && -d "$dir" && ! -L "$dir" &&
       -f "$base/shard-path" && ! -L "$base/shard-path" ]] || return 1
    LC_ALL=C printf 'export EE_SHARD_FANOUT_ENABLED=1\nexport EE_SHARDS_DIR=%q\n' "$dir" |
        cmp -s - "$base/env.sh" || return 1
    # This fixture migrates exactly one workspace. Never follow a path read
    # from the marker, even when it happens to name an existing file.
    local -a shards=("$dir"/*.db)
    [[ ${#shards[@]} == 1 && -f "${shards[0]}" && ! -L "${shards[0]}" ]] || return 1
    printf '%s\n' "${shards[0]#"$target/"}" | cmp -s - "$base/shard-path" || return 1
    printf '%s\n' "${shards[0]}"
}

# doctor_fixture_under_condition <fm_dir> <target> <command> [args...]
# Runs the command under the fixture's condition, or directly when the fixture
# has no condition.sh. Returns the command's status, or 97 (see above).
doctor_fixture_under_condition() {
    local fm_dir="${1:?fixture source dir required}"
    local target="${2:?target required}"
    shift 2
    if [ -f "$fm_dir/condition.sh" ]; then
        EE_DOCTOR_FIXTURE_TARGET="$target" bash "$fm_dir/condition.sh" "$@"
    else
        "$@"
    fi
}

# The harness bucket of a fixture, from its manifest label (bd-2oh15 strand 4,
# ruling c9954). Prints one of:
#   coverage  REPAIR, GUIDANCE-ONLY: must pass.
#   gap       NOT-DETECTED, PINNED-DEFECT: must still reproduce its pinned gap.
#   untested  UNCLASSIFIED, UNRESOLVED: marker-only; never a pass, never a failure.
#   out_of_scope  OUT-OF-SCOPE: not a doctor failure mode (manifest scopeReason);
#             never run, never a pass, pinned by exact id in the ratchet.
#   unknown:<label>  anything else, including a fixture missing from the manifest.
doctor_fixture_bucket() {
    local fm_id="${1:?fm id required}"
    local manifest="${2:?manifest path required}"
    local label
    label="$(jq -r --arg id "$fm_id" '[.fixtures[] | select(.id == $id) | .label] | first // ""' "$manifest")"
    case "$label" in
        REPAIR | GUIDANCE-ONLY) printf 'coverage\n' ;;
        NOT-DETECTED | PINNED-DEFECT) printf 'gap\n' ;;
        UNCLASSIFIED | UNRESOLVED) printf 'untested\n' ;;
        OUT-OF-SCOPE) printf 'out_of_scope\n' ;;
        *) printf 'unknown:%s\n' "$label" ;;
    esac
}

# The manifest label of a fixture ("" when absent).
doctor_fixture_label() {
    local fm_id="${1:?fm id required}"
    local manifest="${2:?manifest path required}"
    jq -r --arg id "$fm_id" '[.fixtures[] | select(.id == $id) | .label] | first // ""' "$manifest"
}

# THE shared UNTESTED ratchet pin (bd-2oh15 rulings c9954 and the follow-up):
# one pin for every sub-harness that counts fixtures. It is exact in both
# directions: more untested fixtures than the pin fails (a new fixture must
# arrive classified), and fewer also fails until the pin is lowered in the same
# commit that classified the fixture, so the pin can only move down.
DOCTOR_FIXTURE_PIN_UNCLASSIFIED=0
DOCTOR_FIXTURE_PIN_UNRESOLVED=0
# OUT-OF-SCOPE fixtures are pinned by EXACT id (bd-2oh15 ruling on c9985), so
# relabelling a fixture OUT-OF-SCOPE can never be used to satisfy the pins
# above. Sorted, space separated. Each carries a manifest scopeReason.
DOCTOR_FIXTURE_OUT_OF_SCOPE_IDS="fm-policy_safety-redaction-class-coverage-gap fm-policy_safety-trauma-guard-policy-denied-exit-7"

# Counts the UNCLASSIFIED and UNRESOLVED fixture directories under
# <fixtures_src>, prints the counts for <harness>, and fails unless both equal
# their pins. Also prints the OUT-OF-SCOPE set on its own line and fails
# unless it equals DOCTOR_FIXTURE_OUT_OF_SCOPE_IDS exactly.
doctor_fixture_untested_ratchet() {
    local harness="${1:?harness name required}"
    local src="${2:?fixtures source required}"
    local manifest="$src/manifest.json"
    local unclassified=0 unresolved=0 out_of_scope="" fm_dir fm_id label
    for fm_dir in "$src"/fm-*; do
        [ -d "$fm_dir" ] || continue
        fm_id="$(basename "$fm_dir")"
        label="$(doctor_fixture_label "$fm_id" "$manifest")"
        case "$label" in
            UNCLASSIFIED) unclassified=$((unclassified + 1)) ;;
            UNRESOLVED) unresolved=$((unresolved + 1)) ;;
            OUT-OF-SCOPE) out_of_scope="$out_of_scope $fm_id" ;;
        esac
    done
    out_of_scope="$(printf '%s\n' $out_of_scope | LC_ALL=C sort | tr '\n' ' ' | sed 's/ *$//')"
    printf '%s: %s UNCLASSIFIED (not tested, pin %s); %s UNRESOLVED (not tested, pin %s)\n' \
        "$harness" "$unclassified" "$DOCTOR_FIXTURE_PIN_UNCLASSIFIED" \
        "$unresolved" "$DOCTOR_FIXTURE_PIN_UNRESOLVED" >&2
    printf '%s: %s OUT-OF-SCOPE (not doctor failure modes; never run, never a pass): %s\n' \
        "$harness" "$(printf '%s\n' $out_of_scope | grep -c .)" "${out_of_scope:-none}" >&2
    if [ "$out_of_scope" != "$DOCTOR_FIXTURE_OUT_OF_SCOPE_IDS" ]; then
        printf '%s: OUT-OF-SCOPE set changed; it is pinned by exact id (expected: %s)\n' \
            "$harness" "$DOCTOR_FIXTURE_OUT_OF_SCOPE_IDS" >&2
        return 1
    fi
    if [ "$unclassified" -gt "$DOCTOR_FIXTURE_PIN_UNCLASSIFIED" ] ||
        [ "$unresolved" -gt "$DOCTOR_FIXTURE_PIN_UNRESOLVED" ]; then
        printf '%s: UNTESTED ratchet exceeded; classify the new fixture instead of raising the pin\n' \
            "$harness" >&2
        return 1
    fi
    if [ "$unclassified" -lt "$DOCTOR_FIXTURE_PIN_UNCLASSIFIED" ] ||
        [ "$unresolved" -lt "$DOCTOR_FIXTURE_PIN_UNRESOLVED" ]; then
        printf '%s: UNTESTED ratchet pin is stale; lower DOCTOR_FIXTURE_PIN_* in tests/doctor_fixtures/lib.sh to %s/%s\n' \
            "$harness" "$unclassified" "$unresolved" >&2
        return 1
    fi
}
