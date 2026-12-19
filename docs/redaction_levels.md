# Redaction levels (`--redaction <level>`)

> **What this file is:** the canonical specification of `ee`'s
> `--redaction <level>` flag — the level vocabulary, per-level behavior
> matrix, per-surface defaults, and the round-trip symmetry property.
>
> **Bead:** [`bd-17c65.11.6`](../README.md) (K6 — Documentation epic).
> Composes with [B10 / `bd-17c65.2.9`](../README.md) (output-time
> snippet redaction) and the per-subsystem redaction helpers in
> `src/core/support_bundle.rs`, `src/core/swarm_brief.rs`,
> `src/core/lab.rs`, and `src/core/task_frame.rs`.
>
> **How to use this file:** as the SINGLE source of truth for level
> semantics. The unit/e2e test matrix at
> `tests/redaction_levels_unit.rs` (and the per-surface integration
> tests) MUST agree with the table below. The doc-consistency gate at
> `tests/redaction_levels_doc_consistency_test.rs` asserts the level
> enum, ordering, and per-surface default declarations are present
> here in canonical form.

## Level vocabulary (5 levels, ordered increasing-redaction)

```
none < minimal < standard < strict < paranoid
```

Every `--redaction` flag, config setting, and code path that names a
level MUST use exactly one of these five strings (lowercase, no
hyphen-variants, no synonyms). The
`tests/redaction_levels_doc_consistency_test.rs` gate enforces this.

## Per-level behavior matrix

| Level     | Secrets (api_key, jwt, password, etc.) | High-entropy tokens                 | Memory content body                          | Tags         | Audit details |
|-----------|----------------------------------------|-------------------------------------|----------------------------------------------|--------------|----------------|
| `none`    | passthrough                            | passthrough                          | passthrough                                  | passthrough  | passthrough    |
| `minimal` | redacted with `[REDACTED:<class>]`     | passthrough                          | screened body + exported-body hash           | passthrough  | omitted        |
| `standard`| redacted                                | redacted if entropy ≥ 4.0 bits/byte  | screened body + exported-body hash           | passthrough  | omitted        |
| `strict`  | redacted                                | redacted if entropy ≥ 3.5 bits/byte  | truncated to 200 chars + exported-body hash   | passthrough  | omitted        |
| `paranoid`| redacted                                | redacted always                      | `[REDACTED]` + placeholder hash              | hashed       | omitted        |

Notes on the matrix:

- **`<class>`** in the redaction marker is the secret-detector class
  (e.g. `api_key`, `stripe_secret`, `aws_secret_access_key`, `jwt`,
  `password`, `oauth_token`, `private_key`, `ssh_key`,
  `service_account_json`, `tailscale_metadata`). Detector classes are
  emitted by the `src/policy/mod.rs::redact_secret_like_content` pipeline
  through `SecretRedactionMatch::pattern_id` and
  `SecretRedactionReport::redacted_reasons`, plus the field-name detector
  `src/core/recorder.rs::detected_redaction_classes` for structured
  identity material (e.g. tailscale `selfNodeKey`, `selfTailscaleIp`,
  `tailnetId`, `selfMagicDnsName`, `selfAdvertisedTags`,
  `binaryAbsolutePath`, `binaryVersionRaw`).
- **`tailscale_metadata`** (SRR6.46.1 / `bd-36bbk.1.1`) tags any payload
  carrying tailscale identity fields registered in
  `src/obs/volatile_fields.rs::VOLATILE_FIELD_NAMES`. The volatile-field
  strip pass scrubs those fields from canonical-hash inputs; the
  `tailscale_metadata` class label propagates through
  `ee.redaction.event.v1` records and the recorder payload-class
  surface so support bundles and pack-ledger summaries record which
  classes contributed to a redacted payload.
- **Audit details omitted** means `audit.details` becomes `null` at
  every redacted level. The event's operation, timestamp and target linkage
  remain subject to the selected identifier policy. No digest, length or
  original-payload presence marker survives; the exported event does not
  authenticate the discarded details or reconstruct their original audit chain.
- **Memory content hashes** at every redacted level bind the exact emitted
  body, including truncated text or the public sealed-memory placeholder.
  They replace any incoming digest of withheld content. Metadata-only exports
  hash the emitted empty body even with `--redaction none`; unredacted exports
  that include the body preserve the supplied hash. Public hashes of discarded
  bodies or audit details permit offline guessing of short secrets and are
  therefore not redaction markers.
- **Scope of this protection:** existing historical exports and immutable
  source commitments are not rewritten. Artifact hashes retain their separate
  whole-file identity contract. This behavior protects JSONL memory-body and
  audit-detail projections; it does not claim to remove every historical
  content commitment.
- **Tags hashed** at `paranoid` replaces each tag string with
  `tag_<blake3-prefix>` so the cardinality is still observable but
  the literal labels are unreadable.

## Per-surface defaults

| Surface           | Default level | Rationale                                                       | Override status                 |
|-------------------|---------------|-----------------------------------------------------------------|---------------------------------|
| `ee export`       | `standard`    | Round-trip safe; preserves shape for re-import.                  | current `--redaction <level>`   |
| `ee backup create`| `minimal`     | Preserves identifiers by default (bd-cjt23). With `standard`, restore assigns new identifiers. | current `--redaction <level>`   |
| `ee handoff create`| `standard`   | Handoff capsules are redaction-safe artifacts.                 | current `--redaction <level>`   |
| `ee context --json`| `minimal`    | Agent-facing; minimal interference with retrieval intent.        | current `--redaction <level>`   |
| `ee support bundle`| `paranoid`   | Third-party-facing; max safety for bug-report uploads.           | current `--redaction <level>`   |
| `ee why`          | `none`        | Forensic surface; must show the actual stored content.           | no override planned             |

Current implementation note: as of this K6 slice, the canonical five-level
`--redaction <level>` CLI vocabulary is implemented for export/backup-style
JSONL artifacts, `ee handoff create`, `ee context --json`, and
`ee support bundle`. Support bundles apply the level as a final diagnostic
redaction pass: `none`/`--include-raw` keeps collected diagnostics raw,
`minimal` applies only the secret detector, and `standard`/`strict`/`paranoid`
apply the support-bundle diagnostic redactor for secret-like values and
path-like segments. Some nested support-bundle sections are already
summary-only before this final pass, so higher levels may have identical output
when no additional path-like or secret-like text is present.

Per-workspace defaults live in `.ee/config.toml`:

```toml
[redaction.defaults]
export         = "standard"
handoff_create = "standard"
context_json   = "minimal"
support_bundle = "paranoid"
```

The `export` key also sets the default for `ee backup create`, so the example
above makes backups re-mint ids on restore; omit it to keep the `minimal`
backup default.

The override precedence is:
CLI flag → workspace config → built-in default. No `EE_REDACTION_*`
redaction-level override is currently registered; adding one must update
both `src/config/env_registry.rs` and `docs/env_vars.md` in the same change.

### CLI examples

Keep existing backups with `derived/shards/*.db`, `derived/index/`, or
`derived/lab/episode_files/` private. In version 0.20.1, `--include-derived`
could copy raw files at every redaction level, including unrelated files
from the shared home lab directory. Create a fresh redacted backup from the
source workspace without that option and review it before sharing.

For private replay, use `ee backup create --include-derived --redaction none`.
Current builds include frozen captures with valid names and episode hashes
and raw index metadata only from the selected store. Redacted backups omit
these files. Durable task episodes follow the database export policy.

Graph snapshots and algorithm caches can contain original memory IDs.
Version 0.20.1 could include them in `derived/graph/` even without
`--include-derived`. Keep these older archives private. Current builds
omit graph files under `standard` and `paranoid`, even if explicitly
requested, and report `graph_cache_identifiers_redacted`. For levels that
preserve IDs, use `--include-graph-cache=false` to omit these files.

When verifying an older backup, `backup_private_companion_skipped` identifies
incompatible files that restore will leave out. The files remain in the source archive
and must still pass integrity checks. See [shard backup and restore](architecture/shard-fanout.md#backup-and-restore)
for the separate rules on raw database copies.

Use explicit levels when the artifact will cross an agent or workspace
boundary, or when a verifier needs to prove that a surface honors the canonical
five-level vocabulary:

```bash
ee export --workspace . --redaction standard \
  --output-dir ./redacted-export --dry-run --json
ee backup create --workspace . --label pre-share \
  --redaction paranoid --dry-run --json
ee context "prepare release handoff" --workspace . \
  --redaction minimal --json
ee handoff create --workspace . --out handoff.ee-handoff.json \
  --since HEAD --profile handoff --redaction strict --dry-run --json
ee support bundle --workspace . --dry-run \
  --redaction paranoid --json
```

### Response metadata status

Current JSON surfaces expose the effective level with existing fields such as
`redactionLevel` and, where available, `redactionSummary`. They also expose a
source-aware response block so callers can distinguish CLI overrides from
workspace config and built-in defaults:

```json
"redaction": {
  "level_applied": "standard",
  "level_source": "cli",
  "fields_redacted": ["items[0].content"],
  "patterns_matched": ["api_key"]
}
```

`level_source` is one of `cli`, `workspace_config`, or `built_in_default`.
`fields_redacted` and `patterns_matched` are intentionally honest: surfaces
that cannot yet produce field-level detail emit an empty array instead of
fabricating precision. `redactionLevel` remains during the transition, but
callers should prefer the `redaction.level_applied` and
`redaction.level_source` fields for new integrations.

## Round-trip symmetry property

`ee export --redaction <level> --output-dir <a>` followed by
`ee import jsonl --source <a>` MUST produce a workspace where:

1. **Non-redacted fields are byte-identical** to the original
   workspace. The export → import round trip is lossless for any
   field that wasn't classified for redaction at the chosen level.
2. **Redacted memories retain their redaction status.** JSONL records
   carry `redacted` and `redaction_reason`; import includes those values
   in its audit details. The optional `content_hash` in a redacted export
   describes the exported body. Neither it nor any `redaction_markers[]`
   should expose a public digest of the original withheld content.
3. **Audit chain shows import activity.** Imported records receive local
   import audit rows. Redacted source audit events preserve their public
   event metadata and target linkage, but omit details; they cannot prove
   the original payload or reconstruct its original audit chain.

This property holds for ALL 5 levels (including `none` — trivially —
and `paranoid` — where re-import is still possible, just with all the
secrets gone and tags hashed).

## Failure modes (composes with J6)

Four failure-mode fixtures are pinned under
`tests/fixtures/failure_modes/`:

- **`redaction_pattern_matched.json`** (severity `medium`) — emitted
  on every redaction that triggers a detector class match.
- **`redaction_level_invalid.json`** (severity `low`, error envelope)
  — emitted when `--redaction <not-a-level>` is passed; the error
  envelope's `error.details.acceptedValues` carries the canonical 5
  levels.
- **`redaction_round_trip_marker_preserved.json`** (severity `info`)
  — emitted by `ee import` when one or more `redaction_markers[]` are
  preserved on import; informational confirmation of the round-trip
  property.
- **`redaction_uncertain.json`** (severity `warning`) — emitted when
  a redaction-sensitive surface cannot confidently prove whether a field
  is safe, such as performance-forensics comparisons over redacted or
  partially redacted artifacts.

## Test and Evidence Surfaces

- **Unit:** `tests/redaction_levels_unit.rs` — level matrix coverage
  × 4 surfaces) that asserts per-row output exactly matches the table
  above. Each row carries a `tests/fixtures/secrets/pre_redaction.jsonl`
  fixture pattern as the seed memory.
- **Round-trip:** `tests/contracts/backup_import_roundtrip.rs`
  (registered by `tests/contracts.rs`) — for each level, seed → export
  → import → assert the symmetry property.
- **E2E:** `scripts/e2e_overhaul/policy_detectors.sh` K6 block —
  exercises every level end-to-end against the real binary, asserts
  the per-surface defaults, and verifies the audit chain shows
  `redaction.apply` rows.
- **Doc consistency (THIS BEAD'S TEST):**
  `tests/redaction_levels_doc_consistency_test.rs` — parses this file,
  asserts the 5-level enum and per-surface default table are present
  in canonical form.

## Logging event (composes with J1 / `ee.test_event.v1`)

```json
{
  "schema": "ee.test_event.v1",
  "kind": "redaction_apply",
  "level": "none|minimal|standard|strict|paranoid",
  "surface": "export|handoff|context|support_bundle|why|other",
  "memory_id": "<id|null>",
  "fields_redacted_count": 0,
  "patterns_matched": ["api_key", "stripe_secret"],
  "tokens_truncated": 0,
  "content_hash_original": "blake3:<hex>",
  "audit_row_id": "<id|null>"
}
```

The `kind: "redaction_apply"` event is pinned in the test-event
schema at `docs/schemas/test_event_v1.json` so log consumers can
validate it.

## Cross-references

- [B10 (`bd-17c65.2.9`)](../README.md) — output-time snippet redaction
  is the secret-detection foundation that K6's level matrix layers on.
- [`tests/fixtures/failure_modes/SCHEMA.md`](../tests/fixtures/failure_modes/SCHEMA.md)
  — fixture catalog format for the redaction failure modes.
- [`docs/degraded_code_taxonomy.md`](degraded_code_taxonomy.md) —
  `redaction_uncertain` and related codes classified as `response_time`.
- [`docs/env_vars.md`](env_vars.md) — the canonical registry for `EE_*`
  overrides if a future redaction-level env override is added.
