# state_files repair specs

Repair specs for the `state_files` fixtures under `tests/doctor_fixtures/`.
Labels, fields and the coverage rule are defined in
[`docs/doctor/README.md`](../README.md).

## fm-state_files-missing-database-with-wal

- **Label:** GUIDANCE-ONLY
- **Severity:** P0. Scored P0 as `pop-ee_db-missing`.
- **Detector:** The `database` and dependent `search_index` checks report EE-E200 when a WAL survives its main database. Only the database check offers a recovery command.
- **Real trigger:** Populate a private store, then copy its WAL with live frames to the default location without a main file.
- **Repair:** Inspect backups with `ee backup list --workspace .`. A partial run records one `database_missing` guidance action and exits 6.
- **Undo:** Leave the main file absent. Preserve the original WAL and compare its bytes after every invocation.
- **Oracle:** Check recovery guidance before and after the fix. Reject creation of a database or shared-memory sidecar, an index repair or any change to workspace content.
- **Negative control:** The same workspace without prior store evidence receives setup advice. The private populated source passes the core health checks.
- **Pinned sha:** Release 0.20.1 at `31bd1e1ff5` suggested an index rebuild on the missing store. The strict harness checks the build under test.

## fm-state_files-invalid-database-header

- **Label:** GUIDANCE-ONLY
- **Severity:** P0. Scored P0 as `pop-ee_db-corrupt_header`.
- **Detector:** The `database` check reports a SQLite header error with EE-E202 and blocked posture. The dependent index check carries the same code without a repair.
- **Real trigger:** Replace the first signature byte in a new copy of a checkpointed, populated store. Compare the rest of the image to the intact original.
- **Repair:** Preserve the store for backup review. A partial fix records a single `database_corrupted` guidance action and exits 6.
- **Undo:** No database mutation is expected. Compare the workspace digest after diagnosis and guidance.
- **Oracle:** Require the specific header diagnosis, backup advice and blocked index probe. Refuse creation of shared memory or an index rebuild request.
- **Negative control:** The source store has the SQLite signature and a passing health report before the copy.
- **Pinned sha:** Release 0.20.1 at `31bd1e1ff5` repeated the backup command on the dependent index check. The strict harness checks the build under test.

## fm-state_files-workspace-identity-mismatch

- **Label:** GUIDANCE-ONLY
- **Severity:** P0. Scored P0 as `pop-workspace-identity_mismatch`.
- **Detector:** The `database` check reports EE-E103 for a readable local store bound to another root. Dependent index inspection stops.
- **Real trigger:** Checkpoint a healthy store at a different workspace, independently read its sole workspace path, then copy the database into the selected root.
- **Repair:** Inspect the selected root with `ee workspace resolve --workspace . --json`. Fix exits 6 with a manual unresolved check and zero fixer results.
- **Undo:** No binding or index change is allowed. The store bytes and its sole workspace path must survive.
- **Oracle:** Require EE-E103 before and after the fix. Reject an index repair suggestion, a new index, any fixer dispatch or a changed database.
- **Negative control:** The original workspace is healthy with the same database bytes.
- **Pinned sha:** Release 0.20.1 at `31bd1e1ff5` suggested an index rebuild and exited 3 on fix. The strict harness checks the build under test.

## fm-state_files-sqlite-wal-shm-sidecar-drift

- **Label:** GUIDANCE-ONLY
- **Severity:** P0. Scored P0 as `pop-wal_shm-stale_sidecar` in `docs/doctor/failure_mode_scores.jsonl`.
- **Detector:** Before engine open, `unreadable_database_file` checks file types, WAL header, page size and frame alignment. An invalid layout yields `database` EE-E207. A complete old WAL can pass those checks. When the published index generation exceeds the selected database generation, Doctor blocks dependent repairs and reports EE-E207. This conflict can also follow a restore or concurrent publication. Without a newer index the old WAL may remain undetected.
- **Real trigger:** In an empty workspace, `corrupt.sh` uses `EE_DATABASE_PATH` to keep a private seed database. It saves the first populated WAL, checkpoints, remembers a second memory and checkpoints again. It copies the second main database and first WAL to new files under the same workspace, leaving the second index in place.
- **Repair:** Preserve the database, sidecars and both index generations. Retry after writers finish and verify the selected store and backups before considering a checkpoint or rebuild. Doctor provides manual guidance on a conflict.
- **Undo:** No automatic repair of the disputed store. Even a read-only engine open can create shared memory. Inspect separate copies for each control.
- **Oracle:** The first memory ID must remain visible while the second disappears and the index generation exceeds the source. `assert.sh` requires EE-E207 on both core checks before and after `doctor --fix`, exit 6 and a single manual `database_unavailable` result. The main database, WAL and index must remain byte-identical.
- **Negative control:** The same checkpointed main file exposed both memories with no WAL, a header alone, or its own WAL. The earlier main file with the newer WAL also exposed both. Each control reported matching generations.
- **Pinned sha:** Release 0.20.1 at `31bd1e1ff5` reproduced the discrepancy with a 48-frame WAL and failed the assertion with EE-E301. The layout and generation checks landed in `ce3149f23` and `4b22c3ecc` respectively.

## fm-state_files-sqlite-integrity-page-malformed

- **Label:** GUIDANCE-ONLY
- **Severity:** P0. Scored P0 as `pop-ee_db-corrupt_page`.
- **Detector:** `database` reports EE-E202 and posture `blocked` when the read-only `quick_check` finds damage. Doctor skips the dependent search index check and offers no index repair. Failure to run the probe follows the database inspection error path.
- **Real trigger:** Preserve a checkpointed source in `.fixture_baseline/`. Derive the page size and root page of `idx_memories_kind` from that source. Set its page type to `0xff` in a new copy at `.ee/ee.db`.
- **Repair:** `--fix` exits 6 with `completed_partial` and a single manual `database_corrupted` result with outcome `guidance_recorded`. Preserve the store and its sidecars and inspect backups before recovery.
- **Undo:** No undo is needed. Compare the workspace content digest across diagnosis and guidance and require `.ee/index-rebuild-request.json` to stay absent.
- **Oracle:** `doctor_fixture_assert_guidance_only` checks the error and fixer result. Stock SQLite must independently report corruption before and after guidance. Empty output and unrelated inspection failures cannot satisfy the assertion.
- **Negative control:** `doctor_fixture_healthy_store` asserts the undamaged store is healthy before the damage.
- **Pinned sha:** The integration test `doctor_fixtures_detect_malformed_index_page_without_repairing_the_store` uses the binary built from the revision under test. Older pins used a random page and do not apply.

## fm-state_files-empty-or-truncated-database

- **Label:** GUIDANCE-ONLY (was PINNED-DEFECT bd-xa6ud until 9ed78b70d fixed it)
- **Severity:** P0. Scored P0 as `pop-ee_db-empty_truncated`.
- **Detector:** `database` reports EE-E202 ("the database is truncated: its header records N pages ... but the file holds 8192 bytes") and `search_index` carries the same EE-E202; posture `blocked`. A zero-byte store reports EE-E206 instead (not exercised by this fixture).
- **Real trigger:** The real `.ee/ee.db` is moved into `.fixture_baseline/` and replaced by its own first 8192 bytes. Doctor's lock is provisioned by a healthy no-op `--fix` before the damage.
- **Repair:** None. `--fix` exits 0 with status `completed_ok` and records one guidance-only fixer: finding `database_corrupted`, operation `manual`, outcome `guidance_recorded`. No index or migration repair runs and no index rebuild is requested.
- **Undo:** Not applicable: nothing is written. The `.ee` content digest is identical before and after `--fix`.
- **Oracle:** `doctor_fixture_assert_guidance_only` for `database_corrupted` / `database` EE-E202, plus: EE-E202 on `database` and `search_index` with posture `blocked` before and after `--fix`, every fixer result manual guidance, and an identical content digest around `--fix`. Before 9ed78b70d the fixture pinned bd-xa6ud (exit 3 `doctor_runtime_io`); at 466ee56ee that pin failed as designed, at its detection check (bd-2oh15 c9944).
- **Negative control:** `doctor_fixture_healthy_store` asserts the undamaged store is healthy, and the lock-provisioning `--fix` reports `actionCount` 0.
- **Pinned sha:** 466ee56ee, measured on its stamped release build (fix at 9ed78b70d).

## fm-state_files-merge-conflict-markers

- **Label:** REPAIR (full round trip). Upgraded from NOT-DETECTED under spec rule V6 on 2026-10-14 (bd-ooj2h), after the pinned-gap assertion began failing with "GAP no longer reproduces; the label is wrong, relabel it". The bucket was spelled COVERAGE here while `manifest.json` already said REPAIR; the fixture contract requires this field to START with the manifest label, so the two had drifted apart in vocabulary rather than in meaning.
- **Severity:** P1. Scored P1 as `pop-config-malformed`: an unparseable config blocks search and pack until edited, but loses no data. Settled by execution (bd-2oh15 c9891/c9892) on a stamped 11f6e832e build: `status`, `remember` and `doctor` succeed on the conflicted workspace and only `search` fails (exit 2, `configuration`), so the failure does not block every command and P0 clause 2 does not apply. The manifest said P0 until then. NOTE: the `doctor` half of that 2026-09 finding is now stale — doctor reports this workspace as blocked, see Detector.
- **Detector:** `workspace`, error code `EE-E101`, posture `blocked`, repair hint "Fix the TOML syntax in the config file the error names, then re-run the command". Conflict markers ARE invalid TOML, so this lands in the same detector as `fm-workspace_config-config-toml-malformed` and doctor reports the two IDENTICALLY — same check, code, posture and repair string. The two fixtures therefore now assert one observable and differ only in how `corrupt.sh` produces the damage; whether both should survive is an open question on bd-ooj2h.
- **Real trigger:** A valid comment-only `.ee/config.toml` baseline is replaced by the same file wrapped in `<<<<<<<` / `=======` / `>>>>>>>` markers.
- **Repair:** `fix_workspace_config_malformed_toml` (src/core/doctor_fixers.rs:309), dispatched for EE-E101 by `fix_finding_for_check` under the join bd-bigu7 records, which is GUARDED on the check name so a second EE-E101 emitter cannot inherit this repair by accident. Operation `quarantine_by_rename`, outcome `applied`, `status: completed_ok`, `actionCount: 1`, `guidanceOnlyFixerCount: 0`; doctor then reports `healthy: true`, posture `ok`, empty `actionable`. The conflicted config is renamed aside, never deleted.
- **Undo:** Applicable now. `--undo <run-id>` restores the damaged baseline and the fixture asserts `EE-E101` returns, which the digest comparison alone cannot establish.
- **Oracle:** `doctor_fixture_assert` plus detection-before-repair, the fixer operation by name, `actionsUndone > 0`, and `EE-E101` after undo. The witness remains `ee search`, failing with an `ee.error.v2` envelope whose code is `configuration`.
- **Negative control:** The comment-only baseline config passes `doctor_fixture_healthy_store` before the markers are written.
- **Pinned sha:** oracle measured 2026-10-14 on an RCH worker against a binary that job built. The previous pin was 9188a0661 on the ab83e3f23 release binary, whose behaviour this entry no longer describes.

## fm-state_files-jsonl-tombstone-drift

- **Label:** NOT-DETECTED (pinned gap; NOT coverage; bd-2oh15 ruling c9986)
- **Severity:** P1. Scored P1 as `pop-beads_jsonl-tombstone_drift`, a row added after the blind inventory (bd-2oh15 c9985/c9986), because doctor has no JSONL export check.
- **Detector:** None. `src/core/doctor_fixers.rs` declares the family as FM-SF-02 (`fix_beads_jsonl_drift`, finding `beads_jsonl_drift`: rewrite the export from the database), but no doctor check produces that finding, so it is never dispatched.
- **Real trigger:** A real `br` tracker in the workspace (`br init`, two issues, `br sync --flush-only`). One issue is deleted with `br delete` and flushed, so the database and the export both hold its tombstone. The export is then MOVED into `.fixture_baseline/` and replaced by the export taken before the delete: it has lost the tombstone and carries the deleted issue as live, which an import would resurrect. `br doctor --json` reports the tracker degraded (`ok: false`). The fixture needs `br` and `sqlite3` on `PATH`.
- **Repair:** None. Doctor finds nothing, so `--fix` dispatches nothing.
- **Undo:** Not applicable. The export is unchanged by `--fix`.
- **Oracle:** `doctor_fixture_assert_pinned_gap` on `.beads/issues.jsonl`: doctor healthy with an empty `actionable`, `--fix` reports 0 actions, and the export bytes are unchanged. The witness is read-only: `sqlite3 -readonly` reads the deleted issue's status as `tombstone` in `.beads/beads.db` while the export carries the same id with another status.
- **Negative control:** Before the export is replaced, it carries the tombstone, the database agrees, and `br doctor` reports `ok: true` (`corrupt.sh`). A measured control that restores the tombstone-bearing export makes `assert.sh` fail with "witness lost".
- **Pinned sha:** 25a9d7f8d, measured on its stamped release build on an RCH worker with `br` 0.6.0 (corrupt 0, assert 0: "pinned gap confirmed"; the restored-tombstone control failed with "witness lost"). `br doctor` reported `ok: false` with `base_jsonl`, `db.export_hash_cache` and `sync.metadata` on the drifted tracker.

## fm-state_files-orphaned-pid-write-lock

- **Label:** GUIDANCE-ONLY (was PINNED-DEFECT bd-ixxzq until the bd-ixxzq classifier fix; re-scoped to the live holder by the bd-2oh15 rulings c9984/c9986)
- **Severity:** P1. Scored P1 as `pop-ee_db-locked`.
- **Detector:** An orphan as named self-heals: the kernel releases a flock when its process dies, so there is no orphaned state to detect. What remains is a LIVE writer that holds `.ee/ee.write.lock` and makes no progress. The `database` check waits out the flock gate (38 s without progress, `src/db/mod.rs`) and reports `EE-E201` (locked), and `search_index` reports `EE-E300`, posture `blocked`. The route comes from `DbError::is_write_lock_contention`, which reads the error's own structure. History: before bd-ixxzq this was `EE-E202` with the corrupted-store plan. The first fix (29168c8d8) keyed on message prefixes, missed the wrapped message, and reported `EE-E207` (unavailable).
- **Real trigger:** A healthy store, and a holder (`.fixture_baseline/hold-write-lock.py`) that takes an exclusive `flock(2)` on the existing write lock (opened for reading, so no byte changes) and then does nothing. `assert.sh` and `condition.sh` run the holder only while they measure and stop it before they return, so no process outlives the fixture. The fixture needs `python3` on `PATH`. One held `ee doctor` run takes about 150 s.
- **Repair:** Guidance only. `--fix` exits 6 `completed_partial` with `database_locked` / `manual` / `guidance_recorded`: wait for the active writer, leave the lock file, database and sidecars in place, and rerun doctor. Nothing is repaired, which is correct: the store is not damaged.
- **Undo:** Not applicable. Guidance writes nothing outside doctor's run records.
- **Oracle:** `assert.sh`: the witness (a second non-blocking exclusive flock is refused while the holder lives); doctor `blocked` with `database` `EE-E201` and the lock message; `doctor_fixture_assert_guidance_only` for `database_locked` / `database` `EE-E201`, with no `database_corrupted` or `database_unavailable` result; then, with the holder stopped, doctor healthy and the content digest unchanged. That last step shows the store was never damaged.
- **Negative control:** With no holder the lock probe reads `free` and doctor is healthy (`corrupt.sh`).
- **Pinned sha:** __PIN_LOCK__

## fm-state_files-permissions-too-permissive

- **Label:** REPAIR (implementation and executable oracle; RCH runtime verification pending)
- **Severity:** P1. Scored P1 as `pop-state_files-permission_permissive`.
- **Detector:** On Unix, `state_directory_permissions` and `state_file_permissions` inspect canonical `.ee` and `.ee/ee.db` metadata. Group or other permission bits emit EE-E208 and affect core health. Symlinks, unexpected entry types and inspection failures emit EE-E209 without an automatic permission repair. Missing artifacts remain the responsibility of the workspace and database checks.
- **Real trigger:** A healthy store whose private modes (`ee init` sets `.ee` 0700 and `ee.db` 0600) are opened to `.ee` 0755 and `ee.db` 0644, so any local user can read the memory store. `corrupt.sh` fails unless the baseline was private and the store is group/other readable afterwards.
- **Repair:** Opt-in `--fix` dispatches `fix_state_directory_permission_drift` and `fix_state_file_permission_drift` to fixed canonical paths. `TightenPermissions` caps the directory at 0700 and database at 0600 through a no-follow descriptor, adding no permission bits, and journals the existing `chmod` action. Unreadable-store findings remain unresolved independently. WAL/SHM sidecars are outside this detector's scope.
- **Undo:** Restore each recorded original mode exactly through the existing chmod inverse, preserving database bytes. Runtime validation refuses redirected paths and changed postconditions.
- **Oracle:** `assert.sh` requires both EE-E208 findings with unchanged bytes/modes during read-only diagnosis, two applied permission fixers with `chmod` operations, actual 0700/0600 modes and healthy diagnosis after repair, no permission dispatch on a second fix, then exact 0755/0644 modes and the full original content digest after undo. The independent mode witness uses `ls -ld`, portable across GNU and BSD.
- **Negative control:** `corrupt.sh` requires a healthy private store before opening it up. Unit tests cover private and more restrictive owner modes, missing paths, symlink and wrong-type refusal, and unresolved database failure alongside permission repair. Runtime tests exercise restrictive modes and no-follow refusal.
- **Pinned sha:** Pending RCH verification of the implementation. Historical 02524267e measured the former gap only; it is not evidence that this repair roundtrip has run.

## fm-state_files-workspace-ambiguous-multiple-candidates

- **Label:** NOT-DETECTED (pinned gap; NOT coverage; bd-2oh15 ruling c9986)
- **Severity:** P1. Scored P1 as `pop-workspace_selection-explicit_environment_conflict`, a row added after the blind inventory (bd-2oh15 c9985/c9986), because workspace resolution happens before doctor runs.
- **Detector:** None. `diagnose_workspace_resolution` (`src/config/workspace.rs`) reports `workspace_explicit_environment_conflict` when `--workspace` and `EE_WORKSPACE` name different initialized workspaces, but only `ee workspace resolve` and `ee status` surface it. Doctor runs against the explicit workspace and reports it healthy. This matches `fm-workspace_config-nested-ee-markers`.
- **Real trigger:** Two healthy initialized workspaces are both candidates for one command: `--workspace` names the target and `EE_WORKSPACE` names a second workspace under `.fixture_baseline/other-workspace` (outside the content digest). The environment is carried in `.fixture_baseline/env.sh`. Resolution runs from inside the target, so the workspace discovered from the current directory is the target itself and adds no second finding.
- **Repair:** None. Doctor finds nothing, so `--fix` dispatches nothing.
- **Undo:** Not applicable. Nothing is written.
- **Oracle:** `doctor_fixture_assert_pinned_gap` (artifact `-`, since the damage is the environment) run under the ambiguous environment from inside the target: doctor healthy with an empty `actionable`, and `--fix` reports 0 actions. The witness is `ee workspace resolve` reporting exactly `["workspace_explicit_environment_conflict"]`.
- **Negative control:** Without `EE_WORKSPACE` the same resolve reports no diagnostics (`corrupt.sh`). A measured control that points `EE_WORKSPACE` at the target itself makes `assert.sh` fail with "witness lost".
- **Pinned sha:** 25a9d7f8d, measured on its stamped release build on an RCH worker (corrupt 0, assert 0: "pinned gap confirmed"; the agreeing-environment control failed with "witness lost").
