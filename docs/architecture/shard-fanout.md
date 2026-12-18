# Per-Workspace Shard Fan-Out

**The workspace database remains authoritative after migration.** The CLI
can [preview or create isolated copies](#migration). Ordinary commands keep
using the original database, including after a verified copy. Setting
`EE_SHARD_FANOUT_ENABLED=1` requests inspection. No setting in this version
switches live traffic to the copies.

**Version 0.20.1 can report an enabled shard when it sees both files.**
Even then, `ee remember` writes to the original database alone.
That release can also rewind the workspace generation
when copying edited memories. Preserve the original even when the older
diagnostic reports success. The checks described below apply to this source tree.

The proposed [ADR 0040](../adr/0040-per-workspace-shard-fanout.md) describes
the routing design for `bd-f6jfs`. The read, write, rollback and backup
requirements below apply to a future cutover.

## Current Anchors

- `src/db/mod.rs` defines `FILE_WRITE_OWNER_GATES`. Writable file opens in
  `DbConnection::open_once` use `lock_file_write_owner_gate`.
- `src/db/migrate.rs` inventories the source under a writer fence, copies
  from the preserved image and verifies each shard before recording a receipt.
- `src/db/shard.rs::resolve_shard_fanout_status` determines the inspection
  posture used by status, doctor, the storage router and backup.
- `src/core/workspace.rs` exposes deterministic workspace identity and registry
  reports through `WorkspaceEntry` and `WorkspaceResolveReport`.
- `src/config/env_registry.rs` is the required registry for any new `EE_*`
  variables.
- `src/core/search.rs` currently defaults search database paths to
  `<workspace>/.ee/ee.db` and carries memory-scope and strict-scope options.
- `src/core/memory_scope.rs` owns workspace/team/swarm scope and mesh
  authorization/redaction decisions.
- `src/core/backup.rs` currently creates backups from one workspace database
  path and optional derived assets.
- `src/cli/mod.rs` exposes current `ee backup`, `ee db`, and `ee migrate`
  surfaces.

## Layout

Default data root:

```text
~/.local/share/ee/
  catalog.db
  shards/
    <workspace_id>.db
```

Workspace-local override for tests or explicit operators:

```text
EE_SHARDS_DIR=/path/to/shards
```

To inspect the proposed layout, set this variable for the diagnostic command.

```text
EE_SHARD_FANOUT_ENABLED=1 ee doctor --only shard_fanout --workspace . --json
```

Status-only resolver contract:

- When `EE_SHARD_FANOUT_ENABLED` is absent or false, `ee status --json` and
  `ee doctor --json` report shard fan-out as `disabled` and keep
  `<workspace>/.ee/ee.db` authoritative.
- When enabled, the read-only resolver derives a shard path from the stable
  workspace ID: `<shards_dir>/<workspace_id>.db`.
- The default shard directory is `$XDG_DATA_HOME/ee/shards` when
  `XDG_DATA_HOME` is set, otherwise `$HOME/.local/share/ee/shards`.
- `EE_SHARDS_DIR` overrides only the shard directory. The catalog is planned as
  the sibling `catalog.db` under the same data root.
- Resolver/status/doctor inspection must not create, delete, migrate, or open
  files for writing. Missing catalog or shard files are reported as
  `migration_required`.
- When both files exist, the resolver reports `degraded` with
  `shard_fanout_routing_unsupported`. Doctor can separately compare the
  selected copy to its receipt. A hash match confirms that copy only.
- The shard directory must be absolute and must not contain `..` or existing
  symlinked path components. Unsafe roots fail closed with
  `shard_fanout_root_unsafe`.

The catalog records:

- layout schema version;
- workspace ID to shard ID/path mapping;
- workspace alias and canonical path metadata needed for routing;
- migration phase and last verified hash per shard;
- rollback availability and preserved legacy DB path;
- global posture fields for status, doctor, support bundles, and closeout.

Each shard records one workspace's source-of-truth rows. A shard should contain
memories, audit rows, pack records, mesh imported rows, and any workspace-local
tables required by command execution. Derived assets may have their own files,
but they remain rebuildable from the shard plus catalog.

## Write Routing

With a valid workspace and inspection disabled, `DbShardRouter::resolve`
returns a legacy handle for `<workspace>/.ee/ee.db`. With inspection enabled,
it refuses a missing or non-authoritative layout with `ShardNotAuthoritative`.
The resolver never produces the `enabled` posture required to select
`routingMode=shard_fanout`. Creating the files cannot authorize a write.

The proposed routing path is

```text
workspace path -> workspace_id -> catalog lookup -> shard path -> DbConnection
```

Any cutover must preserve the following guarantees.

1. One durable write command targets exactly one workspace shard.
2. The per-shard `.write.lock` remains the cross-process lock for that file.
3. Same-shard writes serialize and preserve one audit order.
4. Different-shard writes must not share the old process-wide mutex.
5. Catalog writes stay rare and must not be on the foreground write hot path
   unless the command is creating, migrating, repairing, or deleting no data.

Inside one process, `src/db/mod.rs` now keeps one write-owner mutex per database
location instead of one process-wide mutex for every file database. Re-entrant
same-file writes track depth per database path; a different shard file receives
an independent process gate and still takes its own `.write.lock`. Nested
attempts to hold two database-file write owners on the same thread fail closed
rather than creating an implicit cross-shard write transaction.

The router must treat symlink and unsafe-path checks as source-of-truth safety
concerns. A shard path that escapes the configured data root or traverses a
symlinked component must fail closed.

## Read Routing

After a future cutover, single-workspace reads should open one shard through
the read pool.

Cross-workspace reads are read-only. Search, context, why, audit timeline, and
inspection commands may attach or open peer shards only in read-only mode.

Read union rules:

- Apply memory-scope and mesh policy before including peer rows.
- Redact or omit peer bodies according to the policy decision.
- Order results deterministically by score, timestamp, workspace ID, shard ID,
  and stable row ID tie-breakers.
- Emit degraded codes when a peer shard cannot be attached, but do not fail a
  local-only result set unless strict scope requires the missing peer.
- Never use a read-only peer attachment as permission to write into that peer.

## Audit Strategy

Audit chains are per shard.

Required shard audit fields:

- `workspace_id`
- `shard_id`
- local audit sequence or row ID
- previous local audit hash
- current local audit hash
- operation/action
- subject ID
- actor
- timestamp

The global audit timeline is a view:

```text
UNION ALL per-shard audit rows
ORDER BY audit_ts, workspace_id, shard_id, audit_id
```

That global view is for operator comprehension. It is not a cross-shard commit
chain and must not be described as one. A row in the global timeline must expose
the shard that produced it so `ee why`, support bundles, and backup verification
can explain provenance.

## Migration

**The legacy database stays authoritative.** Ordinary commands continue to
read and write it after a copy. With `EE_SHARD_FANOUT_ENABLED=1`, the resolver
reports `shard_fanout_routing_unsupported` when it finds both catalog and shard.
Keep the copied databases intact for verification.

Preview the copy first.

```bash
ee migrate shard-fanout --workspace . --dry-run --json
```

Inspect `data.plan.blockers` even when the preview succeeds. The plan lists
the source path and hash, preserved image, catalog, shard paths and expected
row counts. Each workspace's `rowCountsByTable` describes the rows to copy.
The plan sets `retrieval_affinity_cursor` and
`retrieval_affinity_accumulation` to zero when present. Partitioning changes
row numbers, so a future consumer must rebuild both from the shard's pack
and audit history. The source retains its original weights and cursors.

Both preview and apply check the source before creating a copy. The
migration history must start at V001, contain no gaps and match the known
migrations. The copier builds the recorded schema in memory and checks for
missing tables and mismatched column names on tables it copies. Otherwise
a missing `tombstoned_at` column could make a forgotten memory appear live
without changing the row count. V137 and later also require the session
exclusion table. Each exclusion must belong to exactly one workspace.
If a check fails, preserve the source and compare its schema with a backup.

For sources before V125 the copier reapplies the revision backfill after
loading the data. It checks for a newer member of the same revision chain
before treating an end date as a supersession. The current revision can
keep its own expiry. A repeat refuses an older copy that still presents a
superseded predecessor as current.

Whenever `workspace_generations` is present, each workspace must have a
revision row. The copy preserves both the counter and its timestamp.
Replaying the surviving rows alone would lose the increments from earlier
edits. A repeat checks the revision even when the row counts match. If an
older copy differs, keep both databases and preview a fresh destination.
Use a separate parent directory for the new shards so the sibling
`catalog.db` is separate too. This leaves the preserved image beside the
source. If the source has changed since that image was created, keep the
image and use an isolated restore of a current backup for a fresh preview.

Omitting `--dry-run` **applies** the plan. The command preserves the source
as `.pre-shard-fanout.db` before copying workspace rows, checking references
and counts, and recording verified shard hashes in the catalog.

```bash
ee migrate shard-fanout --workspace . --json
```

Read `data.dryRun` for the invocation mode. The nested plan remains a preview
in both modes. On apply, inspect `data.apply.outcome` and `data.apply.routingMode`.
A verified repeat can return `already_applied` with routing mode `legacy`.
A blocked apply exits 6. Preserve both stores and inspect a fresh preview
before retrying.

## Rollback And Off Switch

`EE_SHARD_FANOUT_ENABLED=0` disables inspection. There is no dual write.
The preserved image predates later writes to the original database, so
restoring that image over the live file would lose those changes.

Rollback must:

- start with dry-run;
- report all paths, hashes, row counts, and safety checks;
- use the preserved legacy DB or verified backup as source;
- restore behavior into an isolated or explicitly approved target;
- never delete shard files or preserved DB evidence.

Fail-closed examples:

- catalog exists but a required shard is missing;
- catalog points outside the allowed shard root;
- disabled mode sees only a migrated layout and no preserved legacy DB;
- a command requests a cross-shard write transaction;
- shard audit-chain verification fails.

## Backup And Restore

Today, backup uses the selected workspace database. Even with
`--include-derived`, the backup collector forwards the inspection warnings
and skips the catalog and shard payloads unless the posture is `enabled`.
Preserve any migration copies separately.

Treat any archive containing `derived/shards/*.db` as private. Version
0.20.1 could include byte-for-byte database copies with `--include-derived`
even when the records were redacted. Keep the original archive and its
source keys private. To replace a redacted archive, create a new backup
from the source workspace without `--include-derived` and verify it.

The shard collector omits raw databases for every redaction level except
`none`. For a private v1 shard backup, verification checks the catalog and
single workspace shard against the authenticated inventory, including file
roles, paths, workspace identity, schema versions, sizes and hashes. Both
restore modes reject inconsistent layouts. Restoring the copies under
`.ee/catalog.db` and `.ee/shards/` leaves routing unchanged.

For a future authoritative shard layout, backup must include all of the following.

- `catalog.db`;
- every workspace shard needed by the selected scope;
- manifest entries with workspace ID, shard ID, relative path, size, hash,
  schema version, and redaction posture;
- derived asset manifests when explicitly requested.

Restore must reconstruct the same layout under a side path and verify hashes
before reporting success. Restore must not overwrite a live catalog or shard
unless a later operator-approved workflow defines that behavior.

## Status, Doctor, And Support Bundles

Status and diagnostic surfaces should report:

- feature enabled/disabled;
- catalog path and existence;
- shard root;
- shard count;
- current migration phase;
- rollback availability;
- per-shard audit-chain posture;
- degraded codes and structured recovery actions.

Posture must distinguish `ok`, `initializing`, `degraded_recoverable`,
`degraded_required`, and `blocked` in the same spirit as the existing response
contract.

## Tracing And Test Events

Shard fan-out tracing uses:

- `surface=shard_fanout`
- `workspace_id`
- `shard_id`
- `request_id`
- `phase`
- `elapsed_ms`
- `degraded_codes`

Allowed phases:

- `input`
- `catalog_lookup`
- `attach_peer`
- `write`
- `chain_append`
- `cross_shard_union`
- `response`

The concurrency harness in `bd-f6jfs.8` must additionally emit
`ee.test_event.v1` events with fields for:

- `workspace_id`
- `shard_id`
- `phase=enqueue|grant|commit`
- `elapsed_ms`
- `worker_id` or equivalent
- `request_id` or operation ID

## Degraded Codes

Downstream implementation beads should add failure-mode fixtures and taxonomy
entries for codes such as:

- `shard_attach_failed`
- `shard_chain_mismatch`
- `cross_shard_skew_detected`
- `shard_catalog_missing`
- `shard_catalog_mismatch`
- `shard_missing`
- `shard_unsafe_path`
- `shard_fanout_disabled_migrated_layout`
- `cross_shard_write_unsupported`

The exact code names may change during implementation, but every emitted code
must have a fixture under `tests/fixtures/failure_modes/`, taxonomy coverage,
and structured recovery actions.

## Implementation Order

The child beads intentionally keep the rollout narrow:

1. `bd-f6jfs.1`: ADR, architecture doc, and migration schema.
2. `bd-f6jfs.2`: catalog, shard path resolver, and env registry.
3. `bd-f6jfs.3`: DbShardRouter and per-shard write ownership.
4. `bd-f6jfs.4`: deterministic migration and preserved rollback path.
5. `bd-f6jfs.5`: cross-shard read attach and search parity.
6. `bd-f6jfs.6`: per-shard audit chains and global timeline view.
7. `bd-f6jfs.7`: backup, restore, and side-path parity for shards.
8. `bd-f6jfs.8`: concurrency e2e and throughput benchmark harness.
9. `bd-f6jfs.9`: rollback, off-switch, and fail-closed behavior.
10. `bd-f6jfs.10`: closeout proof matrix and RCH verification aggregation.

Do not skip directly to code that changes the write hot path without the
catalog, migration, rollback, and proof surfaces being explicit.

## Verification Checklist

For the docs/schema bead:

```bash
jq empty docs/schemas/ee.migration.shard_fanout.v1.json
git diff --check -- docs/adr/0040-per-workspace-shard-fanout.md docs/architecture/shard-fanout.md docs/schemas/ee.migration.shard_fanout.v1.json docs/adr/README.md
rg "catalog.db|shards/<workspace_id>.db|EE_SHARD_FANOUT_ENABLED|EE_SHARDS_DIR|shard_attach_failed|cross_shard_write_unsupported" docs/architecture/shard-fanout.md docs/adr/0040-per-workspace-shard-fanout.md
```

For implementation beads, Cargo verification is RCH-only. No local Cargo
fallback is acceptable on this Mac.
