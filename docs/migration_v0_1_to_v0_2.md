# Migrating from `ee` v0.1 to v0.2 (bd-17c65.11.5 / K5)

## Graph diff completeness

`ee graph diff` now emits `ee.graph.diff.v2`. The historical
`ee.graph.diff.v1` schema remains unchanged and exportable through
`ee schema export`.

Summary counts now describe the full comparison before any detail cap:
community births/deaths can exceed 64, centrality movers can exceed 10,
and `communitiesMatched` includes both changed and unchanged matches.
Clients must use these counters rather than array lengths for totals.

Structural and community detail arrays use `detailCap: 64`; centrality
movers declare `moversCap: 10`. Changed matched-community details are now
bounded too. The report's `truncated` object adds `communitiesMatched`,
`communityBirths`, `communityDeaths`, `communityMembers`, and
`centralityMovers`. Flags are true only when entries are omitted.

Matched communities add full `joinedCount` and `leftCount`, with
`joinedTruncated` and `leftTruncated`. Birth/death endpoints add
`membersTruncated`, while `size` remains their full member count.
`truncated.communityMembers` also covers clipped membership in a community
omitted by the outer cap.

All CLI selectors require distinct snapshots. A missing side or a pair
that resolves to the same snapshot returns the existing low-severity
`graph_diff_snapshot_missing` degradation with a refresh repair, including
explicit identical IDs and `--since` at or after the newest snapshot.

## Daemon resident search response

New daemons advertise and emit `ee.daemon.search.response.v4`. Its strict
`reuseContract` describes the resident resources and the admission boundary:

| Field | Required value |
| --- | --- |
| `daemonProcess` | `long_lived` |
| `defaultSearchEmbedder` | `process_scoped` |
| `searchIndex` | `generation_scoped` |
| `searchIndexAdmission` | `per_request` |
| `searchIndexUncached` | `wal_or_unverified_artifacts` |

The index cache retains bounded immutable readers and their quantized tiers
for an admitted generation. Every request still validates the canonical
workspace and source state. A WAL-bearing or unverifiable vector artifact
uses the uncached canonical reader. This contract describes eligibility for
reuse; it does not assert that every request was a cache hit.

The historical `ee.daemon.search.response.v3` schema remains unchanged and
exportable through `ee schema`. Updated clients negotiate and accept an older
running daemon's exact three-field v3 contract, including
`searchIndex: "per_request"`. A v3 response carrying the v4 fields, or a v4
response carrying only the legacy contract, is rejected. Restart the daemon
after upgrading the binary to use the new resident-resource implementation.
Older clients that support only v3 use their existing local fallback when a
new daemon advertises v4. The request remains
`ee.daemon.search.request.v2`; transport framing, workspace authorization, and
the retrieval-only `ee.daemon.pack_search` method remain unchanged.

Public pack and search JSON attach `data.servingPath`, `data.retrievalPath`,
and nullable `data.fallbackReason`. Pack retrieval served by the daemon with
local assembly/persistence is `hybrid`; rejected or unavailable daemon
execution is `in_process_fallback` with a machine-readable reason. These
delivery diagnostics are outside pack identity and stored prompt content.

The retrieval-only CLI pack route still requires an empty feedback ledger.
When the daemon's early check finds any workspace feedback event, including
a neutral outcome, it refuses before retrieval with method error and
`fallbackReason` `daemon_pack_search_feedback_unsupported`. Cold-model and
storage admission retain their existing error precedence. The CLI uses
canonical local execution and the existing `daemon_search_fallback`
degradation. This avoids
doing remote retrieval that the final feedback-snapshot check would reject;
it does not add daemon pack acceleration for workspaces with feedback. Search
daemon routing remains supported. The pack benchmark's empty-ledger result
must not be presented as evidence for this unsupported state.

## Verified retrieval-tuning application

`ee.shadow.retrieval_tuning_report.v1` keeps its public shape. Promotion now
requires a matching private evaluator receipt and an append-only attestation
in the addressed database. Regenerate older reports with `ee shadow run`;
editing or rehashing a report cannot make it eligible. Default persistence
writes both report files and an audit receipt; `--no-persist` saves none of
them. Promotion rechecks the current evidence, source binding, generation,
policy gates, and effective configuration before applying weights.

Promotion/demotion publish config through a durable intent and an atomic file
replacement, with recovery for an interrupted completion audit. Demotion owns
only `search.lexical_weight`, `search.semantic_weight`, and
`search.graph_weight`: unrelated later edits survive, conflicting manual
weight changes are refused, and unchanged config restores prior bytes exactly.
Legacy promotion audits without source binding and owned-field snapshots are
retained but cannot authorize automatic demotion. No public response schema or
database table migration is introduced by these authority and recovery checks.

## Optional explanation budgets

`runtime.explanation_budget_ms` and `EE_EXPLANATION_BUDGET_MS` opt into a
cooperative cap on optional `why` enrichment and Pack DNA work. Absent or zero
keeps the existing path. Required findings and pack selection are not gated;
omissions and invalid optional environment settings use existing `degraded[]`
entries with repair instructions. No response schema changes. An enabled cap
can change optional detail with timing; if DNA is omitted, the delivered text
and its pack identity both reflect that omission. Replay guidance
preserves the original selection constraints, using the original request when
its options cannot be faithfully expressed as a simple CLI command.

## Global promotion review proposals

`ee memory promote-global` now emits `ee.global_promotion.report.v2`, containing
`ee.global_promotion.plan.v2`. Exact compatible twins continue to reuse their
global memory. When differing text passes the bounded near-duplicate gate,
`plan.detail.action` is `propose_merge`: a pending curation candidate is stored
in the global database, and neither memory content nor a search-index job is
changed. Both original texts are retained in the proposed content. The additive
report fields `mergeCandidateId` and `reviewCommand` are nullable on ordinary
insert/exact-twin paths; the command explicitly routes review to the global
workspace and database. Dry runs compute the same proposal ID without writes.

`executed=true` on a proposal means its review record was persisted, not that
global knowledge was merged. `alreadyPromoted` remains false until an exact
twin exists or that same origin's reviewed merge has already been applied to
the still-current destination. Repeated promotion reuses the candidate,
including a previous rejection, and never resets a review decision. Approved
merges use the existing `curate show`, `curate validate` / `curate accept`, and
`curate apply` workflow. Application rechecks the candidate and complete target
snapshot under the writer transaction; changes to content, trust, type,
lifetime, seal, or structured fields require a fresh proposal.

Applying a global merge records its single-document index job in that same
transaction and publishes to the global store's `indexes/` directory. A failed
publication reports degraded recall while retaining the approved memory and
job. Repeating `curate apply` or promotion after application recovers the same
job without appending content again; ordinary workspace curation routing is
unchanged.

The durable `ee.global_promotion.merge_snapshot.v1` receipt binds origin IDs,
origin content and payload commitments, and the target/proposed-content
commitments. These hashes detect changed inputs; they are not signatures.
Existing `ee.global_promotion.report.v1` audit receipts and capture-start proofs
are retained unchanged. Both historical v1 wire schemas and current v2 schemas
remain available through `ee schema`.

## Production quality ranking and pack identity v6

Search now applies EE's observed recency, confidence, utility, harmful-feedback,
native-rule maturity and scope signals after Frankensearch retrieval. Candidate
collection is bounded and occurs before the final limit, so a stronger candidate
can enter even when the requested limit is one. Original engine scores and
relevance-floor semantics remain available unchanged.

The existing metadata extension map now carries `qualityScoring`, including
the policy digest, measured inputs, explicit observation availability and the
component breakdown. `--explain` adds named quality factors through its existing
factor list. Consumers should use this weighted result order while retaining
`relevanceScore` for its documented engine-domain meaning. An unavailable
signal has a neutral effect and is reported as unobserved.

Configure the eight active `scoring.*` controls through TOML or
`ee config set/get/show`. The parser and mutation path share finite/range
validation. Memory feedback is read from the owning database at the request's
reference time; a future event cannot penalize a historical request.

New pack responses retain `ee.pack.v2` and identify their hash input as
`ee.pack.hash_input.v7`, with `snapshotIdentity.version=7`. The
`qualityScoring` component binds the policy actually used by retrieval; a
direct pack builder without search binds an explicit absence marker. Thus a
policy change can change identity even when selected items remain equal.
Historical pack records, ledger bytes and hashes are not rewritten.

V7 adds `snapshotIdentity.components.storeScopes`. It distinguishes concrete
workspace/global database addresses, their actual workspace bindings, included
tiers and effective self/team membership even when generations, selected items
and prompt text match. Resolvable path aliases and unordered team membership
canonicalize. Only a digest is public; raw paths, workspace IDs and producer
names are not added to the response. Ordinary writes do not change an address.
Relocation changes address identity. Global binding metadata is an observation
before assembly, not proof of its earlier content snapshot or an atomic
multi-store snapshot; immutable content roots remain separate work.

V6 adds `snapshotIdentity.components.effectiveConfig`. It binds effective
candidate/result limits, allowed sections, speed/source/scope policy, visibility,
structured filters, explicit relevance floor, pagination, redaction and sentinel
controls, changed-symbol selectors, and resolved graph/LOD settings. Hybrid
fusion weights come from the retrieval execution or its validated daemon handoff.
Different policies therefore have different identities even when their selected
items and prompt text happen to match. Equivalent defaults, unordered sets,
proportional LOD/fusion weights, and signed zero canonicalize. Persistence paths,
cache observations, timing and audit-ID seeds are not selection policy.

V5 finalizes the actual prompt renderer after backend, analysis and requested
DNA attachment, before persisting or caching its identity. The text digest
binds every delivered byte except the terminal hash-footer value, which uses
the declared `ee.pack.hash.self.v1` placeholder while hashing. JSON may omit
`pack.text`, but Lean Markdown remains bound. Late delivery notices remain in
the envelope and do not change the finalized prompt or stored hash.

The L2 cache key is now `ee.pack.l2_cache_key.v12`, with payload schema
`ee.pack.l2_context_response.v4`. Cache admission verifies finalized text and
recomposes its v7 identity, including `storeScopes`; older entries miss. Retrieval and source
admission run before cache lookup; reuse covers assembly/rendering and binds
the actual quality policy and scored candidate pool. Daemon pack handoffs
with observed feedback trigger fresh retrieval, avoiding stale top-K reuse.
Requested DNA bypasses L2 and uses the held selection snapshot. Historical
`context show` and `pack replay` remain redacted selection projections carrying
their original opaque hashes; they do not reconstruct original prompt bytes.

> **Audience.** Agent-harness authors and integration code consuming
> `ee`'s `--json` output. Human users of the `ee` CLI surface should
> read [`docs/migration-guide.md`](./migration-guide.md) for the
> per-command behavior changes; this document is the **schema and wire
> contract** delta you need to update against.

This guide documents every wire-format change the v0.2 milestone
makes against v0.1. Per AGENTS.md the project does **not** ship a
permanent backward-compatibility shim; agents pinned to v0.1 must
update before consuming a v0.2 binary. Where we offer a one-release
transition window, it is called out explicitly per surface and
gated by an env var so no consumer trips over it accidentally.

The companion test [`tests/migration_v0_2_unit.rs`](../tests/migration_v0_2_unit.rs)
enforces this guide: removing a guide section without retiring the
corresponding v1 surface fails CI, and adding a new v1 string to
`src/` without a guide entry also fails CI.

---

## Schema versions

| Envelope | v0.1 | v0.2 | Status |
|---|---|---|---|
| Response envelope (success path) | `ee.response.v1` | `ee.response.v2` | **Breaking for strict parsers.** Success envelopes now include the v2 schema marker, explicit `success: true`, and response-scoped `degraded[]` semantics. |
| Error envelope | `ee.error.v1` | `ee.error.v2` | **Breaking.** `error.details.recovery[]` added as structured array (F1); `error.nonRecoverable?: bool` added. See [A10](#a10--error-envelope-v1--v2). |
| Pack object inside response | `ee.pack.v1` | `ee.pack.v2` | **Breaking.** See [A1 phase 2](#a1-phase-2--collapse-selectioncertificate--provenancefooter-into-items). |
| Pack replay response | `ee.pack.replay.v1` | `ee.pack.replay.v2` | **Breaking for strict parsers.** Unverified record metadata and denormalized `storedItems` are no longer replay evidence; creator and command fields are hashed in a redaction-safe ledger projection. |
| Pack diff response | `ee.pack.diff.v1` | `ee.pack.diff.v3` | **Breaking for strict parsers.** Integrity-verified comparisons use typed entity identities and include native evidence and revision changes. See [Pack diff](#pack-diff). |
| Support-bundle pack replay summary | `ee.support_bundle.pack_replay_summary.v1` | `ee.support_bundle.pack_replay_summary.v2` | **Breaking for strict parsers.** Unverified metadata becomes `null`, truncation is explicit, and every pack carries an attestation manifest. |
| Context delta response | `ee.context.delta.v1` | `ee.context.delta.v2` | **Breaking for authority-sensitive consumers.** The server-verification marker is now false for caller-created snapshots and true only after central persisted-ledger validation. |
| Model status data object | `ee.model.status.v1` | `ee.model.status.v2` | **Breaking for strict parsers.** `data.reranker` was added and active embedder selection is now explicitly embedding-purpose only. See [N8](#n8--model-status-reranker-posture). |
| Sentinel check data object | `ee.memory_sentinel.check.v1` | `ee.memory_sentinel.check.v2` | **Breaking for strict inner-schema parsers.** Result rows add `polarity`; aggregates add `byPolarity.gate` and `byPolarity.revive`. v1 is no longer emitted. |
| Why sentinel data object | `ee.memory_sentinel.why.v1` | `ee.memory_sentinel.why.v2` | **Breaking for strict inner-schema parsers.** Spec rows move from `ee.memory_sentinel.spec.v1` to `.spec.v2`, add `polarity`, and expose polarity-specific aggregates. v1 is no longer emitted. |
| Hook contract | `ee.hook.context_pack.v1` | `ee.hook.context_pack.v1` | **Unchanged.** E2's filter applies; no field shape changes. |
| Other envelopes (`ee.memory.list.v1`, `ee.rule.list.v1`, `ee.search.v1`, `ee.handoff.capsule.v1`, …) | v1 | v1 | **Unchanged at envelope level.** Some field-level renames; see per-surface sections. |

The v2 response marker makes response-scoped degradation explicit. Agents should
key success parsing on `schema == "ee.response.v2"` and treat `degraded[]` as
runtime evidence that affected the emitted response.

### Sentinel check and why inner schemas

`ee sentinel check --json` and `ee why <memory-id> --include-sentinel --json`
still use the standard `ee.response.v2` envelope. Their nested data markers now
emit only `ee.memory_sentinel.check.v2` and `ee.memory_sentinel.why.v2`.
Check result rows add `polarity: "gate" | "revive"`; why spec rows add the same
field and use `ee.memory_sentinel.spec.v2`. Both containing objects add
`byPolarity.gate` and `byPolarity.revive` aggregates while retaining the total
summary. Consumers must stop accepting the corresponding v1 markers because
the CLI no longer emits them.

These three markers are command-local inner contracts, not standalone public
schema-registry entries: there are no matching files under `docs/schemas/`, no
entries in the schema list/export registry, and no schema-list/export goldens to
update. The emitted contract is pinned directly by `scripts/e2e_sentinels.sh`.
This registry posture is intentional for this slice; promoting an inner marker
to `ee schema export` later requires the normal schema file, registry, golden,
and drift-test changes together.

**Migration tool.** None for the wire change. Databases that predate sentinel
polarity still require the compiled V096 migration before these read surfaces
can load dual-polarity rows.

### Replay, diff, support-summary, and context-delta authority hardening

These four nested surfaces first moved to v2 together because their v1 shapes
could promote denormalized or caller-asserted metadata beyond its authority.
Pack diff subsequently advanced to v3 for typed entity comparison. They keep
their existing envelope families: replay, diff, and context delta use a
`{schema, success, data, ...}` command response, while the support summary is a
standalone artifact. In every case the top-level `schema` is the
surface-specific value listed below rather than `ee.response.v2`.

#### Pack replay

**Before.** `ee.pack.replay.v1` repeated raw `query` and `createdBy` values,
returned the canonical ledger as though it were an export projection, and
included `storedItems` loaded from denormalized `pack_items` rows even when the
ledger was missing or invalid.

**After.** `ee.pack.replay.v2` exposes record metadata only when the stored
ledger passes hash, shape, invariant, and record-binding checks. Its
`data.pack.query` is a redaction record rather than a string; creator and
command surfaces are `createdByHash` and `commandSurfaceHash`; and
`recordMetadataVerified` states whether the remaining fields are authoritative.
The value at `data.replay.ledger` is explicitly a public projection with
`projectionSchema`, `projectionRedacted`, and `sourceLedgerHash`. There is no
`storedItems` fallback. Missing, malformed, oversized, or hash-mismatched
ledgers emit empty selected/omitted arrays plus the corresponding stable
`pack_replay_ledger_*` degradation.

```python
replay = response["data"]
if not replay["pack"]["recordMetadataVerified"]:
    treat_as_diagnostic_only(replay["pack"]["ledgerStatus"])
else:
    query = replay["pack"]["query"].get("redactedText") \
        or replay["pack"]["query"].get("text")
    selected = replay["replay"]["selectedItems"]
```

#### Pack diff

**Before.** `ee.pack.diff.v1` could compare raw record fields or replay-item
strings even when one side lacked a trustworthy ledger.

**After.** `ee.pack.diff.v3` produces item, degradation, and derived-asset
changes only when both ledgers are Available. Otherwise `replayable` is false,
comparison scalars are `null`, collections are empty, and
`likelyCauses` contains `ledger_unavailable_or_untrusted`. Treat
`data.diff.summary.replayable` as the admission gate before consuming any
comparison.

The v3 response also replaces the memory-only identity used by v2. Consumers
must read `entity.kind` and `entity.id` in `added`, `removed`, `changed`, and
`redactionChanges` rather than `memoryId`. Kinds are `memory`, `rule`, and
`evidence_span`; native evidence is compared under its own ID. Identity keys
must include both fields. Collections sort by kind in that order, then by ID.
Item snapshots include `entityRevision` as a BLAKE3 revision or `null` when the
stored ledger has none. Changed rows require `revisionChanged`, including when
the revision is the only difference.

Current ledger admission supports memories and native evidence; the `rule`
identity variant is reserved for the native rule pack migration.

This is a read-side change over verified stored ledgers. It does not rewrite
historical ledgers or pack hashes and does not use live source rows to invent
missing revisions. The historical `ee.pack.diff.v2` schema remains available;
the CLI emits v3.

#### Support-bundle replay summary

**Before.** `ee.support_bundle.pack_replay_summary.v1` could repeat record
metadata without proving its ledger binding and did not distinguish a complete
16-row result from a truncated workspace.

**After.** `ee.support_bundle.pack_replay_summary.v2` loads and validates one
bounded record at a time. Unverified record fields are `null`,
`recordMetadataVerified` is false, and `database.recordUnavailableCount`,
`database.summaryTruncated`, and `database.unsummarizedPackCount` make partial
coverage explicit. Every `packs[]` entry includes an `attestationBundle`
manifest; consumers compare its `bundleHash` and status, never raw evidence.

#### Context delta

**Before.** public callers could construct an `ee.context.delta.v1` snapshot
whose `computedFromServerVerifiedPackRecord` field claimed server authority.

**After.** `ee.context.delta.v2` makes that marker false for ordinary public
snapshots. It becomes true only inside the CLI after an exact workspace/hash
candidate is loaded and its persisted selection ledger passes central
validation. Consumers that require an authoritative base must check the marker
before applying `items.added`, `items.removed`, or `items.modified`.

**Migration tool.** The response changes are read-side only. Existing databases
also need the compiled V084 migration so `pack_records.profile` accepts all six
canonical profiles and `pack_omissions.reason` accepts
`contradiction_suppressed`. V084 rebuilds the parent and its four inbound-FK
tables transactionally while preserving parent insertion order; run
`ee migrate run --workspace .` before expecting grounding, orientation, or
submodular packs to persist.

**Verification.** Replay/diff goldens and focused CLI tests pin the v2 public
projections; context-delta schema tests validate real emitted envelopes; the
V084 populated-V083 upgrade regression in `src/db/mod.rs` proves child rows,
indexes, foreign keys, row ordering, and profile/omission domains survive the
forward migration. `scripts/e2e_boundary_migration.sh` covers the agent-facing
wire boundary; it is not a substitute for the populated-database regression.

---

## Breaking changes by bead

Each section lists the bead ID, the surface affected, a `Before` /
`After` JSON example, the agent-rewrite recipe, and whether
`ee migrate run` is sufficient to handle the data-side of the
migration.

### 1azkt.1 — pack-hash input v2 and `snapshotIdentity` v2

**Bead.** bd-reality-core-convergence-1azkt.1 (ADR 0087).

**Surface.** `data.pack.hash` and `data.pack.snapshotIdentity` on
`ee.pack.v2`. The `ee.pack.v2` schema id does not change; the
snapshot identity carries its own version, which this change bumps.

**What changed.** The pack hash is now built from labeled,
length-delimited components under the input schema
`ee.pack.hash_input.v2`, so every `pack.hash` value changes once. The
hash keeps its `blake3:<64 hex>` shape. `snapshotIdentity` moves from
version 1 to 2, gains `inputSchema`, and exposes the component digests.

```jsonc
// Before
"snapshotIdentity": {
  "version": 1,
  "digest": "blake3:…",
  "numericDomain": "q20.12",
  "componentDigestsAvailableLocally": false
}
// After
"snapshotIdentity": {
  "version": 2,
  "inputSchema": "ee.pack.hash_input.v2",
  "digest": "blake3:…",
  "numericDomain": "q20.12",
  "componentDigestsAvailableLocally": true,
  "components": {
    "request": "blake3:…", "items": "blake3:…", "omitted": "blake3:…",
    "degraded": "blake3:…", "coordination": "blake3:…", "renderedText": "blake3:…"
  }
}
```

**Agent rewrite.** Do not compare a stored `pack.hash` from before this
change with a new one: equal state now hashes differently. Read
`snapshotIdentity.version` (or `inputSchema`) beside the hash and compare
only hashes of the same version. When two v2 hashes differ, compare
`snapshotIdentity.components` field by field to name the component that
differs.

**Data side.** No migration. `pack_records.pack_hash` has no version
column, so rows written before this change hold v1 hashes and cannot be
told apart from v2 rows by the row alone. The L2 pack cache key schema
moved to `ee.pack.l2_cache_key.v7`, so cached v1 responses miss and are
rebuilt rather than replayed.

### N7.1 — Bayesian memory posterior columns and optional backfill

**Bead.** bd-17c65.14.7.2

**Surfaces.** `ee migrate run`, `ee why --json`, memory export/import.

**Before (v0.1).**
```json
{"data":{"confidence":0.8}}
```

Confidence was a scalar. Existing databases did not have
`memories.bayes_alpha` or `memories.bayes_beta`, so strict consumers could
not distinguish high confidence backed by one observation from high
confidence backed by many observations.

**After (v0.2).**
```json
{"data":{"bayesPosterior":{"schema":"ee.bayes.posterior.v1","alpha":1.6,"beta":0.4,"mean":0.8}}}
```

The schema migration adds `bayes_alpha REAL NOT NULL DEFAULT 0.5` and
`bayes_beta REAL NOT NULL DEFAULT 0.5`. `ee why --json` reports
`data.bayesPosterior` when those columns are readable. Export/import keeps
the fields as additive optional memory-record fields.

**Backfill modes.**

- Default `ee migrate run`: leave existing memories at the Jeffreys prior
  `(0.5, 0.5)`.
- `ee migrate run --bayes-backfill-from-utility`: after schema migration,
  inverse-fit legacy confidence into `(alpha, beta)` with total weight `2.0`
  (`0.8 -> alpha=1.6, beta=0.4`).
- `ee migrate run --bayes-backfill-from-feedback-events`: after schema
  migration, replay stored memory feedback events through the Beta-Bernoulli
  update rule.

The two explicit backfill flags are mutually exclusive. Each changed memory
gets a `memory.bayes_posterior_updated` audit row with `backfillSource`
identifying the selected mode. Live `ee outcome` writes use the distinct
`outcome.bayes_update` audit action so operators can separate feedback-driven
posterior changes from migration backfills in `ee audit timeline`.

**Agent rewrite.**
```python
posterior = response["data"].get("bayesPosterior")
if posterior:
    confidence = posterior["mean"]
    evidence = posterior["effectiveSampleSize"]
else:
    confidence = response["data"].get("confidence")
    evidence = None
```

**Migration tool.** Required for v0.1 databases. Use default mode for a clean
prior; choose exactly one explicit backfill flag only when preserving legacy
confidence or replaying feedback events is operationally required.

**Verification.** `tests/bayesian_backfill_unit.rs`,
`tests/bayesian_posterior_update_unit.rs`, and
`tests/why_renders_credible_interval_unit.rs` cover the posterior math,
update rule, and `ee why --json` renderer. CLI parser/help coverage for the
backfill flags lives in `src/cli/mod.rs`.

### N8 — model status reranker posture

**Bead.** bd-17c65.14.8

**Surfaces.** `ee model status --json`.

**Before (v0.1).**
```json
{"data":{"schema":"ee.model.status.v1","active":{"selectedRegistryEntry":null},"registeredCount":1,"availableCount":1}}
```

With a reranker-only registry, strict consumers could see
`availableCount: 1` and incorrectly infer that semantic embedding was
available.

**After (v0.2).**
```json
{"data":{"schema":"ee.model.status.v2","active":{"selectedRegistryEntry":null},"reranker":{"registeredCount":1,"availableCount":1,"availableModelIds":["ms-marco-minilm-l-6-v2"]},"registeredCount":1,"availableCount":1}}
```

Active embedder selection now only considers available entries with
`purpose: "embedding"`. Available reranker entries are reported under
`data.reranker`, and a reranker-only registry emits
`model_registry_no_available_entry` because no embedding model is marked
available.

**Agent rewrite.**
```python
status = response["data"]
active_embedding = status["active"].get("selectedRegistryEntry")
reranker = status.get("reranker", {"availableCount": 0})
```

Consumers that only need embedding posture should keep reading
`data.active`. Consumers that need cross-encoder readiness should read
`data.reranker` and must not treat top-level `availableCount` as
embedding availability.

**Migration tool.** None required — pure read-side schema bump.

**Verification.** `tests/model_status_contract.rs` covers the reranker-only
registry and `tests/smoke.rs` pins `ee.model.status.v2` on the real binary
model-status smoke path.

### D1 — canonical `content` field across list/preview surfaces

**Bead.** bd-17c65.4.1

**Surfaces.** `ee memory list`, `ee rule list`, `ee learn uncertainty`, `ee why`.

**Before (v0.1).**
```json
{"data":{"memories":[{"id":"mem_…","content_preview":"Run cargo fmt…","level":"procedural"}]}}
```

**After (v0.2).**
```json
{"data":{"memories":[{"id":"mem_…","content":"Run cargo fmt…","content_truncated":false,"level":"procedural"}]}}
```

**Agent rewrite.**
```python
# v0.1
preview = response["data"]["memories"][0]["content_preview"]

# v0.2
mem = response["data"]["memories"][0]
content = mem["content"]
if mem.get("content_truncated", False):
    full = subprocess.check_output(["ee", "memory", "show", mem["id"], "--json"])
```

**Migration tool.** Not required — D1 is a read-side rename. No on-disk schema changes.

**Verification.** `tests/contracts/canonical_content_field.rs` asserts every list/preview surface uses `content` + `content_truncated` and that `content_preview` is **gone** as a JSON key in the emitted output.

---

### E1 — `posture` enum replaces `healthy: bool` in doctor + status

**Bead.** bd-17c65.5.1

**Surfaces.** `ee doctor --json`, `ee status --json`.

**Before (v0.1).**
```json
{"data":{"healthy":true,"checks":[…]}}
```

**After (v0.2).**
```json
{"data":{"posture":"ok","healthy":true,"checks":[…]}}
```

The `healthy: bool` field is **kept for the v0.2 transition release** so agents pinned to it do not crash mid-migration. Read `posture` for new code; the mapping is:

| `posture` | implied `healthy` |
|---|---|
| `"ok"` | `true` |
| `"degraded_recoverable"` | `false` (no operator action required) |
| `"blocked"` | `false` (operator action required) |

In v0.3 the `healthy` field is removed; `tests/migration_v0_2_unit.rs::healthy_field_pending_v0_3_removal` tracks the residue (currently 5 emission sites in `src/output/mod.rs`) and flips green once they are cleaned up.

**Agent rewrite.**
```python
# v0.1
if response["data"]["healthy"]:
    proceed()

# v0.2 (preferred; v0.3 enforced)
match response["data"]["posture"]:
    case "ok": proceed()
    case "degraded_recoverable": warn_and_proceed()
    case "blocked": abort_with_repair_hint(response["data"].get("repair"))
```

**Migration tool.** None required — pure read-side.

---

### E2 — conditional banner emission for `degraded[]`

**Bead.** bd-17c65.5.2

**Surfaces.** Every command that emits `data.degraded[]` (most prominently `ee context`).

**Before (v0.1).** `data.degraded[]` always populated with every build-time gap and workspace-state condition, plus a meta `degraded_context` summary code. Agents trained to ignore the banner because it always fired.

```json
{"data":{"degraded":[
  {"code":"degraded_context","message":"2 degraded context signals present"},
  {"code":"graph_snapshot_unimplemented","message":"…"},
  {"code":"search_index_stale","message":"…"}
]}}
```

**After (v0.2).** `data.degraded[]` filters out non-affecting signals by default — only entries whose category is `AffectsThisResponse` survive. The meta `degraded_context` code is **deleted**. Agents seeing `degraded: []` can infer the response was unaffected by any degradation.

```json
{"data":{"degraded":[]}}
```

When a signal **does** affect the current response, it surfaces as before:
```json
{"data":{"degraded":[{"code":"no_relevant_results","severity":"medium","message":"…"}]}}
```

**Verbose mode.** Pass `--include-non-affecting-degradations` for the pre-E2 verbose behavior:
```bash
ee context "prepare release" --workspace . --include-non-affecting-degradations=true --json
```

**Agent rewrite.**
```python
# v0.1
# Ignore degraded[] because it's always non-empty.

# v0.2
for d in response["data"].get("degraded", []):
    # Every entry here affects the current response; do not ignore.
    handle_repair(d.get("repair"), d["code"])
```

**Migration tool.** None — pure read-side filter.

**Verification.** `tests/diagnostics_banner_categorization_unit.rs`, `tests/diagnostics_banner_emission_unit.rs`, `tests/diagnostics_banner_aliasing_unit.rs` (16 tests total), plus `scripts/e2e_overhaul/diagnostics_honesty.sh epic_E_banner_emission`.

---

### E3 — `graph_snapshot` → `graphCompute` + `graphSnapshotArtifact`

**Bead.** bd-17c65.5.3

**Surfaces.** `ee status --json`.

**Before (v0.1).**
```json
{"data":{"status":{"graph_snapshot":{"status":"unimplemented","message":"…"}}}}
```

**After (v0.2).** Two separate concerns get their own fields.
```json
{"data":{
  "graphCompute":{"status":"available","liveComputeSupported":true},
  "graphSnapshotArtifact":{"status":"empty","memoryGraph":{"edgeCount":0,"availability":"live_compute_available"}}
}}
```

**Agent rewrite.** Read `status.graphCompute.status` for "can I run an on-demand algorithm" and `status.graphSnapshotArtifact.status` for "is there a persisted snapshot".

**Migration tool.** None — pure read-side rename.

---

### A1 phase 2 — collapse selection audit arrays + `provenanceFooter` into `items[]`

**Bead.** bd-17c65.1.1 (A1) phase 2 (commit bd-2pe1z).

**Surfaces.** `ee context --json`, `ee pack build --json`.

**Before (v0.1).** Three parallel arrays carried per-item data:
- `data.pack.items[]` — basic fields
- `data.pack.selectionCertificate.selected_items[]` — feasibility, marginal gain
- `data.pack.selectionCertificate.steps[]` — selection trace
- `data.pack.provenanceFooter.entries[]` — provenance schemes per rank

An agent reading `items[i]` had to chase three more arrays by rank. The
v0.2 canonical audit path is `data.pack.selectionAudit`; the legacy
`selectionCertificate` name is available only when explicitly requested during
the transition window.

**After (v0.2).** Each `pack.items[i]` carries the union of fields (rank, memoryId, section, content, estimatedTokens, scores, marginalGain, objectiveValue, feasibility, sourceIndex, provenance). The legacy arrays are **dropped**.

```json
{"data":{"pack":{
  "items":[{
    "rank":1,
    "memoryId":"mem_…",
    "section":"procedural_rules",
    "content":"…",
    "estimatedTokens":42,
    "scores":{"relevance":0.85,"utility":0.7,"marginalGain":0.12},
    "feasibility":"selected",
    "sourceIndex":0,
    "provenance":[{"scheme":"ee-mem","uri":"ee-mem://mem_…"}]
  }],
  "selectionAudit":{
    "algorithmId":"mmr_with_coverage_fill_v1",
    "algorithmDescription":"Two-pass MMR with coverage fill"
  },
  "provenanceFooter":{"memoryCount":1,"sourceCount":1,"schemes":["ee-mem"]}
}}}
```

`selectionAudit` is retained as a top-level field carrying `algorithmId` + `algorithmDescription`. Its sub-arrays are gone. `provenanceFooter` is retained as a summary; its `entries[]` array is gone.

**Agent rewrite.**
```python
# v0.1
selected = response["data"]["pack"]["selectionCertificate"]["selected_items"]
gain_by_rank = {s["rank"]: s["marginalGain"] for s in selected}
prov_by_rank = {p["rank"]: p["provenance"]
                for p in response["data"]["pack"]["provenanceFooter"]["entries"]}

# v0.2
for item in response["data"]["pack"]["items"]:
    rank = item["rank"]
    gain = item.get("scores", {}).get("marginalGain")
    prov = item.get("provenance", [])
    feasibility = item.get("feasibility")
```

**Migration tool.** None — pure read-side restructure.

---

### A4 — `pack.text` rendered Markdown body inline

**Bead.** bd-17c65.1.4

**Surfaces.** `ee context --json`.

**Before (v0.1).** Agents had to parse `items[]` to build a prompt fragment, or run `ee context --format markdown` separately.

**After (v0.2).** `data.pack.text` carries the rendered Markdown body that an agent prepends directly to its LLM prompt.

**Agent rewrite.** Use `pack.text` first, fall back to building from `items[]` if absent for forward-compat. See `scripts/agent_consume_pack.py` for a 42-SLoC reference consumer.

**Opt out.** Pass `--no-rendered-text` to suppress `pack.text` emission.

**Migration tool.** None — pure read-side addition.

---

### A10 — error envelope `ee.error.v1` → `ee.error.v2`

**Bead.** bd-17c65.4.7

**Surfaces.** Every command that emits an error envelope.

**Before (v0.1).**
```json
{"schema":"ee.error.v1","error":{"code":"search_index_stale","message":"…","repair":"ee index rebuild --workspace ."}}
```

**After (v0.2).**
```json
{"schema":"ee.error.v2","error":{
  "code":"search_index_stale",
  "message":"…",
  "severity":"medium",
  "repair":"ee index rebuild --workspace .",
  "details":{
    "recovery":[
      {
        "priority":1,
        "kind":"command",
        "rationale":"Rebuild the derived search index from the database.",
        "riskClass":"idempotent_refresh",
        "requiresHumanApproval":false,
        "mutatesExternalState":false,
        "mutatesTrackerState":false,
        "privacyClass":"bounded_command_no_raw_state",
        "command":"ee index rebuild --workspace ."
      },
      {
        "priority":2,
        "kind":"env",
        "rationale":"Select the intended existing index directory.",
        "riskClass":"read_only_probe",
        "requiresHumanApproval":false,
        "mutatesExternalState":false,
        "mutatesTrackerState":false,
        "privacyClass":"metadata_only",
        "envName":"EE_INDEX_DIR",
        "valueHint":"<absolute path>"
      }
    ]
  },
  "nonRecoverable":false
}}
```

**Agent rewrite.**
```python
# v0.1
human_action = parse_freeform(response["error"].get("repair", ""))

# v0.2
recovery_actions = sorted(response["error"]["details"].get("recovery", []),
                          key=lambda r: r["priority"])
for action in recovery_actions:
    if action["kind"] == "command":
        run(action["command"])
        break
    elif action["kind"] == "env":
        print(f'Set {action["envName"]} to a value matching {action["valueHint"]}')
```

**Forward-compat.** A v0.1 consumer that ignores unknown fields keeps working against v0.2 because the recovery struct goes into `details`. A v0.1 consumer with `additionalProperties: false` in its own JSON Schema breaks; update the consumer's schema first.

---

### B1 — relevance floor + `no_relevant_results` degraded entry

**Bead.** bd-17c65.2.1

**Surfaces.** `ee search --json`, `ee context --json`.

**Before (v0.1).** Search returned every hit regardless of score. Agents saw long noise tails.

**After (v0.2).** A default relevance floor (0.05 for single-arm sources, 0.005 for hybrid/RRF — see bd-n22a4) drops below-floor hits. When every hit was below floor:
```json
{"data":{"results":[],"degraded":[
  {"code":"no_relevant_results","severity":"medium",
   "message":"All N candidates scored below floor 0.0500. Top candidate scored 0.0123.",
   "repair":"Lower --relevance-floor, rephrase the query, or check `ee status` for stale indexes."}
]}}
```

**Agent rewrite.** Treat empty `results[]` + `no_relevant_results` in `degraded[]` as "no signal" — distinct from "no memories in the workspace". Optionally retry with `--relevance-floor 0`.

**Migration tool.** None — read-side semantic change.

---

### C1 + C3 — secret detector + tag validator overhaul

**Beads.** bd-17c65.3.1 (C1), bd-17c65.3.3 (C3).

**Surfaces.** `ee remember` content rejection, tag validation.

**Before (v0.1).**
- Secret detector: substring keyword match. Memories *mentioning* "secret", "token", "password" in English were rejected.
- Tag validator: `^[a-z0-9-]+$` — no dots, no underscores, no Unicode.

**After (v0.2).**
- Secret detector: **value-shape match.** Recognizes actual API key patterns (sk-…, AKIA…, ghp_…, BEGIN PRIVATE KEY) by their structural shape, not by keyword. English text mentioning "the secret detector" works fine.
- Tag validator: `^[a-zA-Z0-9._:-]+$` after NFC normalization. Dots (`v0.1.0`), underscores (`policy_release`), Unicode (`café`) all accepted.

**Agent rewrite.** Many memories that were rejected by v0.1 now land cleanly. No agent-side change needed; just retry the rejected ones.

**Migration tool.** None — read-side semantic change.

---

### F1 — structured `error.details.recovery[]` actions

**Bead.** bd-17c65.6.1

Already covered as part of [A10](#a10--error-envelope-v1--v2). The recovery struct is the v2 error envelope's signature addition.

---

### H1 — spec-minimal Markdown escape policy

**Bead.** bd-17c65.8.1

**Surfaces.** `ee context --format markdown`, every renderer that escapes string content into Markdown.

**Before (v0.1).** Aggressive escaping. `v0.2.0` rendered as `v0\.2\.0`. `policy.detector.value` rendered as `policy\.detector\.value`. Output looked like noisy code.

**After (v0.2).** Spec-minimal escaping per CommonMark — only characters that would actually produce different rendered output get escaped:
- `## Heading` at line start → `\## Heading` (escaped)
- `# include` mid-line → unescaped (not an ATX heading)
- `v0.2.0` → unescaped (dot after digit mid-line is not a list marker)
- `policy.detector.value` → unescaped (intra-word dot)
- `mem_01HQ3K5Z` → unescaped (intra-word underscore)

**Agent rewrite.** None required if you strip Markdown formatting on the consumer side. Markdown-rendering consumers see cleaner prose now.

**Migration tool.** None — read-side change.

---

## Schema version cross-reference

| Old schema | New schema | Coverage |
|---|---|---|
| `ee.response.v1` | `ee.response.v2` | success envelope contract |
| `ee.error.v1` | `ee.error.v2` | A10 |
| `ee.pack.v1` (inside data.pack) | `ee.pack.v2` | A1 phase 2, A4 |
| `ee.pack.replay.v1` | `ee.pack.replay.v2` | replay authority and redaction projection |
| `ee.pack.diff.v1`, `ee.pack.diff.v2` | `ee.pack.diff.v3` | integrity-gated comparison with typed entity identity and revision changes |
| `ee.support_bundle.pack_replay_summary.v1` | `ee.support_bundle.pack_replay_summary.v2` | bounded verified summaries and attestation manifests |
| `ee.context.delta.v1` | `ee.context.delta.v2` | truthful persisted-record authority marker |
| `ee.memory_sentinel.check.v1` | `ee.memory_sentinel.check.v2` | polarity on result rows plus `byPolarity` aggregates |
| `ee.memory_sentinel.why.v1` | `ee.memory_sentinel.why.v2` | polarity on `.spec.v2` rows plus `byPolarity` aggregates |
| `ee.memory_sentinel.spec.v1` (inside why sentinel data) | `ee.memory_sentinel.spec.v2` | explicit `polarity` |
| `ee.eval.report.v1` (inside eval run data.report) | `ee.eval.report.v2` | verbatim/paraphrase split: `metrics.verbatim_queries`, `verbatim_share`, `paraphrase_queries`, `paraphrase_mean_precision_at_1`, and `per_query[].verbatim` (1azkt.11.1) |
| `ee.hook.context_pack.v1` | `ee.hook.context_pack.v1` (unchanged) | — |

---

## Env vars

`EE_CASS_BINARY` was honored in v0.1 but undocumented. Now in [`docs/env_vars.md`](./env_vars.md). The full env var registry ships at v0.2; see K4 (bd-17c65.11.4) for the canonical list.

---

## Things that did **NOT** change

- `data.success` field on the envelope stays a bool.
- Memory `id` format (`mem_<26-char-ULID>`) is unchanged.
- Workspace identity tuple is unchanged.
- Audit log row shape is unchanged.
- `--format` accepted values (`json | markdown | toon | jsonl | compact | hook | mermaid | human`) are unchanged. H1 + H2 change the Markdown content, not the format list.

---

## Test coverage

- [`tests/migration_v0_2_unit.rs`](../tests/migration_v0_2_unit.rs) — CI enforcement: forbidden-list residue check, guide structure check, CHANGELOG cross-reference, forbidden-list duplicate check.
- [`tests/contracts/canonical_content_field.rs`](../tests/contracts/canonical_content_field.rs) — D1.
- [`tests/diagnostics_banner_categorization_unit.rs`](../tests/diagnostics_banner_categorization_unit.rs), [`tests/diagnostics_banner_emission_unit.rs`](../tests/diagnostics_banner_emission_unit.rs), [`tests/diagnostics_banner_aliasing_unit.rs`](../tests/diagnostics_banner_aliasing_unit.rs) — E2.
- [`tests/contracts/schema_canonical_fields.rs`](../tests/contracts/schema_canonical_fields.rs) — D4 schema-drift gate.
- [`tests/contracts/retrieval_field_naming.rs`](../tests/contracts/retrieval_field_naming.rs) — retrieval JSON style.
- [`tests/contracts/schema_drift.rs`](../tests/contracts/schema_drift.rs) and the
  v2 files under [`docs/schemas/`](./schemas/) — public replay, diff, support-summary,
  and context-delta registration/export closure.
- [`scripts/e2e_sentinels.sh`](../scripts/e2e_sentinels.sh) — command-local
  sentinel check/why v2 inner markers, polarity rows, and aggregates. These
  inner markers are deliberately outside the schema list/export registry.
- `src/db/mod.rs::v084_pack_profile_rebuild_preserves_parent_children_indexes_and_order`
  — populated V083 database preservation through the V084 parent/FK rebuild.

---

## Reporting issues

If a migration step in this guide doesn't match your observed behavior on a v0.2 binary, the gap is either (a) a bug in the implementation, (b) a stale section in this guide, or (c) a bead that closed without purging its v1 string from `src/`. File a follow-up bead referencing this section by anchor; the migration test points at this document so the guide-versus-impl drift is detectable in CI.
