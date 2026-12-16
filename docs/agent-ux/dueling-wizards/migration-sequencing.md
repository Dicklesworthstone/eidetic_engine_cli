# Dueling-Wizards Migration Sequencing

This registry is the human-facing companion to
`tests/fixtures/contracts/dueling_wizards_migration_registry.json`. It is
owned by `bd-1n0np.23.1` and enforced by
`tests/contracts/dueling_wizards_migration_registry.rs`.

The current compiled migration tail in `src/db/mod.rs` is `V137`. The next
planned allocation starts at `V138`. `V094_MEMORY_ATTEMPT_FAMILY` and
`V095_ATTEMPT_FAMILY_LEDGER` are non-initiative attempt-family migrations
(bd-multiplicity-aware-trust-p0u7g), and `V096_MEMORY_SENTINEL_POLARITY` is the
shipped inverse-sentinel migration (bd-wake-on-condition-inverse-sentinel-65uci).
`V097_SESSION_INDEX_GENERATIONS` is the bd-3k1mg forward-only session
generation repair, `V098_MEMORY_SEALS` is the commit-reveal seal sidecar
from bd-sealed-preregistration-memory-b67be,
`V099_MESH_PEER_TRANSPORT_IDENTITY` binds mesh peers to authoritative
LocalAPI observations, `V100_PACK_EVIDENCE_ITEMS` preserves native
imported-evidence identity in pack provenance, and
`V101_ATTEMPT_FAMILY_IMMUTABILITY_REPAIR` closes the shipped ledger's delete
and pointer-rewrite gaps without modifying V095 history.
`V102_RETRIEVAL_AFFINITY_PROJECTION` and `V103_SUGGEST_LINK_CANDIDATE_TYPES`
are the bd-3a1op graph-intelligence projections (retrieval-affinity cursor +
edges; link-proposal/contradiction-review candidate types), and
`V104_MESH_ORIGIN_EVENTS` is the team-confed T2.0 origin stream
(bd-tc-epic-qzk7o.3.1: per-origin append-only chain, body-fetch-only nonce
sidecar, sparse receiver dispositions). The team migrations `V105` through
`V118` add invites, members, member-node bindings, history projections,
posture, join attempts, projects, IdP policy/OIDC/replay protection, body-cache
lifecycle, reconciled projects, removal acknowledgements, and admission
snapshots. `V119_CURATION_GENERATION_TRIGGER_REPAIR` restores the curation
triggers and indexes omitted by V103; `V120_TEAM_JOIN_ATTEMPT_FIRST_SYNC_PHASE`
admits completed first-sync joins; `V121_EVIDENCE_FEEDBACK_TARGETS` admits
typed CASS evidence in feedback events and quarantine. All shipped migrations
after the initiative allocations remain visible under
`nonInitiativeCompiledMigrations`. Every
dueling-wizards schema task must
allocate from the registry before adding a runtime migration, then keep the
runtime `MIGRATIONS` array contiguous. The registry is a plan artifact, not a
substitute for the real migration constants.

The three documentation-only reservations that previously occupied
`V097`-`V099` moved forward to `V098`-`V100` when the runtime session repair
needed the actual next compiled slot, then moved together again to
`V099`-`V101` when the memory-seal sidecar compiled as `V098`, then to
`V101`-`V103` when the mesh transport binding and pack-evidence migrations
compiled as `V099` and `V100`, then to `V102`-`V104` when the forward-only
attempt-family immutability repair compiled as `V101`, then to `V105`-`V107`
when the graph-intelligence projections and the T2.0 origin stream compiled
as `V102`-`V104`, and now to `V138`-`V140` after the team, curation-repair,
evidence-feedback, native pack-reference, evidence-admission-verdict, native
pack-rule, pack-guard trigger, evidence reader-projection, bounded admission
counter, native anti-pattern section, code-anchor source, sentinel-kind,
recorder-links, revalidate-candidate, and session-exclusion migrations compiled
through `V137`.
This preserves their order and ownership without inserting placeholder migrations. Runtime
migration versions cannot skip a reservation: the schema-version watermark
would advance past the hole and make a later migration at that version
permanently unreachable.

The migration number line is shared with non-initiative workstreams:
`V073_ERROR_REPAIR_LINKS` (an extension of the `error_fingerprints` allocation
scope), `V074_JOURNAL_ENTRIES`, `V075_REMEMBER_IDEMPOTENCY_KEYS`,
`V076_MEMORY_ANCHOR_INDEX`, `V077_PRIMER_CACHE`, `V078_PACK_BASELINES`,
`V079_SITUATION_RECORDS` (bd-1tp6p.2.1 persisted situation storage),
`V080_WORKSPACE_GENERATION_FLOOR_REBUILD` (forward-only V071 bootstrap repair),
`V081_AUDIT_LOG_WORKSPACE_TIMELINE_INDEX`, `V082_MEMORY_DEBT_SNAPSHOTS`,
`V083_ERROR_FINGERPRINT_GENERATION_TRIGGERS` (forward-only V072 generation
repair), `V084_PACK_RECORD_PROFILE_DOMAIN` (forward-only canonical pack
profile/check repair), `V085_EVIDENCE_SECURITY_POSTURE` (forward-only
fail-closed evidence admission and provenance-integrity repair),
`V086_RULE_INDEX_GENERATIONS` (forward-only procedural-rule generation
tracking and source-row repair), `V087_EVIDENCE_STORAGE_REBUILD`
(forward-only canonical evidence-table rebuild and generation repair),
`V088_MESH_LANE_GRANT_STATES` (durable exact-peer lane consent with monotonic
grant generations and target-rotation invalidation), and
`V089_MESH_LANE_GRANT_CONFIG_BINDINGS` (forward-only immutable-V088 repair
that binds widened lanes to exact config bytes and invalidates legacy unbound
allows), and the ADR 0086 TC-D7 trust CHECK rebuilds
`V090_MEMORY_PEER_HUMAN_ATTESTED_TRUST`,
`V091_CURATION_PEER_HUMAN_ATTESTED_TRUST`,
`V092_PROCEDURAL_RULE_PEER_HUMAN_ATTESTED_TRUST`, and
`V093_PACK_ITEM_PEER_HUMAN_ATTESTED_TRUST`,
`V094_MEMORY_ATTEMPT_FAMILY`, `V095_ATTEMPT_FAMILY_LEDGER`,
`V096_MEMORY_SENTINEL_POLARITY`, `V097_SESSION_INDEX_GENERATIONS`,
`V098_MEMORY_SEALS`, `V099_MESH_PEER_TRANSPORT_IDENTITY`,
`V100_PACK_EVIDENCE_ITEMS`, and `V101_ATTEMPT_FAMILY_IMMUTABILITY_REPAIR` landed
between the initiative's implemented allocations and the compiled tail.
Implemented allocations therefore record historical fact (two
allocations may share one compiled migration, as the sentinel pair does under
`V069_MEMORY_SENTINELS`), while planned allocations stay strictly contiguous
from `nextPlannedMigration`.

## Policy

The migration plan is forward-only and idempotent. Reversible behavior is
allowed where the existing migration surface supports safe round trips, but
rollback must never be required for ordinary repair. A task that adds durable
or derived storage must also name the backup/export/restore asset class and the
boundary migration coverage path before source work starts.

Do not reuse migration numbers. If the compiled tail moves past `V137`, update
this registry in the same change that adds the runtime migration.

### V085 legacy-evidence remediation

`V085_EVIDENCE_SECURITY_POSTURE` immediately denies pre-migration evidence and
removes its raw upstream references. It does not silently infer trust or
rewrite stored excerpts. An operator can then re-screen legacy rows through the
bounded maintenance job. The current job also recovers eligible imported CASS
evidence and requires `V127_EVIDENCE_ADMISSION_VERDICTS` or newer, so migrate
before either kind of recovery:

```bash
# Apply the fail-closed posture before requesting a rescreen preview.
ee migrate run --workspace . --json

# Preview the next deterministic batch; this never writes evidence or audit rows.
ee job run evidence_rescreen --workspace . --item-limit 500 --dry-run --json

# Apply exactly one preview-sized batch in a transaction.
ee job run evidence_rescreen --workspace . --item-limit 500 --json
```

The item limit bounds decisions and source-row updates, not the reads needed
to count all pending candidates. Counting uses bounded pages and loads reader
projections only for selected rows. If a large workspace exhausts the default
60-second job budget during the read-only preview, increase the time override
for both preview and apply, for example `--time-limit-ms 300000`. Reducing the
item limit alone does not shorten the full count scan. The evidence job's
maximum batch size remains 500 even when another maintenance job permits a
larger item-budget override.

Repeat the apply command while `pendingAfter` is greater than zero. Each
rewritten row gets one redaction-safe `evidence.security_rescreen` audit record;
reruns skip completed rows. Recognized producers are re-screened under the
current policy, supporting evidence remains denied from direct retrieval, and
ambiguous, malformed, instruction-like, or cross-workspace rows remain
quarantined. The report exposes IDs, dispositions, reason codes, and counts,
never the raw excerpt or upstream path.

Imported CASS rows are selected when quarantined or screened under an older
revision, unless either search or pack eligibility is explicitly denied. The
job verifies workspace/session ownership, any attached memory, the stored
security envelope, and the original full-source commitment before applying
current screening. Recovery requires the retained excerpt's hash and byte
length to match that complete-source commitment. Missing commitments,
truncated sources, and sources whose original bytes were redacted cannot be
recovered from the retained excerpt alone; verify the complete original source
through import instead. Tool records and instruction-bearing content that
still fail screening remain unavailable to direct search and packs. Explicitly
withdrawn evidence is never selected for recovery.

An imported row that cannot be recovered has disposition `retained`: its source
row remains unchanged, and apply records an audit receipt bound to that source,
the current policy revision, and its live ownership. Reruns skip an unchanged
refusal so later batches can progress; changed source or ownership is
reconsidered. `selected` counts all evaluated rows, while `updated` counts only
rewritten evidence rows. A receipt-only batch can therefore have
`durableMutation: true` with `updated: 0` and `indexRebuildRequired: false`.
The latter flag describes only that batch. After a nonempty sweep completes,
the job recommends rebuilding the index even when its final batch only
retained rows, because an earlier batch may have recovered searchable evidence.

Applying the job can permanently replace secrets in legacy excerpts with
redaction markers, while the V085 migration itself permanently replaces raw
upstream references. Before migrating or applying the job, create a protected
offline snapshot of the entire workspace `.ee` state if exact byte-for-byte
recovery is required. Stop all writers first and keep the database, WAL, and
shared-memory files together. The normal `ee backup create` artifact is still
recommended for logical source-of-truth recovery, but it is intentionally
redacted and does not preserve raw legacy evidence as an in-place rollback
mechanism.

There is no automatic in-place rollback because restoring the old evidence
would reintroduce the unsafe bytes. If recovery is required, validate the
protected snapshot in an isolated side path and make the restore decision
explicit. After the final applied batch—and after any explicit restore—rebuild
the derived index so stale pre-remediation bytes cannot remain searchable:

```bash
ee index rebuild --workspace . --json
```

`V087_EVIDENCE_STORAGE_REBUILD` materializes the full post-V085 evidence row
shape in one canonical table. It copies every row in deterministic row order,
recreates the evidence indexes and integrity/generation triggers, and advances
the generation of each workspace containing evidence. The migration does not
grant admission or reinterpret legacy provenance; V085-denied rows remain
denied until the explicit bounded rescreen above evaluates them. Because the
table replacement is forward-only, the same protected offline-snapshot posture
applies before migration when byte-for-byte recovery is required.

### V089 immutable-V088 repair

`V088_MESH_LANE_GRANT_STATES` remains byte-for-byte identical to its first
committed definition. `V089_MESH_LANE_GRANT_CONFIG_BINDINGS` performs the
approved-config binding as a new forward-only table rebuild. It accepts the
official 13-column V088 table and the one briefly shipped 19-column physical
shape, copies only the shared V088 columns, and produces one canonical table
with six lane-specific approval-digest columns and cross-column constraints.
The rebuilt target also aligns `peer_id` with the published opaque-ID grammar
`^peer_[A-Za-z0-9._:-]{6,128}$`, including its minimum and maximum lengths;
the runtime target adapter applies the same bound before emitting grant data.

An old `allow` has no trustworthy binding to the current config bytes. V089
therefore converts each such lane to explicit `deny`, clears every approval
digest, advances that row's consent generation once (saturating at SQLite's
integer maximum), and refreshes its update timestamp. Existing `deny`,
`quarantine`, and inherited `NULL` values remain restrictive or inherited as
before. Migration-history validation recognizes only the exact computed
checksum and exact audit label from the accidental rewritten V088; any other
V088 checksum remains migration drift. Rerunning migration is idempotent and
does not rewrite either the V088 history record or already canonical rows.

## Allocations

| Version | Allocation | Status | Bead | Durable scope |
| --- | --- | --- | --- | --- |
| `V066` | `memory_anchors` | implemented | `bd-1n0np.3.2` | Implemented typed anchors for paths, commands, env vars, schemas, degraded codes, dependencies, and config keys. |
| `V067` | `pack_candidate_impressions` | implemented | `bd-1n0np.2.2` | Pack selected/omitted candidate impressions. |
| `V068` | `outcome_evidence_rows` | implemented | `bd-1n0np.2.3` | Derived outcome evidence rows from verification, Beads, commit, and recorder sources. |
| `V069` | `memory_sentinel_specs` | implemented | `bd-1n0np.16.2` | Declarative sentinel specifications attached to memories (landed with the results table in `V069_MEMORY_SENTINELS`). |
| `V069` | `memory_sentinel_results` | implemented | `bd-1n0np.16.2` | Sentinel check results and hashes (same compiled migration as the specs table). |
| `V070` | `typed_memory_kind_sidecar` | implemented | `bd-1n0np.12.1` | Optional validated per-kind memory JSON sidecar fields (landed as `V070_MEMORY_TYPED_FIELDS` on `memories`). |
| `V071` | `workspace_generations` | implemented | `bd-1n0np.8.2` | Monotonic workspace and derived-asset generation state. |
| `V072` | `error_fingerprints` | implemented | `bd-1n0np.4.3` | Error fingerprints plus repair, proof, and outcome links (`error_repair_links` landed separately as `V073_ERROR_REPAIR_LINKS`). |
| `V138` | `attestation_bundles` | not_stored | `bd-1n0np.22.1` | Retired reservation (`bd-5p62d`): canonical `models::attestation::AttestationBundle` and deterministic BLAKE3 hashing landed without a dedicated SQLite table. |
| `V139` | `query_miss_ledger` | not_stored | `bd-1n0np.6.3` | Retired reservation (`bd-5p62d`): redacted `search.miss_recorded` audit entries landed on `audit_log` without a separate `query_miss_ledger` table. |
| `V140` | `source_write_stats` | not_stored | `bd-1n0np.8.5` | Retired reservation (`bd-1n0np.23.2` / `bd-5p62d`): per-source write-stream statistics are computed over the write-owner observation deque without a persisted table. |

`V084_PACK_RECORD_PROFILE_DOMAIN` is covered by the FrankenSQLite regression
`db::tests::v084_pack_profile_rebuild_preserves_parent_children_indexes_and_order`.
It upgrades a populated V083 database, preserves the parent plus all four FK
children and indexes, checks FK/integrity posture and row admission order, and
proves all six canonical profiles plus `contradiction_suppressed` persist.

`V126_TYPED_PACK_AUXILIARY_IDENTITY` extends native foreign keys to
`pack_omissions` and `pack_candidate_impressions`, and binds native pack
references to their source workspace. Its upgrade coverage is
`db::tests::v126_auxiliary_identity_preserves_legacy_rows_order_and_ledger_bytes`.
The existing pack-history backup asset retains the same memory writer fields;
historical pack hashes and compressed or uncompressed replay bytes are unchanged.
Native rule/evidence writers and typed replay remain the coordinated public v3
migration under `bd-vp087`.

`V131_EVIDENCE_ADMISSION_COUNTS` adds transactionally maintained evidence
buckets keyed by workspace, producer and stored eligibility. A separate state
row binds readiness to the candidate predicate and counter policy and records
the total source-row count, including an explicit ready-empty workspace. The
migration backfills existing evidence, and insert/delete/reclassification
triggers maintain the buckets in the authoritative write transaction. Healthy
generation-matched index probes read bounded totals; missing, stale, damaged or
overflowed counters fall back to the authoritative scan. Index rebuild repairs
these derived tables explicitly. Both tables use the `derived_rebuildable` /
`rebuild_on_restore` backup policy, and staged restore rebuilds the index before
publication. Source evidence and admission decisions remain authoritative.
Conflicting SQL inserts invalidate every affected workspace before replacement
can bypass delete triggers. Successful `REPLACE`, `IGNORE`, or `UPSERT` may
therefore use the scan until an explicit rebuild; ordinary append imports keep
their counters current, and an aborted insert rolls back the invalidation.

`V132_PACK_RULE_FAILURE_SECTIONS` permits native learned anti-pattern rules in
the `failures` pack section. It rebuilds the leaf `pack_rule_items` table while
preserving historical rows, rank and identity uniqueness, source foreign keys,
the rule lookup index, and V129's scalar workspace guards. Pack hashes and
stored replay bytes remain unchanged. The existing `pack_history` backup asset
exports and restores both procedural and failure rule rows with their native
RuleId and revision. Upgrade, replay, guard and restore coverage lives in
`db::pack_guard_trigger_tests::v132_rule_failure_sections_preserve_history_guards_and_recovery`.

`V133_MEMORY_CODE_ANCHOR_SOURCES` is additive: it creates
`memory_code_anchor_sources`, which records normalized `path` and `symbol`
anchors per memory under a `blake3:` value hash, with an `explicit` or
`index_rebuild` source and provenance. Anchors live beside memory rows rather
than in them, and insert/delete triggers advance the owning workspace's
generation so cached context sees anchor changes.

`V134_MEMORY_SENTINEL_JSON_VALUE_COMPARE` (GH #90) widens the
`sentinel_kind` check on `memory_sentinel_specs` to admit `json_value_compare`.
SQLite cannot alter a check in place, so it rebuilds both sentinel tables the
way `V096_MEMORY_SENTINEL_POLARITY` did: the child results table references
the specs table, and a bare rename would carry its foreign key to the retired
copy. Every spec and result row is copied unchanged, so stored hashes,
polarity, the polarity-aware uniqueness key and all five indexes survive, and
the retired copies are dropped so the table set does not change. Upgrade
coverage lives in
`db::tests::v134_sentinel_kind_rebuild_preserves_rows_and_admits_json_value_compare`.

`V135_RECORDER_LINKS` adds workspace-owned typed recorder associations
(`recorder_links`) retained independently of immutable event chains and
authenticated by recorded-history backup/restore and workspace shard migration.

`V136_REVALIDATE_CANDIDATE_TYPE` (bd-49mts) rebuilds `curation_candidates` to
admit `revalidate` curation candidates emitted by `freshness_sweep` for drifted
code-anchored memories, preserving all existing candidate rows in `rowid` order,
all 12 secondary indexes, and all 3 workspace-generation triggers. Upgrade
coverage lives in
`db::tests::v136_revalidate_candidate_type_rebuild_preserves_rows_indexes_and_triggers`.

`V137_SESSION_EXCLUSIONS` (GH#101) adds the workspace-scoped `session_exclusions`
table keyed by canonical `(workspace_id, session_id)` plus privacy-safe
`source_identity_hash`, indexed by `(workspace_id, source_identity_hash, status)`
and `(workspace_id, status, session_id)`, with three workspace-generation
triggers and portable backup/recovery coverage (`cass_session_exclusions`).

## Transition Matrix

The manifest's `transitionMatrix` mirrors the allocation table one-for-one.
This is the implementation gate: `implemented` rows must name the compiled
migration constant and stay at or behind the current compiled tail (`V137` at
the time of this registry). `planned` rows must stay ahead of the compiled tail,
name a non-closed `ownerBead` in `.beads/issues.jsonl`, and keep
`migrationConstant`, `boundaryMigrationEvidence`, and
`backupCoverageEvidence` set to `required_before_implemented`. `not_stored` rows
record initiative allocations whose owning bead delivered the capability without
a dedicated SQLite table; they must carry a `scopeRuling` on the allocation and
set `runtimeRule: delivered_without_table` plus `not_applicable_not_stored` on
their migration and backup evidence fields.

The implemented constants currently covered by the registry are
`V066_MEMORY_ANCHORS`, `V067_PACK_CANDIDATE_IMPRESSIONS`,
`V068_OUTCOME_EVIDENCE_ROWS`, `V069_MEMORY_SENTINELS`,
`V070_MEMORY_TYPED_FIELDS`, `V071_WORKSPACE_GENERATIONS`, and
`V072_ERROR_FINGERPRINTS`.

All transition rows use `proofPosture: rch_only_no_local_fallback`. Moving an
allocation from `planned` to `implemented` requires the runtime migration,
boundary migration coverage, backup coverage, and RCH-only proof to land in the
same change.

`scripts/e2e_cross_cutting.sh` statically pins the registry's conservative
posture before runtime proof is available. The shell gate pins the exact
implemented version layout (`V066` through `V072`, with the sentinel pair
sharing `V069`) plus the planned reservations (`V122` through `V124`),
transition rows mirror allocation rows by ID, version, and status, implemented
rows stay at or behind the compiled tail, planned rows stay at or beyond the
next allocation, and backup assets mirror each allocation's asset kind,
allocation ID, owner bead, hash policy, and fail-visible missing-asset policy.

### `V066_MEMORY_ANCHORS` Implemented Shape

The `memory_anchors` allocation is owned by `bd-1n0np.3.2`. Its registry entry
includes a `plannedShape` block that now matches the runtime V066 migration. The
columns are `memory_id`, `anchor_kind`, `anchor_value_hash`,
`redacted_anchor_value`, `confidence`, `source`, `provenance`,
`captured_span_hash`, `freshness_state`, `generation`, `created_at`, and
`updated_at`.

Required indexes are:

- `memory_id_anchor_kind_value_hash_unique`
- `anchor_kind_value_hash_lookup`
- `freshness_state_generation_lookup`

Raw anchor values are not durable public payloads. The storage policy is
`hash_required_raw_value_forbidden`, and mesh export is
`redacted_or_hashed_values_only`. Freshness changes use
`rank_down_only_no_tombstone`, so symbol drift can demote or mark a memory for
revalidation but must not silently remove it. Writes are
`append_or_upsert_by_generation` to keep repeated extraction idempotent and
auditable.

## Coverage Rule

Each allocation must be covered by `scripts/e2e_boundary_migration.sh` and the
Rust migration boundary tests once it moves from `planned` to implemented
runtime code. The allocation must also be included in the backup/export/restore
asset manifest owned by `bd-1n0np.23.2`.

Local Cargo fallback is not valid proof for migration sequencing.
