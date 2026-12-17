# Portable Decision Library (`ee-decision`)

`crates/ee-decision` extracts the pure, dependency-clean Eidetic Engine decision
logic into an independently consumable Rust library (`ee-decision` v0.1.0,
pinned to CLI `0.20.1`, wire contract `ee.decision.v1`).

## Design Boundary

Embedded and OS memory services must evaluate **only** records already eligible
under their caller's policy without host discovery, filesystem scanning,
subprocess execution, SQLite access, or model downloads.

`ee-decision` enforces this boundary by construction:

- **Dependency closure**: depends only on `blake3`, `serde`, and `serde_json`
  (zero database, search-index, HTTP, async-runtime, CLI, timezone, or
  model-fetching dependencies).
- **Zero ambient authority**: `#![forbid(unsafe_code)]` and zero uses of
  `std::fs`, `std::env`, `std::process`, `std::net`, `SystemTime::now`, or
  `Command::new`.
- **Six injected capability ports** (`ee_decision::ports`):
  1. `EligibleRecordSource` — caller-filtered records, contradictions, sentinels, and proof ledger records.
  2. `DecisionClock` — deterministic logical clock (`FixedClock`).
  3. `CandidateSearch` — deterministic span/candidate scoring (`LexicalSpanSearch` matching `ee ask`).
  4. `CancellationToken` — cooperative cancellation checked before and during every decision stage.
  5. `DigestProvider` — deterministic `blake3:v1:` and `blake3:` hashing (`Blake3Digester`).
  6. `ByteAccountant` — deterministic per-category byte-budget accounting (`FixedByteBudget`).

## Covered Decision Surfaces

- `memory`: portable memory types (`MemoryLevel`, `TrustClass`, `RecordEligibility`, `ValidityWindow`, `MemoryRecord`) and strict eligibility admission (`admit_eligible_records`) that strips hidden, revoked, tombstoned, expired, quarantined, or out-of-scope records before counting, scoring, explaining, or error formatting.
- `selection`: deterministic ranking, duplicate-evidence deduplication, structured explanations (`ee.decision.selection.v1`), and explicit premise revocation (`revoke_premises` -> `ee.premise_invalidation.v1` + `ee.context.delta.v2`).
- `ask`: extractive answer composition, extractiveness verification, and exact `ee.ask.v1` JSON serialization matching `ee ask --json`.
- `context_delta`: `ee.context.delta.v2` wire codec and canonical `ee.context.delta.snapshot.v1` (`blake3:v1:`) digest verification shared directly with `eidetic-engine`.
- `sentinel`: verifiable sentinel specifications (`ee.memory_sentinel.spec.v1`) and pure injected-observation evaluation (`ee.memory_sentinel.result.v1`).
- `outcomes`: exit-code-independent typed evidence outcomes (`ee.evidence_outcome.v1`) shared directly with `eidetic-engine`.
- `proof`: proof-broker admission (`ee.proof_broker.v1`) strictly separated from verification ledger validity (`ee.proof.outcome_view.v1`), rejecting stale proofs and local-bypass fallbacks without executing commands.
- `wire`: versioned `ee.decision.v1` envelope and fail-closed `UnknownWireVersion` validation.

## Versioned Fixtures and Reproducible Consumer Verification

Versioned behavior and wire fixtures pinned to CLI `0.20.1` live under
`crates/ee-decision/fixtures/v0.20.1/` with `manifest.json`
(`ee.decision.fixture_manifest.v1`).

Run the standalone consumer tests, example, and dependency-tree verification:

```bash
cargo tree --manifest-path crates/ee-decision/Cargo.toml --locked
cargo test --manifest-path crates/ee-decision/Cargo.toml --locked
cargo run --manifest-path crates/ee-decision/Cargo.toml --locked --example portable_consumer
```
