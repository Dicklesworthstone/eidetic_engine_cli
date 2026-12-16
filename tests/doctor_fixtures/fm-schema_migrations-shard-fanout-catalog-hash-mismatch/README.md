# fm-schema_migrations-shard-fanout-catalog-hash-mismatch

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-schema_migrations-shard-fanout-catalog-hash-mismatch` |
| Severity | P0 |
| Subsystem | schema_migrations |
| Repair spec | [`docs/doctor/repair-specs/schema_migrations.md#fm-schema_migrations-shard-fanout-catalog-hash-mismatch`](../../../docs/doctor/repair-specs/schema_migrations.md#fm-schema_migrations-shard-fanout-catalog-hash-mismatch) |

## Round-trip contract

1. `corrupt.sh` creates a private workspace, checkpoints its source and
   copies one workspace to a shard. It records the catalog digest, the
   intact shard, a clean migration preview and the full Doctor report in
   `.fixture_baseline`. It then changes one memory in the copy using Python's
   SQLite module.
2. With `EE_DOCTOR_FIXTURE_RUN_EE=1` and `EE_DOCTOR_FIXTURE_BINARY` set,
   `assert.sh` checks that Doctor gives the same routing warning before and
   after the edit. It runs the suggested migration preview and requires
   `shard_fanout_target_hash_mismatch` for the affected workspace.
3. The default Doctor report must still show healthy core checks. An
   unscoped `ee doctor --fix` must take zero actions. The fixture verifies
   that both the damaged shard and the catalog retain their original bytes
   throughout diagnosis. No undo step is needed.

## Wiring status

**NOT-DETECTED** remains the Doctor label in the repair spec and manifest.
The routing advisory also appears on an intact copy. Only the migration
planner distinguishes the damaged copy. When Doctor detects the difference
directly, update the fixture and label together.
There is no per-FM fix: `ee doctor --fix --only <id>` is a usage error,
because `--fix` declares a conflict with `--only`.
`scripts/verify-undo.sh` runs this fixture with `EE_DOCTOR_FIXTURE_RUN_EE=1`
when an `ee` binary is on `PATH`; its caller, the `ee doctor Safety Harness`
stage of `scripts/verify.sh`, is not run by any CI workflow (bd-feftl).
`scripts/verify-idempotence.sh` and `scripts/verify-metamorphic.sh` run every
doctor call through `condition.sh`, which sources `.fixture_baseline/env.sh`
(shard fan-out enabled, `EE_SHARDS_DIR` at the fixture's shard root). Before
bd-2oh15 ruling t2250 R2 they ran doctor without it, so their passes for this
fixture checked shard fan-out switched off.
