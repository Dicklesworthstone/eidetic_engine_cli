# Graph Snapshot Lifecycle

This document is the lifecycle contract for graph-derived snapshots. The source
of truth remains FrankenSQLite. Graph snapshots are derived assets that can be
rebuilt from memory, link, evidence, and revision rows.

## Current Anchors

- `graph_snapshots` was introduced in migration V015 and expanded by V045 for
  typed graph families.
- `GraphSnapshotType` currently supports:
  - `memory_links`
  - `session_graph`
  - `procedure_graph`
  - `evidence_graph`
  - `composite`
  - `causal_evidence`
  - `revision_dag`
  - `rule_provenance`
  - `contradiction_subgraph`
  - `retrieval_affinity`
- `GraphSnapshotStatus` currently supports `valid`, `stale`, `invalid`, and
  `archived`.
- `refresh_graph_snapshot` currently persists `memory_links` centrality
  snapshots and uses the advisory-lock table before durable writes.
- `ee status --json` reports the `memory_links` snapshot as the
  `graph_snapshot_artifact` derived asset.
- `ee graph export` can export persisted graph snapshots by ID or latest
  snapshot type.

## Snapshot Families

Snapshot pruning supports the first five families below. Retrieval affinity
uses a separate projection and refresh job.

| Family | Stored type | Refresh trigger | Primary consumers |
| --- | --- | --- | --- |
| Memory links | `memory_links` | Every memory link write and explicit refresh | status, context graph enrichment, graph export |
| Causal evidence | `causal_evidence` | Every causal evidence insert | causal why, causal bottlenecks, lab replay |
| Revision DAG | `revision_dag` | Every memory edit or `logical_id` change | impact analysis, dominance frontiers |
| Rule provenance | `rule_provenance` | Nightly maintenance and explicit refresh | load-bearing memory badges |
| Contradiction subgraph | `contradiction_subgraph` | Every `contradicts` memory-link insert | structural health and contradiction clusters |
| Retrieval affinity | `retrieval_affinity` | `retrieval_affinity_refresh` steward job (cursor over pack ledger + search audits) | `ee graph suggest-links` and diagnostics ONLY — never live ranking (ADR 0066 hard rule, test-pinned) |

The older `session_graph`, `procedure_graph`, `evidence_graph`, and `composite`
types remain valid schema values, but they are not part of the first
graph-accretion lifecycle gate unless a later bead gives them a concrete
builder and consumer.

## Status Transitions

Snapshot status is per `(workspace_id, graph_type)`.

1. A successful durable refresh inserts a new `valid` snapshot.
2. Prior `valid` snapshots for the same `(workspace_id, graph_type)` become
   `archived` in the same transaction as the new insert.
3. A refresh precondition failure does not archive the prior valid snapshot.
   It reports a degraded code and leaves the last usable snapshot in place.
4. A validator can mark a snapshot `invalid` when its metrics JSON is malformed,
   its content hash does not match, or its schema is unsupported.
5. A stale detector can mark a snapshot `stale` when the source generation has
   advanced but a replacement has not been persisted yet.
6. `archived` and `invalid` snapshots are never selected as the latest usable
   snapshot for runtime features.

For the four typed operational families, a source that becomes empty replaces an
existing snapshot with an explicit empty snapshot through the same transaction.
The previous snapshot is archived and its algorithm results are evicted.
Initially empty sources remain report-only. A preview, memory-budget refusal, or
source-decoding error preserves the previous snapshot. Export accepts empty
typed snapshots only when their known schema, family, centrality marker, and
both copies of the empty topology agree.

## Eviction Policy

Archived snapshots are bounded derived data.

- Retention target: keep archived snapshots for 7 days.
- On-demand command: `ee maintenance graph-snapshot-prune --workspace . --graph causal_evidence --json`.
- The `--graph` selector accepts one of `memory_links`, `causal_evidence`,
  `revision_dag`, `rule_provenance`, or `contradiction_subgraph`. Omitting it
  preserves the `memory_links` default.
- Equivalent job routes are `ee maintenance run --job graph_snapshot_prune --graph causal_evidence --json`
  and `ee job run graph_snapshot_prune --graph causal_evidence --json`.
- `--graph` is rejected for other maintenance jobs. Unsupported families,
  retrieval affinity, and `all` are rejected before store access.
- Each run covers one workspace and one family. `--item-limit` bounds the
  eligible rows in a batch. The default and maximum are 10,000. Larger
  requests fail before the store, locks or job history are opened. The
  database may examine more rows to skip malformed timestamps.
- Dry-run mode reports candidate counts and bytes without deleting rows,
  acquiring advisory or workspace maintenance locks, or writing job history.
- Durable mode removes only archived rows whose RFC 3339 creation instants
  precede the seven-day cutoff. Equality and invalid dates are retained.
  The writer rechecks the selected batch in its transaction and stops if
  the selection changes or the job loses its budget.
- Durable mode must never remove `valid`, `stale`, or `invalid` rows.
- The source rows that built the snapshot are never deleted by snapshot pruning.

A zero-candidate result is a successful prune no-op. It does not assert that the
source graph is empty or that refresh succeeded. Preview results describe the
candidate set at the time of the read; a later durable run evaluates eligibility
again under its locks.

The prune command is intentionally separate from `cache_pruning`. General cache
cleanup can call the same implementation later, but the graph snapshot policy
needs its own JSON surface and tests because it carries graph-specific safety
rules.

## Locking Policy

Refresh and prune use advisory locks. The lock scope is the graph type, not the
whole workspace.

Canonical lock IDs:

| Operation | Resource type | Resource ID |
| --- | --- | --- |
| Refresh `memory_links` | `graph_snapshot` | `<workspace_id>:memory_links` |
| Refresh `causal_evidence` | `graph_snapshot` | `<workspace_id>:causal_evidence` |
| Refresh `revision_dag` | `graph_snapshot` | `<workspace_id>:revision_dag` |
| Refresh `rule_provenance` | `graph_snapshot` | `<workspace_id>:rule_provenance` |
| Refresh `contradiction_subgraph` | `graph_snapshot` | `<workspace_id>:contradiction_subgraph` |
| Prune archived rows | `graph_snapshot_prune` | `<workspace_id>:<graph_type>` |
| Refresh retrieval affinity | `retrieval_affinity_refresh` | standard job ledger/budget discipline |

Rules:

- Two refreshes of the same graph type serialize.
- Refreshes of different graph types may run in parallel.
- Pruning a graph type conflicts with refresh for the same graph type.
- The TTL is 300 seconds.
- Lock acquisition failure must surface a typed degraded code, not a panic or
  silent no-op.
- Dry-run prune reports stay read-only and do not write advisory-lock rows;
  durable prune acquires the prune lock and the matching refresh lock before
  listing or deleting candidates.

The refresh implementation uses these per-type `graph_snapshot` lock IDs, so
different graph families can refresh independently while same-type writers stay
serialized. Graph snapshot pruning bypasses the generic CLI workspace maintenance
lock and uses its two family-scoped advisory locks. Database writes remain
subject to the ordinary database writer fence. Other maintenance jobs retain
their existing workspace lock.

## Memory And Disk Budgets

Runtime admission defaults to 250 MiB for a snapshot and 100 MiB per
algorithm. The storage test measures a different quantity. It limits stored
`metrics_json` to 50 MiB per family and 250 MiB across all five families.

## Retrieval affinity: rebuilding a derived projection

The `retrieval_affinity` family is **derived and rebuildable**. It is not a
source of truth, and nothing durable is lost by discarding it.

Storage (created by migration `retrieval_affinity_projection`):

- `retrieval_affinity_accumulation` — decayed co-selection counts per
  canonical memory pair.
- `retrieval_affinity_cursor` — one row per workspace holding
  `(pack_ledger_rowid, search_audit_rowid)`, the high-water marks of the rows
  already folded into the accumulation.

The `retrieval_affinity_refresh` steward job advances that cursor over the pack
ledger and search audits, so the projection is reconstructible by replaying
those rows. **To force a full rebuild, reset the workspace's cursor row** and
let the refresh job run again; it re-accumulates from the beginning of the
retained ledger. Note the rebuild is bounded by ledger retention — pruned
ledger rows cannot be replayed, so a rebuilt projection reflects the retained
window rather than all history.

**Blast radius of dropping it is deliberately small.** A cold or missing
projection degrades `ee graph suggest-links` only: the report omits the
`affinity` signal, sets `affinityCold`, and emits `retrieval_affinity_cold`.
It never affects live ranking — that is an ADR 0066 hard rule, pinned by
`retrieval_affinity_is_not_a_search_scoring_input`. So resetting the cursor is
a safe operation whose worst case is temporarily weaker link suggestions.

Required behavior:

- Workspaces below 10k memories may cache graph objects during a foreground
  command when the budget estimate fits.
- Workspaces at or above 10k memories should prefer rebuild-each-time mode for
  large graph objects unless an explicit background cache exists.
- A large graph that cannot fit the budget must produce a degraded code such as
  `graph.large_graph` while preserving lexical and direct database behavior.
- Snapshot metrics JSON should store only the topology and computed fields
  needed by consumers. It must not duplicate source-of-truth row bodies.

The storage-footprint contract for this bead is:

- A deterministic 5k-memory fixture persists all five operational snapshot
  families.
- Total `graph_snapshots.metrics_json` bytes for the fixture stay within 250 MiB.
- The test reports per-family byte counts so regressions are actionable.

## Refresh Cadence

Refresh cadence is event-triggered unless the family is explicitly background
only.

| Family | Foreground write behavior | Background behavior |
| --- | --- | --- |
| `memory_links` | Refresh after a memory-link write when graph features are enabled | Can be rebuilt by centrality refresh |
| `causal_evidence` | Refresh after causal evidence insert | Can be rebuilt by maintenance |
| `revision_dag` | Refresh after memory edit or `logical_id` change | Can be rebuilt by maintenance |
| `rule_provenance` | Mark stale on rule/source mutation | Nightly refresh plus explicit graph refresh |
| `contradiction_subgraph` | Refresh after `contradicts` link insert | Can be rebuilt by maintenance |

When a foreground refresh would exceed its budget, the command should mark the
snapshot family stale and emit a recoverable degraded entry that points to the
explicit refresh command.

## JSON Surface Requirements

Every command that mutates or inspects graph snapshots must follow the response
envelope contract:

- JSON goes to stdout.
- Human diagnostics go to stderr.
- `degraded[]` is populated only when the current response is affected.
- `repair` points to a concrete command.
- Stable fields are ordered deterministically.

The CLI returns the prune report at `.data.results[0].details` in the
maintenance response. This example shows a preview with no candidates.

```json
{
  "schema": "ee.graph.snapshot_prune.v1",
  "command": "maintenance graph-snapshot-prune",
  "workspaceId": "wsp_...",
  "graphType": "memory_links",
  "dryRun": true,
  "retentionDays": 7,
  "cutoffTimestamp": "2026-05-08T00:00:00Z",
  "candidateCount": 0,
  "prunedCount": 0,
  "candidateBytes": 0,
  "prunedBytes": 0,
  "oldestRetainedAt": null,
  "candidates": [],
  "lock": {
    "resourceType": "graph_snapshot_prune",
    "resourceId": "wsp_...:memory_links",
    "ttlSeconds": 300,
    "acquired": false,
    "holderId": null
  },
  "degraded": []
}
```

## Worked Refresh Example

A memory-link write can mark graph context stale until a refresh produces a new
valid snapshot. An agent should treat the stale signal as a graph-explanation
gap, not as a storage failure.

```bash
ee remember "RCH verification must stay remote-only." --workspace . --json
ee memory link mem_a mem_b --relation supports --workspace . --json
ee pack "verify release" --workspace . --explain --json
```

Expected behavior:

```json
{
  "schema": "ee.response.v2",
  "success": true,
  "data": {
    "pack": {
      "packDna": {
        "schema": "ee.context.pack_dna.v1",
        "degraded": [
          {
            "code": "graph_snapshot_stale",
            "repair": "ee graph snapshot refresh --workspace . --json"
          }
        ]
      }
    }
  },
  "degraded": []
}
```

Agent interpretation: use the context pack, but do not cite Pack DNA as complete
until the graph snapshot is refreshed.

## Worked Prune Example

Snapshot pruning is safe only for archived derived rows. Agents should start
with dry-run mode and inspect counts before allowing a durable maintenance run:

```bash
ee maintenance graph-snapshot-prune --workspace . --dry-run --json |
  jq '.data.results[0].details | {schema, graphType, dryRun, candidateCount, prunedCount, candidateBytes, prunedBytes}'
```

Example output for a batch of twelve eligible snapshots

```json
{
  "schema": "ee.graph.snapshot_prune.v1",
  "graphType": "memory_links",
  "dryRun": true,
  "candidateCount": 12,
  "prunedCount": 0,
  "candidateBytes": 4096,
  "prunedBytes": 0
}
```

If a prune fails, the job retry command requests a fresh preview. It preserves
the selected graph family and explicit item and time limits. Inspect the
candidate set before choosing to run a durable prune.

## Lifecycle tests

| Behavior | Where to look |
| --- | --- |
| Family selection, safe retries, job history and preview side effects | `graph_snapshot_prune_` tests in `src/cli/mod.rs` |
| Family isolation, refresh lock conflicts, bounded batches and cancellation | `src/steward/mod.rs` |
| Cutoff equality, invalid timestamps, transaction rechecks and retained rows | `graph_snapshot_prune_only_removes_old_archived_same_type_rows` in `src/db/mod.rs` |
| Empty replacements, failed refresh and eviction | `typed_graph_snapshot_` tests in `src/graph/mod.rs` |
| Preview and durable report fields | [Prune schema](../schemas/ee.graph.snapshot_prune.v1.json) and `graph_snapshot_prune_schema_documents_archived_row_safety` |

`graph_snapshot_storage_footprint_5k_fixture_stays_under_budget` uses the
production graph builders on deterministic inputs, including synthetic
centrality scores. It reads each stored payload back, checks node and edge
counts and measures the serialized bytes. Peak runtime memory and live
centrality computation require separate measurements.

## Non-Goals

- Snapshot pruning does not delete memories, links, evidence, revisions, packs,
  or source databases.
- Snapshot pruning does not vacuum SQLite by itself.
- Snapshot refresh does not make graph analytics a prerequisite for search,
  context, or why. Graph features must degrade while core retrieval keeps
  working.
- The first lifecycle gate does not require a daemon. The CLI path must work on
  demand.
