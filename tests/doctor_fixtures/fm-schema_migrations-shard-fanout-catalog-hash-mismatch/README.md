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
   `assert.sh` checks that Doctor reports a matching receipt before the edit
   and advisory `EE-E212` afterwards. It runs the suggested migration preview
   and requires `shard_fanout_target_hash_mismatch` for the affected workspace.
3. The default Doctor report must still show healthy core checks. An
   unscoped `ee doctor --fix` must take zero actions. The fixture verifies
   that both the damaged shard and the catalog retain their original bytes
   throughout diagnosis. No undo step is needed.

## Wiring status

Label: **GUIDANCE-ONLY**

The legacy database remains authoritative. Use `ee doctor --only shard_fanout
--json` for the selected copy. Doctor skips the comparison when it cannot
obtain a stable standalone catalog and shard within its byte limits.

The CLI rejects `ee doctor --fix --only <id>` because `--fix` conflicts
with `--only`. The integration contract uses Cargo's test binary.
`scripts/verify-undo.sh` also runs the fixture with `EE_DOCTOR_FIXTURE_RUN_EE=1`
when an `ee` binary is on `PATH`.
`scripts/verify-idempotence.sh` and `scripts/verify-metamorphic.sh` run every
doctor call through `condition.sh`, which checks the saved environment and
shard path against the single local shard. It enables shard fan-out and sets
`EE_SHARDS_DIR` from the fixture directory without executing `env.sh`. Before
bd-2oh15 ruling t2250 R2 they ran doctor without it, so their passes for this
fixture checked shard fan-out switched off.
