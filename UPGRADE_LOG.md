# Dependency Upgrade Log

## 2026-12-09 — v0.20.0 Franken-stack 0.6/0.5 closure and security dependency refresh

Refreshed direct and transitive crates.io dependencies in `Cargo.toml`, `Cargo.lock`, `fuzz/Cargo.toml`, and `fuzz/Cargo.lock` to the highest coherent single-version Franken-stack closure published on crates.io, synced `franken-stack.lock`, `src/core/doctor.rs` (`DEPENDENCY_CONTRACT_ENTRIES`), and `scripts/audit_install_pipeline.sh`, and resolved three `serde_json` security advisories plus 14 `cargo audit` warnings.

- **Security vulnerability remediation (`cargo audit`: 4 -> 1 vulnerabilities, 18 -> 4 warnings on both `Cargo.lock` and `fuzz/Cargo.lock`):**
  - `serde_json` `1.0.154 -> 1.0.157` (manifest floor `1.0.149 -> 1.0.157` in both root and `fuzz/Cargo.toml`): clears `RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`, and `RUSTSEC-2026-0659`.
  - `serde` / `serde_core` / `serde_derive` `1.0.229 -> 1.0.230`: clears 3 yanked-crate warnings.
  - `pin-project-lite` `0.2.18 -> 0.2.19`: clears 1 yanked-crate warning.
  - `rustix` `1.1.5 -> 1.1.6` (unlocked by `frankensearch-index 0.5.0`): clears `RUSTSEC-2026-0486` unsound warning.
  - `tru` `0.2.4 -> 0.3.0` (`features = ["serde"]`): removes unused `vergen-gix` build dependency (~108 `gix-*` build crates removed), clearing all 9 `heapless 0.8.0` unsound warnings (`RUSTSEC-2026-0574`..`0582`).
- **Coordinated Franken-stack closure (single-version across all 38 Franken-stack crates in both root and `fuzz/Cargo.lock`):**
  - `asupersync` `=0.5.0 -> =0.6.2` (both `[dependencies]` and `[dev-dependencies]`; `fnx-runtime 0.4.1`'s `asupersync` edge aligned to `0.6.2` so no `0.5.0` copy remains; `asupersync-macros`/`franken-kernel`/`franken-evidence`/`franken-decision` `0.5.0 -> 0.6.0`; `.cargo_vcs_info.json` `a5d23e8dd2c8d776bd02e2da8e38e6296600e84c`).
  - `fsqlite` (all 17 resolved family crates uniformly) `=0.4.10 -> =0.5.1` (brings strictly passive `immutable=1` opens, live WAL-FEC self-healing, XXH3-128 WAL commit certs, and unifies `fuzz/Cargo.lock` off mixed `0.4.10`/`0.4.12`; `.cargo_vcs_info.json` `545c4ebfd84a3105f634f6ddeac1df51d03381a0`).
  - `sqlmodel-core` and `sqlmodel-frankensqlite` `=0.5.0 -> =0.6.0` (`.cargo_vcs_info.json` `0afa5707214fa401af262dafee908fbb8febd424`).
  - `frankensearch` `=0.7.1 -> =0.8.0` (`frankensearch-{core,embed,fusion,index,lexical,storage}` `0.4.0 -> 0.5.0`, `frankensearch-rerank` `0.5.0 -> 0.6.0`; unlocks `arc-swap =1.9.5` and `rustix 1.1.6`; `.cargo_vcs_info.json` `d1b9da15b384f587a0acaca3173756417aa557b4`).
  - `tru` `=0.2.4 -> =0.3.0` with `default-features = false, features = ["serde"]` (new feature split; `.cargo_vcs_info.json` `c3e84193e46a2034153c20f29a73aed10a108939`).
  - `franken-agent-detection` `=0.3.8 -> =0.4.1` (`.cargo_vcs_info.json` `0aa31157d399370a2fa19faa0341dc1725324880`).
  - `fnx-{algorithms,cgse,classes,runtime}` remain `=0.4.1` (already latest).
- **Compatible direct patches:**
  - `arc-swap` `=1.9.2 -> =1.9.5`, `fs4` `1.1.0 -> 1.1.1`, `getrandom` `0.4.3 -> 0.4.4`.
- **Intentionally skipped / upstream-constrained:**
  - `asupersync 0.7.0` and `fsqlite 0.6.0`: `sqlmodel-frankensqlite 0.6.0`, `frankensearch 0.8.0`, `tru 0.3.0`, `franken-agent-detection 0.4.1`, and `fnx-runtime 0.4.1` all require `asupersync ^0.6.2` / `<0.7` and `fsqlite ^0.5.1`; moving `asupersync` or `fsqlite` ahead of downstream crates would split-brain the stack.
  - `RUSTSEC-2026-0620` (`curve25519-dalek 4.1.3`): remains solely via `asupersync 0.6.2 -> nkeys 0.4.5 -> ed25519-dalek 2.2.0` (unconditional even in `asupersync 0.7.0`). `ee`'s own signing uses direct `ed25519-dalek 3.0.0 -> curve25519-dalek 5.1.0`.
  - Remaining 4 `cargo audit` warnings are upstream-unfixable: `chrono 0.4.45` (`RUSTSEC-2026-0543`), `paste 1.0.15` (`RUSTSEC-2024-0436`), `unsafe-libyaml 0.2.11` (`RUSTSEC-2024-0449`), and `lru 0.16.4` (`RUSTSEC-2026-0253`, pinned by `tantivy 0.26.2`).
  - `roaring` stays `0.11.5`: `0.12.0` introduces `fearless_simd` with reported Windows `x86_64-pc-windows-msvc` compilation risks; deferred to keep the 6-target release matrix stable.
  - Load-bearing caps retained and verified: `wasm-bindgen-futures >=0.4, <0.4.79` (`bd-iuybr`, blocks transitive `tokio`), `zstd >=0.14.0, <0.14.5` and `zstd-sys >=2.0, <2.2.0` (`tantivy 0.26.2` / `zstd-safe 7.4.1`), and `fnx-* =0.4.1`.
- **Gates:** `./scripts/check-forbidden-deps.sh --strict-fuzz-lock --json` passed (`root.status = audited`, `fuzz.status = audited`, `capsVerified = true`, 0 forbidden crates); `cargo fmt --check`, remote RCH `cargo clippy --locked --all-targets -- -D warnings`, and contract/core test suites verified against the upgraded stack.

## 2026-12-01 — toolchain pin nightly-2026-08-31 -> nightly-2026-12-02

`rust-toolchain.toml` now pins `nightly-2026-12-02` (`rustc 1.102.0-nightly (852931e6d 2026-12-01)`). Every `.github/workflows` `toolchain:` input and `RUSTUP_TOOLCHAIN:` assignment moved with it, and cache keys that embedded the old date moved so a new nightly cannot restore objects built by the previous one. `scripts/check-toolchain-pins.sh` reports 84 invocations and 84 pins, and its self-test is 9/9. The self-test fixture still uses `nightly-2026-08-31` as its own sample channel. CHANGELOG history that names `nightly-2026-08-25` was left alone.

Five Rust files needed a reformat under rustfmt 1.12.0-nightly and were formatted with `skip_children`. No compile or test gate was run on this nightly before the pin changed.

## 2026-12-01 — compatible registry patches and curve25519-dalek 5.1.0

Direct crates.io dependencies were compared with the latest stable releases. Only semver-compatible patches with no API migration were applied. Exact franken-stack pins, the `wasm-bindgen-futures <0.4.79` cap, and the `frankensearch-index` exact pins on `arc-swap` and `rustix` were left in place.

- **Updated**
  - `blake3` 1.8.7 -> 1.8.9. 1.8.8 is alignment work. 1.8.9 fixes out-of-bounds reads in the AVX2 and AVX-512 assembly (the extra bytes were discarded; an unmapped following page can crash). No public API change. The lock also moved transitive `constant_time_eq` 0.4.2 -> 0.6.2 because 1.8.9 requires it. ee does not call `constant_time_eq`.
  - `clap` / `clap_builder` 4.6.9 -> 4.6.10. Changelog: reduce per-argument parse overhead. No API change. `fuzz/Cargo.toml` floor moved 4.6.1 -> 4.6.10. `clap_complete` was already 4.6.12.
  - `sha2` 0.11.1 -> 0.11.3. 0.11.2 is yanked. 0.11.3 fixes big-endian AArch64 backends, an explicitly selected `aarch64-sha2` backend, and the 32-bit RISC-V SHA-512 backend. The 0.10.9 copy stays for older transitive users. MSRV 1.88, inside the pinned nightly.
  - `toml_edit` 0.25.20 -> 0.25.21 (and `toml_parser` 1.1.6 -> 1.1.7). 0.25.21 returns an error instead of a serde stack overflow on many dotted keys.
  - `zstd` 0.14.4 -> 0.14.5, `zstd-safe` 8.3.0 -> 8.4.0, `zstd-sys` 2.1.3+zstd.1.5.7 -> 2.2.0+zstd.1.6.0. The 0.13.5 / `zstd-safe` 7.4.1 line stays. The zstd-rs repository root has no changelog; this is the published 0.14 patch and it bumps the bundled C library to 1.6.0.
  - `curve25519-dalek` 5.0.0 -> 5.1.0 (`RUSTSEC-2026-0620`, AVX-512 scalar-multiplication bug). `ed25519-dalek` 3.0.0 allows `^5.0.0`. Same bump in `fuzz/Cargo.lock`.
- **Gates actually run:** `./scripts/check-forbidden-deps.sh --strict-fuzz-lock --json` reports `root.status = audited`, `fuzz.status = audited`, caps verified, no forbidden crate. `cargo audit` went from 2 vulnerabilities to 1. No `cargo test` or `cargo check` was run: those subcommands are tripwired on this host.
- **Still vulnerable, not updated**
  - `curve25519-dalek` 4.1.3 remains. `asupersync` 0.5.0 -> `nkeys` 0.4.5 -> `ed25519-dalek` 2.2.0 requires `curve25519-dalek ^4`, and 4.1.3 is the newest 4.x. Clearing `RUSTSEC-2026-0620` completely needs an asupersync release that stops pulling dalek 4.
  - `chrono` 0.4.45 (`RUSTSEC-2026-0543`) is already the newest 0.4 release. `cargo audit` classifies it as an allowed warning.
  - `rustix` 1.1.5 (`RUSTSEC-2026-0486`, warning) cannot move to 1.1.6: `frankensearch-index` 0.4.0 requires `=1.1.5`.
  - `lru` 0.16.4 (`RUSTSEC-2026-0253`, warning) stays upstream-constrained.
- **Skipped on purpose**
  - Franken-stack exact pins: `asupersync` 0.5.0 (latest 0.7.0), `fsqlite` 0.4.10 (latest 0.5.1), `frankensearch` 0.7.1 (latest 0.8.0), `sqlmodel-core` / `sqlmodel-frankensqlite` 0.5.0 (latest 0.6.0), `tru` 0.2.4 (latest 0.3.0), `franken-agent-detection` 0.3.8 (latest 0.4.1). Each is a new minor or major of a coordinated stack. Not applied.
  - `arc-swap` stays `=1.9.2` because `frankensearch-index` 0.4.0 requires that exact version. Latest is 1.9.5.
  - `roaring` stays 0.11.5. 0.12.0 adds `fearless_simd` and `fearless_simd_macros` and raises MSRV to 1.90.
  - `wasm-bindgen-futures` cap `>=0.4, <0.4.79` stays. 0.4.79 and 0.4.80 still depend on `tokio` for `cfg(all(target_os = "emscripten", wasm_bindgen_unstable_tokio))`, which is enough to put tokio in `Cargo.lock`. Resolved version remains 0.4.45.

## 2026-11-26 — FrankenNetworkX 0.3.0 -> 0.4.1 (GH #73, bd-reality-core-convergence-1azkt.82)

`fnx-algorithms`, `fnx-classes` and `fnx-runtime` move `=0.3.0 -> =0.4.1`, and transitive `fnx-cgse` moves `0.2.3 -> 0.4.1`. Those four are the only packages that change in `Cargo.lock` and `fuzz/Cargo.lock`. Every other new 0.4.1 dependency (`rayon`, `mt19937`, `mwmatching`, `rand_core 0.10`, `indexmap`, `rustc-hash`) was already in the tree, and `ftui`/`pprof`/`dhat` stay optional and off.

- **API changes ee had to absorb:**
  - `louvain_communities` takes a `PythonSum` and returns `Option`, with `None` where networkx would raise. ee passes `PythonSum::Plain`, the plain `+=` that 0.3.0 summed with. Both callers (`src/graph/health.rs`, the `graph louvain` CLI) go through `graph::health::louvain_partition`, which leaves every node alone when fnx declines and reports it. With ee's float or absent weights, fnx declines on a zero, non-finite or overflowing total weight. The partition carries `declined` and a warning is logged for every caller. `graph louvain` also reports `graph_louvain_declined` in its JSON; the other callers (contradiction clusters, skyline, Pack DNA, graph diff, status) use the singleton partition and only log.
  - `AttrMap` is now an insertion-ordered struct, not a `BTreeMap<String, CgseValue>` alias, and `CgseValue::Map` holds one. The nested-map arm of `cgse_value_to_json` now sorts, so content hashes keep their old key order. The two edge-attribute sites already collected into a `BTreeMap`.
- **What 0.4.1 makes available:** `personalized_pagerank`, a deterministic weighted seed-personalized PageRank. `graph::ppr` now computes PPR through it with no local kernel. The context rerank, Pack DNA `pprNeighbors` and the `graph suggest-links` PPR signal run in production again, and `graph_ppr_upstream_unavailable`, the stand-down code used while 0.3.0 lacked it, is retired (item 3 of the bead). `tests/networkx_differential.rs` compares the result with NetworkX's `pagerank` node by node under `--features differential-networkx`.
- **Provenance:** `franken-stack.lock` moves `franken_networkx` to `9b566128f`. That is the v0.4.1 tag, and it is the commit that `.cargo_vcs_info.json` names (`dirty=false`) in all three published crates.
- **Gates:** `check-forbidden-deps.sh` keeps its fnx caps, now `=0.4.1`, with reasons rewritten for the new pin. Its self-test passes every arm, and `--strict-fuzz-lock --json` reports `root.status = "audited"` and `fuzz.status = "audited"`.

## 2026-11-21 — v0.19.0 release dependency refresh

Registry dependencies in `Cargo.toml`, `Cargo.lock`, and `fuzz/Cargo.lock` were refreshed to the latest compatible stable releases under the pinned `nightly-2026-08-31` toolchain while preserving all coordinated franken-stack pins and load-bearing forbidden-dependency caps.

- **Security vulnerability remediation (`cargo audit`: 12 -> 0 vulnerabilities on both `Cargo.lock` and `fuzz/Cargo.lock`):**
  - `zstd`: `0.14.0 -> 0.14.4` and transitive `0.13.3 -> 0.13.5` (RUSTSEC-2026-0391)
  - `zstd-safe`: `8.0.0 -> 8.3.0` and transitive `7.3.0 -> 7.4.1` (RUSTSEC-2026-0396..0405)
  - `zstd-sys`: `2.1.0+zstd.1.5.7 -> 2.1.3+zstd.1.5.7` (RUSTSEC-2026-0410)
  - `pulldown-cmark` (dev): `0.13.4 -> 0.13.6` (RUSTSEC-2026-0414, RUSTSEC-2026-0433)
  - `rustls-webpki`: `0.103.15 -> 0.103.17` (RUSTSEC-2026-0382)
  - `webpki-roots`: `1.0.9 -> 1.0.12` (RUSTSEC-2026-0381)
  - `ctutils`: `0.4.3 -> 0.4.8` (RUSTSEC-2026-0385)
- **Direct & compatible dependency bumps:**
  - `zeroize`: `=1.9.0 -> =1.9.2`
  - `clap`: `4.6.7 -> 4.6.9`, `clap_complete`: `4.6.11 -> 4.6.12`
  - `libc`: `0.2.190 -> 0.2.191`, `proptest`: `1.11.0 -> 1.12.0`
  - `serde_json`: `1.0.151 -> 1.0.154`, `sha2`: `0.11.0 -> 0.11.1`
  - `signal-hook`: `0.4.5 -> 0.4.6`, `toml_edit`: `0.25.16 -> 0.25.20`
  - `unicode-normalization`: `0.1.25 -> 0.1.26`, `uuid`: `1.27.0 -> 1.29.3`
  - `fuzz/Cargo.lock` synchronized in lockstep (`./scripts/check-forbidden-deps.sh --strict-fuzz-lock --json` passes with `root.status = "audited"` and `fuzz.status = "audited"`).
- **Intentionally preserved pins:**
  - Coordinated franken-stack pins (`asupersync =0.5.0`, `fsqlite =0.4.10` whole family, `sqlmodel-core/=frankensqlite =0.5.0`, `frankensearch =0.7.1`, `franken-agent-detection =0.3.8`, `tru =0.2.4`, `fnx-* =0.3.0` per GH #73 / `bd-lrymw`).
  - `arc-swap =1.9.2` (required `=1.9.2` by `frankensearch-index 0.4.0`).
  - `rustix 1.1.5` (required `=1.1.5` by `frankensearch-index 0.4.0`; `RUSTSEC-2026-0486` unsound warning remains upstream-constrained).
  - `wasm-bindgen-futures >=0.4, <0.4.79` cap (blocks transitive `tokio`, `bd-iuybr`).
  - `lru 0.16.4` (`RUSTSEC-2026-0253`, GH #40 — upstream-constrained by `tantivy 0.26.2`).
  - `roaring 0.11.5` (`0.12.0` is a pre-1.0 major bump introducing `fearless_simd` / `fearless_simd_macros`).

## 2026-10-07 — verified smaller Model2Vec selections (#51)

- **Frankensearch 0.6.1 -> 0.7.1.** Published source
  `d1cb86e1848309fe39fb7c8c4c4d7356ebd878aa` supplies the per-model
  `RegisteredModel2Vec` loader, pinned 8M/32M manifests, and exact execution
  certificates. The core/embed/index/fusion/lexical/storage family resolves
  to 0.4.0; rerank resolves to 0.5.0. The default model's artifact pins and
  EE descriptor fingerprint are preserved, while the upstream native producer
  revision changes. Existing semantic indexes therefore require reembedding;
  producer mismatch rejection is retained.
- **FrankenSQLite 0.4.6 -> 0.4.10, all 17 resolved family crates.**
  Frankensearch storage 0.4.0 requires at least 0.4.7. The prior blocker was
  the 0.4.7 strict read-only open regression. The published 0.4.10 source
  `92aeb2b9762f2f38154fde74c4055959c6ebe294` contains the read-only repair
  `48c6cf6b2dbfce8b51b70f3c295c0b454b8f1d8a` and the bd-obwsy table-corruption
  repairs; the release advisory also reproduces that corruption on 0.4.6.
  Archive SHA-256 and `.cargo_vcs_info.json` were checked against the registry
  and release sources. EE's serialized writer and strict read-only contracts
  remain unchanged.
- Exactly 25 resolved packages change: the eight Frankensearch packages and
  the 17 FrankenSQLite packages. Asupersync, SQLModel, NetworkX, and the
  forbidden-dependency feature restrictions retain their previous selections.
- Qualification includes per-model fetch/registry/descriptor tests, atomic
  selection rollback, strict read-only storage tests, and the opt-in public
  smaller-model retrieval gate. Local compilation is constrained by
  `asupersync` being killed under the execution environment's memory limit;
  runtime results must come from the exact-commit hosted qualification.

## 2026-10-01 — 0.17.0 candidate (release wave)

- **FrankenSQLite 0.4.1 -> 0.4.6, whole family.** Carries 0.4.4's durable
  pending-freelist repairs and 0.4.6's page-referenced-twice (bd-b5vmw) and
  lost-index-entry (bd-11sz4) fixes. sqlmodel-frankensqlite 0.5.0 accepts
  `fsqlite ^0.4.0`. 0.4.7 is deliberately NOT taken: it regresses strict
  read-only opens (see coding_agent_session_search 0450b116; wait for 0.4.8).
  The facade pin `fsqlite = "=0.4.6"` does not pin the family: its internal
  requirements are `^0.4.6`, so a plain `cargo update` resolves the 16 internal
  crates to 0.4.7. All 17 were pinned to 0.4.6 by resolving them together
  against temporary `=0.4.6` pins that were then removed; `cargo metadata
  --locked` accepts the result. Re-check `grep -A1 'name = "fsqlite' Cargo.lock`
  after any `cargo update`.
- **frankensearch 0.6.0 -> 0.6.1** (frankensearch-v0.6.1 = 7cc86150): the
  quill/lexical fixes cass already ships.
- **franken-agent-detection 0.2.3 -> 0.3.3** (v0.3.3 = f3c00b74): ee
  re-exports only `AgentDetect*`, `InstalledAgentDetection*` and
  `default_probe_paths_tilde`, all still public in 0.3.3.
- Semver-compatible: clap 4.6.7, clap_complete 4.6.11, rustix 1.1.5,
  tiktoken-rs 0.12.1.
- Unchanged on purpose: asupersync =0.5.0 (0.6.0 unreleased), sqlmodel 0.5.0,
  fnx 0.3.0 (latest), wasm-bindgen-futures `<0.4.79` cap.
- `franken-stack.lock` revisions updated for frankensqlite, frankensearch and
  franken_agent_detection.

---

**Date:** 2026-08-11  |  **Project:** eidetic_engine_cli  |  **Language:** Rust (franken-stack sibling pins + crates.io)

Scope requested: franken-stack pins, especially the new FrankenSQLite release.
This repo's primary dependencies are sibling checkouts pinned by commit in
`franken-stack.lock` and wired through `[patch.crates-io]`; registry versions
matter only where a requirement falls outside the patched version line.
Verification is remote-only (RCH pinned bundles) per repo policy.

## Summary
- **Updated:** 5 pins (frankensqlite 0.2.1, sqlmodel_rust 0.3.2, franken_networkx, frankensearch, franken_agent_detection)
- **Unchanged:** toon_rust (pin == tip)
- **Rolled back:** asupersync 0.4.3 (transitively blocked — see below)
- **Registry-wide bumps:** deliberately skipped — local cargo resolves for an older toolchain and rewrites the shared lock with downgrades (observed windows-sys/hashbrown regressions); registry churn belongs to a session on the current toolchain.

## Unit 1 — FrankenSQLite 0.2.1 closure (frankensqlite + sqlmodel_rust)

### frankensqlite: 85f5c488 → 1471829d (version 0.1.19 → 0.2.1 + ExpressionTooDeep fix)
- **Why now:** 0.2.1 published to crates.io; 838 commits ahead of the pin.
  Carries the GLOB dash-range fix (a998b05a), FTS5 porter-stem corrections,
  trigger-depth budget + ExpressionTooDeep mapping (1471829d), and the
  0.2.x engine line ee's sqlmodel side already requests.
- **Mechanics:** ee's `[patch.crates-io]` supplies ONE fsqlite version from
  the sibling path. At 0.1.19 the patch satisfied frankensearch's `0.1.2`
  requirement and sqlmodel's `0.2` fell back to registry 0.2.1 (the dual
  entry visible in Cargo.lock). After this bump the patch satisfies
  sqlmodel — ee's PRIMARY DB engine — and frankensearch's storage engine
  falls back to registry 0.1.x. Same dual closure, sides swapped, with the
  patched side now the one ee's own DB layer runs on.
- **Breaking-change research:** the async VFS/pager + Connection API
  migration sits in this range; ee does not consume fsqlite directly —
  sqlmodel-frankensqlite 0.3.2 (already in ee's Cargo.lock via a peer's
  update) is the adapter built for the 0.2 API. Engine-behavior deltas are
  exactly what bd-022z1 measures; the nested-transaction refusal filed as
  bd-mwsdr may change shape under 0.2.1 savepoints.
- **Tests:** remote pinned-bundle compile gate + targeted DB/engine tests,
  then the standing full-suite re-measure (bd-022z1) picks up the rest.

### sqlmodel_rust: f034a97b → 4b355f05 (workspace 0.3.2)
- **Why:** the coherent adapter revision for fsqlite 0.2; ee's Cargo.lock
  already resolved sqlmodel-core/-frankensqlite 0.3.2, so the pin catches
  the lock up to reality.

## Needs Attention

### frankensearch: pinned 83ef0195, tip d8945ad9 — still on the fsqlite 0.1 line
- fsfs/durability/ops crates at tip request `fsqlite 0.1.2`; the project has
  not migrated to 0.2. Until it does, its storage engine resolves from the
  registry 0.1 line (unpatched). Pin bump to d8945ad9 deferred to its own
  unit so unit-1 blame stays clean.

### asupersync: exact-pinned =0.3.10; sibling tip 0.4.3 — MAJOR, deferred
- 0.3.x is known not to compile on macOS (recheck scheduled at 0.4 per
  session memory). Live diagnostics show peer lanes (mesh transport
  T2.2/T2.3 surfaces) currently mid-churn against asupersync API visibility
  (`request_cx_with_budget` went private). Bumping under them would collide
  with in-flight peer WIP. Needs its own migration pass with the transport
  owners; not attempted here.

## Unit 2 — asupersync =0.3.10 → =0.4.3: ROLLED BACK (transitive wall)

- 0.4.0 is a semver re-anchor of the 0.3.10 API (near-drop-in for ee), and
  the `request_cx_with_budget` privacy diagnostics were stale-analyzer noise
  (public at tip). The wall is transitive, not API-shaped:
  frankensearch requires the fsqlite 0.1 line, and **fsqlite-core 0.1.x
  itself requires asupersync <0.4**. ee cannot hold asupersync =0.4.3 while
  frankensearch (and through it the 0.1 engine) sits in the closure.
- **Unblock path:** frankensearch migrates fsfs/durability/ops to fsqlite
  0.2 (its own porting project) → then asupersync 0.4 clears stack-wide.
- **Forward-prep landed:** fnx-runtime accepts asupersync `>=0.3.4, <0.5`
  (franken_networkx 58fe5d19); frankensearch's ceiling raised to `<0.5`
  with its lock unchanged (f65efa25). Both are no-ops today and remove two
  of the three walls in advance.
- A peer sweep committed the mid-flight 0.4.3 manifest (b7ed4ee6) before
  the wall surfaced; c066cbaa restored the resolvable closure.

## Unit 3 — remaining pins

- **franken_networkx** 7faf0a1b → 58fe5d19: the asupersync-range widening.
- **frankensearch** 83ef0195 → f65efa25: tip + the ceiling widening; ee
  consumes the 0.3.x API either way.
- **franken_agent_detection** 5b0d6498 → 88fc6783: includes its fsqlite-0.2
  async-engine bridge — coherent with unit 1.
- **toon_rust**: pin already at tip; untouched.
- **Verification:** remote pinned-bundle compile gate at the final pin set;
  the standing bd-022z1 full-suite measure covers behavior.

---

# 2026-08-15 — v0.13.1 cut: reconcile manifest, Cargo.lock, and franken-stack.lock

Main had become unbuildable in a clean environment: `Cargo.toml` pinned
`ed25519-dalek =3.0.0` and `getrandom 0.4` (used by the mesh signer code)
while the committed `Cargo.lock` still carried ed25519-dalek 2.2.0 /
getrandom 0.2 and no curve25519-dalek 5 tree, and the crate pinned
`asupersync =0.3.10` while `src/mesh` uses 0.4.4-only APIs. `--locked`
builds and the pinned RCH verify lane both failed.

## Changes
- **asupersync:** `=0.3.10` → `=0.4.4` (deps + dev-deps). The 2026-08-11
  transitive wall (frankensearch storage → registry fsqlite 0.1.x →
  asupersync <0.4) has since cleared: the resolved graph now carries a
  single asupersync 0.4.4 from the sibling path patch, and the registry
  0.3.10 line (with franken-kernel/evidence/decision 0.3.10) dropped out
  of `Cargo.lock` entirely.
- **sqlmodel-core / sqlmodel-frankensqlite:** req `0.3.0` → `0.4.0` to
  match the sibling `harmonize/vlsf2-fsqlite03` branch (workspace 0.4.0,
  fsqlite 0.3 adapter).
- **Cargo.lock:** regenerated coherently — adds the ed25519-dalek 3.0.0 /
  ed25519 3.0.0 / signature 3.0.0 / curve25519-dalek 5.0.0 / fiat-crypto
  0.3.0 tree the manifest already pinned; fsqlite path crates 0.3.0 →
  0.3.2; no other registry churn.
- **franken-stack.lock:** refreshed all 7 pins to the sibling revisions the
  build was actually validated against (all reachable on their GitHub
  remotes; sqlmodel_rust rides the pushed `harmonize/vlsf2-fsqlite03`
  branch head 021bd17a).
- **tests/search_fts5.rs:** frankensearch drift fix — `doc_count()` now
  returns `Result<usize, SearchError>`; unwrap through `map_search_error`.

## Verification (local darwin, isolated CARGO_TARGET_DIR)
- `cargo metadata --locked` clean; `cargo check --all-targets` green.
- Targeted gate: `model_status_contract` (8/10 — the 2 failures are
  pre-existing sibling-drift/environment failures, identical at HEAD~),
  `rerank_posture_contract` 7/7, `search_fts5` 4/4, `--lib model` filter
  855/860. All five GH#26 regression tests pass.
- Known pre-existing failures (unchanged by this cut, sources untouched by
  HEAD~..HEAD): `model_status_auto_declares_bundled_embedding_model`,
  `model_status_picks_first_available_registry_entry`,
  `cli::tests::model_status_and_list_keep_json_degraded_and_toon_envelopes_in_parity`,
  `cli::tests::model_status_and_list_toon_errors_match_json_error_envelopes`,
  `core::model::tests::rerank_model_artifact_read_rejects_length_mismatch_before_hashing`,
  `core::proof_verify::tests::tla_command_uses_sibling_model_config_when_present`,
  `models::jsonl::tests::export_record_union_round_trips_line_delimited_jsonl`.

---

# 2026-09-03 — bd-022z1 Franken-stack convergence

The manifest, resolved lock, pinned source graph, runtime diagnostics, install
audit, and dependency-contract golden had drifted onto different versions.
This unit restores one explicit identity across those surfaces.

## Changes

- **Asupersync:** direct and dev requirements `=0.4.9` → `=0.4.10`; source
  pin `86988e38` → the `v0.4.10` release commit `997e8d11`. The selected
  no-default `tracing-integration` profile is unchanged.
- **FrankenSQLite:** direct requirement and every resolved family member
  `0.3.15` → `0.3.16`; source pin `067d5016` → `a6ae92aa`, which contains
  the `v0.3.16` release plus the prefix-BM25 and WAL tail-index fixes.
- **Frankensearch:** declared requirement `0.4.0` → the already-resolved
  `0.4.2`; source pin `3d8d25ca` → current `main` at `4bd29d44`, including
  the receipt-skip verification fix. Resolved crate versions are unchanged.
- **SQLModel:** declared `sqlmodel-core` and `sqlmodel-frankensqlite` floors
  `0.4.1` → the already-resolved `0.4.2`. Its source stays at the known-good
  `3d79be0b` pin because upstream has no newer release tag and current `main`
  is a large unreleased API/test expansion.
- **Identity surfaces:** dependency doctor matrix revision 4, search manifest
  metadata, install-pipeline publication requirements, Markdown research and
  contract matrices, and the contract golden now report the same versions.

## Verification

Pinned RCH verification is pending on the committed tree. Results will be
recorded here and on `bd-022z1`; no local Cargo command is permitted.

---

# 2026-09-12 — Release dependency refresh

Registry versions were checked against the official crates.io sparse index.
Pinned sibling repositories and the nightly toolchain remain explicit release
inputs. Upgrades are applied and tested individually before the next upgrade.

- [x] Inventory direct registry dependencies and preserve path dependencies.
- [x] crossbeam-queue 0.3.13 → 0.3.14: 58 writer queue tests passed.
- [x] base64 0.22.1 → 0.23.1: 151 selected regression tests passed.
- [x] fs4 0.13.1 → 1.1.0: 78 lock and secret-store tests passed.
- [x] uuid 1.24.1 → 1.26.1: 34 identifier and runtime tests passed.
- [x] zeroize 1.8.2 → 1.9.0: five backup/recovery tests passed.
- [x] zstd 0.13.3 → 0.14.0: 44 compression/cache and eight integration tests passed.
- [x] toml_edit 0.25.13 → 0.25.15: 75 configuration/profile tests passed.
- [x] Run final check, Clippy, formatting, tests and dependency audit; results
  below distinguish passing gates from retained test and advisory failures.
- [x] Qualify six DSR artifacts, publish v0.15.0, verify all 16 public assets,
  and publish/read back the four-platform Homebrew formula.
- [x] Check crates.io eligibility: six unpublished versions and a missing
  published runtime API prevent registry publication of this source graph.

## Crates.io publication follow-through

The operator authorized publishing the missing upstream dependency chain after
the v0.15.0 binary release. Registry publication remains in progress; none of
the following checks may be inferred from the existing binary release.

- [x] Store the supplied registry credential outside repositories and source
  bundles, readable only by its owner.
- [x] Package the unchanged `ee-determinism 0.1.0` source from `v0.15.0` and
  pass a packaging-only `cargo publish --dry-run --no-verify`.
- [x] Run all 16 standalone macro tests remotely through DSR and publish
  `ee-determinism 0.1.0` at 2026-09-12 13:33:08 UTC. Earlier uploads received
  the registry's new-crate rate limit; the retry after its final deadline
  succeeded. The public archive's SHA-256 is
  `fa54cf3a70a400e92d1fff502b845ae883145bca4dae8753d4c6ff8c68a6f78b`;
  its source and original manifest match the tagged files byte-for-byte.
- [x] Align the required storage, ORM, search and graph package versions with
  published Asupersync 0.5.0. Its public capability-checked blocking-pool API
  is required by EE; registry 0.4.11 lacks it.
- [ ] Qualify the combined source changes with compiler checks and relevant
  real memory, search, pack, runtime and native model tests.
- [x] Publish all 48 dependency packages in order and verify their downloaded bytes.
  - [x] Publish `fnx-runtime 0.3.0`; all 130 normal runtime tests passed
    (five existing measurement cases ignored). Public source and manifest
    match `fnx-runtime-v0.3.0`; archive SHA-256
    `ee559f4c159dd8bb2017f3d41318e38cb9432f893ccfaafc0c89ed486061e034`.
  - [x] Publish all 22 required FrankenSQLite library packages at `0.4.0`.
    Each public archive matches its registry checksum and its original
    manifest/source files match `fsqlite-v0.4.0` at `a855a1539`.
    All 47 error-crate tests and 23 selected real storage regressions passed.
    The latter cover drop recovery, freelist repair, read-only preservation
    and foreign SQLite readers; they do not qualify optional WAL-FEC.
  - [x] Publish graph classes/algorithms at `0.3.0`; 109 class tests and 970
    algorithm tests passed, with 192 existing ignored cases. Both public
    archives match their registry checksums and tagged source files.
  - [x] Preserve SQLModel's documented lockstep contract: publish all 12
    library packages at `0.5.0`, including EE's two direct dependencies.
    All 1,852 library tests and seven database E2E tests passed; one existing
    retained-file test remains ignored. Concurrent FrankenSQLite writers
    preserved all 50 increments. Cancellation tests used C SQLite; external
    PostgreSQL/MySQL/MariaDB services were not exercised. All 12 public
    archives match the registry checksums and `sqlmodel-v0.5.0` source files.
  - [x] Fix and recheck the unchanged Frankensearch shadow latency guard
    against Asupersync 0.5. All 15 shadow tests passed, including a completed
    persisted comparison using the caller's pool; default missing-pool callers
    explicitly degrade. Core/storage all-target check and strict Clippy passed,
    along with 34 FTS5 adapter tests (one existing scaling probe ignored).
  - [x] Publish the seven base Frankensearch packages at `0.3.0` from
    `frankensearch-v0.6.0` (`dd093fb23`), after individual packaging dry runs.
  - [x] Qualify the three existing native asynchronous reranker cases with
    the actual registered model: 3 passed, 0 failed, 0 ignored in 1.24 seconds
    using the optimized profile. Original assertions and budgets are unchanged.
    Publish rerank `0.4.0`, fusion `0.3.0` and the facade `0.6.0` from the same
    tagged source. The ten search package uploads are complete.
- [x] Package EE 0.15.1 and compile its registry-only dependency graph remotely,
  with no sibling paths or Cargo patches and no duplicate Asupersync runtime.
- [x] Publish `eidetic-engine` 0.15.1, verify a fresh registry installation and run
  its memory/search/pack loop.
- [x] Publish and verify corrected 0.15.2 DSR binaries and Homebrew metadata;
  preserve the existing v0.15.0 tag and assets. The 0.15.1 binary release is
  withheld after runtime qualification found a storage regression.

### Corrected 0.15.2 qualification

The 0.15.1 crate passed compiler checks, strict Clippy, 54 selected tests, and
a fresh Cargo installation with the seven-command memory workflow. All six
DSR binaries compiled. Final real-model reranking then returned only fusion
scores because strict read-only connections failed while a peer pinned a WAL
read transaction. The concurrent-write probe also failed nine of 30 journal
appends; all 30 explicit memories persisted. These failures were not treated
as a successful release. The registry rejected the attempted 0.15.1 yank
because the supplied token lacks yank permission; that version remains public.

- [x] Reproduce read-only WAL admission failure in FrankenSQLite. The first
  patch passes that reproducer but fails checkpointed databases without a WAL;
  the corrected patch adopts WAL mode only after its backend is installed.
- [x] Qualify the correction, including checkpointed databases without a WAL
  sidecar; publish only pager, core and facade 0.4.1 in dependency order.
- [x] Make EE surface rerank document-storage failures and preserve the full
  original fusion order, even when only part of the text batch was readable.
- [x] Compile and test EE against the public corrected storage packages.
- [x] Pass the original native-model rerank and 60-operation writer probes
  before publishing EE 0.15.2.
- [x] Qualify all six final binaries, publish and verify the crate and assets,
  and update the four-platform Homebrew formula.

The dependency diagnostics report the FrankenSQLite facade version. Helper
crates can have independent patch versions, so the contract now compares the
facade with its own Cargo.lock entry instead of requiring unchanged helper
crates such as fsqlite-error to share the same patch version.

FrankenSQLite 0.4.1 is published from `fsqlite-v0.4.1` at `a8b76fb810ff`.
All 46 selected storage regressions and the merged async-context test passed,
as did full-workspace all-target check, strict Clippy and formatting. Public
archives match their registry checksums, publisher candidates, original
manifests and all 64 packaged source files. Only pager, core and facade were
republished; the other storage libraries remain at 0.4.0. EE's lock update
changes only those three versions and checksums, preserving all dependency
edges and the single Asupersync 0.5.0 runtime.

The corrected EE 0.15.2 crate is published from
`1478b2f3b0a912d5302808f6dc6de9e56e589c05`, tagged `v0.15.2`.
All-target check, strict Clippy, formatting, the forbidden-dependency check,
and compilation of the extracted package passed. All 58 selected tests passed:
15 regressions, nine dependency contracts, 33 installer cases and the existing
real-model runtime regression. The installer rerun used the test-only source-pin
expectation correction in `6e99cedb`; that file is excluded from the crate, and
production code remains identical to the release source. The earlier stale-pin
failure is retained rather than relabeled as a passing invocation.

The public crate's SHA-256 is
`e4d5d5896b1628e3384ffe653414f6a0730961bf6c0adc06d7ab9e9c16b17706`.
It matches the qualified Cargo-generated candidate byte for byte, including all
339 source files, original manifest, lockfile and tagged VCS record. Publication
used Cargo's Registry Web API with metadata generated by Cargo, preserving that
exact archive after the excluded installer test changed on main. The public
index matches all 48 direct dependency declarations and ten features. A fresh
Cargo installation into an empty installation prefix passed all seven core
workflow checks; it used a warm dependency/build cache, with no sibling sources
or injected Git build metadata.

The final GNU binary passed the unchanged six-writer, 60-write workload in
27.79 seconds, including all eight persistence/index assertions. The original
160-request real-model rerank workload scored all 96 candidates permitted by
its selected portable profile in 13.966 seconds; the separate fusion-only
request returned all 160 permitted by its own selected profile. No runtime
budget or request count was raised. Three real Model2Vec retrieval scenarios
and installed hooks with automatic daemon model warming also passed.

The tagged shell installer passed an offline installation into a fresh retained
container in 6.255 seconds. Its doctor self-test, Bash completions and installed
binary hash/version/source checks passed. The original harness suppressed
cleanup to preserve files and containers; cleanup, network downloads and
signature verification were not qualified by this fixture.

All six final binaries passed memory workflows with their exact hashes,
version, source and target metadata verified. Apple Silicon and Windows ran
natively; Intel Mac used Rosetta and GNU/Linux ARM64 used QEMU on Debian 10.
GNU/Linux x86-64 and musl x86-64 also ran on Debian 10. Both GNU binaries passed
the glibc 2.28 symbol gate; musl has no interpreter or dynamic-library
dependencies. Windows additionally passed actual byte-lock contention and
two successive doctor repairs, preserving previous/latest pointers and
releasing its lock on process exit. Its cross-build retains platform-specific
unused-import and dead-code warnings; strict Clippy qualification was on Linux.

DSR run `248c90a7-fe8b-4590-b135-0956afc0386d` built the six binaries from the
same tagged source without GitHub Actions. Windows attempt one failed before
compilation on a registry-cache unpack collision; attempt two succeeded.
The five completed target results were reused without rebuilding or changing
their source. The original failed attempt, source stages and receipts remain.

GitHub release [v0.15.2](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.15.2)
was published as stable/latest on 2026-09-12 at 18:48:32 UTC. All 16 public
downloads match their prepared hashes, including both tagged installers;
each of the six archive payloads matches its qualified platform binary.
DSR regenerated `SHA256SUMS` from the six manifest archives; that checksum
inventory was verified separately, with the original preparation record retained.
The public manifest binds the release source and all 572 registry package
checksums, with seven supplemental upstream source revisions and private build
paths redacted. Assets remain unsigned.

The four-platform Homebrew formula was published in
[`3da22c6e1f42`](https://github.com/Dicklesworthstone/homebrew-tap/commit/3da22c6e1f426b26010e5d69c27d9cbb6ffff4a8)
and read back byte for byte from that commit and current main. All four archive
URLs and SHA-256 values match verified public assets; Ruby syntax passed.
An actual `brew install` was not run. Publication used no GitHub Actions or
repository dispatch; the Homebrew commit includes `[skip ci]`.

EE's preregistry source passed all-target check, strict Clippy, four focused
regressions and the existing real-model inference/deadline/cancellation test.
That test ran its original assertions and budgets in 1.27 seconds. These
checks used a private frozen source graph; they do not substitute for the
final public-registry and release-binary checks recorded above.

The EE lockfile has 573 packages: EE itself and 572 checksum-pinned crates.io
packages, with no path/git dependencies or Cargo patches. The initial
path-to-registry conversion changed only source/checksum metadata; package
versions and dependency edges matched the preceding combined candidate.
The subsequent three-package FrankenSQLite 0.4.1 correction is recorded above.
There is exactly one Asupersync version, `0.5.0`.

The first registry-only candidate passed all-target compiler checks, three
focused library regressions and all nine dependency-contract tests. Removing
the obsolete MSRV exposed eleven strict Clippy idiom diagnostics; the fixes
preserve hex validation and cache-maintenance cadence. Installer tests found
one stale README assertion (32 other cases passed): it now checks the current
guarded download commands and cacheable fallback URLs. The superseded DSR
binary build was stopped; publication requires rechecking the corrected source.

The next all-target Clippy pass exposed four remaining test/benchmark idioms;
these were corrected without relaxing the lint policy. Two existing index
snapshot tests also mixed a cached neural producer with hash-embedded queries.
Both ordering scenarios passed unchanged in an isolated hash-model process.
Their fixtures now install the existing workspace-scoped hash-embedder guard
so machine model caches cannot change the producer. Every ordering assertion
is retained; the production index implementation is unchanged.

The refreshed registry lock still contains `lru 0.16.4` through published
Tantivy 0.26.2. `cargo audit --json` exits zero and lists zero vulnerabilities,
but reports RUSTSEC-2026-0253 under informational `unsound` warnings, alongside
the existing unmaintained `paste` warning. The Tantivy version bump does not
resolve issue #40; the strict advisory gate has not been declared passing.

## crossbeam-queue 0.3.14

The [released changelog](https://github.com/crossbeam-rs/crossbeam/blob/crossbeam-queue-0.3.14/crossbeam-queue/CHANGELOG.md)
changes index width on 32-bit platforms with 64-bit atomics and extends the
upstream MSRV support policy. EE's `ArrayQueue` usage needs no API change.
The dependency list is unchanged; the lock checksum was verified against the
official sparse index. Pinned RCH tests at af09aa6bc passed all 58
`core::write_owner::tests` (no failures or ignored tests) on worker-01.

## base64 0.23.1

The [release notes](https://github.com/marshallpierce/rust-base64/blob/069bf7067b949f5c0a92b6ceb82492920502f2c2/RELEASE-NOTES.md)
describe the new default SIMD implementation and error-shape changes. EE uses
the unchanged general-purpose encoding/decoding APIs and does not match the
changed error variant. Default features are disabled and `std` remains enabled;
the scalar implementation is sufficient for EE's cursors and credentials.
Version 0.23.1 was already present in the lockfile for Asupersync. The older
0.22.1 entry remains required by other transitive consumers. Pinned RCH tests
at 4eae0038e passed all 151 selected cursor, query, preflight-token,
deterministic-ID and JSONL regression tests on worker-02, with no failures or ignores.

## fs4 1.1.0

The [upstream source](https://github.com/al8n/fs4/tree/df476ee1de2926ae4599607c325a5aa1d334501d)
exports synchronous `FileExt` at the crate root, renames exclusive locking to
`lock`/`try_lock`, and returns `TryLockError::WouldBlock` for contention.
EE retains synchronous-only features and distinguishes contention from I/O
errors in doctor locking. Key rotation still takes an exclusive lock while
approval transactions hold shared locks. Existing contention and release
assertions use the new API without weakening their guarantees. Tantivy retains
its separate fs4 0.13.1 requirement. Pinned RCH tests at c1e15d265 passed
all 78 selected doctor-lock and secret-store tests on worker-03, with no
failures or ignored tests. The same compiled test artifact also passed three
CLI checks for contention, audited mutation failure and undoable finish failure.
Final Windows qualification also passed real byte-lock contention followed by
two successful doctor repairs with the previous pointer preserved.

## uuid 1.26.1

The [upstream releases](https://github.com/uuid-rs/uuid/releases) retain the
v7 timestamp and builder APIs EE uses. The root requirement is explicit;
the lock checksum was checked against the official sparse index and its
resolved dependency list is unchanged. EE's deterministic generator already
builds its ordinal payload explicitly, so the upgrade does not rely on
ambient randomness. Pinned RCH tests at fffccf651 passed all 34 selected
identifier and deterministic-runtime tests, with no failures or ignored tests.

## zeroize 1.9.0

The [upstream documentation](https://docs.rs/zeroize/1.9.0/zeroize/)
retains the `Zeroize` and `Zeroizing` APIs. EE explicitly enables `alloc`
for its secret-bearing vectors and strings, instead of relying on feature
unification through another dependency. The exact version and checksum match
the official sparse index. Pinned RCH tests at b25703f47 passed all five
backup/recovery tests in 215 seconds, with no failures or ignores. The same
source passed the PPR duplicate-degradation regression and all-targets Clippy
with `-D warnings` on a separate remote worker.

## Compression and configuration upgrades

- **zstd 0.14.0:** the [release notes](https://github.com/gyscos/zstd-rs/releases/tag/v0.14.0)
  tighten prepared-dictionary lifetimes and fix decoder frame completion.
  EE uses owned bulk dictionaries and stream decoding without prepared
  dictionaries, so these changes require no call-site migration. zstd-safe
  moves to 8.0.0; Tantivy still requires the 0.13/7.x pair. zstd-sys 2.1.0
  removes inappropriate MSVC visibility flags. The new BSD-3-Clause license
  is already allowed. Passing tests cover dictionary training, compressed cache
  round-trips, corrupt inputs and compressed replay ledgers.
- **toml_edit 0.25.15:** the [changelog](https://github.com/toml-rs/toml/blob/8e1d5a85c361ac012957441bb4788ae82f5dc9c8/crates/toml_edit/CHANGELOG.md)
  lists allocation and rendering improvements in 0.25.14–0.25.15, with no
  public API migration. The `+spec-1.1.0` suffix is build metadata, not a
  prerelease. All 75 selected configuration/profile tests passed.

The zstd upgrade is now applied with registry-verified checksums for zstd
0.14.0, zstd-safe 8.0.0 and zstd-sys 2.1.0. The separate Tantivy zstd 0.13.3
and zstd-safe 7.2.4 entries remain explicit. Pinned RCH tests at f0b610734
passed all 44 selected compression/cache/ledger tests and all eight pack
metamorphic integration tests, including the corrected timing comparisons.
There were no failures or ignored tests in either selected run.

The toml_edit 0.25.15 upgrade uses its official registry checksum. All 75
config parsing, safe config-write and profile-application tests passed on the
compiled RCH executable from 9e8e72b5c, with no failures or ignores. All-target
Clippy with `-D warnings` also passed on that source. The 9,523 library cases
were accounted for across the original invocation and exact continuation
selections; their results and subsequent fixes are recorded below.

The Asupersync pin now includes ba3342249, whose only change from d69851f4 is
guarding the Unix-only UDP readiness import with `cfg(unix)`. This preserves
the Linux implementation and corrects Windows compilation. The exact updated
archive was staged on both release builders; the final Windows binary compiled
successfully and passed native qualification.

Native qualification preparation also found a Windows doctor defect in the
published 0.14.5 binary: the first `doctor --fix` succeeds, but the next fails
at finish with `doctor_run_root_symlink_refused` on its own `latest` pointer.
The fix validates parent directories while inspecting the leaf without
following it. Existing pointer-preservation and regular-file-refusal tests
now include Windows. The final native probe passed eight commands, including
actual byte-lock contention, release and two completed doctor runs with the
prior pointer preserved.

## Existing release gates

The preceding issue-fix candidate had an E0308 in the optional-reranking
degradation return type; commit daba50a03 fixes that mismatch. A fresh remote
all-targets check passed on daba50a03. The preceding broad integration run had 758
passes and 71 failures; those results predate these upgrades. Rechecks passed
41 previously failing cases. The other 30 retain fixture, performance,
environment, verification-input and product limitations; they are not claimed
fixed by this release.

The subsequent hash-embedder integration run at 2f43ef0cb completed with 784
passes, seven failures and 39 filtered cases. Its PPR duplicate-warning failure
was fixed and passed at b25703f47. Three pack determinism tests compared the
registered volatile `elapsedMs` field; their narrow comparison correction is
included in the passing f0b610734 zstd run. Three semantic north-star scenarios passed
separately with the real Model2Vec model on af09aa6bc. These are distinct runs,
not a claim that the entire integration suite is green.

## Security audit disposition

A fresh RustSec audit on f0b610734 used database revision
`b50980aad8b8f14f77e25a97b32dd94bf008b0af` (1,243 advisories) and scanned
569 locked dependencies. `cargo audit --deny warnings` exits 1 for
[RUSTSEC-2026-0253](https://rustsec.org/advisories/RUSTSEC-2026-0253.html):
Tantivy 0.26.1 still requires affected `lru 0.16.4`. The same dependency was
already present in v0.14.5; this refresh did not introduce it. The existing
`paste` maintenance exception remains unchanged; no LRU exception was added.

Source review of the exact registry code, repeated by a second agent, found
one private Tantivy cache, `LruCache<usize, OwnedBytes>`, in
[`src/store/reader.rs`](https://github.com/quickwit-oss/tantivy/blob/0.26.1/src/store/reader.rs).
It uses `new`, `get`, `put` and `len`, never the affected `pop` operation.
Its integer keys also cannot have the panicking destructor required by this
advisory. This explains the limited impact in EE's pinned use; it does not
turn the audit into a pass or establish that the dependency is free of other
defects. Tantivy 0.26.2, published September 8, retains the same affected
requirement. Clean remediation needs a 0.26.x backport of upstream's LRU
dependency update. This remains an explicit upstream release finding tracked
in [#40](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/40).

The all-features dependency tree at f0b610734 contains none of the 13 forbidden
runtime, storage, graph or HTTP crates. This is a separate passing gate.

## Publication prerequisites checked

CASS view recovered the August 29 release session
`01a04493-0981-7670-851e-8001f6fc191c`, lines 18068 and 18186: six DSR
targets followed by `dsr release --verify-tag --no-dispatch`. The retained
September 11 release record supplies the updated six-target configuration
and Windows cross-compilation/native qualification procedure. All three
repository Actions workflows remain `disabled_manually`.

The current 39-package path dependency graph was checked against crates.io.
Six exact versions are unavailable: `ee-determinism 0.1.0`,
`fnx-algorithms`, `fnx-cgse`, `fnx-classes`, and `fnx-runtime` at `0.2.1`,
and `frankensearch-embed 0.2.7`. Additionally, published Asupersync 0.4.11
comes from `9b114c1f` and has a crate-private `blocking_pool_handle`; EE's
pinned `ba3342249` exposes the capability-checked API required by reranking.
Publishing this EE manifest against the registry would therefore fail.
Crates.io publication needs upstream version releases; binary releases
and Homebrew can consume the exact pinned sources.

## Final v0.15.0 results

Published [v0.15.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.15.0)
on 2026-09-12 from `d09edf26a0adf8d39897de615610b7d67430bb81`. All-target
check, Clippy with `-D warnings`, formatting and the all-features forbidden
dependency gate passed. RCH check/Clippy receipts retain the authorized
build-admission exception and a proof-broker source-state-mismatch diagnostic;
they are compiler passes, not clean infrastructure attestations.

The 9,523-case library selection at `9e8e72b5c` was accounted for across the
original invocation and exact continuation selections: 9,517 passed, two failed
and four were ignored. The original combined build/test invocation reached its
7,200-second timeout; continuation results do not turn it into a successful
single run. The failures exposed stale doctor dependency metadata and a stale
hook-template assertion. After correcting both and fixing the real macOS
buffered-reply race, the three focused regressions passed on final source:
three passed, zero failed, zero ignored, 9,521 filtered out. Two ignored
real-model cases passed separately on an earlier candidate; two explicit
microbenchmarks were not run. The original high-concurrency SIGSEGV (#29) and
the broader integration baseline remain unresolved.

DSR built six targets without GitHub Actions, using nightly-2026-08-31 and
the seven exact sibling revisions in `franken-stack.lock`. Every final binary
passed memory workflows with source/target/version and binary hashes checked.
Windows and Apple Silicon ran natively; Intel Mac used Rosetta and GNU ARM64
used QEMU on Debian 10. GNU x86-64 and musl x86-64 also ran on Debian 10.
Both GNU binaries require at most glibc 2.28; musl has no ELF interpreter or
dynamic-library dependencies. Windows additionally passed actual byte-lock
contention and successive doctor repairs preserving the previous pointer.

The final GNU binary passed six concurrent writers making 60 interleaved
memory/journal writes, with all eight persistence/index assertions passing in
32.273 seconds. A final real-Model2Vec Linux fixture passed 20 CLI/hook commands
while five capabilities observations demonstrated automatic warming followed by
readiness. SessionStart took 0.817 seconds and PreToolUse 0.266 seconds in two
one-rule workspaces; these are fixture measurements, not general guarantees.
The final native Mac fixture passed 17 commands with warming disabled, including
installed hooks, workspace isolation, fallback, deduplication and shutdown.

On the immediately preceding candidate, three real-model semantic scenarios
passed. A 300-memory reranking fixture requested 160 candidates and scored all
96 allowed by the selected portable profile in 15.319 seconds. No profile ceiling
or timeout was raised. Mac boundary migration passed 8/8. The original reporter
also confirmed #36 resolved in v0.14.5 on the original 549-memory workspace;
that confirmation supports closing the report without claiming a bisected cause.

The unchanged shell installer passed a checksum-verified offline installation
and executable self-test in a fresh retained container. Process-local cleanup
suppression preserved temporary files; cleanup and same-host upgrade behavior
were not qualified. All 16 public release downloads then matched the prepared
hashes, and all six archive members matched the qualified binaries. The Homebrew
formula was published in
[`bbaad4e7414a`](https://github.com/Dicklesworthstone/homebrew-tap/commit/bbaad4e7414a11ea3d77113406caa0da798ff31e)
and read back byte for byte with all four archive URLs/hashes checked. An actual
`brew install` was not run. No crates were published; the registry blockers above
remain. Assets are unsigned and do not satisfy `--require-provenance`.

A late report (#41) reproduced on the final binary: intact Claude Code managed
entries reinstall byte-identically, but entries missing `eeManaged` metadata
duplicate on reinstall while status still reports four fresh hooks. The fixture
deliberately removed metadata and does not establish how the original settings
lost it. This issue remains open and is disclosed in the upgrade notes.
