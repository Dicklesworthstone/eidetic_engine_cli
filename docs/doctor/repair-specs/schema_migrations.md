# schema_migrations repair specs

Repair specs for the `schema_migrations` fixtures under `tests/doctor_fixtures/`.
Labels, fields and the coverage rule are defined in
[`docs/doctor/README.md`](../README.md).

## fm-schema_migrations-pending-migrations-detected

- **Label:** GUIDANCE-ONLY
- **Severity:** P1. Scored P1 as `pop-migrations-pending` in `docs/doctor/failure_mode_scores.jsonl`.
- **Detector:** `database` reports EE-E700 (a compiled migration is absent from `ee_schema_migrations`); posture `degraded_recoverable`.
- **Real trigger:** SQL removes the newest row of `ee_schema_migrations` from a healthy store (the ledger drops by exactly one row). A byte copy of the database from before the edit is kept in `.fixture_baseline/ee.db.pre-edit`; doctor's lock is provisioned by a healthy no-op `--fix` first.
- **Repair:** None applied. `fix_schema_migration_pending` dispatches the advisory `run_migration` operation, so `--fix` exits 6 with status `completed_partial` and records only `guidance_recorded` for `schema_migration_pending`. No migration runs.
- **Undo:** Not applicable: nothing is written. The content digest is identical around `--fix`, and the ledger is still one row short afterwards.
- **Oracle:** `doctor_fixture_assert_guidance_only` for `schema_migration_pending` / `database` EE-E700 (exit 6, `completed_partial`, `fixerDispatchPending`), plus every fixer result `run_migration` / `guidance_recorded`, an identical content digest around `--fix`, and the ledger row count unchanged.
- **Negative control:** `doctor_fixture_healthy_store` asserts the store is healthy before the edit, and the lock-provisioning `--fix` reports `actionCount` 0.
- **Pinned sha:** 02524267e, measured on its stamped release build on an RCH worker.

## fm-schema_migrations-migration-drift-checksum-mismatch

- **Label:** GUIDANCE-ONLY
- **Severity:** P0. Scored P0 as `pop-migrations-checksum_drift`.
- **Detector:** `database` reports EE-E702 (migration drift) with the EE-E040 `migration_drift` message, and the posture is `blocked`. The route comes from the typed `DbError::MigrationDrift` (its error id is EE-E040), not from the message text. History: EE-E202 with corruption guidance before bd-ixxzq; EE-E207 (unavailable) under the first, prefix-keyed fix 29168c8d8, whose expected prose never matched this message.
- **Real trigger:** SQL sets the stored checksum of the lowest applied migration in `ee_schema_migrations` to `blake3:` followed by 64 zeros. A byte copy of the pre-drift database is kept in `.fixture_baseline/ee.db.pre-drift`.
- **Repair:** None, correctly. `--fix` records one guidance-only fixer for the EE-E702 store (finding `database_migration_drift`, operation `manual`, outcome `guidance_recorded`): reconcile the binary and the applied migration history before changing the database. It no longer names corruption; the cause is migration drift and the store is intact.
- **Undo:** Not applicable: nothing is written. The tampered checksum is still present after `--fix`.
- **Oracle:** `doctor_fixture_assert_guidance_only` for `database_migration_drift` / `database` EE-E702, plus: posture `blocked` before and after, every fixer result manual guidance and none `database_corrupted`, the `migration_drift` message still reported, an identical content digest around `--fix`, and the tampered checksum still stored.
- **Negative control:** `doctor_fixture_healthy_store` asserts the undamaged store is healthy before the update.
- **Pinned sha:** `edeef7838` added the typed drift route and its guidance assertions.

## fm-schema_migrations-shard-fanout-catalog-hash-mismatch

- **Label:** GUIDANCE-ONLY (report only)
- **Severity:** P0. Scored P0 as `pop-shard-content_drift`.
- **Detector:** With fan-out requested, `ee doctor --only shard_fanout --json` or `--full` reports advisory `EE-E212` and `shard_fanout_target_hash_mismatch` when the selected copy differs from its completed receipt. Doctor hashes readable bytes even if the shard is empty or truncated. Unreadable, unstable or oversized files (catalog over 8 MiB or shard over 64 MiB) leave the comparison inconclusive. Legacy routing stays in effect.
- **Real trigger:** Checkpoint a synthetic source, copy it with `ee migrate shard-fanout` under a private `EE_SHARDS_DIR`, then append text to exactly one memory in the shard.
- **Repair:** Preserve both copies and inspect the difference. Doctor leaves the shard alone.
- **Undo:** No repair runs. The fixture compares the shard and catalog digests after inspection and `--fix`.
- **Oracle:** `doctor_fixture_assert_report_only` requires `EE-E212` before and after zero fixes. The core checks stay healthy. The migration preview identifies the hash mismatch in both the plan and the affected workspace.
- **Negative control:** Before the edit Doctor confirms a matching receipt alongside the routing warning and the preview has zero blockers. The fixture requires a changed shard digest and an unchanged catalog digest.
- **Pinned sha:** c8a99109e for the migration contract. The original observation at 9188a0661 used the older routing check.
