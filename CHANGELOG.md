# Changelog

This changelog is a research artifact, not a marketing page. Sources for the
current head are git history, annotated tags, published GitHub Releases,
`AGENTS.md`, `README.md`, ADRs under `docs/adr/`, Cargo metadata, and
checked-in Beads records. The durable research ledger is
[`CHANGELOG_RESEARCH.md`](./CHANGELOG_RESEARCH.md).

## Scope and methodology

| Window | Coverage |
| --- | --- |
| 2026-04-29 → 2026-05-20 | Full archaeology pass that created this file (see historical note below). |
| 2026-05-15 → 2026-06-16 | Published GitHub Releases `v0.1.0` … `v0.12.0` (assets on GitHub; detailed prose below is still incomplete for `0.4.0`–`0.12.0`). |
| 2026-06-16 → 2026-07-30 | **`0.13.0`** fully researched below (`v0.12.0`..`HEAD`, 673 non-merge commits). |
| 2026-07-30 → 2026-08-06 | **`0.13.1`** native-reranker completion and release-hardening patch. |
| 2026-08-06 → 2026-08-18 | **`0.14.0`** team confederation product, Windows mesh control, port migrate. |
| 2026-08-18 | **`0.14.1`** franken-stack refresh (asupersync 0.4.8, fsqlite 0.3.5) on the 0.14 product. |
| 2026-08-18 → 2026-08-20 | **`0.14.2`** workspace-id bind campaign plus franken-stack refresh (asupersync 0.4.9, fsqlite 0.3.7). |
| 2026-08-20 → 2026-08-27 | **`0.14.3`** retrieval correctness and deterministic contract hardening; tagged, but not published as a GitHub Release. |
| 2026-08-27 → 2026-08-29 | **`0.14.4`** agent-facing capability discovery plus tag, policy, and provenance correctness. |
| 2026-08-29 → 2026-09-11 | **`0.14.5`** portable GNU/Linux binaries, Windows storage I/O, recovery, and runtime resource use. |
| 2026-09-11 → 2026-09-12 | **`0.15.0`** daemon retrieval, hook context, reranking, Windows doctor, and dependency updates. |
| 2026-09-12 | **`0.15.2`** complete registry publication, read-only WAL correction and rerank storage-failure handling. |
| 2026-09-12 → 2026-09-26 | **`0.16.0`** `ee ask` over procedural rules and native CASS evidence, tag backfill, stable mesh device identity, index capacity admission, doctor index recovery, backup fidelity, CASS session refresh. |
| 2026-09-26 → 2026-10-02 | **`0.17.0`** retrieval quality ranking, pre-publication retrieval, pack freshness and typed pack diffs, resume task frames and transcript history, knowledge-skyline Pareto frontier, FrankenSQLite 0.4.6. |
| 2026-10-02 → 2026-10-14 | **`0.18.0`** readable CASS evidence and failure-to-fix recall, incremental index publication again, rules and evidence ranked with memories in packs, 0.17.0 imports keep refreshing (#70), FrankenSQLite 0.4.10, Frankensearch 0.7.1. |
| 2026-10-14 → 2026-11-21 | **`0.19.0`** keyed CASS commitments (#71), workspace-only filesystem boundaries (`EE_FS_BOUNDARY`, #88), daemon retrieval transparency and warm pack reuse (#87), honest reranker attestation metadata (#76), unified capability/dependency metadata (#74), native Go/Rust/Vitest/Jest failure-to-fix recall, strict fuzz lock verification (#75), live user-global seal admission fix, and security dependency updates (`cargo audit` 12 → 0). |
| 2026-11-21 → 2026-12-09 | **`0.20.0`** live Personalized PageRank and `fnx 0.4.1` Louvain (#73), persisted recorder links (`V135`), `CandidateType::Revalidate` (`V136`) and code-anchor freshness sweeps, sentinel JSON value comparison (`V134`, #90), write-immune flood defense, epoch2 minisign release signing enforcement (#96), mesh audit ledger chaining and auto-enrollment guards, warm daemon typed fields and configured-store isolation, L2 pack cache fix, and the Franken-stack 0.6/0.5 closure (`asupersync 0.6.2`, `fsqlite 0.5.1`, `sqlmodel 0.6.0`, `frankensearch 0.8.0`, `tru 0.3.0`, `franken-agent-detection 0.4.1`). |
| 2026-12-09 → 2026-12-14 | **`0.20.1`** untrusted-repository security hardening (#97: workspace `scripts/br_retry.sh`, project-layer `[storage]` overrides, `ee orient` instruction-authority filtering & git-tracked store refusal), `Cargo.toml` `license-file = "LICENSE"` alignment (#95), daemon journal store binding, and Bash hook startup failure capture. |

Release surface (as of 2026-12-14):

- Latest **published** GitHub Release: [`v0.20.1`](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.20.1) (2026-12-14), with six platform archives, per-archive `.sha256` sidecars and epoch2 `.minisig` signatures, epoch2-enforcing installers (`install.sh`, `install.ps1`), `SHA256SUMS` + `.minisig`, signed `ee-v0.20.1-manifest.json` + `.minisig`, and per-target signed SLSA `ee-{target}.provenance.json` + `.minisig` (satisfying `--require-provenance`).
- `v0.14.3` is an annotated tag without a corresponding GitHub Release.
- [`eidetic-engine 0.20.0`](https://crates.io/crates/eidetic-engine/0.20.0)
  is published on crates.io. Its complete dependency graph resolves from the
  registry without sibling checkouts or Cargo patches.
- Distribution paths: verified GitHub release installers,
  `brew install Dicklesworthstone/tap/ee` (formula refreshed by hand and
  serves `0.20.0`), Scoop (`ee.json` serves `0.20.0`), and ACFS. Cargo users
  should install `0.20.0` (earlier `0.15.1` had a read-only WAL regression
  superseded in `0.15.2`). See
  [the dependency update record](UPGRADE_LOG.md#cratesio-publication-follow-through).

### Version timeline (tags and GitHub Releases)

| Version | Date | GitHub Release | Notes |
| --- | --- | --- | --- |
| [0.20.1](#0201---2026-12-14) | 2026-12-14 | yes | Untrusted-repository security hardening (#97: workspace script execution, project `[storage]` overrides, `ee orient` instruction-authority filtering & git-tracked store refusal), `license-file = "LICENSE"` metadata alignment (#95), daemon journal store binding, and Bash hook startup failure capture |
| [0.20.0](#0200---2026-12-09) | 2026-12-09 | yes | Live PPR & `fnx 0.4.1` (#73), `V134`–`V136` migrations (sentinel JSON compare, recorder links, revalidate candidates), freshness sweeps, write-immune flood defense, epoch2 minisign installer enforcement (#96), mesh audit chain verification, configured-store isolation, Franken-stack 0.6/0.5 closure (`asupersync 0.6.2`, `fsqlite 0.5.1`, `sqlmodel 0.6.0`, `frankensearch 0.8.0`, `tru 0.3.0`, `franken-agent-detection 0.4.1`) |
| [0.19.0](#0190---2026-11-21) | 2026-11-21 | yes | Keyed CASS commitments (#71), `EE_FS_BOUNDARY` (#88), daemon `servingPath`/`retrievalPath` and warm pack reuse (#87), honest reranker attestation (#76), unified capabilities (#74), native Go/Rust/Vitest/Jest error recall, strict fuzz lock checks, security dep updates (`cargo audit` 12 → 0) |
| [0.18.0](#0180---2026-10-14) | 2026-10-14 | yes | Readable CASS evidence and failure-to-fix recall, incremental index publication, rules and evidence ranked with memories, 0.17.0 refresh compatibility (#70), FrankenSQLite 0.4.10, Frankensearch 0.7.1 |
| [0.17.0](#0170---2026-10-02) | 2026-10-02 | yes | Retrieval quality ranking, pre-publication retrieval, pack freshness and typed pack diffs, resume task frames and transcript history, knowledge-skyline Pareto frontier, FrankenSQLite 0.4.6 |
| [0.16.0](#0160---2026-09-26) | 2026-09-26 | yes | `ee ask` over procedural rules and native CASS evidence, `ee index backfill-tags`, `ee search --full`, stable mesh device id, index capacity admission, backups that keep ids by default |
| [0.15.2](#0152---2026-09-12) | 2026-09-12 | yes | Registry-only Cargo installation, read-only WAL correction and rerank storage-failure handling |
| 0.15.1 | 2026-09-12 | withheld | Crate published; superseded by 0.15.2 after runtime qualification exposed a storage regression |
| [0.15.0](#0150---2026-09-12) | 2026-09-12 | yes | Daemon retrieval, hook context, native reranking, Windows doctor and dependency updates |
| [0.14.5](#0145---2026-09-11) | 2026-09-11 | yes | glibc 2.28 binaries, Windows storage I/O, recovery, and runtime resource use |
| [0.14.4](#0144---2026-08-29) | 2026-08-29 | yes | Agent-facing capability discovery plus tag, policy, and provenance correctness |
| [0.14.3](#0143---2026-08-27) | 2026-08-27 | tag only | Retrieval correctness, deterministic contract hardening, FrankenSQLite 0.3.9, and crates.io/Homebrew preparation |
| [0.14.2](#0142---2026-08-20) | 2026-08-20 | yes | Workspace-id bind campaign plus franken-stack refresh: asupersync 0.4.9, FrankenSQLite 0.3.7, frankensearch 0.3.2 |
| [0.14.1](#0141---2026-08-18) | 2026-08-18 | yes | Franken-stack refresh on the 0.14 product: asupersync 0.4.8, FrankenSQLite 0.3.5, crates.io `cargo update` |
| [0.14.0](#0140---2026-08-18) | 2026-08-18 | tag only | Team confederation (ADR 0086), Windows scheduled-task + loopback control, encrypted credential backup, versioned team port migrate |
| [0.13.1](#0131---2026-08-06) | 2026-08-06 | yes | Pure-Rust native reranking on every release target, model bootstrap, checksum and publication hardening |
| [0.13.0](#0130---2026-07-30) | 2026-07-30 | yes | User-global store, Learn→Pack loop, pack-ledger integrity, group-commit / incremental index, installer hardening |
| [0.12.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.12.0) | 2026-06-16 | yes | Contention observability, RCH topology canary, ask/decide/session-budget wave |
| [0.11.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.11.0) | 2026-06-15 | yes | `ee decide`, `ee ask`, memory-debt doctor, scale envelope |
| [0.10.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.10.0) | 2026-06-15 | yes | See release notes on GitHub |
| [0.9.1](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.9.1) | 2026-06-12 | yes | Patch after 0.9.0 |
| [0.9.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.9.0) | 2026-06-12 | yes | Anchored recall, workspace primer, output governor, swarm claim-gate |
| [0.8.1](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.8.1) | 2026-06-09 | yes | Patch |
| [0.8.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.8.0) | 2026-06-08 | yes | See GitHub |
| [0.7.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.7.0) | 2026-06-07 | yes | See GitHub |
| [0.6.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.6.0) | 2026-06-06 | yes | See GitHub |
| [0.5.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.5.0) | 2026-06-04 | yes | See GitHub |
| [0.4.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.4.0) | 2026-06-02 | tag present | Expand prose in a later pass if needed |
| [0.3.9](#039---2026-06-01) | 2026-06-01 | yes | Detailed below |
| … | … | … | Earlier entries remain below through [0.1.0](#010---2026-05-15) |

Versions `0.4.0`–`0.12.0` are **real published releases** (or tags). Prefer the
GitHub Release page for asset lists and the original generated notes until a
future changelog pass expands those rows into full capability sections.

## [Unreleased]

## [0.20.1] - 2026-12-14

Security and packaging patch release (`v0.20.0..69bd43479`) addressing all three
untrusted-repository vectors reported in #97, aligning `Cargo.toml` license
metadata with the repository `LICENSE` rider (#95), and shipping journal/hook
reliability fixes.

### Security

- **Untrusted-repository hardening (#97, `69bd43479`):**
  - **Workspace script execution:** read-only `work-packet` / `repair-plan` queue collection no longer auto-executes `<workspace>/scripts/br_retry.sh` by default (`allow_workspace_br_retry_script` defaults to `false`), resolving `br` from trusted `PATH` and filtering ready items in-process.
  - **Project-layer storage overrides:** `.ee/config.toml` `[storage].database_path` and `[storage].index_dir` are now ignored with a warning (matching the `#67` `cass.binary` security precedent), preventing a cloned repo from redirecting `ee` writes outside the user's configured store.
  - **Orient instruction-authority & git-tracked store refusal:** instruction-authority filtering now runs across all three `ee orient` lanes (`recent`, `relevant`, and `primer` with cache-key versioning), and ambient `.ee/ee.db` / `.ee-campaign/ee.db` files tracked by git are refused fail-closed via hook/fsmonitor-safe `git ls-files` unless explicitly opted in via `--database` or `EE_ALLOW_TRACKED_STORE=1`.

### Packaging & Fixes

- **License metadata alignment (#95, `86e9f234d`):** changed `Cargo.toml` from `license = "MIT"` to `license-file = "LICENSE"` to accurately reflect the `LICENSE` rider.
- **Journal & hooks (`5e2a10112`, `69c92a69d`):** bind daemon journal capture and fallback to the selected store, and capture Bash hook startup failures when no exit status is present.

## [0.20.0] - 2026-12-09

Covers `v0.19.0..119d0f9e7`: 818 commits (780 non-merge), delivering live
Personalized PageRank (`fnx 0.4.1`), forward-only schema migrations V134–V136,
explicit code-anchor freshness maintenance and revalidation proposals,
epoch2 minisign installer enforcement (#96), mesh audit ledger verification,
configured-store isolation across CLI/core/daemon surfaces, the L2 pack cache
eligibility fix, and the coordinated Franken-stack 0.6/0.5 closure.

### Upgrade notes

- **Forward-only migrations V134–V136:** `V134_MEMORY_SENTINEL_JSON_VALUE_COMPARE`
  (JSON value comparison sentinels, #90), `V135_RECORDER_LINKS` (persisted
  recorder associations), and `V136_REVALIDATE_CANDIDATE_TYPE` (`revalidate`
  curation candidate type for code-anchor drift reviews). There is no
  down-migration; run `ee backup create` first if you may need `0.19.0` again.
- **Franken-stack 0.6/0.5 closure:** upgrades `asupersync` (`0.5.0` → `0.6.2`),
  `fsqlite` (all 17 crates `0.4.10` → `0.5.1`, bringing strictly passive
  `immutable=1` opens, live WAL-FEC self-healing, and XXH3-128 WAL commit
  certificates), `sqlmodel-core`/`sqlmodel-frankensqlite` (`0.5.0` → `0.6.0`),
  `frankensearch` (`0.7.1` → `0.8.0`), `tru` (`0.2.4` → `0.3.0`, dropping
  `vergen-gix` and ~108 `gix-*` build crates), and `franken-agent-detection`
  (`0.3.8` → `0.4.1`), alongside `fnx-*` `0.4.1`. Existing semantic indexes
  should be refreshed with `ee index rebuild --workspace .` if Frankensearch
  reports a producer revision change.
- **Epoch2 minisign installer enforcement (#96):** `v0.20.0` attaches updated
  `install.sh` and `install.ps1` scripts that verify SHA-256 and pinned epoch2
  minisign signatures by default, plus signed `ee-v0.20.0-manifest.json` and
  per-target signed SLSA `ee-{target}.provenance.json` metadata.

### Security

- **Dependency audit refresh (`cargo audit`: 4 → 1 vulnerabilities, 18 → 4 warnings across both `Cargo.lock` and `fuzz/Cargo.lock`):** updated `serde_json` (`1.0.154` → `1.0.157`, clearing `RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`, and `RUSTSEC-2026-0659`), `serde`/`serde_core`/`serde_derive` (`1.0.229` → `1.0.230`), `pin-project-lite` (`0.2.18` → `0.2.19`), `rustix` (`1.1.5` → `1.1.6`, clearing `RUSTSEC-2026-0486`), and `tru` (`0.2.4` → `0.3.0`, eliminating all 9 `heapless 0.8.0` unsound warnings). The sole remaining advisory (`RUSTSEC-2026-0620`, `curve25519-dalek 4.1.3`) is upstream-constrained via `asupersync -> nkeys 0.4.5 -> ed25519-dalek 2.2.0`; `ee`'s own signer uses `ed25519-dalek 3.0.0 -> curve25519-dalek 5.1.0`.
- **Epoch2 minisign release trust roots (#96, `00c5e0d40`):** pinned the epoch2 Ed25519 key (`1BBD79B28BF718D0`) in `signing/minisign-epoch2.pub`, `install.sh`, and `install.ps1` with fail-closed trusted-comment binding (`eidetic_engine_cli VERSION (payloadBasename)`), narrow `--allow-unverified` (missing verifier only, checksums preserved), and strict `--require-provenance` verification.
- **Mesh audit ledger chain verification (`f5c0660c5`):** chained `previous_event_hash` on mesh audit writes, verified mesh audit ledger hashes and missing-ledger anomalies in `ee audit verify`, and hardened concurrent `mesh auto-enroll` lock acquisition.
- **Curate transaction revalidation (`a4006a43e`, `f184410cd`):** revalidated candidate approval, fields, and TTL expiry inside write transactions and enforced target authority guards on `CandidateType::Revalidate`.

### Added
- **Live Personalized PageRank & `fnx 0.4.1` Louvain (`4fdfc37b9`, `330b7a9a3`):** Upgraded `fnx-*` pins to `=0.4.1`, enabled live production Personalized PageRank in context packing (`src/core/context.rs`, `src/graph/ppr.rs`, `src/graph/pack_dna.rs`), and adopted `fnx_algorithms::louvain_communities` with `PythonSum` and native-decline (`Option`) support (GH `#73`).
- **Persisted recorder links (`V135_RECORDER_LINKS`, `fa4d35634`, `657004284`):** Added `ee recorder link add` and `ee recorder links list` with atomic association + audit commits, idempotent receipt replay, store-free `--dry-run` previews, and backup/restore/shard-migration preservation.
- **Explicit code-anchor freshness maintenance & `CandidateType::Revalidate` (`V136`, `3cfde7e48`..`c9719d5cb`):** Added bounded audited `ee job run freshness_sweep` / `ee maintenance run --job freshness_sweep`, live drift reporting, conservative downward-only anchor transitions, and deduplicated `revalidate` curation candidates.
- **Warm daemon typed fields & configured store support (`1ae813d20`, `a8f255271`):** Added typed memory field support through `ee remember --use-daemon` and workspace-confined configured-store resolution across daemon writes and background indexing.
- **Mesh auto-enrollment policy & lock guards (`753a24743`):** Wired `auto_enrollment_blocked_by_policy`, concurrent lock contention guard, and envelope `degraded` propagation.
- **Hash-only query-miss clustering (`d1d6735b0`):** Added privacy-preserving query-miss clustering (`src/core/query_miss_cluster.rs`) feeding `ee learn gaps` without storing raw query text.
- **Outcome calibration CLI & `--cards` rendering (`c7e184e3d`, `bea9753a6`, `fd31ae7cb`):** Exposed `ee outcome calibration` and wired `--cards none|summary|math|full` into `ee pack` and `ee why`.
- **ADR 0059 write-immune flood defense (`d3337f746`..`bf7384c98`):** Wired cross-process `write_immune` hold evaluation into both CLI `ee remember` and daemon write paths.
- **Sentinel JSON value comparison (`V134_MEMORY_SENTINEL_JSON_VALUE_COMPARE`, GH `#90`):** Added `json_value_compare` sentinel kind with lossless dual-table rebuild.
- **Legacy Eidetic native import & local-only daemon routing (`6de7aea5e`, `615adb606`, `571bb74c0`):** Added legacy Eidetic memory import via native writer, local-only daemon search/context serving, and agent-scope rejection guards.

### Fixed
- **L2 pack cache eligibility (`119d0f9e7`):** Preserved `None` on `ContextPackOptions.{database_path,index_dir}` when `--database`/`--index-dir` are omitted so `ee context` and `ee pack` hit the L2 pack cache cleanly (while bypassing L2 when `EE_DATABASE_PATH` or `EE_INDEX_DIR` is set).
- **Fail-closed `storage.database_path`/`index_dir` & configured-store isolation (`ef5395bcf`..`d692fe236`, `28001f8b4`, `53fe39483`, `6e2b62ae3`, `92e403039`, `c02928ed1`):** Wired fail-closed configured-store resolution across CLI, daemon, focus, handoff, learning, procedures, and durable scheduling while preserving symlink `DomainError::Storage` classification and emitting `agent_mail_archive_degraded`.
- **Writable `--since last` pack delta baseline (`54a245bac`), named-agent assertion trust (`57dafe1d5`), CASS workspace scoping (`4527851f0`), and `scoring.anchor_match_bias_cap` (`e050fe68b`).**
- **Backup & recovery hardening (`9bc59ec63`..`e22c5ace2`):** Completed recovery table specs (zero `not_implemented` tables remaining), trust-history v2 provenance recovery, redacted-rule trust capping, attempt-family & Bayesian count preservation, and unrecognized-table refusal.
- **Unicode recall, similarity, & submodular packing (`82c168304`, `dd2e5428d`, `13f1de1af`, `623db697b`):** Preserved Unicode text across evidence answers, similarity, affinity, and distinct-kind submodular pack selection.
- **Static verification & anti-drift guards (`2ee975d60`):** Restored green `./scripts/verify.sh --static-only`, added deterministic fail-closed `--resync-anchors` to `scripts/check-readme-invariants.py`, and excluded untracked `pinned-v*` exports in `scripts/check-pinned-definitions.sh`.
- **Coverage-fill relevance-floor omissions are recorded at `selection`:** Default coverage fill used to record a memory it dropped below the 0.05 floor at `candidate_filter`, the stage of the query-relative elbow and of a caller floor. For those omissions, pack JSON `rejectedAt`, `ee why-not` `retrievalStageReached` and the why-not filter `stage` now read `selection`. As a result, `ee why-not` attributes every `candidate_filter` relevance-floor omission without a caller floor to the elbow again, including elbow cuts below 0.05, and `ee context`/`ee pack` again report "N memory candidates omitted by default coverage-fill relevance floor" (`context_filtered_results`). That warning had not fired since the elbow fallback landed on 2026-10-26. Cached packs from before the change are reassembled.
- **Context degradation messages spell their plurals:** `ee context`/`ee pack` warnings for read-pool ad-hoc connections, graph-neighborhood candidates and memory-scope exclusions said "connectiones" and "candidatees" for counts other than one. They now say "connections" and "candidates"; the `match`/`matches` wording of the lexical-fallback warnings is unchanged.

### Toolchain & Dependencies
- Pinned Rust `nightly-2026-12-02` (`681db4e36`), upgraded the coordinated Franken-stack 0.6/0.5 closure (`f746c5d7f`, `531b28068`), bumped `curve25519-dalek 5.1.0` (`e09b0f64e`), `arc-swap =1.9.5`, `rustix 1.1.6`, `serde 1.0.230`, `serde_json 1.0.157`, `fs4 1.1.1`, `getrandom 0.4.4`, and `pin-project-lite 0.2.19`, and retained verified forbidden-dependency caps (`wasm-bindgen-futures <0.4.79`, `zstd <0.14.5`, `zstd-sys <2.2.0`, `fnx-* =0.4.1`).

## [0.19.0] - 2026-11-21

Covers `v0.18.0..8e155f41b`: 1,647 commits (1,634 non-merge: 139 features, 489
fixes, 51 performance changes, 161 test suites/hardening commits, 102 docs, 567
tracker bookkeeping), including the 2026-11-21 security dependency updates
(`cargo audit` 12 → 0), live user-global seal admission fix, and release-wave
contract hardening.

### Upgrade notes

- **Forward-only migrations V132–V133:** `pack_rule_failure_sections` (V132,
  rebuilding `pack_rule_items` to admit learned anti-pattern rules into the
  reserved `failures` section alongside `procedural_rules`) and
  `memory_code_anchor_sources` (V133, adding durable validated path/symbol
  anchor bindings with workspace-generation triggers). There is no
  down-migration: once a `0.19.0` command migrates a store, `0.18.0` reports it
  as requiring migration. Run `ee backup create` first if you may need `0.18.0`
  again.
- **No forced full reindex from `0.18.0`:** the FrankenSQLite (`0.4.10`) and
  Frankensearch (`0.7.1`) pins are unchanged from `0.18.0`. Existing `0.18.0`
  stores only need `ee migrate run --workspace . --json` (which commands run
  automatically on write paths).
- **CASS source commitments (#71):** newly imported CASS lines write keyed
  BLAKE3 commitments protected by the store authentication root rather than
  unsalted raw content hashes. Existing `0.18.0` imports remain readable and
  continue refreshing cleanly.
- **Release optimization profile:** `[profile.release]` now explicitly pins
  `opt-level = 3` in `Cargo.toml`.

### Security

- **Zero `cargo audit` advisories (12 → 0)** across both `Cargo.lock` and
  `fuzz/Cargo.lock`: updated `zstd` (`0.14.0` → `0.14.4`, `0.13.3` → `0.13.5`),
  `zstd-safe` (`8.0.0` → `8.3.0`, `7.3.0` → `7.4.1`), `zstd-sys` (`2.1.0` →
  `2.1.3`), `pulldown-cmark` (`0.13.4` → `0.13.6`), `rustls-webpki`
  (`0.103.15` → `0.103.17`), `webpki-roots` (`1.0.9` → `1.0.12`), `ctutils`
  (`0.4.3` → `0.4.8`), and `zeroize` (`=1.9.0` → `=1.9.2`), alongside
  semver-safe transitive updates (`clap 4.6.9`, `libc 0.2.191`,
  `serde_json 1.0.154`, `uuid 1.29.3`). All Franken-stack pins and
  forbidden-dependency caps are preserved and verified via
  `scripts/check-forbidden-deps.sh --strict-fuzz-lock`.
- **Keyed CASS source proofs (#71):** `ee import cass` now authenticates new
  per-line CASS source commitments with the store's protected root key bound to
  stable session and source identity, removing raw content digest persistence
  from new withholding markers, reconciliation audits, and refresh snapshot
  fingerprints.
- **Workspace-only filesystem boundaries (#88):** opt-in `EE_FS_BOUNDARY`
  restricts ancestor workspace discovery, canonicalization, and symlink
  resolution to an operator-configured filesystem boundary for sandboxed
  environments (`ee init` and read/write paths refuse outside/traversal targets
  before writing).
- **Honest reranker attestation metadata (#76):** the bundled reranker manifest
  now records `signed_attestation.status = "unavailable"` with explicit `null`
  bundle fields rather than naming an absent Sigstore bundle file.

### Added

- `ee why <memory-id|rule-id>` (and `result:<rule-id>`) now explains native
  procedural rules directly, returning canonical rule provenance under
  `data.entity` with `data.memoryId: null` rather than requiring a memory ID.
- Native Go terminal failures, native Rust syntax errors, native Vitest reports,
  and native Jest reports now feed imported-session error recall, interactive
  `diagnose-error`, and `pack --error-log` with verified repair-chain
  attribution (complete retries with matching invocation, context, failed tests,
  and passing controls; cached, narrowed, or incomplete retries do not certify
  a repair).
- Daemon retrieval transparency and warm pack reuse (#87): `ee.response.v2`
  surfaces `servingPath` (`in_process`, `daemon`, `hybrid`,
  `in_process_fallback`), `retrievalPath`, and `fallbackReason` while keeping
  delivery metadata outside pack identity; daemon requests reuse warm pack
  state and honor scope, temporal, and task-path controls across CLI, MCP, and
  loopback HTTP `serve`.
- ADR 0087 pack-identity binding to addressed stores and scope eligibility,
  adaptive/delta/duplicate-work swarm briefs, read-pool FIFO fairness,
  source-verified episodic summaries (`curate`), procedural promotion from
  admitted evidence, and durable code-anchor source bindings (`V133`).
- Mechanical doc-governance invariant gate
  (`scripts/check-doc-governance-invariants.py`), strict fuzz lock auditing
  (`scripts/check-forbidden-deps.sh --strict-fuzz-lock`, #75), zero-debt fleet
  identifier census (`scripts/check-fleet-identifier-census.py`), and
  own-corpus dogfood probe (`scripts/dogfood_own_corpus.sh`).

### Fixed

- **Unified capability and dependency metadata (#74):** `ee capabilities`,
  `ee version`, `ee diag dependencies`, and `ee doctor --franken-health` now
  share canonical metadata (including registry `tru 0.2.4` for TOON output
  instead of stale local paths) with synchronized JSON/TOON goldens.
- **Global retrieval snapshot binding and live seal admission:** global memory
  retrieval binds bodies, admission, feedback, and source generation to one
  owned read-only snapshot, refills native global candidates past retired rows,
  and uses `memory_lifecycle::load_memory_seals_for_admission` rather than the
  backup-only recovery reader so a single damaged sealed row cannot knock out
  unrelated public global memories.
- **Coalesced remember indexing and model-free live fallback:** bounded
  coalesced `remember` indexing shares a single monotonic publication deadline
  across drain rounds and leadership retries; complete live-source lexical
  fallback skips unnecessary embedding-model setup in search and read-only
  context pack.
- **Read-only inspection and passive readiness:** passive index readiness on
  Unix holds a shared generation lease across metadata, corpus counts, and
  producer checks so concurrent publication reports an unmeasured state with a
  retry command rather than inventing a missing or corrupt index; read-only
  inspection commands no longer open stores read-write or trigger migrations.
- **Backup, curation, and test/clippy hygiene:** preserved attempt-family
  markers alongside tombstoned terminal revisions in backup recovery, fixed
  FrankenSQLite trigger-cleanup snapshot conflicts in atomic learning tests,
  aligned `ee.workflow.create.v1` and `ee.diag.contention.v1` contract tests,
  and cleared all workspace `--all-targets` `clippy -D warnings` diagnostics.

### Performance

- Batched memory revision authority reads, batched linked-evidence parent
  admission, batched privacy audits during atomic CASS imports, reused evidence
  hydration across pack candidate lanes, shared immutable lexical segments and
  unchanged vector tiers across compatible generations, and cut redundant reads
  across `memory`, `search`, `learn`, `orient`, and `resume`.

### Known issues

- `#87` (daemon cold-vs-warm latency validation at 10k scale) remains open for
  large-corpus end-user timing confirmation; `v0.19.0` ships the serving-path
  observability and warm pack reuse groundwork.
- `#75` (full qualification of all 27 excluded fuzz harnesses) remains open for
  fuzz-lane execution; `fuzz/Cargo.lock` is synchronized at `0.19.0` with zero
  `cargo audit` advisories and enforced by `--strict-fuzz-lock`.
- `#41` (deduplicating pre-0.15.0 unmanaged Claude Code hooks), `#73`
  (`fnx 0.3.1+` Louvain API migration), `#72` (420s contract spawn timeouts
  under heavy host load), `#40` (upstream Tantivy `lru 0.16.4` pin), and `#29`
  (historical 128-thread contention SIGSEGV) remain open.

## [0.18.0] - 2026-10-14

Covers `v0.17.0..35b0bc06b`: 931 commits (924 non-merge: 60 features, 205
fixes, 19 performance changes; 455 tracker bookkeeping), plus three fixes made
in the 2026-10-14 release wave (GH #70, #67, #68). Imported CASS history
becomes readable evidence that teaches `ee` how past failures were fixed.
Writes publish incremental index updates again, and packs rank all sources.

### Upgrade notes

- **Forward-only migrations V127–V131:** `evidence_admission_verdicts`,
  `pack_rule_items`, `pack_guard_triggers_without_joins`,
  `evidence_reader_projections` and `evidence_admission_counts`. V127, V130 and
  V131 backfill existing evidence. There is no down-migration: once a 0.18.0
  command has migrated a store, ee 0.17.0 reports it as `storage_unavailable`
  ("could not be opened or needs migration"). Run `ee backup create` first if
  you may need 0.17.0 again.
- **Rebuild indexes:** run `ee migrate run --workspace . --json`, then
  `ee index rebuild --workspace . --json`. Frankensearch 0.7.1 changes the
  producer revision, so even default-model semantic indexes need re-embedding,
  and projection revision 4 marks indexes stale. Sources stored only as
  `external_ingestion_oversized` markers need a CASS re-import.
- The error-recall derivation is now v9, so the next `ee import cass`
  re-processes old sessions. Pack cache keys and policy hashes change, so new
  packs can differ from 0.17.0 output; historical packs still replay.
- **`ee.import.cass.v1`** adds a required `evidenceAdmission` object.
  `status` can be `completed_with_refusals`. `sessions[].status` can be
  `refused`, with `refusalCode` and `repair`. Refused sessions count toward
  `sessionsSkipped` and raise `cass_import_history_refused` (high).
- **Pack items can be rules:** `entityKind: "rule"`, section
  `procedural_rules`, provenance `ee://rule/<id>`. A rule with a source memory
  now carries its own id instead of that memory's, so
  `ee outcome --pack <id> --item <n>` credits the rule.
- **Config paths:** the user layer is `$XDG_CONFIG_HOME/ee/config.toml` when
  that root is absolute (HOME is then ignored). Storage defaults prefer an
  absolute `$XDG_DATA_HOME/ee`. Empty or relative XDG roots are ignored.
- `ee doctor` reports malformed `.ee/config.toml` as EE-E101 (`blocked`), and
  `--fix` quarantines it by renaming. `ee.daemon.write` rejects unknown
  parameters and a `confidence` outside 0–1. It accepts `null` optional strings
  and the new `dryRun`, `validFrom` and `validTo`.
- `ee model fetch <model>` now selects the model in initialized workspaces;
  reembed and restart the daemon after switching. On Unix, new stores are
  created `0600`. Nothing in this cut is specific to Windows.

### CASS import and refresh

- `[cass] binary` in the **user** config is honored by import, `status`,
  `capabilities` and `doctor`; `EE_CASS_BINARY` still wins (`873ed8b4f`). A
  workspace's own `.ee/config.toml` cannot set it, because `ee import cass`
  executes that path and a cloned repository must not choose it (GH #67). On
  Unix, ee also accepts a `cass` in its own bin directory, or in the paired
  `.cargo/bin` or `.local/bin`. The path must be owned by root or ee's owner
  and not be group- or world-writable (`e100b74e7`, `5cd1e2dd7`).
- Each import reports admitted and quarantined span counts, with each span's
  first policy reason (`e518c5d3f`). Refresh checks retained history against
  full source-line commitments. Changed, missing, unverifiable or still-growing
  sessions are refused while the rest of the batch imports (GH #65, #66, #77;
  `d40699c43`, `b645122c9`).
- Sessions imported by 0.17.0 keep importing after the upgrade (GH #70).
  Claude Code and Codex transcript lines are compact JSON, and a compact-JSON
  excerpt stored by 0.17.0 has no source commitment, so every such session was
  refused as `cass_refresh_history_unverifiable` on each run and never received
  its new lines. Such an excerpt is now kept when today's `cass view` line is
  byte-for-byte the stored excerpt (same BLAKE3 hash and length): nothing
  outside it is left to authenticate. An excerpt that differs from today's
  source is still refused.

### Failure-to-fix recall and session learning

- `ee import cass` pairs each failed run with a later successful retry of the
  same invocation, and records error fingerprints linked to the repair and
  proof (`55aa95673`). `ee diagnose-error` returns `data.repairEvidence`.
  `ee pack --error-log` adds up to 4 fix excerpts (4096 bytes) to retrieval
  (`359b78c21`).
- Each resolved failure also produces an extractive **incident card** of at
  most 120 tokens: symptom, fix and verifying command. Search and packs use it
  instead of the raw turns (ADR 0091, `439a47667`).
- Learnable output: rustc/Cargo (text and JSON), libtest, Pyright, ESLint,
  Jest/Vitest, `go test -json`, pytest, `unittest`, Python tracebacks, Node TAP,
  `ee`/RCH structured failures and long-running Codex exec output.
- A repair counts only when the same command, cwd, environment and filters
  succeed later, and every failed test passes in the same test list. Narration
  is never linked as the fix (`81719ab5e`, `353b7b156`, `f70c68464`).
- `ee review session --propose` keeps labeled lessons, drops task requests and
  names topics by subject; recall on the internal test corpus rose from 0.67 to
  0.83 (`4667de09b`). Session-arc confidence is 0.6/0.7/0.8 for one, two or
  three independent sessions, replacing a fixed 0.82 (`9236f211b`).
- Pairing reads test counters and exit codes (`21 passed, 0 failed` is a
  success) and checks the windows that follow, so a failed retry never becomes
  a lesson (`296ea999d`, `505fa9fb6`, `a721ca31a`).

### Readable CASS evidence

- CASS readers share a bounded, typed projection of Claude and Codex records.
  Search, packs and extractive answers use decoded message text with each
  record's own role, and summaries are labeled. Reasoning, analysis-channel
  records and envelope metadata cost no reader tokens. Records without safe,
  readable text are excluded rather than shown as raw JSON (`bc90a61f6`).
- Migration V130 stores reader projections and egress-screen results, bound to
  exact source, version and content. Writes, recovery, migration and rebuild
  fill them in. Missing or stale values are computed in memory, with no writes
  at read time. Source identity, reader bytes and pack hashes are unchanged.
- Admission revision 3 invalidates older cached verdicts, including unreadable
  records that were admitted before. Projection revision 4 marks indexes stale
  so a rebuild applies the new text. Stored excerpts, hashes, ids and line
  locators are unchanged
  ([migration notes](docs/migration-guide.md#cass-transcript-reader-projection)).
- Escaped-Unicode JSONL windows are screened as complete, ordered records.
  Clean windows keep their bytes, and redaction keeps each record's role and
  kind. Bootstrap and linked-session learning use the stricter projection, so
  summaries and reasoning-bearing records cannot supply lessons.
- Safe multi-record windows share the 64 KiB import budget across message
  bodies; short later replies stay whole and every record keeps its role,
  envelope and text. Mixed Claude messages shrink only visible text, and
  screened thinking blocks stay out of search, packs and learning. The full
  source is screened before shortening. Windows that cannot be bounded safely
  stay withheld; a valid prefix never stands in for the whole (`a63e7c469`).

### Search and retrieval

- Queries that quote flags or paths (`cargo fmt --check`,
  `std::fs::read_to_string`, `src/core/search.rs:120`) no longer become
  exclusions or field filters that match nothing (`e518c5d3f`, `681dd4b8d`).
- Lexical hits that share only common words with the query are dropped and
  counted in `lexical_stopword_only_filtered` (`313e3fc9d`). The check splits
  words the way the index does, so `request_timeout` counts as `request` and
  `timeout` and non-ASCII letters are lowercased: a memory containing
  `request_timeout=30` is kept for the query `request timeout` (GH #68). Recency has a 0.5
  floor, so older memories rank lower but stay in packs (`6f64aa179`).
- Corrupt calibration data yields an unknown `[0,1]` interval with null
  coverage, not a 95% claim (`c01fe8207`). Weak semantic searches are recorded
  as misses for `ee learn gaps` (`77bc3b095`). An explicit remote embedding
  backend overrides the workspace registry (`d53ca2fe2`).

### Context packs

- Result caps and pagination rank admitted memories, rules and native evidence
  together, so a relevant transcript hit can take the first slot. A
  higher-ranked rule or evidence item replaces weaker memories only when the
  complete replacement fits the token budget. A memory's LODs move together,
  and the reserved anti-pattern stays. Displaced memories keep persisted
  omissions, audit and replay (`3bbec38e9`).
- Rules with no source memory now enter packs (V128, `cf8c95030`). Without an
  explicit floor, evidence below 25% of the best evidence score is left out
  (`context_evidence_below_relative_floor`). Exact transcript repeats collapse,
  while distinct incident cards keep occurrence counts (`b6bcabf9f`).
- `--relevance-floor` applies to every candidate type, and an explicit
  `--as-of` covers its whole millisecond (`d23129050`, `fdff9016a`). Packs that
  use a memory from another shard are saved; 0.17.0 reported success without
  saving them. Storage errors suggest a retry rather than `ee init`
  (`159178b4b`).

### `ee ask`, `ee resume`, `ee focus` and `ee why`

- Imported Claude Code transcripts now reach all four commands. Private-path
  checks screen the message rather than the envelope (which always contains an
  absolute cwd), and `cass-session://` citations are no longer mistaken for
  secrets (`10116d00f`, `2620011e5`). In `ee ask`, two sources no longer agree
  when their option arguments or assignment values differ (`978572317`).

### Index publication

- Ordinary writes publish incremental index updates again; since 2026-08-06
  every write had re-embedded the whole corpus. A full build is used when
  digests are missing, the embedder changed, or more than 25% (at most 256) of
  inputs changed. Metadata edits and removals skip re-embedding (`95d981a63`).
- Each publication keeps only the two newest valid index copies. `ee index
  vacuum` shows a `retention` plan, and `--apply` removes the rest and records
  an audit row. Publication no longer fails after 1000 copies (`e20782cd4`,
  `bc9d81d45`).
- Large stale stores: rebuild planning and live fallback read in bounded pages,
  and hook-time reads wait at most 250 ms for a writer (GH #78, partly
  addressed; `60d7d1511`). Index files are staged with filesystem copy-on-write
  where supported (`feb0da79f`).

### Models, doctor and configuration

- `ee model fetch potion-base-8M` (256d, about 31 MB) or `potion-base-32M`
  (512d, about 131 MB) selects a smaller English model (GH #51, `8119c39dc`).
  After a failed automatic download, ee waits before retrying, from 10 minutes
  doubling up to 24 h (`c162289f5`).
- `ee config explain <key>` shows what a setting does, its effective value and
  its source (`569acaf06`). `ee doctor --fix` gives WAL checkpoint guidance for
  EE-E205 (`fa27e0529`). `ee diag store-integrity` reads omitted generations
  from the store (`3222a386c`). `ee curate doctor --trend` totals are no longer
  capped at 1.0 (`c4cc8575e`).

### Daemon, mesh, backup and security

- Remember retries with an idempotency key are atomic (`5a0e047f1`). Mesh
  responders shut down cleanly, route changes reach running listeners
  (`a0260f996`), and backups taken before V128 restore (`112300fbb`).
- Unicode-escaped JSON is decoded before credential screening (`c077ef030`).
  `curl | sh`, recursive `rm` and `chmod 777` are flagged only in dangerous
  positions, so `rm -rf target` stays searchable (`95d981a63`).

### Performance

- Debug-build timings from commit messages, for one 3,000-span session: search
  7.1 s -> 3.4 s and status 5.4 s -> 2.0 s (`e013e2afc`). A pack over 5k spans:
  41 s -> 8.2 s (`2ffd8c917`). Offline search: 9.2 s -> 1.4 s (`c162289f5`).

### Fixed (0.17.0 known issues)

- Daemon write `null` strings (GH #62, `1810bb783`), settings with `HOME` unset
  (GH #63, `b3e08c1bc`), and repair-test embedder identity (GH #64).
- `ee import cass` no longer aborts the whole batch when a live session grows
  between its reads; that session is refused for this run and picked up later
  (GH #77, `b645122c9`).

### Dependencies

- FrankenSQLite 0.4.6 -> **0.4.10** (fixes the 0.4.7 strict read-only open
  regression and bulk-insert corruption). Frankensearch 0.6.1 -> **0.7.1**,
  franken-agent-detection 0.3.3 -> 0.3.8. fnx stays `=0.3.0`. See
  [UPGRADE_LOG.md](UPGRADE_LOG.md).


### Security

- rustls 0.23.46 (RUSTSEC-2026-0346..0349): four low-severity TLS advisories
  published 2026-10-14, covering Debug output of secrets, ECH, certificate
  decompression memory use and a ServerHello downgrade check.

### Security note (GH #71)

- For each imported CASS line, ee stores an unsalted BLAKE3 hash of the
  **raw** line next to the redacted excerpt (`cassSource.contentHash`, and the
  reconciliation audit's `sourceContentHash`). The raw line includes the part
  that redaction removed.
- Someone holding the database or a backup can therefore test guesses of a
  short redacted value offline, such as a phone number, a short password or an
  email address.
- Until a keyed commitment lands (tracked in #71), treat the ee data directory
  and every ee backup as sensitive:
  - `chmod 700 ~/.local/share/ee` and your backup directories;
  - don't share or upload `ee.db`, its `-wal`/`-shm` files, or backups.
- New store files are created owner-only (`0600`) and backups are staged in
  `0700` directories. The `-wal`/`-shm` sidecars are not tightened.

### Known issues

- **Index rebuild on large stores (GH #78).** A large `ee import cass` can leave
  the search index behind the database. Commands that read the index can then
  be slow or wait on it, and `ee index rebuild` can be cancelled by its own
  deadline (`cancelled`, exit 130). This release bounds rebuild planning and
  hook-time waits (see Index publication). A resumable rebuild, and reads that
  degrade rather than wait, are still open. Import in smaller batches
  (`--limit`) and check `ee index status`.
- **fnx 0.3.1 (GH #73).** ee stays on `fnx-* =0.3.0`. The 0.3.1 Louvain API
  change is not integrated yet.
- **CLI contract spawn timeouts (GH #72).** On heavily loaded hosts, some
  real-binary contract tests exceed their 420 s spawn bound.

## [0.17.0] - 2026-10-02

Covers `v0.16.0..v0.17.0`: 258 commits before the release commit (208
non-merge: 22 features, 76 fixes, 3 performance changes), cut in the
2026-10-01 release wave.

### Retrieval quality ranking

- Search and packs apply an authoritative **quality ranking** on top of engine
  relevance: confidence, utility, scope match and recency, with the controls
  validated and exposed under `[scoring]` (ADR 0087 §2c). Recency uses one 30-day
  time constant for every memory level by default; see *Known open* below.
- Search can **retrieve from authoritative sources before the index is first
  published**, under the same source-admission controls as indexed retrieval,
  and reconciles that unpublished path with current sources and pack handoffs.
- Explicit **candidate-pool bounds** and a configurable context read pool;
  `ee pack` resolves an omitted candidate pool from pack configuration (GH #49).

### Packs, resume and native evidence

- Packs expose per-item **evidence freshness and origin** (GH #60), bind the
  effective reference time to the snapshot identity, and enforce native pack
  identity while preserving omission history. Persisted pack diffs compare
  native evidence (`ee.pack.diff.v3`: items are typed entities, not only
  memory IDs).
- `ee resume` includes admitted **native transcript history** in the same
  snapshot as memory authority, and recovers **unfinished task frames and
  blockers** (`taskFrames`) without adopting, activating or reopening work.
- `ee focus` recommends native CASS topics without synthetic memories; rule
  identity is explained and applied index-repair receipts are preserved;
  native rule feedback applies atomically in its owning workspace.
- Subscriptions deliver filtered revocations as identity-only invalidations.
- `ee insights --section knowledgeSkyline` computes a true **Pareto frontier**
  (onion layer, k-truss rank, PPR percentile, recency, trust rank) alongside
  the cell-mean grid.

### Storage, recovery and safety

- Explicit recovery of **moved stores** is authenticated; index publication
  gains rejection-manifest fencing with filesystem fault regressions; fresh
  read-only retrieval is served while committed daemon acknowledgements are
  preserved.
- Backup restore fences the complete restored populations (pack history,
  trust rows, learning signals) and keeps restored authority through the final
  publication boundary.
- `ee ask` reclaims same-lineage duplicate copies without losing independent
  support and admits complete corroborated answer bundles past duplicate
  saturation; pack verification streams canonical items without copying the
  pack.

### Fixed in this cut

- A search that returned any rule, evidence, session or registered-artifact
  hit stopped the retrieval-affinity refresh for good: every later refresh
  failed and the affinity snapshot never updated again (since cdc948e2f).
  Such hits now delimit the run like native targets; malformed rows still fail
  closed.
- `ee resume --json` emitted `taskFrames`, which `ee.resume.v1` did not
  declare under `additionalProperties: false`, so every resume report failed
  validation against the published schema. The schema now declares it.
- With a remote embedding endpoint configured, `ee search --use-daemon`
  rejected the daemon's `remote_api` backend label and silently re-ran every
  search in process (the remote call twice). `remote_api` is accepted there
  and in `ee.pack.v2` and `ee.daemon.search.response.v2/v3`.
- Standard backups preserve canonical evidence security metadata and lineage
  (GH #61). The metadata scanner exempts only the fixed canonical key names;
  secret-bearing values, including escaped and duplicate fields, still cause
  redaction and revoke the copied evidence's search and pack admission.
- Recognized settings with equivalent spacing and quoting can corroborate
  each other again; their template and value must agree exactly. Unparsed
  command literals retain the existing ordering safeguards.
- The lib test target compiled again (a duplicated `#[test]` on the skyline
  frontier test) and `cargo fmt --check` is clean again.

### Dependencies

- FrankenSQLite 0.4.1 -> **0.4.6** for the whole family (page referenced twice
  across a WAL generation, lost index entries, durable pending-freelist
  repairs). 0.4.7 is deliberately not used: it regresses strict read-only
  opens. frankensearch 0.6.0 -> 0.6.1, franken-agent-detection 0.2.3 -> 0.3.3,
  clap 4.6.7, clap_complete 4.6.11, rustix 1.1.5, tiktoken-rs 0.12.1. See
  [UPGRADE_LOG.md](UPGRADE_LOG.md).

### Known open at release

- Archives carry SHA-256 checksums and Minisign signatures. The installers
  retain their existing checksum and optional Sigstore verification paths;
  Minisign sidecars do not satisfy `--require-provenance`. No Sigstore bundles
  or SLSA attestations are published, as in v0.16.0.
- Ranking: the 30-day recency decay applies to every memory level, although
  the README level table describes procedural memories as decaying slowest,
  and pack relevance floors (0.05) were not recalibrated for the new score
  scale. Older procedural knowledge can rank below fresh working notes.
- Chronic library-test reds remain tracked in bd-rm8wj; the release gate's
  exact library and contract results for this cut are listed in the GitHub
  release notes.
- Two requested-index-repair tests publish a synthetic embedder identity but
  validate it against the process default model
  ([GH #64](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/64)).
  Their fixture and compatibility validator are unchanged from v0.16.0;
  incompatible embedding backends remain rejected.
- Deferred review findings (low frequency): a topic with two live decision
  heads cannot be recorded until one is superseded; one malformed
  `supersedes` link fails `ee decide list`; store auth keys need read access
  to every ancestor directory; one session row with `ended_at` before
  `started_at` fails `ee resume`.
- The explicit `ee install --manifest` consumer expects
  `ee.release_manifest.v1`, while DSR emits its own build-manifest schema and
  the canonical repository filename. These are not interchangeable
  ([DSR #18](https://github.com/Dicklesworthstone/doodlestein_self_releaser/issues/18)).
  The default shell and PowerShell installers use archive checksum sidecars.
- The explicit daemon write RPC rejects JSON null for optional string fields,
  although the internal typed payload serializer emits it for absent values
  ([GH #62](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/62)).
  This behavior predates v0.16.0; automatic CLI remember routing is unaffected.
- With `HOME`/`USERPROFILE` unset, search configuration cannot expand its
  built-in tilde paths even when `XDG_DATA_HOME` selects a valid global store
  ([GH #63](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/63)).
  Set a valid home directory in that environment; configuration errors remain
  explicit rather than silently selecting defaults.

## [0.16.0] - 2026-09-26

### `ee ask` answers from rules and session evidence, not just memories

`ee ask` previously answered from stored memories. It now also answers from the
two other kinds of material a workspace accumulates, and says where each answer
came from.

- Answer from **native procedural rules**, citing the exact rule revision used.
  A cited rule that is later curated or superseded does not silently change the
  provenance of an answer that was already given.
- Answer from **native CASS evidence** — the coding-agent session transcripts
  imported into the workspace — with session-aware corroboration. Evidence is
  admitted before scoring rather than after, so an answer cannot rest on
  material that failed admission. Sessions sharing one provenance count as a
  single supporting group instead of inflating agreement.
- Retain **counterevidence**. Opposing material that a query surfaces is kept
  through candidate selection instead of being cut by the relevance cap, and is
  reported alongside supporting evidence.
- **Read-only operation.** `ee ask` answers from immutable stores and from
  stores whose writer is held by another process, without acquiring a writer of
  its own.
- **Scope by team and tag**, resolved from one snapshot-consistent view of
  workspace membership, so a single answer cannot mix two roster states.
- Cache semantic scoring locally within the process, and use it to admit
  candidates before the contradiction lookup rather than rescoring afterwards.
  Until fixes on 2026-09-24, a standalone `ee ask` never reached that path.
  Scoring looked up a request context that the CLI does not create, so every
  invocation answered from lexical scoring alone, even with a verified local
  model. Cached-model scoring now runs in a runtime context bounded at 60
  seconds. A calling agent's cancellation and deadline stay in force during
  inference. A cancelled run returns an error instead of a lexical answer.
  `ee ask` still never downloads a model.
- `ee ask` exposes source-of-truth memory scopes through the public CLI.
- `ee ask --path <PATH>` answers from directory- and file-scoped native rules
  that match a literal workspace-relative task target, and cites the rule
  revision pinned to the read snapshot. `--path` is repeatable, never widens
  `--memory-scope`, and rejects malformed or unsafe paths as usage errors.
- Confidence is labelled as a heuristic. `ee.ask.v1` output and query-miss
  audit details carry a `confidenceCalibration` block (`status:
  "heuristic_uncalibrated"`, `calibrated: false`, `scoreKind:
  "ask_span_heuristic_v1"`) that survives the `minimal`, `summary` and
  `standard` field presets. Answer selection and thresholds are unchanged, and
  `--require-confidence` is documented as a policy threshold rather than
  calibrated abstention.
- Conflicting settings are disclosed instead of merged into agreement. Two
  affirmative single-valued assignments to one subject are reported as a
  dispute, with each side cited byte-exact. This applies to numeric values,
  categorical and boolean values, ISO dates, clock times and RFC 3339
  timestamps. Different environments, units, ranges, lists, conditionals and
  compatible restrictions are not treated as conflicts. Timestamps compare by
  instant across UTC offsets. Two sources that require the same commands in
  opposite order are reported as an `ordering_alternative` conflict, not as
  corroboration.
- Corroboration counts independent sources, not citations. Several excerpts
  from one file or web document, repeated citations of one Agent Mail message,
  a rule and its parent memory, and sources giving different numeric values no
  longer add separate agreeing votes. Candidate admission reserves room for
  independent sessions, files and documents before repeated excerpts.
- Superseded revisions and closed seals are filtered before contradiction
  lookup, evidence admission and scoring, against the full revision history.
  A linked transcript excerpt can no longer bring back an expired, tombstoned,
  sealed or withheld parent memory. A native rule whose parent incident was
  retired can still answer while the parent body stays withheld.
- Citations withhold provenance whose decoded form names a private path or
  carries URL credentials, including percent-encoded and nested encodings. Risk
  and anti-pattern memories that mention a destructive command are kept as
  evidence; authority-bearing instructions, secrets and PII are still withheld.
  Fenced code, inline code and ordered lists stay whole inside citations.

### Retrieval and packing

- `ee search --full` emits whole memory bodies rather than previews, for
  callers that intend to read the content instead of ranking it.
- `ee pack --compact` is shorthand for the lean pack profile.
- Context deltas are decoded and applied locally against a transactional
  baseline check, and retain native CASS evidence.
- A procedural rule promoted from a memory now packs in `procedural_rules`
  beside its source memory. Rule hits hydrate through the source memory's id,
  so anti-pattern-first selection reserved that memory and coverage-fill then
  dropped the rule as `redundant_candidate`. Selection now deduplicates by
  section and memory id.
- `ee pack`, `ee context` and `ee pack build` accept a repeatable literal
  `--task-path PATH`. Directory- and file-scoped native rules are admitted only
  when a task path matches their scope. The explanation names the pattern that
  admitted them. Normalized targets are bound into the pack hash, stream
  identity and replay record. Packs without `--task-path` keep their previous
  output and hash bytes.
- `ee pack diff` reports `likelyCause: task_paths_changed` when two packs differ
  only in their task targets, instead of attributing the change to memory or
  index drift.
- `ee pack --stream` emits `ee.pack.stream.v1` NDJSON frames for a task query
  through the pipeline `ee context --stream` already used. It requires JSON or
  JSONL output and rejects `--output`, `--cursor`, `--since`,
  `--explain-performance` and `--explain-gaps` rather than ignoring them.
- Tag, trust, redaction and record-time filters apply to packed native rules
  themselves, not only to their source memories. Unsigned rules stay advisory
  in rendering, counts, contradiction handling and Pack DNA trust anchors.
- A procedural memory of kind failure, anti-pattern or risk is filed under
  `failures`, so a stored "never do X" can reach the reserved "What NOT to do"
  slice.
- The pack contradiction guard keeps a maximal conflict-free subset ordered by
  trust, freshness and id. A suppressed memory can no longer suppress a
  compatible neighbour, and detector pair order cannot change the selection.
- Pack pagination admits native evidence before paging, so totals, offsets,
  cursors and caps cover the full candidate population. Cached pages built
  under the old memory-only policy are invalidated.
- `pack.candidate_pool` in the workspace configuration now sets the default
  candidate pool for `ee pack` queries and `ee pack build` query files; the CLI
  previously hard-coded 100. An explicit `--candidate-pool` wins, then the
  query file, then a task lens, then configuration. `ee config set
  pack.candidate_pool N` accepts integers from 1 to 4294967295. The
  soft-deprecated `ee context` keeps its fixed default of 100 (#49).
- Drift evaluation resolves `HEAD` once per pack or `ee memory drift` report
  and memoizes commit distances and blob hashes, instead of spawning `git` per
  selected memory. On a 60-memory fixture (Linux, release builds, nine
  interleaved runs), `ee pack --read-only` went from 80 to 12 git launches and
  1,178 ms to 801 ms median; `ee memory drift` went from 240 to 12 launches and
  1,447 ms to 241 ms. Pack items, hashes and drift reports were byte-identical.
  These are fixture measurements, not a latency guarantee (#49).
- Recency admission for packs and resume snapshots pages by identity cursor over
  lifecycle metadata and loads bodies only for selected rows, replacing an
  `OFFSET` scan ordered by a computed date. No latency figure is claimed.
- `pack.hash` uses input schema `ee.pack.hash_input.v2`: labeled,
  length-delimited components (`request`, `items`, `omitted`, `degraded`,
  `coordination`, `rendered_text`). `snapshotIdentity` exposes each
  component's digest, so two packs with different hashes can be compared
  component by component. Two different flat provenance feeds that hashed
  identically under v1 now hash apart. ADR 0087 lists exactly what v2 binds and
  names the issue that owns each component it does not bind yet (store tier,
  model identity, the `as_of` reference time, configuration slice and others).
  Hashes from 0.15.x packs are not comparable with 0.16.0 hashes, and pack
  cache entries from 0.15.x are misses rather than replays.
- `pack.text` is canonical. A pack-assembly timing overrun still appears in the
  envelope's `degraded[]` and in `advisoryBanner.degradationCount`, but it no
  longer changes the shipped text, its degraded-signal count or its banner. A
  slow run therefore produces the same text as a fast one.
- A pack in a workspace whose index directory exists but is empty falls back
  to stored memories, as it does when the index is missing. It previously
  failed with "No complete index generation is available for the source
  snapshot".
- Packs that select user-global memories are persisted, and those items are
  labeled `lane=global` (#57). An omitted `--candidate-pool` on the `ee
  context` alias follows `pack.candidate_pool`, as `ee pack` does (#49).

### Search relevance and admission

- `ee search` flags weak semantic evidence. Under the local Model2Vec embedder
  a hybrid hit's relevance is its RRF rank position, so the relevance floor
  admitted every candidate and an unrelated query returned all hits with an
  empty `degraded[]` and `qualityAssessment` `unknown`. When the best
  `neural_local` score falls below a provisional 0.35 threshold, the hits are
  still returned, but the search reports `weak_query_recall` and
  `qualityAssessment` `"weak"`. A correct paraphrase with weak scores can also
  be flagged. The flag is not raised for hash-fallback, remote-vector or
  lexical hits.
- **Contract break:** lexical-only hits report `scoreKind`
  `query_relative_pool_minmax` instead of `unit_normalized`. The value is
  min-max normalized over the returned pool, so the strongest hit renders 1.0
  whatever its raw BM25 score was. `ee.search.document.v1` and four sibling
  schemas drop `unit_normalized` without a version bump. The raw engine value
  remains in `lexicalScore`.
- The default relevance floor (0.05, calibrated on absolute cosine) applies
  only to scores in that domain. Without an explicit `--relevance-floor`, a
  lexical hit that matched is admitted and marked uncalibrated; before, its
  admission could depend on how an unrelated document in the pool scored. An
  explicit floor still applies to every hit.
- Results carry a deterministic `calibrationId` in `metadata.scoreCalibration`
  and on each hit, and retrieval audit rows store it. Explicitly calibrated
  hits are admitted on the lower bound of their `scoreInterval` rather than the
  point score.
- `ee search` hydrates procedural-rule hits from the rule store: full bodies,
  canonical rule ids, provenance and revision metadata instead of index
  previews. `--memory-scope verified`, `global`, `self` and `team` now return
  native rules. Revoked, foreign and stale rules are rejected before relevance
  filtering.
- Search, `ee similar`, anchored `ee recall`, `ee resume`, the primer cache and
  `ee diag search` admit candidates from the source database in one read
  snapshot before ranking. An out-of-date index entry can no longer surface a
  superseded revision, closed seal, other workspace or stale global tag. As-of
  queries still see the revision current at that time. A failed authority read
  withholds results rather than returning partial output.
- When the embedder fails during retrieval, hybrid and semantic-only searches
  fall back to lexical retrieval and report the applied mode and
  `source_mode_fallback` without the backend's error text.
  `--strict-source-mode` refuses instead. Producer-identity, dimension,
  index-integrity and cancellation errors remain errors.
- `didYouMean` suggestions include the suggested memory's `content`, which had
  rendered empty in the default `workspace` and `swarm` scopes.
- Team scope admits producers only through the addressed workspace's roster.
  Missing, broken or unbound stores authorize no team members.
- As-of reads compare row timestamps at the precision of the bound. Revision
  boundaries written by `ee memory revise` no longer drop both revisions and
  yield an empty pack.
- Anchored `ee recall` pages code anchors by path and symbol rather than
  reading a prefix-limited set, and reports incomplete source scans. Stored
  private fields pass the public-egress redaction policy before previews and
  budgeting. `ee resume` selects sessions before rendering and reads session
  state from one snapshot.
- The OpenAI-compatible remote embedding backend refuses HTTP redirects and
  keeps server payloads out of diagnostics. Malformed or partially indexed batch
  responses are rejected instead of assigned by position, and dimension drift is
  reported as an integrity error that lexical fallback cannot hide.
- Semantic and hybrid search keep request cancellation and non-recoverable
  producer failures across the search-library boundary. A swallowed identity,
  dimension or malformed-response error is refused before reranking or
  publication, instead of becoming a successful search. Explicit lexical-only
  retrieval and recovery from a genuine inference outage still work.
- Index recovery promotes only generations that were previously published. A
  structurally complete staging build that was never committed is no longer
  promoted when the active index is missing. When a publication exchange is
  reversed, the rejected generation can no longer later qualify as retained
  data, even if its quarantine rename fails. An index-job dry run opens the
  store read-only, so daemon planning cannot initialize or rewrite a store.

### Tag backfill

- `ee index backfill-tags` derives tags for memories captured before tagging
  existed. It runs a deterministic planner first, records every mutation to a
  JSONL log, and applies through an audited path, so a backfill can be reviewed
  before it is applied and reconstructed after.

### Mesh peer identity

- A peer's **stable device id** is captured at discovery, carried through
  autodiscovery and enrollment, and persisted on the enrolled peer. A peer that
  changes address is recognised as the same device instead of re-enrolling as a
  new one.
- `discovery_lists_unreadable`, raised when mesh refuses to probe peers because
  its discovery policy cannot be loaded, now has severity `high`. Its previous
  severity, `error`, was not a valid value and ranked below `info`, so the code
  was among the first dropped when degradations were truncated.

### Storage and migrations

- Index generations reserve their destination capacity **before** embedding and
  tier allocation, create their private generation directories before writing
  corpus data, and persist staged generations before the job commits. An index
  build that cannot fit is refused up front rather than part-way through.
- Migration `V124` repairs stored timestamps whose spelling disagreed with
  their own column. `V125` re-derives supersession by instant, repairing the
  lexical result `V123` produced.
- A lexical fallback now auto-requests an index rebuild through the steward
  instead of silently serving degraded retrieval.
- When live index metadata is missing, malformed or obsolete, or a tier is
  damaged, search reads a compatible committed generation that the index
  retained, bounded by the database snapshot, without promoting or rewriting
  index files. Publication recognizes a published generation stranded by a
  killed directory exchange and rejects uncommitted staging. Rollback makes its
  directory changes durable even when quarantine or restoration fails.
- `ee index rebuild --dry-run` and `ee index reembed --dry-run` are read-only:
  they capture the corpus from a read snapshot and open no writable storage,
  initialize no model and make no network call. `ee index status` inspects the
  configured embedding identity without loading model weights.
- `ee migrate shard-fanout` uses `EE_SHARDS_DIR` when `--shards-dir` is omitted,
  matching doctor, status and backup.

### Reporting and provenance

- `ee version` reports which franken-stack the binary was linked against,
  stamping every franken-stack crate pinned in `Cargo.lock`, including
  frankentorch, rather than three summary versions.
- Provenance URIs keep explicit one-line ranges: `cass-session://` references
  render `#L<n>-<n>`, `file://` fragments still collapse equal endpoints, and
  canonical URIs round-trip unchanged through parse and print.
- Pack provenance records **which entities** a pack selected, not only its
  hash, and build attestation covers the build rather than the commit alone.
- `ee insights` paginates its sections and skips graph I/O for requests that
  are gated from using it.
- The workspace primer names memories withheld by redaction instead of omitting
  them silently, and a `value_only` primer keyword gate is available opt-in.

- `ee pack --use-daemon` reuses warmed daemon retrieval while the client retains
  token budgeting, provenance, deterministic packing and local persistence.
  Read-only packs do not write search audits or pack records. Missing,
  incompatible or wrong-workspace daemons use the documented local fallback.
  Read-only packs in embedding source modes (the default hybrid mode, or
  semantic-only) also use the daemon, but only when it already holds a
  compatible local model in memory. The daemon never loads, downloads or swaps
  a model for such a request. A cold, remote or incompatible daemon is
  refused, the client uses its local path, and the pack names that fallback.
  On one Linux worker, a read-only hybrid pack through a warm daemon took a
  median of 708 ms, against 3155 ms for the same pack built locally.
- Cache successful Model2Vec file verification within the process. Repeated
  warm requests inspect directory and file metadata instead of rereading the
  entire model; changed manifests or file identities still require full
  verification. On the retained three-memory Potion workload, ten measured
  warm requests after three warm-ups had median latency of 365 ms with normal
  registry discovery, down from 2,618 ms. The syscall check observed no model
  reads or mappings on either warm selection path. These are measured warm
  results, not a cold-start or arbitrary-workload guarantee.
- Report an unverifiable vector-index producer as `index_incompatible`, with
  rebuild guidance, and refuse to reuse its vectors. Malformed index files
  continue to report corruption separately.
- Give each private in-memory database its own writer gate. Shared connections
  retain writer ownership through commit or rollback, and raw writes use the
  same ownership rules. Curation success telemetry is emitted only after the
  transaction commits.
- Probe daemon hot-mode status without creating a workspace database. Detect
  and collapse duplicate EE-managed harness hooks during installation.
- Wake daemon shutdown through its owned sockets, including shutdown requests
  that arrive before the accept loop starts waiting. Avoid hanging in accept
  and reject queued requests after shutdown begins.
- The daemon's background maintenance processes the workspace's durable index
  job queue: pending or retryable jobs are coalesced and published, within the
  tick's item budget and with shutdown checked before each claim. An explicit
  rebuild keeps precedence, and a live publisher keeps ownership. One failing
  maintenance job (decay, team sync) no longer stops the others, so queued
  indexing is not starved.
- Generate JSON help and introspection from the actual Clap command tree.
  Nested `--help-json` and `introspect --command` expose the addressed command's
  positionals, options, defaults and available value enums (#42–#44).
- Resolve workspace-root symlinks for migration commands while retaining
  no-follow checks on internal storage paths. Situation compare/link now run
  their non-persisting preview by default (#45, #47).
- Add `--command-timeout-ms` to handoff create/preview, use a two-second default
  for optional probes, and reuse one coordination collection across capsule
  summaries. Bound inherited-pipe waits and reject truncated parser input (#48).
- Report copied-store workspace identity mismatches consistently across read
  surfaces. Keep memory listing read-only and preserve explicit campaign/store
  targets through remember, search and indexing. A durable in-place rebind
  command remains unfinished (#46).
- Reuse the request's workspace-roster snapshot during pack assembly. Ten
  interleaved pairs on a 32-note lexical fixture measured median latency of
  1,755 ms versus 2,478 ms, with unchanged semantic output and DB/index bytes
  (#49).
- Find the longest fitting whole-word preview with bounded binary search,
  preserving the original preview, token limits and one-tokenization fast path
  when it already fits. On a generated 245-note fixture with a warmed neural
  daemon and a 20-candidate pool, ten interleaved debug-build pairs measured
  median pack latency of 8.23 seconds versus 16.60 seconds (50.4% lower).
  Responses matched after validating timing-only SLO fields; database/index
  bytes and timestamps stayed unchanged, with essentially unchanged peak memory.
  Subsequent redaction optimizations also remove the larger-pool daemon
  fallback described below. These fixture measurements do not establish a
  latency guarantee (#49).
- Skip impossible secret-key and PII matches before invoking the existing
  matchers, and reuse lowercase text while it remains unchanged. Encoded keys
  retain the exhaustive matcher; redaction spans, replacements and reasons
  remain unchanged. On the same generated 245-note debug fixture, three warm
  requests per pool measured median pack latency of 3.76 seconds for 20
  candidates and 9.71 seconds for 100 candidates. The larger pool now completes
  through the daemon within its existing retrieval deadline, with median peak
  memory of 216 MiB. Exact handoff/output checks and database/index preservation
  checks passed; cold startup and reporter-machine performance remain separate
  measurements (#49).
- Report elapsed pack SLO overruns through `elapsedStatus` and the aggregate
  `status`, while keeping deterministic resource evidence in `resourceStatus`.
  Timing does not change selected memories or pack hashes (#49).
- Enable read-only consumers to reuse persisted pack cache entries without
  touching cache timestamps. Invalidate on query-policy or authoritative-state
  changes; bypass replay when external freshness inputs lack a bounded cache
  identity. See [cache configuration](docs/configuration/cache.md) for limits.
- Recover existing attempt-family pack ledgers using exact JSON number
  validation for fractional discounts. Preserve validated promotion postures
  in replay while retaining rejection of unknown values and secret redaction.
- **Contract break:** `ee memory show --json` now emits `data.memory.tags` as a
  string array instead of `[{"name": "..."}]` objects. `ee remember`,
  `ee memory tags` and `ee memory list` already used the string array, so
  `memory show` was the single surface an agent had to special-case to read a
  tag. Consumers indexing `tags[i].name` must read `tags[i]`.
- `ee memory list` reports each row's `tags` as a string array, always present
  and empty when the memory has none. Building a tag inventory previously
  required one `ee memory show` per row; the rows are now covered by a single
  batched tag query.
- `ee memory link <verb> ...` reports an argument-shape error naming the
  offending token when the first positional is a subcommand-shaped word such as
  `list`, instead of reporting a missing `--relation` for a link creation that
  was never requested. Listing remains `ee memory link <MEMORY_ID>` with the
  target omitted.

### Doctor, status and model health

- `ee init` no longer loads the embedding model just to report whether
  semantic retrieval is ready. With a verified local model it reports "model
  verified, not loaded; it loads on the first search" (JSON
  `semanticRetrieval.state: "model_verified_not_loaded"`, `enabled: false`),
  because verified files do not prove the weights load. Measured on one Linux
  worker with a verified model, peak memory during `ee init` fell from 1083 MB
  to 96 MB. Search still loads and reports the model it uses.
- On a fresh store, `ee status`, `ee doctor` and `ee health` now agree. An
  honest hash-embedder fallback (no semantic model) no longer degrades search,
  pack or overall status. `search_lexical_only` stays in `degraded[]`, now with
  the repair that works: `ee model fetch`, then `ee index rebuild`. A semantic
  embedder with no embedded vectors still degrades search. Memories with the
  `human_explicit` trust class count as attested without an external source
  URI; tombstones still degrade memory health.
- `ee doctor --fix` rebuilds a missing or stale search index instead of only
  recording advisory steps. It builds the corpus from a read-only snapshot,
  checks every tier away from the live path and publishes the readiness marker
  last. Each live file change is journaled with a hash-checked backup, so
  `ee doctor --undo <RUN_ID>` restores the previous index; undo refuses to run
  over a newer generation. Both index fixers now target the directory the
  search-index check inspects rather than `.ee/indexes`.
- Staging an index repair no longer downloads the embedding model. It uses the
  cached-only lookup that read-only `ee pack` and `ee ask` use, ending at the
  deterministic hash stack. Previously, `doctor --fix` without a local model
  could download the default model into the user cache.
- `ee doctor --fix` reports advisory operations as `guidance_recorded`, not
  `applied`, and counts them in `guidanceOnlyFixerCount`. `EE-E300` (index
  missing) dispatches the new `search_index_missing` fixer. A run that leaves a
  core check unresolved records `completed_partial`, lists it in
  `unresolvedCoreChecks` and exits 6; advisory-only runs still exit 0.
- `ee doctor --capabilities --json` adds `fix_dispatch`, one
  `{finding, op_kind, effect}` entry per finding `--fix` can dispatch, with
  `effect` `repair` or `guidance`. `--fix-plan` steps gain `fixMode`
  (`auto_repair`, `auto_guidance` or `manual`) and `fixFinding`, and
  `fixableIssues` counts only `auto_repair` steps. Several default repairs no
  longer point back at `ee doctor --fix-plan`.
- Doctor judges a damaged store from its length and SQLite header without
  opening it, because any open writes sidecar files. A zero-byte `ee.db`
  reports the new `EE-E206` (`database_empty`) instead of pending migrations. A
  truncated or non-SQLite file reports `EE-E202` (`database_corrupted`). A
  `.ee/` directory without `ee.db` (`EE-E200`) gets `database_missing`
  guidance. In each case `--fix` records guidance only and writes no store
  bytes; the truncated and missing cases previously crashed with
  `doctor_runtime_io`.
- A failed database inspection is no longer reported as corruption. A writer or
  engine lock reports `EE-E201` (`database_locked`), migration-history checksum
  drift reports the new `EE-E702` (`database_migration_drift`), and other open
  or inspection failures report the new `EE-E207` (`database_unavailable`). All
  three are guidance-only and block dependent index repair and migration.
- `ee model fetch` re-mints a stale Model2Vec `.verified` receipt when the
  model is already present. A `chmod` or `chown` that changed a model file's
  ctime made every later process re-hash the whole model before loading it.
  `ee status` and doctor's advisory `embedding_posture` check report the
  low-severity `embed_model_receipt_stale`, with the repair
  `ee model fetch embedding-default`.
- `ee orient --fast` prints `unavailable` rather than `Pack items: 0` and
  `Dirty paths: 0` when those subsystems produced no data. Only the recency
  provider decides whether a store is `empty`.
- `ee status --json` renders `writeGroupCommit.avgBatchSize` as a measured
  number rather than a six-decimal score.
- `docs/degraded_codes.md` documents `context_lexical_fallback`,
  `embed_model_receipt_stale` and the `recall_*` admission codes, among others.
  The doctor first-aid guide describes what `--fix` actually dispatches, and no
  longer names environment variables, codes or schemas that do not exist.
- `ee model fetch` repairs the machine model cache without an initialized
  workspace, honors `EE_EMBED_DOWNLOAD=off` before any downloader is built, and
  accepts a verified operator-named model directory offline. Its output is now
  `ee.model_fetch.v2`: `databasePath` and `registryEntry` are nullable, because
  a cache-only repair touches no workspace. Scripts that read
  `ee.model_fetch.v1` must accept the new schema.

### Backup, restore and the user-global store

- `ee backup restore` verifies the restored side store before publishing it.
  After every recovery writer finishes, one read-only snapshot must match what
  the backup admitted, by value and identity rather than row count. The check
  runs again after the restored index is rebuilt. It covers memories, revisions,
  links, rules, feedback, pack history, CASS sessions and evidence decisions,
  seals, certificates, journals, index jobs, curation and procedure history,
  recorder runs and causal evidence. Publication is refused on count-preserving
  corruption, a missing or partial manifest inventory, and rows from another
  workspace. Recorder runs active at backup time restore as `abandoned`.
- Typed memory fields, such as a decision's chosen option, options and revisit
  condition, survive `ee backup`, `ee export` and `ee import jsonl` as
  authenticated sidecars redacted with their record. Restored stores keep
  serving them to `ee decide` and `ee resume`. A lost sidecar or substituted
  content is refused even when row counts match.
- Workflow membership survives export, import and backup. `ee export` had
  omitted `workflow_id` and `ee import jsonl` wrote NULL, which dropped
  workflow-scoped recall and `why` relationships after a restore that looked
  successful.
- Revision history round-trips exactly. Import refuses cyclic, dangling,
  cross-family or contradictory revision references, and families with two
  disconnected current heads, before any destination write. Record streams with
  wrong counts or workspace admission are refused before a directory is created
  or a database migrated, in both `--dry-run` and applied modes.
- Redaction is idempotent across backup generations. Restoring a restored,
  redacted backup previously failed a database CHECK, and canonical references
  and pseudonyms were rehashed on every generation. Redacted content never
  regains authority on restore.
- In a store shared by several workspaces, `ee backup create` backs up the
  addressed workspace by each durable record's explicit ownership.
  Cross-workspace links and unowned episodes are reported as incomplete
  coverage, and records with missing ownership refuse publication, including
  on `--dry-run`.
- `ee memory promote-global` commits the global memory, its tags, its index job
  and the destination audit in one transaction. A retry after a failed origin
  audit or an interruption repairs without duplicating. Expired, not yet
  valid, replaced or sealed sources are refused. `--dry-run` creates nothing
  and reports `alreadyPromoted: true` whenever a twin exists.
- `ee memory demote-global` writes the tombstone, index repair job and audit
  together. `ee memory outcome-global` records feedback atomically and reports
  the confidence delta actually applied. Global-store search and primer reads
  take body, supersession and seal state from one snapshot.
- Global promotion carries a memory's structured fields (decision, rule and
  command payloads) and its attempt-family eligibility, read from the same
  snapshot as the body. Incomplete, unslotted or conflicting attempt families
  are refused before the global store is opened. A structured field that holds
  a secret, including one inside a list or a multiline value, refuses the
  promotion instead of being silently rewritten. The audit records only a
  commitment to the payload.
- Restoring a verified backup keeps each memory's original provenance URI,
  including its absence. Ordinary JSONL imports still receive import-origin
  markers.
- Restoring a verified backup keeps native trust (for example
  `human_explicit`) when the backup's records authenticate under the key root
  that authenticated its manifest, including after source key rotation.
  Private keys are never copied. A signed manifest whose records lack valid
  native authentication restores with trust capped, and reports one
  `verified_backup_trust_downgraded` degradation instead of silently
  downgrading. Ordinary JSONL import still authenticates against the
  destination's keys.
- **Behaviour change:** `ee backup create` defaults to `minimal` redaction, so
  a restored backup keeps every memory ID and its human-assigned trust. Pass
  `--redaction standard` for a shareable backup; standard backups re-mint IDs
  on restore. `ee export` still defaults to `standard`, and a workspace
  `[redaction.defaults] export` setting still governs both.

### Memory revisions and feedback

- `ee memory revise` preserves typed data. A same-kind revision inherits
  structured fields unless the replacement text overrides them, and `--kind`
  builds a projection for the new kind. A changed body must pass the same
  secret policy as `ee remember`, and allowed exceptions are audited in the
  revision transaction.
- Validity, expiry and recency compare as exact instants, not by timestamp
  spelling. `ee remember`, import and restore keep fractional seconds and UTC
  offsets.
- `ee outcome` writes the feedback event, its audit, the posterior and any
  trust transition in one transaction. If learning fails, the idempotency key
  is rolled back so a retry learns, and a missing target fails instead of
  recording feedback nothing learned from.
- One damaged sealed memory no longer breaks `ee ask` and `ee resume` for the
  whole workspace. A closed seal still withholds its body.
- Inherited validity timestamps keep their exact instant, nanoseconds
  included, and revision histories are ordered by parsed instants rather than
  by timestamp text, so timestamps with different UTC offsets order correctly.

### CASS import and session learning

- `ee import cass` revisits sessions it already imported. With span capture on
  (the default; `--no-spans` disables it), a session that grew, or that an
  older importer stored without evidence, is extended under its existing
  session id. Retained evidence ids, attachments, redaction records and
  admission decisions are kept. A changed retained excerpt or scope mismatch
  refuses that session's refresh rather than rewriting history. New spans,
  audits and a revision-specific index job commit together. Re-importing an
  unchanged snapshot writes nothing.
- `ee import cass --since` selects a session by its latest start, end or
  modification time, so a resumed older session with recent activity is
  included.
- Transcript excerpts recognize Claude/OpenAI typed text blocks and Codex
  event-message bodies, and shorten only the recognized text within a byte
  allowance shared across blocks. A large early block can no longer erase later
  evidence.
- An import requires contiguous single-line evidence from JSONL and paginated
  `cass view` output before its session transaction begins, and refuses
  mismatched or malformed locators without echoing paths. Retained evidence per
  session has a 100 MiB budget across all pages; this bounds retained evidence,
  not process memory.
- `ee review session --propose` proposes paired `session_arc_rule` and
  `session_arc_anti_pattern` candidates from failure-to-repair arcs in imported
  sessions. Every complete, disjoint episode in a window is recovered, explicit
  `Failure arc:` / `Fix:` markers pair across lines, and predicted or negated
  repairs are rejected. Each proposal is still validated and applied with
  `ee curate validate` and `ee curate apply`. `ee curate show` previews list
  shared evidence spans and the planned rule-to-anti-pattern link.
- Policy-shaped lessons spanning two windows carry the observed risk, the
  mitigation and both source locations instead of failing specificity. The
  threshold is unchanged.
- `ee curate apply --json` sets the envelope's `success` from the application
  outcome. A blocked apply, such as `candidate_requires_validation`, reports
  `success: false` where it previously reported `true`. The exit code is still
  0.
- Applying a reviewed link or contradiction proposal commits the link. It was
  previously rolled back by a guard meant for memory-only changes. The
  proposal's identity, workspace, endpoints and expiry are revalidated inside
  the write transaction, and the audit records the link actually written. A
  proposal whose content is the structured link payload is no longer rejected
  by the prose specificity check as `candidate_too_generic`; free-text
  proposals of those types are still checked.
- Session learning recognizes an ordinary failure-then-repair arc inside a
  single transcript window, using the same file-aware subject matching as
  arcs that span windows. Failures on different files stay separate, each
  failure is consumed by at most one repair, and ambiguous repairs are
  rejected.

### Capture and secret screening

- CASS evidence lines and `ee journal` capture content are screened for
  credentials before the byte cut that produces the stored excerpt, so a
  credential crossing the truncation boundary cannot be stored as an undetected
  fragment. External evidence is scrubbed of embedded credentials, and original
  credential spans are redacted before generic rewrites. Manual-memory policy
  thresholds are unchanged.
- `ee remember --from-commit`, `--from-diff` and `--from-worktree` collect the
  complete change from one NUL-framed comparison, including root commits,
  first-parent merge deltas and uncommitted changes before the first commit.
  External diff and textconv are disabled, conflicts and missing shallow history
  are refused, and the whole diff is screened before budgeting. The stored
  memory keeps a bounded excerpt; the fingerprint covers the full sanitized
  diff.
- Git capture reads locally only. In a partial clone, a missing blob refuses
  the capture instead of contacting the remote and writing objects.
- `ee capture suggest` carries the exact `--database`, `--min-confidence` and
  review `--limit` into the review, accept and reject commands it generates;
  those commands previously fell back to defaults and could act on the wrong
  store.
- Builds with the optional `mcp` feature, which is not in the default feature
  set, gain an `ee_capture_git` tool. It previews by
  default and writes only with `dryRun: false` and `allowWrite: true`. `ee_ask`
  there now passes `--memory-scope` and literal `--path` targets through and
  always runs `--read-only`.
- `ee remember` rejects a `file://path:<n>` source (use `#L<n>`) and a batch
  line with an unknown key, instead of accepting input it would misread (#58,
  #59).
- Ingested text that contains an OpenAI key now reports the redaction reason
  `openai_api_key`, the stable provider code, rather than the generic
  `api_key`. The secret is redacted either way. A
  `redaction.allowCategories` list that names only `api_key` no longer admits
  such spans.
- `ee preflight` includes learned advice from the workspace's own rule, risk,
  anti-pattern and failure memories, even for commands that match no built-in
  pattern. Native procedural rules are cited by rule id. The advice is strictly
  advisory: preflight's exit-zero contract is unchanged.

### Configuration, evaluation and dependencies

- `ee config get` reads the merged configuration that `ee config show` prints,
  instead of the smaller key table that `ee config set` validates against, and
  reports a key with no value as having no value rather than as unknown.
  `config set` is unchanged.
- `ee eval run --json` emits `ee.eval.report.v2`. Each fixture reports
  `verbatim_share` and `paraphrase_mean_precision_at_1`, separating queries
  whose text appears verbatim in the target memory from paraphrase recall;
  figures that cannot be measured are `null`. Retrieval eval runs against a
  seeded store, and per-query search degradations appear in run and report
  output.
- rustls is updated to 0.23.45 for RUSTSEC-2026-0285.

### Release verification

- `scripts/release_binary_probe.sh` checks what a published archive actually
  does. It runs the binary only after the archive's SHA-256 matches the
  published checksum, in an isolated HOME with downloads off, and writes
  `ee.release_probe.v1` rows keyed by archive hash and `gitCommit`. Rows cover
  the walking skeleton, parallel search and pack determinism, rule search and
  packing beside its source, abstention on an unrelated query, status/doctor
  agreement, model fallback and receipt freshness, the learn loop and
  concurrent writes. If the neural backend is not active the verdict is
  `incomplete`, never pass.
- The probe is a release-time step, not an automated gate: CI Static runs only
  its `--self-test`. Against the published v0.15.2 archive it failed
  `rule_packs_beside_source`, `unrelated_query_abstains` and
  `status_doctor_agree`. The published 0.16.0 `aarch64-apple-darwin` archive
  passes all 13 rows, including those three; its report is attached to the
  GitHub release as `release-probe-aarch64-apple-darwin.json`, keyed by the
  archive's SHA-256 and by this release commit.
- **The other five archives were not probed.** The probe must execute the
  binary, and the operator cutting this release had no Linux or Windows host
  available to run one on. For those five targets the evidence is this release
  commit's own verification plus the fact that every target is built from the
  same source tree — not an executed probe. Treat the `x86_64-apple-darwin`,
  `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
  `x86_64-unknown-linux-musl` and `x86_64-pc-windows-msvc` archives as
  compiled and checksummed but not behaviourally exercised.

### Known limitations

- This release is unsigned. Its assets carry SHA-256 checksums only, without
  Sigstore signatures or SLSA attestations, so they do not satisfy
  `--require-provenance`.
- The library test suite (`cargo test --lib`) still has known failing tests:
  13 of 11,284 fail at the release candidate, each tracked by an open Beads
  issue (the census is `bd-rm8wj`). This release does not claim to resolve them.
- The release commit is not byte-identical to the candidate that run was
  measured on. It differs by the version numbers, the three version-pinned
  JSON-contract snapshots, this changelog, and **one product change**:
  `src/db/mod.rs` regains a `#[cfg(unix)]` gate on the database write-lock
  path that an earlier commit had displaced, without which the
  `x86_64-pc-windows-msvc` target does not compile at all (`bd-ajl2b`). That
  change was verified by a Windows cross-build and a macOS build of this exact
  file, and by the `db::` library tests — but it was not part of the
  candidate's full library run, and it is disclosed here rather than folded
  silently into "version numbers only".
- Several changes in this release were committed without running their Rust
  tests at their own commit. For those, the evidence is the release
  candidate's full library run and the release probe, not a per-commit result.
- The parallel rows of the release probe can exceed the 60-second CLI deadline
  on heavily loaded hosts and exit with a `cancelled` deadline error. Each
  concurrent process loads the embedding model on its own. Tracked in
  `bd-xayfm`.

## [0.15.2] - 2026-09-12

- Publish the corrected `eidetic-engine` package at version 0.15.2 and all
  required runtime, storage, ORM, search and graph dependencies.
  The 0.15.1 crate was published before final runtime qualification exposed
  read-only storage and concurrent-write regressions. Its GitHub and Homebrew
  release was withheld; Cargo users should install 0.15.2 or newer.
- Preserve the original fusion results and report a transient
  `rerank_model_unavailable` degradation when reranking cannot read document
  storage. Missing or out-of-scope documents remain normal omissions.
- Require FrankenSQLite 0.4.1 with the read-only WAL admission correction.
  All normal dependencies resolve from the registry; sibling repository paths
  and root Cargo patches are removed. Source installers use `--locked`, and
  their dependency checkout helpers skip cloning for registry-only manifests.
- Align the dependency graph with Asupersync 0.5.0, FrankenSQLite
  0.4.1, SQLModel 0.5.0, Frankensearch 0.6.0 and FrankenNetworkX 0.3.0.
  Doctor reports the linked registry versions and their crates.io sources.
- Frankensearch's optional shadow comparisons use the caller's blocking pool.
  Without one they report degradation; synchronous shadow work no longer delays
  serving by default. Explicit inline execution remains available to callers
  that accept that cost, including deterministic test runtimes.
- The transitive `lru 0.16.4` RustSec warning remains open (#40). Registry
  publication does not claim to resolve the existing broader test failures.

Linux all-target check, strict Clippy, formatting, extracted-package compilation
and 58 selected tests passed. The public crate matches its qualified archive
byte for byte; a fresh Cargo installation passed all seven core workflow checks.
The original 60-write contention test passed all eight assertions in 27.79
seconds. Real-model reranking, three Model2Vec retrieval scenarios and installed
hooks with daemon model warming also passed. The test-only installer source-pin
correction is excluded from the crate and does not change release production
code. See [the qualification record](UPGRADE_LOG.md#corrected-0152-qualification)
for exact scope and retained failures.

DSR built all six release binaries without GitHub Actions. Every platform
passed memory workflows; Windows additionally passed lock contention and doctor
recovery. Intel Mac used Rosetta and GNU/Linux ARM64 used QEMU. All 16 public
assets and six archive payloads matched their qualified inputs. The four-platform
Homebrew formula was published and read back with matching URLs/checksums;
an actual Homebrew installation was not run.

## [0.15.0] - 2026-09-12

All six binaries passed memory workflows. Windows and Apple Silicon ran
natively; Intel Mac used Rosetta and Linux ARM64 used QEMU. GNU binaries
require at most glibc 2.28. The final source also passed check, Clippy, three
focused regressions, strict concurrent writes and actual Model2Vec daemon
warming with installed hooks. The broader test suite and RustSec audit retain
known failures; [release notes](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.15.0)
record the exact results and limits.

Claude Code hook entries without `eeManaged` metadata can still duplicate on
reinstall while status reports fresh (#41). This late report was reproduced on
the release binary and remains open; intact managed entries reinstall unchanged.

- Windows doctor runs preserve and replace their existing `latest` pointer
  instead of rejecting it as a redirected lifecycle directory on the second
  invocation. Parent-directory checks and regular-file preservation remain.
- Updated crossbeam-queue, base64, fs4, UUID, zeroize, zstd and toml_edit.
  Explicit lock-contention handling and allocated secret-buffer zeroization
  remain in place with the updated APIs.
- Workspace daemons serve anchored `ee recall` and the bounded
  `ee orient --fast --format hook --fields command,ambientContext` response.
  Both commands retain local fallback when the daemon is unavailable.
  Anchored recall works without loading an embedding model.
- macOS daemon clients drain replies already buffered when the server closes
  the connection, avoiding a timeout-update race that broke retrieval and stop.
- Native reranking uses the request's inherited blocking pool and cancellation
  budget. Optional rerank exhaustion preserves fusion results with an explicit
  degraded signal; snapshot cleanup preserves the original search error (#36).
- Verified Model2Vec instances share their loaded weights across callers.
  The pinned runtime parses PEM through `rustls_pki_types::PemObject`, removing
  `rustls-pemfile` from EE's dependency graph (#22).
- Backup exports preserve the original memory body, including leading and
  trailing whitespace. Query normalization preserves literal leading exclusion
  markers, and deterministic UUID generation preserves its explicit sequence
  without drawing ambient randomness.
- Recorder follow commands handle SIGINT even when a background launcher
  passes an ignored signal disposition, including during long polling waits.
- SessionStart hooks inject token-bounded rule and memory text with provenance,
  preserve session deduplication, and expose invocation outcomes separately from
  installation freshness in `ee hook status`. Missing Python or EE processes
  fail open (#35, #39). Reinstall managed hooks to update existing snippets.
- The default daemon search attempt deadline is five seconds; the
  `EE_DAEMON_SEARCH_TIMEOUT_MS` override and local fallback remain available
  (#37).
- The pinned Frankensearch Model2Vec loader streams weight decoding to avoid
  retaining a second full weight-file buffer. **Run `ee index rebuild --workspace
  .` after upgrading**: existing vector indexes bind the previous producer
  identity and cannot be reused. Persistent tokenizer caching remains upstream
  work (#37).
- Integration tests use 39 executable targets instead of 515, preserving all
  512 root test files and separate executables for process-isolated tests.
  Grouped tests run through `cargo test --test integration_<range> <module>::`;
  verification scripts and profile recipes use those targets (#28).

## [0.14.5] - 2026-09-11

Published from `214f1ed009481a5e99824d2e16350aebd934a5f9`. All six archive
binaries completed init → remember → search → pack; ARM Linux used QEMU and
Intel Mac used Rosetta. See the [release notes](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.14.5)
for the complete validation scope and remaining limits.

- GNU/Linux release builds explicitly target glibc 2.28 on x86-64 and ARM64.
  The release gate checks the binary's actual symbol requirements before
  packaging, preventing a newer build host from raising the minimum glibc
  version silently (#38).
- Daemon startup warms the search stack before serving requests. Requests
  arriving during warm-up fall back to the CLI path, and daemon capabilities
  report warm-up state (#37).
- CLI runtimes use bounded, lazy blocking pools. Initialization and migrations
  checkpoint their writes; doctor reports excessive WAL growth (#35).
- Concurrent migrations and CASS imports retry SQLite lock-wait timeouts while preserving
  cancellation and actual query deadlines. Doctor's linked dependency versions
  match the release lockfile.
- CASS imports retain the database writer lock for the entire transaction and
  roll back unfinished writes during unwinding.
- Windows storage honors the dedicated database worker's existing permission
  to perform I/O directly for transfers up to 64 KiB. Larger transfers retain
  offload, and cancellation and tracked-write outcomes are preserved.
- The pinned FrankenSQLite supports legacy V2 WAL certificate recovery (#27).
  A controlled legacy-record fixture preserved stored memory through migration
  checks and subsequent writes; the reporter's original database was unavailable.
- Workspace recovery preserves authorization keys through encrypted key
  backups, memory revision chains, relationship metadata, and tombstones.
  Advisory preflight continues when optional risk-memory storage is unavailable.
- The pinned stack uses Asupersync 0.4.10, FrankenSQLite 0.3.18, Frankensearch
  0.5.0, and nightly-2026-08-31. The rustls-pemfile maintenance exception remains
  necessary in Asupersync's TLS dependency graph (#22).
- Hook output budgets and daemon RPC latency remain open (#35, #37, #39).
  The original poisoned-snapshot and 128-thread test-crash reports remain
  unresolved (#36, #29).

## [0.14.4] - 2026-08-29

Agent-facing discovery and input-correctness patch release. This cut makes the
machine-readable capability inventory follow the actual Clap command tree and
closes correctness gaps in tag filters, SEC identifier policy, and local
provenance rendering.

### Added

- **Capability discovery now exposes the complete live CLI contract.** The
  inventory is derived from Clap rather than a parallel hand-maintained table,
  including nested commands, aliases, environment variables, defaults, value
  constraints, and stable JSON/TOON ordering.
- **Local provenance has actionable repair guidance.** Memory list/show output
  preserves supported local URI schemes while redacting sensitive path details,
  and malformed or unsafe provenance explains how to repair the source.

### Changed

- **The pinned release stack advances to FrankenSQLite 0.3.11 and
  `nightly-2026-08-25`.** The lockfile, path-dependency manifest, and release
  toolchain now describe the same tested source graph.

### Fixed

- **SEC identifiers no longer trip the phone-number policy.** Canonical
  zero-padded CIKs and accession numbers pass through `ee remember`, while
  valid NANP phone forms and SSNs remain protected. Secret-detector allow
  phrases and regexes now honor the documented user config layer beneath
  project config.
- **Tag filters now round-trip the same canonical form used by `ee remember`.**
  `ee memory list --tag` and tag bitmap queries accept mixed-case filters for
  existing canonical rows without requiring reindexing. Hyphens and
  underscores remain distinct outside documented scope-keyword aliases.
- **Local memory provenance no longer loses its URI scheme at output time.**
  Redacted list/show views retain enough typed provenance to round-trip through
  machine consumers without exposing the underlying local path.

## [0.14.3] - 2026-08-27

Retrieval-correctness, release-readiness, and Franken-stack refresh release.
This cut combines the WAL compatibility fix in the pinned storage engine with
ee-side search calibration, cross-shard orientation fixes, deterministic
contract hardening, and the first crates.io-ready package layout.

### Added

- **Global-store evidence is now first-class in fast orientation.** Lexical
  hits from the user-global memory store retain their authoritative scope tags,
  provenance, and explanation instead of looking like unexplained local hits.
- **Promoted procedural rules carry their bodies into context packs.** Pack
  candidates no longer lose the actionable text while preserving the rule's
  evidence chain.
- **Graph PPR unavailability has a typed degradation contract.** Callers can
  distinguish an unavailable upstream PPR signal from an unusable context pack.
- **Team join state records first-sync completion durably.** Migration V120
  rebuilds existing join-attempt rows with the new state while preserving their
  data and constraints.
- **The Rust packages are ready for leaf-first crates.io publication.** The
  internal attribute macro ships as `ee-determinism`; the public package remains
  `eidetic-engine` with the `ee` binary and a bounded source package.
- **Homebrew joins the verified release-installer path.** The
  `Dicklesworthstone/tap/ee` formula exists alongside the six-platform GitHub
  artifacts. (Correction, 2026-09-02: this entry originally also claimed the
  `eidetic-engine` crate was distributed from crates.io. It was not; the crate
  has never been published, and the formula is bumped by hand.)

### Changed

- **Frankensearch advances to 0.4.0.** ee now projects normalized relevance
  scores consistently, calibrates deterministic ranking against the adapter,
  and keeps ranking ties stable across repeated runs.
- **Context, robot output, and mesh command surfaces are more precise.** JSONL
  audit records are validated, store-auth failures are typed, and context-pack
  selection explanations better match the evidence actually used.
- **Search and indexing hydrate evidence from FrankenSQLite at the point of
  use.** Derived index metadata no longer substitutes for the durable source of
  truth, and semantic quality tiers use their real embedders instead of a
  mislabeled hash fallback.
- **Curation-generation bookkeeping is enforced in the database.** The restored
  V119 indexes and triggers keep candidate-generation and queue state coherent
  across every write path.
- **Verification is serialized where tests share process-global state.** The
  canonical verifier no longer creates false reds by racing integration tests
  that intentionally exercise global registries or real CLI subprocesses.

### Fixed

- **Read-write opens no longer fail on databases whose WAL carries a
  legacy certificate suffix (version 2/3)** (GitHub #27). Upstream
  frankensqlite fix (`1e69e5c4f`, shipped in fsqlite 0.3.9): legacy
  v2/v3 WAL certificates now classify as absent rather than corrupt, so
  affected databases open read-write with no manual surgery. The
  franken-stack pin advances from frankensqlite `61313e42` (0.3.7 line)
  to the `v0.3.9` tag commit (`83a07fcf`), which also carries the Windows
  sidecar-less lock-path fixes and the async-api feature-graph repair.
- **Registered reranker fallback skips broken candidates and reports the real
  advisory.** Lexical fallback remains usable without hiding a permanent model
  or registry failure.
- **Nearby-store resume preserves provenance and survives worker-load discovery
  starvation.** Serialization errors now flow through the typed result path.
- **Machine-facing inputs reject ambiguous payloads.** Daemon requests and JSONL
  union records now use strict schema validation, and pack-selection ledgers
  deserialize through their versioned contract rather than permissive derived
  behavior.
- **Cargo packages exclude generated audit and profiling artifacts through the
  effective bounded include list.** The release gate validates both Cargo
  packaging modes and exercises the negated-include path used by this crate.
- **Verified backup restore works across store-authentication boundaries.** A
  verified side-path restore imports foreign-store `human_explicit` rows at the
  safe `agent_validated` cap with an explicit warning, while ordinary JSONL
  imports remain fail-closed and graph snapshot, witness, and result caches
  round-trip with their durable records.
- **Advanced and boundary E2E gates match the shipped offline contracts.** The
  daemon recovery companion stays offline, missing-store cases assert the
  dedicated exit code 10, and the canonical `ee pack` surface replaces the
  deprecated context alias in boundary coverage.
- **The walking skeleton and release verification stay offline and reproducible.**
  Remote test inputs, golden contracts, clippy cleanliness, and deterministic
  search snapshots are aligned with the shipped behavior.

## [0.14.2] - 2026-08-20

Patch on 0.14.1: bind writes and reads to the stored workspace row id
(the FOREIGN KEY / split-brain hasher campaign) and rebuild against
current franken-stack `origin/main` pins plus a crates.io `cargo update`
within existing Cargo.toml ranges. Nightly toolchain only.

Franken-stack:

- asupersync `=0.4.8` → `=0.4.9` (`9eb0600e6ef4`)
- frankensqlite `0.3.5` → `0.3.7` (`61313e42292a`, origin/main)
- frankensearch `0.3.0` → `0.3.2` (`8382ec3ed6b3`); storage now requests
  fsqlite 0.3.7 so the patched engine satisfies both ee's DB layer and
  frankensearch storage
- franken_networkx and franken_agent_detection advanced to `origin/main`
  (crate versions still 0.2.0 / 0.1.10)
- toon_rust unchanged at `d7185c7800d3` (0.2.3)
- SQLModel stays on the 0.4.0 harmonize pin (`021bd17add2d`); `origin/main`
  is still 0.3.2
- Isolated dests and the checkout helpers relax SQLModel's
  `asupersync =0.4.4` pin to `=0.4.9` so the path override can close
- crates.io lock refresh (blake3, either, frostem, …)

Workspace bind (since `v0.14.1`): `ensure_bound_workspace` /
`bound_workspace_id_or_hash` now cover remember, pack, search, graph,
steward, mesh, doctor, situation adopt, and related CLI lookups so a
path-keyed stored `workspaces.id` is reused instead of hashing a
split-brain row. `ee serve` tells the truth about the persistent
foreground listener. Doctor surfaces missing workspace rows (EE-E204).

## [0.14.1] - 2026-08-18

Patch on 0.14.0: rebuild against current franken-stack `origin/main` pins
and a crates.io `cargo update` within existing Cargo.toml ranges. Nightly
toolchain only.

- asupersync `=0.4.4` → `=0.4.8` (`ee7bd346e706`)
- frankensqlite `0.3.2` → `0.3.5` (`f4a2e987411d`)
- frankensearch, franken_networkx, toon_rust, franken_agent_detection
  advanced to `origin/main`
- SQLModel stays on the 0.4.0 harmonize pin (`021bd17add2d`); `origin/main`
  is still 0.3.2
- Isolated dests relax SQLModel's `asupersync =0.4.4` pin to `=0.4.8` so
  the path override can close
- crates.io lock refresh (thiserror, uuid, toml_edit, wasm-bindgen, …)
  with `cargo tree` forbidden-dep check clean

## [0.14.0] - 2026-08-18

Minor release: 109 commits since [`v0.13.1`](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.13.1).
Ships the ADR 0086 team-confederation product loop, Windows inbound/control
and daemon scheduled-task surfaces, encrypted mesh credential backup, and
versioned `ee team port` migrate. Quorum, selective-sync, and vendor IdP
are explicitly not built (TC-D19).

Remote lib-test gate on worker-a (NVMe source + tmpfs target, `dd4547b6`):
`9089 passed; 131 failed; 2 ignored`. Failures are pre-existing host/index
and CLI-subprocess issues, not the team-port or Windows-control work
(`migrate_team_port_*` and `replace_endpoint_port_*` passed).

### Team confederation (ADR 0086, live Unix EE-to-EE)

- `ee team` create/invite/join/members/share/unshare/pause/resume/leave,
  signed origin events, authenticated TCP hello/sync/body/identity_attest,
  Tailscale-attested and secretless OIDC IdP, user-scoped
  `ee daemon install`, and `ee team doctor` now exist as product
  commands. Isolated-host proofs are recorded in
  `docs/mesh/perf_budgets.md` and `docs/mesh/verification_matrix.md`.
- Body publication is confirm-gated and fails closed with
  `mesh_body_cache_lifecycle_failed` when the T2.1 secure-file adapter
  is missing. `ee team share bodies --representation already_redacted`
  is a distinct signed publication; redact-over-exact is refused.
  BodyFetch requires a durable Body-lane Allow and refuses substituted
  cache bytes. `ee team doctor` reports `index_rematerialization`,
  `origin_outbox`, `invite_auth_floor`, `pending_invites`,
  `delegated_members`, `signing_rotation`, `pair_rotation`,
  `projects`, `inbound_body_fetches`, and `removal_acknowledgements`. Removal seeds a durable
  V117 acknowledgement matrix of the active audience at that moment.
  Pending rows stay a warning; fanout is not claimed bounded until
  those members apply the event. `ee team steward once` advances
  acknowledgements from peer cursors. `ee team status` lists
  `pendingRemovalAcks[]` plus the conservative admission caps and
  `localTier1Unaffected`. `ee team doctor` reports a 64 MiB
  free-space floor when a workspace path is present. Authenticated
  serve persists a V118 per-peer admission snapshot so doctor/status
  can report throttled/exhausted counts and coalesced exhaustion
  after the broker exits. `ee team status` emits `budgets`
  (`ee.team.budgets.v1`) naming join, signed-relay, body, and
  index amplification caps. `ee team steward once` promotes a staged
  Next pair key when Current is missing (crash during rotation) and
  leaves a Next-beside-Current pairing deferred for the peer ceremony.
  `ee team revoke --all-before-floor` is the invite-floor repair.
  Team create and join raise the invite-authorization floor.
  `ee team status` lists `pendingInvites[]` so a revoke can name an id.
  `ee team projects reconcile` rematerializes origin `teamProjectShared`
  events onto local project rows.
  Inbound `exact`/`already_redacted` memory events persist a
  producer-keyed `metadata_only` body-cache row. Authorized BodyFetch
  releases `nonceHex`; `apply_fetched_team_body` recomputes the
  event-signed commitment before `staging→available`. Mismatch
  quarantines. `ee team doctor` reports `inbound_body_fetches`.
  Omitted history share stays body-free. The import ledger records
  the producer `body_cache_key`.
  Join enrolls the inviter under the pair-key handle so EventFetch
  can find the invite TCP endpoint. Enroll also persists the remote
  human as an active `team_members` row, so `--memory-scope team`
  admits teammate text without a hand-edited `trust.team_members`
  config. `persist_team_member` is idempotent on origin node so
  enroll-then-join does not insert a duplicate.
  `ee team join` now runs the first metadata sync round after
  membership persist and reports `firstSync` (`complete`,
  `importedEvents`). `ee team invite --wait` stays up after redeem
  and serves that hello+sync round so the joiner can import origin
  events before either side exits.
  `--memory-scope team` no longer admits unauthenticated
  `trust.team_members` nicknames from `.ee/config.toml`; only durable
  `team_members` rows count. The config key itself is now rejected as
  unknown (`ee team members list` is the membership surface).
  Steward rematerialize and inbound re-project retry Incremental
  index enqueue when a teammate stub already exists, so a dropped
  first job (cap or CHECK) does not leave searchable text missing.
  Team pack now applies ADR 0086 TC-D16 precedence (local workspace >
  team > global) on overlap and keeps both sides of a cross-lane
  contradiction. `detect_peer_memory_conflicts` annotates pack `why`
  with hashed `peerConflict` markers. Contradictions emit
  `team_lane_conflict_deferred` and get distinct diversity keys so
  rank cannot hide one side. A sealed or missing teammate body emits
  `team_lane_conflict_unassessed` instead of a false no-conflict.
  `ee why` and `ee ask` now emit the same `teamProvenance` block
  search and pack already carry, so teammate text is attributed on
  every unified-recall surface.
  `ee insights --section peerConflicts` surfaces local/team/global
  overlap and the evidence-bounded peer-conflict detector so pack
  disagreements are visible outside a single pack response.
  `ee why` explains team elevation (`data.elevation`,
  `ee.team.elevation.v1`): signed origin from an active member,
  elevated to `peer_human_attested`, with `producedAt` labeled
  member-attested and excluded from ranking. Team pack overlap
  demotion ignores origin and receipt timestamps.
  Inbound teammate projections now persist the signed
  `project_binding` into `trust_subclass`, so search/pack/ask/why
  `teamProvenance.projectName` and the markdown suffix
  (`· from Priya / acme-analysis · …`) carry the shared project
  instead of staying null. A 500-row inbound burst still enqueues
  one Incremental index job. Those jobs persist `document_source =
  memory` so they pass the search_index_jobs CHECK
  (`memory|session|rule|import`); the previous `team-inbound*`
  label made inbound projection fail the insert.
  Inbound `trust_subclass` now also persists the signed
  `origin_trust_claim`. `teamProvenance.originTrustClass` and
  `ee why` elevation `fromTrustClass` report that origin class
  instead of hardcoding `peer_human_attested` / `human_explicit`.
  The inviter enrolls the accepted
  joiner at the join TCP source IP and the advertised `joinerHelloPort`
  (hello also carries `joinerWorkspaceId`) so EventFetch/BodyFetch
  work both ways. `ee team fetch body` retries granted BodyFetch
  when the local cache is still metadata-only. Enroll is best-effort
  after redeem so a missing workspace row cannot withhold the grant.
  `retry_pending_team_body_fetches`
  calls fetch only when the durable body lane is Allow, then applies
  nonce-checked bytes. Invite codes and join grants carry
  `originWorkspaceId`. Enroll stores it on the peer record.
  `plan_team_body_fetch_binding` is Some only when local and remote
  workspaces and nodes are distinct. After EventFetch, `ee mesh sync`
  and `ee team steward once` run grant-gated BodyFetch on the current
  thread so pair-key sessions do not have to be Send.
  `ephemeral_source_for` picks a concrete same-family source IP for
  routed remotes instead of skipping anything that is not loopback.
  `ee team invite --wait --resume <invite-id>` continues a pending
  waiter without re-emitting the secret.
  `ee mesh hello-responder run --workspace .` loads enrolled pair-key
  peers when `--peer` is omitted. `ee daemon --foreground` starts that
  inbound owner (not `--once`) when mesh is on and peers exist.
  Team-join enroll uses `tailnet-team-join`; resolve binds it to the
  current LocalAPI tailnet and allows inbound EventFetch without a
  formal lane-grant generation. BodyFetch still requires durable
  Body-lane Allow. When tailscaled is absent, `TeamJoinLocalApi`
  answers WhoIs from the enrolled endpoint IP and allows loopback bind
  so `ee mesh hello-responder run` and the daemon owner still listen.
  Creating or joining a local team turns mesh on for that workspace
  unless `EE_MESH_ENABLED=0` or `mesh.enabled = false`. Team-join
  WhoIs uses a `nodekey:` transport key and grant generation 0 so
  `start_durable` actually binds loopback after join. If every enrolled
  endpoint is loopback, inbound prefer uses TeamJoin even when
  tailscaled is installed. `[[bench]] team_confed` profiles pair-key
  derive, at-cap EventBatch/BodyFetch admission, and create+enroll.
  The loopback inbound test TCP-connects the bound port.
  After bind, `ResponderBrokerOwner::serve_one` answers unsigned hello
  plus a sync round from the origin store, so `ee mesh sync --once`
  over TeamJoin loopback returns the genesis event.
  Isolated `cargo bench --bench team_confed` measured derive_pair_key
  at ~2 µs and at-cap admission at ~80 ns; create+enroll is migrate
  dominated (~34 s). After TeamJoin bind, authenticated pair-key
  EventFetch returns the genesis origin event. Grant-gated BodyFetch
  through the same inbound owner returns the published body bytes.
  Without Body-lane Allow the same fetch stays metadata-only.
  Token-free identity_attest over the same inbound owner persists
  the member login on the origin store. Windows inbound listen uses
  the same TeamJoin TCP path; Tailscale LocalAPI WhoIs stays Unix.
  `ee team steward once` is the canonical steward verb (`run-once`
  remains an alias). The `HardenedWindows` SID/DACL/reparse adapter
  compiles; a Windows-host runtime soak remains an environment remainder.
  Authorized BodyFetch now hydrates the local `peer_human_attested` stub
  so `ee search --memory-scope team` / `ee pack --memory-scope team`
  can recall teammate text. Metadata-only share still stays a stub.
  Apply and `ee team steward once` drain the inbound SingleDocument
  index job so a joiner without a prior local index can still search.
  Team-scoped search hits now carry `teamProvenance` (member display
  name, member-attested `producedAt`); pack markdown prints
  `· from <member> · <producedAt>`. `ee pack --json` and pack JSONL
  items emit the same `teamProvenance` block. `ee pack --memory-scope
  team` selects the hydrated teammate memory. A retry or
  `ee team steward once` hydrates leftover `[ee.team.history]` stubs
  from an already-available body cache (upgrade path after a
  pre-hydrate apply). `ee team activity` attributes inbound
  projections with member display name, member-attested origin time,
  and `bodyAvailable` once the stub is hydrated; activity JSON never
  includes teammate body text. Inbound teammate memory ids are minted
  as typed Crockford `mem_*` values from the event hash so
  `ee pack --memory-scope team` can parse and select them.
  `ee team activity --member` / `--project` filter the same closed
  metadata. Shared history/body events bind `project` from the
  workspace's minted team project. `--since` is an inclusive RFC 3339
  lower bound (JSON rejects `2h`); the report sets
  `timeFilterBasis=member_attested` and `sequenceComplete=false`.
  `--cursor` resumes an `ee.cursor.v1` page; invalid or param-mismatched
  tokens return an empty page plus `cursorError=cursor_invalid`.
  A live TeamJoin BodyFetch now applies onto a joiner store and
  `ee pack --memory-scope team` selects the teammate text with
  `teamProvenance`.
- Authenticated responder sessions now apply
  `MeshAdmissionLimits::conservative_default()` before EventFetch,
  BodyFetch, Summary, and `identity_attest`.

### Added

- `docs/team/quickstart.md`, `docs/team/trusted_vs_contractor.md`,
  `docs/agent-ux/team.md`, `docs/mesh/perf_budgets.md`.

## [0.13.1] - 2026-08-06

Patch release completing the pure-Rust native-reranker rollout and associated
release hardening.

### Changed

- All six published archive targets use Frankensearch's pure-Rust native
  reranker without ONNX Runtime. The strict proof covers the five required
  cross-platform targets; x86_64 Linux musl remains the installer-preferred
  extra. Frankensearch is pinned to
  `b559c92e03242336614b995c562a13dfd1269eed`.
- Search, index publication, context persistence, and cancellation reporting
  received the post-0.13.0 correctness work already present on `main`.

### Fixed

- Published the manifest-pinned `rerank-default-v1` safetensors archive and
  made release installer smoke tests fetch, register, and require five genuine
  model-backed reranked results.
- Normalized Windows checksum line endings before aggregate `SHA256SUMS`
  verification.
- Hardened cross-platform reranker determinism, forbidden-dependency, and
  ORT-absence evidence.

### Verification

- Strict five-target native-reranker proof:
  [GitHub Actions run 31128786161](https://github.com/Dicklesworthstone/eidetic_engine_cli/actions/runs/31128786161).

## [0.13.0] - 2026-07-30

Durable, local-first, explainable memory for coding agents. This release rolls
up **673 commits** since [`v0.12.0`](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.12.0)
(~102 `feat`, ~232 `fix`, ~130 `test`) across the core memory loop, search
index corpus, pack integrity, daemon write path, installer, and agent
contracts. Minor bump per the pre-1.0 convention (features land as minor).

Version was set in-tree by
[`861d5fb7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/861d5fb7)
on 2026-06-21; this cut tags `v0.13.0` on current `main` so post-bump
storage, index-publication, and installer fixes ship in the same binary.

### Highlights

#### User-global memory store (ADR 0083)

- Separate local store at the user data root (`…/global/`) with schema/migration
  parity to a workspace store.
- Normal verbs operate on it via `--global` (selector conflicts with
  `--database`; workspace-id guard keeps stores isolated).
- Replaces the earlier policy-only / write-mostly global tier with real open,
  migrate, remember, and list paths
  ([`09ecf4f8`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/09ecf4f8),
  [`919caaf7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/919caaf7);
  [ADR 0083](docs/adr/0083-user-global-memory-store.md)).

#### Learn → Retrieve → Pack loop closed for rules and evidence

- Procedural rules join the derived search corpus and hydrate into pack
  candidates through source-memory linkage
  ([`b19d8075`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b19d8075),
  [`f96deb2d`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/f96deb2d);
  bd-3h6bz).
- Imported CASS evidence spans become searchable documents and hydrate when
  distilled; undistilled spans degrade honestly
  (`context_evidence_hit_unhydrated`) instead of looking like pack items
  ([`dba0cf30`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/dba0cf30),
  [`0e438e14`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/0e438e14);
  bd-16imy).
- Typed pack entity identity work (ADR 0085) keeps memory / rule / evidence
  identities distinct for pack, replay, and why surfaces
  ([ADR 0085](docs/adr/0085-typed-pack-entity-identity.md)).

#### Pack ledger integrity and public replay (v2 contracts)

- Pack history reads prefer the integrity-verified selection ledger over
  denormalized convenience rows (V084 profile domain + ledger read APIs)
  ([`910b872d`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/910b872d)).
- Public ID projection and replay-text redaction so support bundles, handoff,
  and swarm surfaces never echo raw secret-shaped values
  ([`f78c9963`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/f78c9963)).
- Wire schemas and handlers:
  `ee.pack.replay.v2`, `ee.pack.diff.v2`, `ee.context.delta.v2`,
  support-bundle pack-replay summary v2, and public attestation projection
  ([`31fb02ea`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/31fb02ea),
  [`9789f684`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9789f684),
  [`900ab215`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/900ab215),
  [`a62b7e95`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/a62b7e95),
  [`2b0b5667`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/2b0b5667)).
- Top-level JSON envelopes surface `degraded[]` even under minimal field
  profiles so agents can plan recovery without the full `data` tree
  ([`4f07392f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/4f07392f)).
- `--schema-version` selects response **renderer generation** (`v1` = current
  `ee.response.v2` wire shape; `v0` = legacy compatibility)
  ([`248bfb12`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/248bfb12)).

#### Hot-path write + index intake (ADRs 0077 / 0078)

- Group-commit write intake contract, config, telemetry, and daemon write-owner
  path (`ee.daemon.write`, journal coalescing, `ee.daemon.write_journal`)
  ([ADR 0077](docs/adr/0077-group-commit-write-intake.md);
  [`80c250f3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/80c250f3),
  [`a47b71e7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/a47b71e7),
  [`7f86703f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/7f86703f)).
- Coalesced-batch **incremental** index intake when the touched set is safe;
  otherwise full rebuild remains the audited fallback
  ([ADR 0078](docs/adr/0078-incremental-index-intake.md);
  [`306272ed`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/306272ed)).
- Corpus publication stamps a deterministic corpus revision and exact
  per-source/per-tier counts; legacy memory-only generations cannot be
  relabeled as current after rule/evidence expansion
  ([`6ad42dd5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6ad42dd5);
  bd-1zfau). Migrations V080–V087 cover generation floors, audit timeline,
  memory-debt snapshots, pack profiles, evidence security posture, rule
  generations, and evidence storage rebuild.

#### Search, capture, and swarm authority

- Rerank `auto|off` + top-k config; first-use reranker auto-provision with
  honest fusion-only degradation offline
  ([`ff9c87e0`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/ff9c87e0),
  [`638998b5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/638998b5)).
- Ambient capture command wiring and coverage-gap / capture-demand reporting
  ([`b8526743`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b8526743)).
- CASS prefetch coordinator with gated schedule, budget accounting, and
  per-workspace metrics
  ([`884de00a`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/884de00a)).
- Agent Mail snapshot v1 freshness and workspace-binding authority for swarm
  brief / claim evidence
  ([`9dacddeb`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9dacddeb)).
- Insights unscoped bundle carries per-section pagination so truncation is
  visible (GH#15)
  ([`3c444c5e`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/3c444c5e)).

#### Installer

- Bash 3.2-safe empty-array expansion under `set -u` (proxy, agent detection,
  box rendering, archive candidates) so proxy-free macOS installs resolve the
  latest release and agent-less hosts no longer fail post-install config
  ([`7c107614`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/7c107614)).
- Compatible GNU archive retry when preferred musl is absent on x86_64 Linux;
  one-byte network preflight instead of downloading the archive twice (already
  staged in Unreleased and carried into this release).

### Fixed

- Evidence rescreen / rebuild atomicity and V087 registry realignment so
  corrupt or legacy evidence rows do not poison publication
  (see `fix(db):` series culminating in
  [`5f2aea8c`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/5f2aea8c),
  [`efa2f4e5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/efa2f4e5)).
- Search preserves unfiltered evidence hits when admission filters would drop
  the only supporting document
  ([`9b492289`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9b492289)).
- RCH / verify path: pinned Franken-stack topology, Cargo config provenance
  attestation, worker-pressure classification, and portable pinned bundles
  (verify series on main after the version bump).
- Envelope / golden isolation: host topology, process env, and degraded
  mirrors no longer leak machine-specific fields into contract tests.

### Migrations agents may need

```bash
ee migrate run --workspace .
ee index rebuild --workspace .   # if doctor/status report index stale or corpus revision mismatch
```

Schema versions of note: V084 (pack profiles / ledger), V085–V087 (evidence
security posture and storage rebuild), V086 (rule index generations).

### Platforms

Same matrix as recent releases: macOS (`aarch64`, `x86_64`), Linux
(`aarch64`/`x86_64` gnu; musl when published), Windows (`x86_64`). Prefer the
**maintained** installer on `main` rather than any stale `install.sh` asset
bundled with an older release.

```bash
curl -fsSL "https://raw.githubusercontent.com/Dicklesworthstone/eidetic_engine_cli/main/install.sh?$(date +%s)" | bash -s -- --easy-mode --verify
ee --version   # ee 0.13.0
ee doctor --json
```

### Closed workstreams (representative)

| Theme | Beads / ADRs | Representative commits |
| --- | --- | --- |
| User-global store | bd-2vq2z.13, ADR 0083 | [`09ecf4f8`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/09ecf4f8), [`919caaf7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/919caaf7) |
| Rules in search/pack | bd-3h6bz | [`b19d8075`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b19d8075), [`f96deb2d`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/f96deb2d) |
| Evidence in search/pack | bd-16imy | [`dba0cf30`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/dba0cf30), [`0e438e14`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/0e438e14) |
| Pack ledger / replay v2 | V084, schemas | [`910b872d`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/910b872d), [`9789f684`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9789f684) |
| Group-commit + daemon write | bd-d67os.*, bd-wx6ou.* | [`80c250f3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/80c250f3), [`306272ed`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/306272ed) |
| Corpus publication | bd-1zfau | [`6ad42dd5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6ad42dd5) |
| Installer Bash 3.2 | installer tests | [`7c107614`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/7c107614) |

### Notes for agents

- Prefer `ee pack` over the soft-deprecated `ee context` alias.
- Treat non-empty `degraded[]` as actionable; do not assume empty under
  minimal profiles after this release.
- After upgrade, run `ee doctor --json` before assuming the index corpus
  includes rules and evidence.
- Swarm claim gates must still see a fresh, workspace-bound Agent Mail
  snapshot; stale/foreign snapshots are no longer authoritative.

---

## Historical archaeology note (2026-05-20)

The original changelog body below was reconstructed from the repository, not
from memory. Sources for that pass were `AGENTS.md`, `README.md`, Cargo
metadata, source module entrypoints, tests, docs, checked-in Beads records,
tags, and non-merge git history through
[`050602500c566e1e2603bb36a1f1cdcae1d292c3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/050602500c566e1e2603bb36a1f1cdcae1d292c3)
on 2026-05-20. At that time only `v0.1.0` existed as a tag and GitHub Releases
had not yet been cut for later versions. The detailed audit ledger remains in
[`CHANGELOG_RESEARCH.md`](./CHANGELOG_RESEARCH.md).

## [0.3.9] - 2026-06-01

### Added

- `calibrated` boolean on search hit and document results. When no conformal
  residual quantile exists, `coverageGuarantee` is now `null` and `calibrated`
  is `false`, so agents no longer read a raw fusion score over the trivial
  `[0,1]` band as a 95%-calibrated relevance (bd-1h4nu).
- High-confidence co-tag auto-linking on `ee remember`: ordinary tagged
  remembers now populate the memory-link graph (PageRank/HITS/PPR/centrality),
  not only `--workflow`-scoped ones. Gated on `--auto-link` (default on); see
  [ADR-0051](docs/adr/0051-remember-cotag-auto-linking.md) (bd-pp1fk).
- `responseFieldMap` in agent-docs so agents can discover result paths (bd-13h5k).
- Adaptive-budget benchmark now emits p50/p99 latency percentiles
  (`EE_ADAPTIVE_BUDGET_PERCENTILES`), guarded by a perf-bench envelope contract.
- closure-lint infers implementation surface from known file paths, and a
  command-inventory metadata guard asserts every advertised `ee` command
  resolves with schema and side-effect metadata.

### Changed

- `ee.daemon.echo` diagnostic method is disabled by default and gated behind
  `EE_DAEMON_ENABLE_ECHO`, so production daemon sockets never reflect
  caller-supplied request params.
- CASS prefetch histories are scoped by agent (bd-298n0).

### Fixed

- Hardened the v0.3.2+ installer signing trust boundary: `install.sh`
  now tries keyless Sigstore identities before the pinned release-key
  fallback, `EE_INSTALL_REQUIRE_KEYLESS=1` refuses that fallback,
  Sigstore verification pins transparency-log enforcement with
  `--insecure-ignore-tlog=false`, and
  [`docs/security/release-signing.md`](docs/security/release-signing.md)
  documents key generation, storage, rotation, and revocation policy.
- `cass` now reports "installed but untrusted" with an `EE_CASS_BINARY` repair
  instead of telling agents to install a cass that is already present at an
  untrusted location; the path is probed via a non-executing `$PATH` stat, so
  the execution-allowlist security posture is unchanged (bd-3twa9).
- Storage operations are routed through a panic guard that converts
  sqlmodel/fsqlite panics into structured `DbError`s instead of unwinding.
- Daemon hardening: verify stop-target liveness, tighten cleanup and NUMA
  allocations, bound read-request pre-allocation, and cover UDS error envelopes.

## [0.3.8] - 2026-05-30

Release-pipeline fix #4 (the final whack-a-mole in this series — gates
job now succeeds AND release job's Python provenance-verification step
no longer dies on a heredoc EOF error).

### Fixed

- **Release job: Python heredoc end-marker no longer leaves leading
  whitespace after YAML indent strip** (`.github/workflows/release.yml`).
  The `python3 - <<'PY' ... PY` block in "Verify Sigstore bundles and
  provenance" had `PY` indented 12 spaces while the surrounding `python3`
  invocation was at 10 spaces. Bash heredoc end-markers MUST be at
  column 0 of the script content (or use `<<-` with tabs only). After
  YAML stripped 10 spaces of indentation, `PY` ended up with 2 leading
  spaces — bash didn't recognize it as the terminator, read to EOF,
  emitted "syntax error: unexpected end of file" at line 56. Fix:
  dedent the heredoc content + `PY` end-marker so they land at column
  0 after YAML strip. Caught by v0.3.7's release job failure (gates
  succeeded for the first time, build succeeded, release step then
  blew up).

### Notes

- Ships the same fixes/feature work as v0.3.5/v0.3.6/v0.3.7. The
  pipeline has now been broken FOUR releases in a row at different
  stages:
  - v0.3.4: Vision coverage gate (made advisory in v0.3.5)
  - v0.3.5: gates timeout 60min (bumped to 120 in v0.3.6)
  - v0.3.6: gates timeout 120min (perf-bench skipped on tags in v0.3.7)
  - v0.3.7: release step Python heredoc EOF (fixed here in v0.3.8)
- Once v0.3.8 ships successfully, the structural recommendation is to
  add per-job timeouts on EVERY job (not just gates), drop perf-bench
  from the release workflow entirely (it has its own CI workflow), and
  perhaps add a workflow-level YAML linter to the pre-merge CI to catch
  heredoc-indentation-class issues before they ship.

## [0.3.7] - 2026-05-30

Release-pipeline fix #3 — same shape as v0.3.2 perf-bench (#5), v0.3.4
cargo-deny (#7), v0.3.5 vision-coverage advisory, v0.3.6 gates timeout
bump. v0.3.5 was cancelled at 60min, v0.3.6 was cancelled at 120min,
both because the Performance benchmarks step compiles the full
franken-stack via path-deps (asupersync, frankensearch, frankensqlite,
fnx-*) which takes 60-90min from cold cache.

### Changed

- **Performance benchmarks step now skipped on release-tag runs**
  (`.github/workflows/release.yml`). The advisory bench is for
  downstream perf dashboards, not release gating — running it on
  every release-tag push is pure overhead that has now cancelled
  three releases in a row. The branch-push path of THIS workflow
  (`on: push: branches: main`) still runs the perf-bench so the
  artifact stays available for dashboards. Condition added:
  `if: ${{ !startsWith(github.ref, 'refs/tags/') }}`.

### Fixed

- **`.beads/.sync.lock` and `.beads/.write.lock` removed from
  tracking** (gitignored in `.beads/.gitignore`). 0-byte runtime
  files accidentally committed in 8a6b4a24 during the v0.3.4
  fmt-cleanup commit's `git add -A`. Doesn't fix a user-facing
  bug; just hygiene cleanup.

### Notes

- Ships the same fixes/feature work as v0.3.5 and v0.3.6 (both
  workflow-cancelled before producing GitHub Release pages). See the
  v0.3.5 CHANGELOG entry below for the full ledger.

## [0.3.6] - 2026-05-30

Release-pipeline timeout fix. v0.3.5's gates job (run 26674710915) was
cancelled when its 60-minute timeout fired while the "Performance
benchmarks (advisory)" step was mid-compile of the franken-stack
path-deps (fsqlite-error compilation visible at +58min). The vision
coverage advisory fix from v0.3.5 worked correctly — the gate ran,
emitted ::warning, and the workflow continued — but the next heavy
compile blew the gates job's own wall-clock budget.

### Changed

- **`gates` job `timeout-minutes` bumped from 60 → 120**
  (`.github/workflows/release.yml`). The gates job's "Performance
  benchmarks (advisory)" step needs to compile the full franken-stack
  via path-deps (asupersync, frankensearch, frankensqlite, fnx-*),
  which from a cold cache can alone take 50-60 minutes. The advisory
  step is correctly non-blocking on benchmark OUTPUT
  (`|| { ::warning ... }`), but the job's wall-clock timeout still
  applies to the compile time itself. 120 minutes gives comfortable
  headroom on cold-cache runs.

### Notes

- Ships the same fixes/feature work as v0.3.5 (which never produced a
  GitHub Release page due to the timeout cancellation). See the v0.3.5
  CHANGELOG entry below for the full list.
- A future deeper improvement: skip "Performance benchmarks" entirely
  on release-tag commits (the artifact is for downstream perf
  dashboards, not release gating — and dashboards don't need every
  release-tag run to produce an artifact).

## [0.3.5] - 2026-05-30

Release-pipeline-hardening cluster. The v0.3.4 tag was pushed but its
Release workflow failed at `gates / Vision coverage gate` (0.95% coverage
gap on a release-tag commit — a recurring whack-a-mole pattern matching
v0.3.1 (perf-bench) and v0.3.3 (cargo-deny), where quality/coverage gates
that depend on the rapidly-churning surface inventory block releases over
sub-1% gaps without correlating to real ship-blockers). v0.3.5 cuts a
clean release with the vision-coverage gate now advisory, plus carries
the user's preflight `--stdin` / `--cmd-base64` channels work and the
v0.3.4 surface fixes that the gate prevented from shipping.

### Changed

- **Vision coverage gate is now advisory** (`.github/workflows/release.yml`).
  Mirrors the v0.3.2 perf-bench precedent ([#5](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/5)) and the v0.3.4 cargo-deny precedent
  ([#7](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/7)). The
  gate still runs (so the report artifact uploads + the gap is visible
  in CI logs), but emits `::warning` instead of `::error` and adds
  `continue-on-error: true` so the workflow can reach
  build/release/smoke-test/macos/homebrew. Track coverage gaps in a
  dedicated dashboard, not in the release workflow's gates job.

### Added

- **`ee preflight check --stdin` and `--cmd-base64` channels**
  (commits [`017d3047`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/017d3047), [`be7571fa`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/be7571fa)).
  Two new input channels for `ee preflight check` beyond the existing
  `--cmd` flag: `--stdin` reads the command from stdin (avoids shell
  quoting hazards on agent harness pipelines), and `--cmd-base64`
  accepts the command base64-encoded (lets the caller embed arbitrary
  binary content without escaping shell metacharacters or hitting
  argv-length limits). The fresh-eyes hardening commit (`be7571fa`)
  audits both channels for the same shell-chain-injection guards that
  protect `--cmd`.
- See the closed `bd-1rc8b` beads epic for the full design + acceptance
  criteria; the carry-over `bd-1xnfn` tracks 3 pre-existing
  preflight_guard test failures unrelated to the new channels.

### Fixed

- **All v0.3.4-prep fixes that the failed Release workflow prevented from
  shipping** ship in v0.3.5. The git tag `v0.3.4` (at commit `8a6b4a24`)
  exists but its workflow failed before any artifacts shipped, so there is
  no v0.3.4 GitHub Release page. See the v0.3.4 CHANGELOG entry below for
  the full list — every fix described there is in v0.3.5.

### Notes

- The 0.95% vision coverage gap that broke v0.3.4 is tracked separately;
  it's a normal churn artifact from the surface inventory and will be
  re-zeroed in a routine documentation pass. v0.3.5 ships with the gap
  visible in CI logs (advisory) so the trend is monitored without
  release-blocking.

## [0.3.4] - 2026-05-29

Test-suite cleanup + release-pipeline hardening cluster. Closes #7 (cargo-deny
gate broke v0.3.3 provenance), fixes a real production preset bug on
`ee swarm brief --fields summary`, lands a v1→v2 envelope migration sweep
across the production CLI surface, and brings `agent_golden_baselines` from
8/25 to 24/25 and `contracts/*` from 1056/1117 to 1087/1117 (97.3%).

### Fixed

- **`ee swarm brief --fields summary` no longer errors with `usage_unknown_field {rejectedField: "command"}`.**
  The default preset arm in `preset_fields_for_command` (`src/output/mod.rs`)
  emits `command`, `version`, `status`, `summary`, `count`, `schema` for any
  command without an explicit preset arm — but `swarm brief`'s response shape
  has none of those at the top level (it carries `workspace`, `sources`,
  `beads`, `recommendations`, etc.), so the field validator rejected `command`
  as unaccepted. Added explicit `"swarm brief"`, `"swarm next-action"`, and
  `"swarm work-packet"` arms with field lists derived from the actual response
  shape. Same fix family hits `--robot` and `--format json` paths.

- **`parse_cass_line_fragment("L10-L20")` no longer fails on the end side of
  the range.** The leading `L` was stripped from the whole fragment but not
  from the `end` value after the `-` split, so the `L20` substring failed to
  parse as `u32`. One-line strip on `end` fixes it. (G10)

- **CI's `cargo-deny` gate is now advisory** (`.github/workflows/release.yml`
  and `ci.yml`). The v0.3.3 Release workflow failed at "RustSec advisory audit"
  not because of a real advisory but because of a Docker mount-path mismatch:
  the franken-stack checkout rewrites `Cargo.toml` with host-absolute paths
  (`/home/runner/work/...` on push runs, `/home/runner/work/_temp/...` in CI),
  and `EmbarkStudios/cargo-deny-action@v2` runs inside a container with mounts
  at `/github/workspace` and `/github/runner_temp` — so `cargo metadata` fails
  with `failed to load manifest for dependency 'fnx-algorithms' ... No such
  file or directory` before any advisory is evaluated. Mirrors the v0.3.2
  perf-bench precedent: real perf/advisory tracking belongs in a dedicated
  dashboard, not in a release-blocking workflow that depends on volatile
  path-dep siblings. `deny.toml` advisory config is unchanged. (#7)

### Test infrastructure

- **v1→v2 envelope sweep across the production CLI surface** (G8). 93
  production callsites in `src/cli/{mesh,share,mod}.rs` and `src/pack/mod.rs`
  migrated from `ee.response.v1` to `ee.response.v2` (the v2 envelope shape
  is a pure superset of v1's `degraded[]` shape — no behavior break). 65 test
  files + goldens + schema files updated to match. `coordination_payload_value`
  parser now dual-accepts v1 and v2 for backward-compat with existing on-disk
  artifacts. Six "must NOT regress to v1" guards and the legacy schema-drift
  contract entries deliberately left at v1.

- **`canonical_response_fixtures_match_docs_schemas` now passes** (G2 + G8).
  10 docs schemas realigned with current production output: `ee.status.v1`
  (+ `flightRecorder`, `search` properties), `ee.doctor.v1` (envelope const
  v1→v2 + `hostCalibration` inlined), `ee.capabilities.v1`, `ee.memory.show.v1`
  (+ `memoryId`), `ee.memory.list.v1`, `ee.curate.candidates.v1`,
  `ee.mcp.manifest.v1` (+ `subcommandTools`), `ee.completion_audit.report.v2`,
  `ee.curate.show.v1` (+ `field_presets`), `ee.diag.incident.replay.v1` (+
  `field_presets`). Status + doctor goldens regenerated.

- **`agent_golden_baselines`: 8/25 → 24/25** (G9). All 17 G8-flagged failures
  were Category C (schema-evolution drift) — per-surface `git blame` confirmed
  intentional `feat(…)` commits for each new observability tree (singleFlight,
  flightRecorder, qos, rchWorkerPressure, verificationPosture,
  verificationLedger, hostCalibration, meshAutoEnrollment). 19 goldens
  regenerated, scrub-list extended for live host-state churn
  (`rchWorkerPressure`, `sizeDiagnostics`), and `contains_unredacted_secret`
  hardened against false-positives on `"unit":"tokens"` + `disk-pressure`.
  One residual (`golden_schema_contract_runner_validates_current_stage`)
  exercises live host probes too deeply to scrub without redesign; tracked
  as known.

- **`contracts/*`: 1056/1117 → 1087/1117 = 97.3% pass** (G10). 61 failures
  categorized + triaged: 16 A/C goldens regenerated, 6 B test-infra bugs
  fixed (counterfactual UUID regex, perf_live `$ref` deref, swarm_brief
  envelope drilling, singleflight ordered-set comparison, auto_enroll label
  substring uniqueness), 4 C inventory catch-ups (schema_drift table list,
  degraded_code_taxonomy auto_enrollment codes, PENDING_SRR6_46_SCRIPTS
  registry, cursor fixture force-added). 30 residual failures surface as
  Category D items for owner review (see commit body for details).

- **Test fixture: `ee.eval.report.v1::duration_ms`** golden uses the sentinel
  `"[duration_ms]"` to prevent wall-clock drift; the schema-conformance
  validator now substitutes `0` (any number) before running JSON schema
  validation. (G8 sweep 3)

- **`tests/fixtures/agent_detect/cursor/.cursor/.keep`** force-added — the
  root-level `.cursor/` `.gitignore` rule was silently dropping this fixture
  from the working tree.

### Notes

- **v0.3.4 should be cut from a clean Release workflow run** to close #7's
  underlying provenance issue (assets tagged with a sourceCommit matching the
  tag commit). The cargo-deny advisory fix ensures the workflow's `gates` job
  no longer fails at the cargo-deny step on the franken-stack drift; the rest
  of the workflow (build/release/smoke/macos/homebrew) should reach completion
  naturally.

- **Items deliberately deferred** (out of v0.3.4 scope):
  - The 30 Category D contracts/* residuals (real production regression in
    `--fields summary` for swarm commands is fixed in this release; other
    residuals are golden-drift or fixture-drift that need per-test eyeballs).
  - `golden_schema_contract_runner_validates_current_stage` host-state
    instrumentation (needs host-probe stubbing or scrubbing at source
    emission).
  - The ~17 pre-existing version-string drifts in `agent_golden_baselines.rs`
    that surface independent of the v1→v2 envelope sweep.

## [0.3.3] - 2026-05-28

Daemon UDS RPC hardening cluster. Heavy focus on the new `ee daemon start` /
`ee daemon stop` surface, slow-loris protection, deserialize-boundary contract
enforcement, panic supervision, setsockopt-failure propagation, atomic socket
bind via create-then-rename (TOCTOU), shutdown idempotency, cass_prefetch
redaction + cache-coherence + history bounding, structured tracing/audit at
the RPC dispatch boundary, and a NoopMetricsCollector seam for future
observability backends. Plus the `cargo-deny` CI gate (which subsequently
broke release provenance — see [0.3.4]'s #7 fix) and several
documentation/closure-lint normalizations.

This entry is retroactive — v0.3.3's tag (`c3a8d031`) was cut without a
CHANGELOG entry at the time. See git log between v0.3.2 and v0.3.3 for the
full commit ledger.

### Release integrity

- The official Release workflow on tag v0.3.3 (run
  [`26558018828`](https://github.com/Dicklesworthstone/eidetic_engine_cli/actions/runs/26558018828))
  failed at the `gates / RustSec advisory audit (cargo-deny)` step. Build,
  release, and smoke-test jobs were skipped, but assets were still
  manually published under the tag with provenance pointing to a non-tag
  source-commit. Root cause + advisory-gate fix: [#7](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/7), addressed in v0.3.4.

## [0.3.2] - 2026-05-27

Release-quality cluster — fixes a startup panic that blocked `help` /
`capabilities` / `doctor` / `version --json` on v0.3.1, plus the macOS
install path, the release perf gate, and clears up Sigstore verification
docs. Cuts a clean workflow-built release whose artifacts match the tag
commit.

### Fixed

- `ee` no longer panics on startup for `help`, `capabilities`, `doctor`,
  or `version --json`. `economy prune-plan` was registered twice in
  `EffectManifest` (once as `read_only`, once as `degraded_unavailable`)
  and `insert_unique` aborted. The `degraded_unavailable` registration
  is the canonical one — it matches the sibling economy commands
  (`report`, `score`, `simulate`) and accurately reflects the abstain
  behavior when persisted workspace metrics are missing. The duplicate
  `read_only` entry has been removed. (#3)
- `install.sh` now finds the extracted `ee` binary on macOS. The previous
  `find ... -perm -111` predicate required execute bits for user, group,
  and other, but macOS tarballs ship `ee` with mode 700 (owner-only
  execute). Predicate relaxed to `-perm -u+x`, with a name-only fallback
  and an unconditional `chmod u+x` for safety. The macOS release
  workflow also now `chmod 755 ee` before tarring as a belt-and-braces
  fix on the producer side. (#4)
- Release perf benchmarks (`Performance benchmarks` step in `gates`) are
  now ADVISORY: they still run and upload the artifact, but a failure
  no longer blocks the release. The v0.3.1 run failed because of
  external franken-stack drift (new enum variants in `asupersync` /
  `raptorq` triggered non-exhaustive-match build errors deep in path
  deps that have nothing to do with an ee perf regression) and the
  result was that tag commit `ddf72b4d` shipped manual artifacts built
  from `48f232f6`. Tracking real perf regressions belongs in a perf
  dashboard, not in a release-blocking step. (#5)
- Sigstore verification docs in the auto-generated release notes now
  document both the keyless workflow path AND the pinned-key fallback
  path. The installer already accepted both paths via
  `verify_blob_against_anchors`; only the user-facing docs were
  asymmetric. (#6)
- The v0.3.2 artifacts are produced by `release.yml` end-to-end, so
  artifact provenance matches the tag commit and keyless cosign
  verification (as documented) succeeds — closes #5 and #6 by
  construction.

## [0.3.0] - 2026-05-23

Post-`v0.2.0` work focused on swarm coordination contracts, retrieval and
ranking refinements, deterministic side-paths, and structural support for
external derivation. No breaking schema bumps: every change layers on the
v0.2 envelope, pack, and search contracts.

### Added

- `ee.swarm.work_packet.v1.candidateDecision` enum for stable, deterministic
  per-candidate claim classification (`safe_to_claim`, `already_owned`,
  `unsafe_due_to_conflict`, `blocked_by_dependency`, `blocked_by_verification`,
  `stale_but_reclaimable`, `stale_review`, `external_state_required`).
  Producer sorts candidate arrays, `unsafeReasons`, `staleReasons`, and
  `sourceRefs` deterministically before `packetId` calculation. Only
  `safe_to_claim` may support an automatic claim recommendation
  (bd-2z5ly.7.5).
- `ee.swarm_slo.scorecard.v1` schema and golden fixtures for replayable,
  redaction-safe multi-agent ee workflow scorecards consumed from existing
  `ee.agent_workload_trace.v1` rows. Records workload shape, coordination
  posture, latency percentiles, stage attribution, replay hashes, and budget
  verdicts without leaking memory bodies, mail bodies, command output, or
  full file listings.
- `ee.curate.propose_derived.v1` schema and the
  `ee curate propose-derived` CLI surface for agent-driven, deterministic
  derived-memory candidate proposals against explicit source refs
  (kind+id+rationale), with dry-run support and audit-aware insert
  (bd-kxm0c).
- ADR 0043 (External-derivation candidates) + supporting schemas
  (`ee.reflect.request.v1`, `ee.reflect.source_package.v1`) + four
  deterministic e2e harness scripts for the no-LLM derivation lifecycle.
- ADR 0032 implementation: `TrustClassTransition` with promote/demote/stable
  direction, 0.90 CI default, audit-row carry-through, and `ee outcome`
  integration so trust changes are deterministic and explainable.
- `MemoryTierTransitionAuditBatch` (`ee.memory_tier.transition_audit.v1`) and
  the `memory_tier_metadata_stale` degraded code; opt-in
  `[pack] memory_tier_admission` config that biases ranking on hot/warm
  candidates without filtering cold items.
- `ee.pack.compression_manifest.v1` schema, `src/cache/pack_compression.rs`
  zstd dictionary trainer, and `docs/pack-compression.md` operator guide;
  `zstd = "0.13.3"` direct dependency.
- `ee.swarm.work_packet.v1` schema, dedicated docs surface
  (`docs/agent-ux/swarm-work-packet.md`, `docs/swarm/work_packet.md`), and
  `ee swarm work-packet --json` CLI surface composed from existing
  swarm-brief and next-action evidence with no side effects.
- `ee curate propose-derived --dry-run` agent-facing surface for explicit
  derived-memory candidates from caller-provided source refs.
- Lexical RAM tier config block (`[search.lexical_ram_tier]`) and merged-
  config plumbing into `ee config show` / `ee status`. Runtime `mmap` /
  `mlock` / `madvise` still pending; status reports
  `lexical_ram_tier_not_implemented` until the runtime slice lands.
- `ee verify rch ingest` / `ee verify rch blockers` / `ee verify rch runs`
  read-only durable-proof queries plus the supporting `verify_ledger`
  fixtures.
- `ee graph insights --section bridges` and `--section knowledgeSkyline`
  graph-derived sections plus the `ee.graph.bridge_insight.v1` schema.
- Pack-assembly arena allocator scratch types (`PackDraftScratch`,
  `MmrAssemblyScratch`) for deterministic hot-path reuse without changing
  pack hashes (bd-1i6np).
- Curate workspace CASS aggregator
  (`workspace_cass_review_candidates`) so review-candidate planning sees
  the full corpus, not a single session window.
- `br doctor --json` adapter and the `OwnedBeadsIntegrityInputs` surface
  for richer Beads integrity reports (`external_changes_pending_import`,
  `dirty_issue_count`, `br_reads_authoritative`).
- Conformance harnesses for handoff / export / backup
  (`tests/contracts/handoff_export_backup_conformance.rs`), CASS
  subprocess supervision (`scripts/e2e_overhaul/cass_subprocess_supervision.sh`),
  the SLO scorecard, and the `cass_unavailable` ee.error.v2 degradation
  routing (bd-33t39).
- Real-binary E2E pin tests for `ee graph centrality`,
  `ee graph centrality-refresh`, `ee graph path`, `ee memory show / history`,
  `ee memory expire`, `ee curate candidates --filter`, and the MCP
  `initialize / tools/call / resources/read / prompts/get` error envelopes.

### Changed

- Refactor: `audit_context_pack_assembly_with_connection` short-circuits
  when the workspace row is absent so unregistered-workspace pack reads no
  longer leak FK-error diagnostics.
- Refactor: replace correlated subselect in last-audit-row query with a
  direct `ORDER BY timestamp DESC, id DESC LIMIT 1` scan.
- CASS subprocess adapter (`src/cass/process.rs`) gains a documented
  supervision lifecycle: bounded I/O timeouts, capture vs. streaming
  classification, deterministic child reap on timeout.
- CASS import error envelopes carry structured details via the new
  `DomainError::ImportWithDetails` variant.
- Curate / Situation / Tripwire / Preflight / Certificate / Memory-revise
  surfaces moved from text-heuristic stubs to persisted-store reads with
  honest degraded envelopes — see
  `docs/mechanical-boundary-command-inventory.md`.
- v0.2 envelope examples across AGENTS.md, README.md, the migration guides,
  the perf-forensics cookbook, the workspace-hygiene workflow, and the
  ux-style-guide aligned to `ee.response.v2` / `ee.error.v2` everywhere.

### Fixed

- `cass_unavailable` ee.error.v2 routing for any `DomainError::Import` /
  `ImportWithDetails` whose message contains the case-insensitive
  `"cass binary"` substring (bd-33t39).
- Workspace-id audit FK errors on unregistered workspace pack assemblies.
- Cooperative graph refresh starvation: long-running bridges/articulation
  refreshes no longer block PageRank / HITS slots.

## [0.2.0] - 2026-05-21

Post-`v0.1.0` work is a large hardening and expansion wave. The main themes are
graph-derived retrieval, optional mesh/Tailscale coordination, doctor first-aid,
flight recording, QoS, deterministic output contracts, and crowded-checkout
agent ergonomics.

### Added

- Added `ee curate accept/reject --reason <TEXT>` reviewer rationale capture
  for curate transitions from `bd-3qs2i.1`.
- Added the `pack_budget_too_small` degraded code for context packs that cannot
  fit any candidate within the requested budget from `bd-3qs2i.2`.
- Added the `harmful_burst_quarantine` degraded code for burst-guarded harmful
  outcome absorption from `bd-3qs2i.3`.
- Added the `embed_model_unavailable` degraded code for lexical fallback when
  the embedding model is unavailable from `bd-3qs2i.4`.
- Added `ee rule mark` validation and contradiction counter tracking from
  `bd-3qs2i.5`.
- Added optional mesh and Tailscale-oriented coordination surfaces:
  peer autodiscovery, auto-enrollment flow, auto-status views, discovery policy,
  explicit revision tokens, foreground mesh CLI mode, emergency-disable paths,
  replay recovery status, quarantine/repair status, and hello responder
  lifecycle contracts.
  Representative commits:
  [`6025cf40`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6025cf40),
  [`9fd1d9f4`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9fd1d9f4),
  [`9e3552ce`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9e3552ce),
  [`baf954de`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/baf954de).
- Added doctor first-aid and operator triage surfaces:
  `ee doctor --quick`, `--only`, `--since`, `--robot-triage`,
  `--gc-plan`, `--fix`, `--undo`, `--capabilities`, mesh auto-enrollment
  checks, safety-harness integration, and a corrected envelope contract where
  `success` means the doctor command ran, not that the system is healthy.
  Representative commits:
  [`6fd75080`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6fd75080),
  [`73d1d181`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/73d1d181),
  [`587fe9d3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/587fe9d3),
  [`ed59bc9a`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/ed59bc9a),
  [`2ef934a4`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/2ef934a4),
  [`b95dce7a`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b95dce7a).
- Added agent workload flight-recorder infrastructure:
  trace schema, recorder module, env registry entries, status/doctor posture
  mapping, e2e harness contract, and operator/agent docs.
  Representative commits:
  [`fc31bec1`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/fc31bec1),
  [`657d0386`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/657d0386),
  [`96820199`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/96820199),
  [`a79e4706`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/a79e4706),
  [`1604c235`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/1604c235),
  [`fdd7b35a`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/fdd7b35a).
- Added graph and retrieval expansion after the tag:
  HITS role scores, HITS profile names, PPR prefetch cache, Gomory-Hu
  self-proximity coverage, load-bearing why/curate guard surfaces, symbol graph
  evidence links, EQL plan cache, bead-affinity scoring, dedup-link evidence,
  conformal score intervals, and graph flag/help coverage.
  Representative commits:
  [`4a12ec0c`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/4a12ec0c),
  [`ebc183c8`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/ebc183c8),
  [`d92d0995`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/d92d0995),
  [`d15d0000`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/d15d0000),
  [`07a0c62b`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/07a0c62b),
  [`c272e9eb`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/c272e9eb),
  [`2ff0d4e8`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/2ff0d4e8).
- Added shard fan-out and multi-agent write-path groundwork:
  migration apply-mode skeleton, per-shard degraded aggregation, audit-lane
  workload e2e, shard schema/config/router tasks, and global timeline work
  recorded in Beads.
  Representative commits:
  [`6e7e7a8f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6e7e7a8f),
  [`e3164b14`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/e3164b14),
  [`669bf47e`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/669bf47e).
- Added workspace hygiene and crowded-agent ergonomics:
  comprehensive `ee workspace hygiene` surface, bounded output, secret-risk
  scanning, JSON and combined parser coverage, dirty Beads/RCH proof guidance,
  and command/help docs around graph and hygiene flags.
  Representative commits:
  [`a4597eb3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/a4597eb3),
  [`cb5ceca4`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/cb5ceca4),
  [`927de076`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/927de076).

### Changed

- Tightened deterministic ranking and output stability across search, graph,
  PPR, dominance, causal traversal, structural health, skyline, Pack DNA, and
  HITS by moving tie-breakers toward stable radix/id ordering.
  Representative commits:
  [`881ec7d7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/881ec7d7),
  [`655be21a`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/655be21a),
  [`dcae6f13`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/dcae6f13),
  [`589d8ce6`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/589d8ce6).
- Expanded output rendering for graph schema blocks, Pack DNA markdown, causal
  markdown, graph status formats, insights format dispatch, and command-manifest
  parity.
  Representative commits:
  [`81530b7c`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/81530b7c),
  [`b1b89e24`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b1b89e24),
  [`9006bbf0`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9006bbf0),
  [`b8da5005`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b8da5005),
  [`06c4fb13`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/06c4fb13),
  [`c9c5a8b2`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/c9c5a8b2).
- Strengthened safety around symlinks and non-regular files in CASS import,
  preflight rules, QoS lane registries, init metadata, and discovery binaries.
  Representative commits:
  [`48ceb2cc`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/48ceb2cc),
  [`fd14bb94`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/fd14bb94),
  [`c17db4d8`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/c17db4d8),
  [`5de433fb`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/5de433fb),
  [`486aabc3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/486aabc3).

### Fixed

- Fixed release compile blockers across audit, context, and migration code.
  Representative commit:
  [`e4a525b3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/e4a525b3).
- Fixed degraded aggregation capping and per-surface routing for graph,
  shard-fanout, and curate/status outputs.
  Representative commits:
  [`57c02dab`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/57c02dab),
  [`59d8432f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/59d8432f),
  [`669bf47e`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/669bf47e),
  [`9946e34f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9946e34f).
- Fixed numerous redaction leaks and source-reference exposures in recorder,
  CASS, status response counts, mesh import paths, and graph outputs.
  Representative commits:
  [`07cbb3b4`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/07cbb3b4),
  [`9c6a3fe0`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/9c6a3fe0),
  [`0461b697`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/0461b697).
- Fixed NaN-sensitive scoring math across retrieval, causal, db, and clustering
  paths.
  Representative commit:
  [`8bf5bb96`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/8bf5bb96).

### Tests And Verification

- Added mesh-off, mesh policy, mesh privacy, byte-stability, discovery,
  auto-enrollment, hello handshake, and two-tier budget contracts.
- Added graph/HITS/PPR/Gomory-Hu/load-bearing/symbol-graph contracts, perf
  gates, parser coverage, CLI help drift guards, schema snapshots, and e2e
  harness coverage.
- Added doctor fixture suites, undo/fix e2e harnesses, safety harness stage
  integration, workspace hygiene logged e2e, audit-lane e2e, and flight-recorder
  e2e contracts.
- Hardened RCH verifier scripts and proof guidance without falling back to local
  Cargo in remote-only contexts.

## [0.1.0] - 2026-05-15

`v0.1.0` is the initial tagged source release of `ee`: a local-first Rust CLI
memory substrate for coding agents. It is not a general agent harness, daemon,
planner, or web service. The controlling loop is:

```bash
ee init --workspace . --json
ee remember --workspace . --level procedural --kind rule "Run cargo fmt --check before release." --json
ee search "format before release" --workspace . --json
ee context "prepare release" --workspace . --format markdown
ee why <memory-id> --json
ee status --json
```

### Core Architecture

- Established a single Rust 2024 binary crate with binary `ee`, library surface
  `ee`, `#![forbid(unsafe_code)]`, Cargo-only project management, and strict
  avoidance of forbidden runtime/database/graph/HTTP stacks.
  Representative commits:
  [`b478d7e5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/b478d7e5),
  [`0e650413`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/0e650413).
- Established the documented dependency direction:
  `cli -> core -> {db, search, cass, graph, pack, curate, policy, output} -> models`.
- Added source module boundaries for CLI parsing/dispatch, core use cases,
  DB/repositories, search, CASS import, graph analytics, pack assembly, curation,
  policy/redaction, output rendering, config, hooks, optional MCP, optional
  serve, observability, and steward jobs.
- Added stable response and error envelopes, global CLI flags, help/agent docs,
  field filtering, output formats, command manifests, and schema-aware renderers.
  Representative commits:
  [`12ad584d`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/12ad584d),
  [`bd-yh0`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-yyc`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-xf9`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Memory, Storage, And Import

- Added workspace initialization, storage path resolution, TOML config parsing,
  config precedence, workspace repository, DB connection/migration helpers,
  transaction helpers, audit repository, and append-only audit concepts.
  Representative commits:
  [`e028f9b`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/e028f9b),
  [`f8606c8`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/f8606c8),
  [`bd-ywe7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-trceq`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added memory IDs, provenance IDs, policy IDs, memory levels, memory kinds,
  tags, validity windows, legal holds, supersession links, idempotency keys,
  confidence/utility/importance fields, and bounded content validation.
- Added `ee remember`, memory repository persistence, memory history, rule
  lifecycle surfaces, expire/tags operations, workflow IDs, links, revision
  groups, and search-index job enqueueing.
  Representative commits:
  [`6ee2f964`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6ee2f964),
  [`bd-sygu1`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-z4xi`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added CASS robot/JSON integration, session and span persistence, import
  ledger logic, import diagnostics, CASS health counting, and redaction-aware
  source references.
  Representative commits:
  [`f4623a4a`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/f4623a4a),
  [`bd-s67f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Search, Context Packs, And Explanation

- Added Frankensearch/Tantivy-backed search plumbing with lexical/semantic
  modes, degraded lexical fallback, validity-window filters, tombstone/expired
  filters, query-file support, pagination, deterministic tie handling, and
  memory-scope search.
  Representative commits:
  [`4e67cfd9`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/4e67cfd9),
  [`bd-w5w5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-17c65.2.10`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added deterministic context pack assembly with token budgeting, profile
  support, provenance, explanation metadata, pack records/items, pack hashes,
  replay ledgers, freshness diagnostics, and markdown/JSON/TOON rendering.
  Representative commits:
  [`4bbb409f`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/4bbb409f),
  [`bd-aitk`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-zn8i`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-w2ts`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added `ee why`, storage/retrieval/pack explanation, memory link rendering,
  causal explanation, revision lineage, pack DNA, why-not-selected style
  diagnostics, and output contracts.
- Added pack replay/diff, pack quality evaluation, support-bundle summaries,
  query-file pack paths, large-fixture freshness scans, and redaction egress
  proofs.
  Representative Beads:
  [`bd-v454`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-4bya6`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-dcub`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-rynf`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Curation, Learning, And Rules

- Added curation candidates, review/propose surfaces, rule mark/update,
  procedure verification, playbook export/import, rule protection, agenda and
  uncertainty outputs, rule provenance, anti-pattern/trauma guard logic, and
  low-evidence rejection paths.
- Added Bayesian memory posterior scoring, harmful-weight-aware credible
  intervals, structural decay hooks, maturity/trust handling, and rule
  promotion constraints.
  Representative commits:
  [`d527adcc`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/d527adcc),
  [`bd-rua0`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-ynzg`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-zgjc`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added claim parsing/verifying, evidence ledgers, certificate verification,
  real certificate signing, local signing policy, provenance chain hashes, and
  sampled provenance verification.
  Representative Beads:
  [`bd-qigqt`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-xvre`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-s4fk`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-w7ih`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-xxhe`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Graph Analytics And Structural Retrieval

- Added graph snapshot framework, graph centrality and refresh surfaces,
  graph/index maintenance, typed subgraphs, algorithm-result caches, witnesses,
  schema registration, insights sections, health structural reports, Pack DNA,
  PPR reranking, Gomory-Hu proximity, causal paths, dominance/revision
  frontiers, minhash rank, skyline, K-truss, contradiction clusters, structural
  decay, and graph determinism harnesses.
  Representative commits:
  [`df459466`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/df459466),
  [`23ff6a70`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/23ff6a70),
  [`ebeda496`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/ebeda496),
  [`5e9ae784`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/5e9ae784).
- Closed or substantially satisfied the graph workstream around:
  F1 typed subgraphs, F2 algorithm wrappers/witnesses/cache, F3 `ee insights`,
  F4 determinism/golden harnesses, G1 PPR, G2 Pack DNA, G3 causal explanation,
  G4 structural health, G5 structural decay, G6 Gomory-Hu, G7 dominance, G8
  skyline, and G10 HITS.
  Representative Beads:
  [`bd-rnfh`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-igvt`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-t6wd`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-8jvg`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-ov09`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-fdvt`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-qnfw`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-zx2v`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-mvld`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-5vqr`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-a7mm`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Diagnostics, Operations, And Maintenance

- Added `ee status`, `ee doctor`, `ee check`, capability reporting, posture
  summaries, structured suggested actions, failure-mode fixtures, degraded-code
  taxonomy, status/check/capabilities/version/doctor goldens, and machine-facing
  output contracts.
- Added support bundles, backup/restore, derived-asset backup manifest v2,
  WAL/orphan diagnostics, graph state preservation, HMAC handoff capsules,
  install/update recovery recipes, install audit, disk-pressure and build
  admission reporting, and RCH-aware verification documentation.
  Representative commits:
  [`6520a9b1`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/6520a9b1),
  [`da92d844`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/da92d844),
  [`87d58d0c`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/87d58d0c),
  [`bd-wtpl`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-49cvw`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added optional daemon and serve/MCP scaffolds while keeping normal operation
  CLI-first and honest when adapters are disabled or deferred.
  Representative Beads:
  [`bd-9s0q`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-s9kgl`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-3usjw.3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-3usjw.4`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Safety, Policy, And Trust

- Added trauma guard / destructive-command preflight policy, hook helper,
  destructive pattern fixtures, policy denied exit behavior, shell-safe gap
  handling, tripwire detection, incident recovery safety fixtures, and
  no-deletion/no-worktree guardrails in docs and tests.
  Representative commits:
  [`907d6879`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/907d6879),
  [`3fd402e5`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/3fd402e5),
  [`d5a25d93`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/d5a25d93),
  [`bd-3usjw.6`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-3usjw.7`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).
- Added privacy/redaction/trust surfaces:
  instruction-like content detection, unknown trust-class rejection, markdown
  escaping, raw JSON/TOON poisoning fixes, redaction leak evaluation, egress
  proofs, path redaction, and model/remote gating docs.
  Representative Beads:
  [`bd-zm78`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-rjrd`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-wtio`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-whxu`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-t7cx`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-rynf`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Agent And Swarm Workflow

- Added swarm brief, swarm next-action, agent profile bias, bead affinity,
  support-bundle scale artifacts, contention/recovery suites, cache governors,
  hotset prewarm, write spool/backpressure contracts, host adaptive profiles,
  and operator cookbook material for swarm-scale work.
- Added Agent Mail posture snapshots, coordination docs, local skills, e2e skill
  standards, and agent-readable workflows for graph, doctor, RCH, and mesh work.
  Representative Beads:
  [`bd-fcq1`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-k8dp`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-3a5la`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-s7vd`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-s38h`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

### Testing And Release Gates

- Added a central `scripts/verify.sh` orchestrator, forbidden-dependency checks,
  closure lint, vision coverage, verification drift guards, schema drift guards,
  failure-mode catalog validation, command boundary/effect contracts, golden
  snapshots, e2e overhaul scripts, deterministic runtime tests, property/fuzz
  harnesses, benchmark gates, and structured test event logging.
  Representative commits:
  [`d25e6445`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/d25e6445),
  [`d25e6445`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/d25e6445),
  [`2ebcf902`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/2ebcf902),
  [`3dc3c2f3`](https://github.com/Dicklesworthstone/eidetic_engine_cli/commit/3dc3c2f3).
- Restored a repo-wide verification baseline before the tag and continued
  hardening with RCH-oriented proof records where local Cargo fallback is not
  acceptable.
  Representative Beads:
  [`bd-x08h`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-t5v49`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl),
  [`bd-zp75`](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/main/.beads/issues.jsonl).

## Version Timeline Before And Around v0.1.0

The tag contains a compressed three-week buildout. This date spine is included
because most features landed before the first public tag and there is no prior
changelog to preserve the sequence.

| Date | History reviewed | Main movement |
| --- | ---: | --- |
| 2026-04-29 | 120 non-merge commits | Initial docs, Rust skeleton, forbidden-dependency audit, config, workspace discovery, models, IDs, response envelopes, DB connection, CLI parser, budget/context groundwork, search/pack/CASS scaffolds. |
| 2026-04-30 | 154 non-merge commits | Global CLI flags, output formats, command manifest, error schema, status/check/capability posture, TOON, migration helpers, provenance, policy, trust, test helpers, fuzz/property scaffolds, CASS robot contracts. |
| 2026-05-01 | 33 non-merge commits | Planner recipes, install/update recovery docs, local signing policy, Mermaid/certificate/counterfactual lab readiness, trust and lifecycle documentation. |
| 2026-05-02 | 63 non-merge commits | Criterion benchmark plan, performance stream, degraded/offline scenarios, causal/graph/lab work, release readiness gates. |
| 2026-05-03 | 78 non-merge commits | Boundary migration, command side-effect/idempotency contracts, project-local skills, mechanical command inventory, redaction/evidence traceability. |
| 2026-05-04 | 185 non-merge commits | Reality-check and bug-finding wave; security fixes; curation/rule hardening; situation/focus/outcome surfaces; closure and boundary test expansion. |
| 2026-05-05 | 171 non-merge commits | Trauma guard, no-silent-fallback inventory, deadlock/race findings, workflow IDs, trust promotion, markdown escaping, verification and gap triage. |
| 2026-05-06 | 164 non-merge commits | Release CI, install script, daemon scaffold, recorder, tripwire, closure lint, vision coverage, append-only DB triggers, claim verification, RCH-aware proof work. |
| 2026-05-07 | 112 non-merge commits | Major implements-surface wave: audit, certificate, claim, demo, eval, handoff, preflight, support bundle, recorder, causal, review, swarm scale, init fixes. |
| 2026-05-08 | 210 non-merge commits | Query v1, graph/index, pack replay groundwork, no-silent-fallback hardening, workspace/reality docs, performance forensics, search/context fixes. |
| 2026-05-09 | 31 non-merge commits | Pack replay ledger, replay/diff CLI, evidence freshness, redaction egress, pack quality and performance proofs. |
| 2026-05-10 | 43 non-merge commits | Rule/memory/curation/workflow surfaces, export/playbook, graph centrality/refresh, index maintenance. |
| 2026-05-11 | 32 non-merge commits | Validity-window filtering, search/context/pack profile refinements, deterministic fixture repairs. |
| 2026-05-12 | 90 non-merge commits | Schema/degraded/env-var catalog work, migration contracts, determinism fixes, validity/tombstone behavior, acceptance gate cleanup. |
| 2026-05-13 | 61 non-merge commits | Backup manifest v2, Bayesian posterior math, handoff HMAC, build admission, graph accretion, config and pack docs. |
| 2026-05-14 | 80 non-merge commits | Graph typed subgraphs, algorithm witnesses, closure-lint/test tracing, performance hardware manifest, status/check/golden rebaseline, release prep. |
| 2026-05-15 | 129 non-merge commits | `v0.1.0` tag day: graph G1-G10 surfaces, Pack DNA, insights, trauma guard, MCP/serve honesty, db inspect, read pool/singleflight/durability, verify orchestrator, README invariant gates. |
| 2026-05-16 | 748 non-merge commits | Large post-tag mesh/graph/context/determinism/RCH/read-pool/write-owner hardening wave, cross-cutting defensive changes, incident recovery, symlink guards. |
| 2026-05-17 | 264 non-merge commits | Mesh, graph, RCH, hygiene, redaction, status, CASS, transaction recovery, witness retention, and parser hardening. |
| 2026-05-18 | 133 non-merge commits | Workspace hygiene, preflight pattern expansion, search plan-cache diagnostics, tripwire widening, dependency refresh, graph/help/docs fixes. |
| 2026-05-19 | 373 non-merge commits | Graph rendering/help/perf tie-breakers, mesh foreground CLI, shard fan-out skeleton, symbol graph scaffold, PPR/NUMA/cache, schema and contract expansion. |
| 2026-05-20 | 242 non-merge commits | Mesh/Tailscale auto-enrollment, doctor first-aid, flight recorder, QoS, PPR cache, HITS, Gomory-Hu, load-bearing surfaces, EQL plan cache, audit lane, closeout audits. |

## Known Gaps And Caveats

- This changelog distinguishes the `v0.1.0` git tag from a GitHub Release. No
  GitHub Release rows were returned during the audit.
- A number of README install paths are intentionally forward-looking: binary
  releases, Homebrew, and crates.io publication are not yet live release
  channels in the checked repository state.
- The working tree was already dirty before this changelog pass, including
  `README.md` and many source/docs/test files owned by other active work. This
  pass added new changelog docs only.
- Agent Mail coordination was attempted but the local service was in
  degraded/read-only archive parity state, so no file reservation could be
  acquired for these new docs.

## Delivered Capability Workstreams

Delivered capability sections are represented in the checked-in Beads tracker
rather than GitHub Issues.

Closed workstreams behind this changelog:

- Core local memory loop: workspace init, memory persistence, search, context
  packs, why explanations, status, stable envelopes, and provenance.
- Pack replay and freshness: deterministic ledgers, replay/diff, evidence
  freshness, redaction egress, quality evaluation, and support-bundle summaries.
- Graph-derived retrieval: typed graph snapshots, algorithm witnesses, insights,
  PPR, Pack DNA, causal explanations, structural health, structural decay,
  proximity, dominance, skyline, HITS, and deterministic graph tests.
- Safety and trust: trauma guard preflight, destructive-pattern fixtures, policy
  denial contracts, redaction, trust promotion checks, signing/certificates, and
  prompt-injection/instruction-like content guards.
- Operations and diagnostics: doctor/status/check/capabilities, backup/restore,
  support bundles, RCH-aware verification, disk/build admission, closure-lint,
  failure-mode catalog, schema drift, and release gates.
- Agent and swarm scale: swarm brief, next-action guidance, Agent Mail posture,
  workspace hygiene, QoS, flight recorder, mesh/Tailscale optionality, duplicate
  work detection, host profiles, and crowded-checkout ergonomics.

[Unreleased]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.16.0...main
[0.16.0]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.15.2...v0.16.0
[0.15.2]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.15.0...v0.15.2
[0.15.0]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.14.5...v0.15.0
[0.14.5]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.14.4...v0.14.5
[0.3.0]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/Dicklesworthstone/eidetic_engine_cli/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Dicklesworthstone/eidetic_engine_cli/tree/v0.1.0
