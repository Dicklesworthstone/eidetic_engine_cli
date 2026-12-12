# CLOSE_THE_GAP_PLAN — `ee` (Eidetic Engine CLI) — **PART III, TWO-TRACK CONVERGENCE (2026-08-17; reality-check revisions 2026-09-04, 2026-10-01, 2026-10-22, 2026-10-31, 2026-11-05, 2026-11-10, 2026-11-20, 2026-11-22, 2026-12-02, 2026-12-11)**

> Track A: mesh / team-confederation acceptance reconciliation after the Unix
> EE-to-EE campaign. Track B: core-product, durability, verification, and
> release convergence uncovered by the 2026-08-23 full-project reality check.
>
> **Status: ACTIVE (Part III).** Parts I and II (2026-05) are archived at
> `docs/archive/close_the_gap_2026-05.md`. This file is the in-place Part III
> revision required by `AGENTS.md` *Reality-Check Cadence*. Do not create a
> second plan file at the repo root.
>
> **Current assessment (2026-12-11, §25). The audited tree fails to compile.**
> Four E0599 errors in mesh cache freshness handling stopped the pinned
> core workflow before any test ran. Start with `.123` and `.124`.
> The shipped v0.20.0 CLI can carry a lesson across sessions, cite it,
> record feedback and recover it. On the 4,009-span store, 14 questions
> had two relevant concepts eligible for recall. The top five search
> results covered both on 0/14, while packs did
> so on 11/14. The pack evaluator separately flags 13/13 cases.
> Keep Part III open under §15.
> §25 supersedes all earlier status tables and release distances.
>
> **Historical assessment (2026-12-02, §24).** Three realities diverge sharply at
> `HEAD = acc494851` (**710 commits ahead of shipped `v0.19.0`**, 648 commits
> since §23):
> - **Code Reality (Substantial, ~1.48M LOC across 777 `.rs` files):** `0`
>   `todo!()`/`unimplemented!()` macros, `148/148` documented CLI surfaces
>   witnessed (`vision-coverage.sh`: `0%` gap), clean root + fuzz
>   forbidden-dependency trees (`--strict-fuzz-lock` exit `0`), `fnx 0.4.1`
>   live production PPR & Louvain (`4fdfc37b9` / `330b7a9a3`), schema tail
>   `V135` (`V134_MEMORY_SENTINEL_JSON_VALUE_COMPARE`, `V135_RECORDER_LINKS`),
>   zero `not_implemented` tables remaining in `src/core/backup.rs` recovery
>   specs, `write_immune` wired into CLI + daemon, `ee outcome calibration` and
>   `--cards` (`pack`/`why`) implemented, `.closure-quality-report.json`
>   suspects cut `84 → 23` (`0` P0), and `4,955/5,028` beads closed (`98.55%`,
>   `82/99` Part III children closed).
> - **Verification Reality (HARD RED `main` on 5 Static Gates + Unverified
>   `nightly-2026-12-02` + 4 Live Lane Reds):** `./scripts/verify.sh --static-only`
>   **FAILS on Stage 1** (`cargo fmt --check`: 31 diff hunks across 7 files);
>   **four additional Python static gates FAIL** (`check-boundary-inventory-coverage.py`
>   missing `recorder link add`/`recorder links list`, `check-degraded-repair-actionability.py`
>   flag-only repair at `src/core/memory_drift.rs:626`, `check-open-coded-success-baseline.py`
>   grown row at `tests/why_conformance.rs:1041`, and `check-readme-invariants.py`
>   with **33 failures** against `tests/readme_invariants/manifest.toml`), plus
>   `check-pinned-definitions.sh` false-fails on untracked root `pinned-v1/`.
>   `681db4e36` (today) bumped `rust-toolchain.toml` + 84 workflows from
>   `nightly-2026-08-31` → **`nightly-2026-12-02`** and `e09b0f64e` bumped
>   `curve25519-dalek 5.1.0` with **zero compile, clippy, or test verdict**.
>   Live executed failures (`bd-first-execution-reds-0afeaa806-s90ms`, `.83.1`,
>   `.83.2`) and the active fleet-identifier leak (`bd-fleet-guard-misses-worker-ids-ntmlj`,
>   47 tracked `.beads/issues.jsonl` lines) were **not wired into `.76`/`.22`**.
>   Zero single-SHA populated `ee.release_candidate_proof.v1` capsules exist.
> - **Shipped, Config, Doc, & Host Reality (Stale + Silent Dead Keys):**
>   Public `v0.19.0` (2026-11-21, 22 assets, 0 `release-probe-*.json`, 0
>   manifest/Sigstore/SLSA) is **710 commits behind `HEAD`** (`Cargo.toml`
>   still `0.19.0`); local Mac `~/.local/bin/ee` is `0.14.2`, `~/.local/share/ee/models/`
>   still holds 414 orphaned staging dirs, and `/Volumes/USBNVME16TB` is
>   unmounted. `README.md:327` still mislabels Chroma/Qdrant vector-only,
>   `docs/testing-strategy.md:995` still tells agents to dispatch hosted Actions
>   `CI Static`, `migration-sequencing.md` still reports compiled tail `V134`
>   vs `V135`, **10 parsed-but-unread config keys** remain silent no-ops, and
>   GH `#89` (`blink-multilingual-64M`) had zero tracking bead. All new gaps
>   are now tracked in **`.95`–`.101`** (§24) with repaired DAG blocking edges
>   and `0` active cycles.
>
> **2026-11-22 assessment (§23, historical).** The published `v0.19.0` native
> memory loop passed its smoke checks; exact-candidate release and
> scale-qualified recovery evidence required by §15 remained open.
>
> **2026-11-20 end-to-end reality check (§22, historical).** Three realities
> diverge sharply at `HEAD = 60f756136969e0c6b9c55f52037b448e9afc1705`:
> - **Code Reality (Substantial):** ~1.32M LOC of Rust across `src/` with `0`
>   `todo!()`/`unimplemented!()` placeholders, `148/148` documented CLI surfaces
>   implemented and behaviorally exercised (`vision-coverage.sh`: `0%` gap), clean
>   forbidden-dependency trees (`root` + `fuzz`), and `4,922/4,962` historical
>   beads closed (`99.19%`).
> - **Verification Reality (RED `main` + Unverified Candidate):** `./scripts/verify.sh --static-only`
>   **FAILS (exit 1)** at `check-degraded-repair-actionability.py` (3 violations in
>   `src/core/journal.rs:2678,2687` and `src/core/workspace.rs:2755` introduced by
>   `a2a99dabd`), and `scripts/check-open-coded-success-baseline.py` **FAILS (exit 1)**
>   on 3 grown rows / 7 sites in `tests/cli_loop_e2e.rs` (`4f926dd1d`). Seven
>   consecutive 2026-11-20 commits (`586441516..60f756136`, ~3,500+ LOC) landed on
>   `main` completely uncompiled and untested. `bd-reality-core-convergence-1azkt.19`
>   closed prematurely on 2026-11-17 citing only 4 targets (56 tests out of ~12,000+)
>   while `scripts/lib/emit_proof_capsule.py` STILL never sets
>   `completeness.populated = true` (`populated: False`, `manifestHash: None`,
>   `logicalTests: None`, `shards: []`).
> - **Shipped & Local Binary Reality (Stale):** Public `v0.18.0` (GitHub, Homebrew,
>   crates.io; 2026-10-14) is **1,642 commits behind `HEAD`** while `Cargo.toml` is
>   still `0.18.0`. On this Mac host, `~/.local/bin/ee` is `0.14.2`,
>   `$CARGO_TARGET_DIR/debug/ee` is Nov 5 `a1e0a079b` (**246 commits stale**), and
>   `$CARGO_TARGET_DIR/release/ee` is a Linux x86_64 ELF binary.
> - **Live Contract Lies, Doc Drift, & Open Issues:** Live `ee capabilities --json`
>   (`src/core/capabilities.rs:144-156,334-355`) still emits `tru 0.2.3` from path
>   `"/data/projects/toon_rust"` and phantom features `embed-quality`/`mesh` while
>   omitting `graph`/`differential-networkx`/`science-analytics`, and
>   `docs/dependency-contract-matrix.md` lines 36/38/43/44 are stale — missed by
>   BOTH `dependency_contract_matrix.rs` and `contract-drift-radar.sh` (GH `#74`).
>   Seven internal doc/governance contradictions (`AGENTS.md:1040` hosted CI claim,
>   stray `master`/`origin/master` branch, `README.md` PPR row & closed `.15`/`.48`
>   references, `CHANGELOG.md` stuck on `v0.15.2`, `PUBLISH_CHECKLIST.md:31`
>   phantom manifest claim, `docs/feature_flag_registry.md:38` stale `serve` + 180d
>   expired reservations, `COMPREHENSIVE_PLAN.md:7` `0.14.x` banner), the unverified
>   ADR 0052 10k-memory `>=2x` warm-daemon gate (GH `#87`), Claude Code unmanaged
>   hook duplication (GH `#41`), silent `fuzz/Cargo.lock` stale-skip + 414 local
>   model staging dirs (GH `#75`), 84 compile-only/uncited behavioural closures in
>   `.closure-quality-report.json` + 6 unwired doctor fixers + 41 orphaned E2Es,
>   and 30 external RCH/`br`/`bv` infra beads (75% of open backlog) are now tracked
>   in 11 dependency-wired beads **`.75`–`.85`** (§22) with `0` active cycles.
>
> **2026-11-10 end-to-end reality check (§21, historical).** Both external
> volumes (`/Volumes/USBNVME16TB` and `/Volumes/EERCHExport` APFS) and the
> pinned nightly toolchain are mounted, every local non-Cargo gate in
> `verify.sh` / `ci-static.yml` passes (including `build_degraded_codes_doc.sh --check`
> in `0.25s`, 34/34 wired Python `--self-test` suites, and 14/14 shell/fixture
> suites), and a runnable native `aarch64-apple-darwin` debug binary built at
> `a1e0a079b` (`2026-11-05`, 1,389 commits ahead of `v0.18.0`, 92 commits behind
> `HEAD` `f56c48099`) exists on disk at
> `/Volumes/USBNVME16TB/temp_agent_space/cargo-target/debug/ee`. Black-box
> probing against `a1e0a079b` proves that `probe.py --self-test --ee` passes
> **39/39 arms** (including E2E positive/negative controls at `recall_at_5 = 0.70`,
> `UTR = 0.9995`), `bd-sxalp` source-commit refusal works live (`a1e0a079b != f56c48099`),
> `.52` (`why-not` across `MemoryId`, `RuleId`, `EvidenceId` + non-selection
> prose `f25f546c7`), `.54` (`hits_profiles=false` on `ee status`), `.69` (`cass`
> `missing-db` hint), and `.13` (`backup_evidence_admission_reduced` +
> `rowCountBasis` + `source`/`exported` admission histograms prior to rule
> packing) are all working in executable code. However, four critical new gaps
> were uncovered and filed as `.71`–`.74`:
> 1. **`.71` (P0 product bug):** `StoredPackHistory::rebind_recovery_ledger`
>    (`src/db/mod.rs:36558-36572`) omits `rule_inputs()`, causing `ee backup create`
>    to fail hard with exit 5 (`"rebound selection has no stored item"`) on any
>    workspace after a pack selects a procedural rule (`rule_`).
> 2. **`.72` (P1 policy/blocker contradiction):** `AGENTS.md` (`3b79854c9`,
>    2026-11-01) permanently banned GitHub Actions in favor of `dsr` / `act`,
>    yet `bd-actions-disabled-repo-wide-33mfm` remained the #1 `bv --robot-triage`
>    pick and §11/§15 still demanded hosted Actions CI.
> 3. **`.73` (P1 `bd-2phcw` constant-green gate defect):**
>    `verification-drift-guard.sh --gate=closure-lint` regex-matches
>    `closure.*lint` across open bead descriptions rather than checking
>    `.closure-lint-report.json` violating bead IDs, causing `verify.sh` to
>    silently excuse unbaselined `closure-lint.sh --audit` failures (such as `.67`).
> 4. **`.74` (P1 unwired static gate fleet):** 7 of 19 `scripts/check-*.py`
>    gates (156 self-test arms, ~2s runtime, including `check-e2e-execution-coverage.py`
>    and `check-adr-evidence-citations.py` whose beads closed without runner
>    wiring) have zero callers in `verify.sh` / `ci-static.yml` because
>    `verify-budget.toml` is at `605/608` integer seconds (`Option<u64>` 1s floor).
>
> **2026-10-31 / 2026-11-01 audit (§19; see also §20 2026-11-05 local pass).** The shipped offline memory loop
> works in a small isolated workspace. Current source has substantial recovery
> and identity improvements, but there is no complete green proof for one
> candidate. A fresh shape-corpus run finds relevant scenarios but packs much
> material outside the judged sessions (§19.2); headline metrics conceal this.
> A pinned-source run finishes 44 passed / 8 failed across 52 tests: backup is
> green; essential release/cleanup advice and several test contracts are red.
> Actions remains disabled repository-wide; a same-version release
> 1,326 commits behind the audit baseline passes the current-binary guard.
> Nine missing closeout dependencies have been added, and the existing binary
> identity owner now requires source identity rather than a version bump.
> Earlier measurements below are historical: §18 corrects several §17 claims,
> including the import speed comparison and backup-loss attribution.
>
> **2026-10-22 re-baseline (§17, historical; see §18 corrections).** Track R
> worked. Measured black-box on the shipped `v0.18.0` against
> the `.43` oracle corpus, five of the six headline 2026-10-01 failures are
> fixed and two of the five outcome metrics now MEET their targets:
> **UTR 1.0000** (was ~0.65, target ≥ 0.95) and **PAP precision 1.00 / recall
> 0.83** (was 0/10, target ≥ 0.70). Search is **0.83 s** and pack **1.14 s** at
> 4,009 spans (were 11.1 s / 8.7 s), import is **0.60 s per session** (was ~18 s),
> retained generations are **2** (were one full copy per write, capped at 1,000),
> and CASS evidence now reads as projected `assistant:` / `user:` text instead
> of raw JSONL envelopes.
>
> Three things block the bridge, and the first two are new:
> - **A fully populated store can return zero results while every health
>   surface says it is fine.** With the default model-download policy, a
>   CASS-imported store answers every query with 0 results and
>   `index_incompatible`, while `ee index status` reports `ready`/no
>   degradation, `ee status` reports `posture.overall = ok`, and **`ee doctor`
>   reports `posture: ok` with zero non-ok checks**. The per-response repair
>   (`ee index rebuild`) is correct and works; no health surface ever offers it.
>   NO_BEAD at audit → `.66` (P0).
> - **The instrument for every Track R metric cannot run on the developer's own
>   platform.** `scripts/real_shape_corpus/probe.py` (`.63`) dies at import on
>   macOS, reports an empty reason when it does, and its model passthrough sets
>   a variable that is not in the env registry. Run as shipped it publishes
>   UTR null, FAR null and **recall@5 = 0.0** against a product that retrieves
>   correctly — a false-red gate. NO_BEAD at audit → `.67` (P0).
> - **Hosted verification has been dark for 14 days.** GitHub Actions is
>   `enabled: false` repo-wide; the last run of anything was 2026-10-08 and it
>   failed on an **allowed-actions policy** ("all actions must be from a
>   repository owned by Dicklesworthstone") that rejects `actions/checkout@v4`,
>   `dtolnay/rust-toolchain@nightly` and `cargo-deny-action` — a configuration
>   failure, not a code verdict. Owned by `bd-actions-disabled-repo-wide-33mfm`;
>   the policy root cause is recorded there by this pass.
>
> `bd-3k1mg`, `bd-16imy` and `bd-3h6bz` — three named §15 archive criteria —
> are now closed. §8 rows were revised in place; §17 carries the evidence.
>
> **2026-10-01 real-data re-baseline (§16, historical).** The shipped
> `v0.16.0` now passes the small-store loop end to end: concurrent determinism,
> complete fresh-store backup, and cited `ask`. On real Claude Code transcripts
> it fails usefulness and scale:
> - CASS is refused at its standard install path, and the documented config
>   opt-in is dead code;
> - evidence is packed as raw JSONL;
> - session proposals are template junk;
> - search and pack take 9–11 s after 4.9k spans;
> - every write rebuilds the whole index (a regression since 2026-08-06) and
>   leaves a full retained copy, with a hard failure after 1,000 writes.
>
> Main is red on `CI Static`. Children `.41`–`.65` own the fixes, and §16.5
> defines the outcome metrics (UTR / TTFUC / PAP / FAR / WCS) that gate them.
> The §8 rows below were revised in place.
>
> Companions: `docs/adr/0085-typed-pack-entity-identity.md`,
> `docs/adr/0086-team-memory-confederation.md`,
> `docs/mesh/team_confederation_plan.md`,
> `docs/mesh/verification_matrix.md`, `README.md`.
>
> **2026-08-23 audit addendum (full project reality check).** All remainder
> closures were re-verified against current Beads evidence. That audit found a
> mismatch: `.3.8` closed on two-host evidence while §5 required two humans.
> The two-host boundary was accepted on 2026-09-17 on delegated authority
> (`bd-reality-core-convergence-1azkt.8`; its close struck the earlier "user
> approved in WildBluff's session" provenance as unverifiable). The earlier claim that `.3.9` had an empty
> close reason is stale: its current reason names the property/fuzz surface,
> remote host, duration, and commit. Windows, the publication fence, the
> narrowed fake-IdP v1 decision, remaining fuzz, and the program closeout all
> have recorded dispositions. The scope amendment resolves this mismatch;
> Part III still cannot archive until the broader §15 criteria are satisfied.
>
> The same audit found a broader core-product bridge (§§6–13 below). The
> implementation is substantial, but the core CASS → retrieval → pack and
> curate → rule → retrieval loops are open, identical concurrent search/pack
> requests are not deterministic, current verification is red or inconclusive,
> and release/performance evidence is weaker than the README claims. This file
> remains Part III instead of opening a competing Part IV while §15 is unresolved.
>
> **2026-08-24 independent rerun addendum.** The reality check was repeated from
> the complete `AGENTS.md`, `README.md`, controlling plans/ADRs, implementation,
> tracker, installed release, hosted release/CI, and source-attested verification
> surfaces. Current `main` is `c355087fe23f809719a3b1d510fc3f735389a606`
> (`v0.14.2-98-gc355087f`), with source package version `0.14.3`; the installed
> probe binary remains release `0.14.2`. Source now has a real, first-class
> `PackEvidenceItem` path for positively admitted CASS spans, persists those
> rows in `pack_evidence_items`, accepts targetless audit records during backup,
> and opens existing store-auth state without creating it during dry-run. Those
> are material improvements and invalidate the earlier `REGRESSED` labels for
> the whole CASS and backup goals. They do not yet provide the generic ADR 0085
> entity model, native rule identity, a complete durable backup inventory,
> evolved-store recovery proof, calibrated lexical relevance, or deterministic
> immutable index generations. README still describes unlinked CASS evidence as
> un-packable, so source and public contract have also drifted in the opposite
> direction.
>
> A fresh installed-`0.14.2` walking-skeleton probe did persist, search, pack,
> and explain one manual procedural memory with provenance, confirming that the
> ordinary component path is real. Its status is nevertheless
> `degraded_recoverable` because the selected workspace index is missing/stale,
> and its version output cannot attest a source commit or target. The pinned
> current-source RCH command did not reach compilation: `rch_verify.sh`
> correctly refused the source state because `franken-stack.lock` materializes
> FrankenSQLite/fsqlite `0.3.9` while `Cargo.lock` still resolves `0.3.7`.
> `contract-drift-radar --strict` separately found that the dependency contract
> documents still expect Asupersync `0.3.9` while `Cargo.toml` requests `0.4.9`.
> Closure lint, verification drift guard, and the 134/134 surface-oriented
> vision inventory pass; none compiles or proves product behavior. Hosted CI run
> `32759250334` for this exact SHA was cancelled with zero jobs, as were the
> immediately preceding main runs. This is a source-state/proof failure, not
> evidence that compilation or the product suite passed.
>
> The bridge was then re-run independently through three ambition rounds
> (agent outcome, durable recovery/operation, and proof/release ambition) and
> five plan-space refinement passes (dependency order, observability/oracles,
> privacy/failure handling, shared-checkout/execution risk, and final
> clarity/scope). No additional unowned controlling goal emerged. The passes
> sharpened `.1`, `.10`, `.13`, and `.18`; the existing epic plus reused blockers
> still covers all 24 checklist rows. Its 23 records remain 20 open and 3 in
> progress, and `.22` still graph-blocks on every mandatory child and reused
> blocker. No duplicate plan or Bead was created.
>
> **2026-09-01 current-HEAD refresh.** The audit was repeated end to end at
> `c716ae31ecdc2628fc80f609aa453222eddd6787` (`v0.14.4-26-gc716ae31`), source
> package `0.14.4`, while the installed probe remains unattested release
> `0.14.2`. A pinned committed-tree RCH `cargo check --locked --all-targets`
> now reaches compilation and passes against the exact seven-repository
> `franken-stack.lock` bundle. That materially supersedes the 2026-08-24
> lock-mismatch refusal, but the proof remains degraded by unavailable local
> build admission and a proof-broker source-state mismatch. Exact-HEAD pinned
> `cargo clippy --locked --all-targets -- -D warnings` also passes; focused
> behavioral tests, the complete manifest, and hosted CI remain separate gates.
>
> Current source also supersedes the old literal raw-BM25 saturation finding:
> a complete pure-lexical result pool now uses Frankensearch's canonical
> min-max normalization while retaining raw `lexicalScore`, and unit tests keep
> distinct `9/5/2` BM25 values distinct. `.11` remains open for the public
> query-relative/calibration contract and every downstream admission/quality
> consumer, not for re-applying the obsolete clamp fix. Rule North-Star tests
> now require the applied `RuleId` to be searchable by its own content and
> verify post-mutation projection metadata. The no-mock CASS flow now requires
> exact imported `SessionId` and `EvidenceId` search, but still stops before a
> public pack/replay/why/outcome closure on that same evidence identity. The
> exact focused test fails on the required RCH lane before import semantics:
> its workspace is derived from the remote `CARGO_TARGET_DIR`, and CASS path
> safety rejects a symlink component in that materialized path. This is a
> non-hermetic verifier failure, not proof of an ordinary physical-path import
> defect, but it prevents the test from serving as current readiness evidence.
>
> The proof surface is still materially weaker than the command inventory:
> vision coverage reports 137/137 and zero gaps from dispatch/file mappings,
> while bridge staleness still inspects Part II and recommends planning Part
> III despite this active 23-node bridge. README also contradicts itself by
> saying both that CASS excerpts require curation before packing and that a
> live-admitted unlinked evidence span packs directly. Fresh installed-release
> init/remember/search/pack/why succeeds, but search/pack/status report a stale
> or missing index while `ee index status` reports ready with equal generations.
> GitHub reports CI, macOS artifact, and release workflows as manually disabled;
> public `v0.14.4` is 26 commits behind this source and has archives, checksums,
> installers, and a manifest but no Sigstore or SLSA provenance asset.
>
> Four ambition passes (core agent outcome, operator recovery, integration and
> release, and outcome-measured product ambition) plus five refinement passes
> (deduplication, granularity, adversarial acceptance, dependency order, and
> final scope/clarity) found no missing top-level work item. Existing children
> `.5`, `.7`, `.9`, `.11`, `.16`, and `.17` received dated evidence comments;
> no new Bead was created, no status was advanced, and the scoped graph still
> has no cycle (20 open, 3 in progress, 0 closed).
>
> **2026-09-02 fourth-pass reality check (shipped-binary focus).** Repeated
> end to end at `a4289680` (`v0.14.4-77-ga4289680`), this time probing the
> **public `v0.14.4` release archive** (`ee-aarch64-apple-darwin.tar.xz`,
> `ee version --json` reports `gitCommit: null`) in a fresh isolated
> workspace, alongside the installed `0.14.2`. New or sharpened findings:
>
> - **Shipped search truth is wrong.** With the pinned Model2Vec model
>   present and `ee model status` reporting `neural_local`, 9/9 vectors
>   embedded, every `search`/`similar`/`recall` call emits high-severity
>   `embed_model_unavailable` ("semantic index metadata does not record a
>   vector dimension") even immediately after `ee index rebuild`; `ee orient`
>   reports `embed_backend: hash_fallback` while `ee search` reports
>   `neural_local`; `ee status` reports `search_index_degraded` +
>   `search_unavailable` + `graph_feature_disabled` (a skyline *config* flag,
>   on a build whose graph feature is on) while `ee index status` reports
>   `ready` with equal generations. §B's fix (`1898c975`) is on `main` only;
>   the release users install predates it by 77 commits.
> - **Concurrency non-determinism reproduced on `0.14.4`, not just `0.14.2`.**
>   Eight identical concurrent searches split 5 `cosine_similarity` +
>   `source_mode_fallback` (lexical arm unavailable) vs 3 `rrf_fused`, with
>   different result ordering; six concurrent read-only packs produced two
>   distinct hashes; four packs alongside one `remember` produced three hashes
>   plus `search_index_stale`. Serial runs are byte-stable (10/10 searches,
>   6/6 packs). On installed `0.14.2`, 5/8 concurrent searches return zero
>   results and 2/8 error `search_index`. Owners remain `.10`, `.2`, `.3`.
> - **`ee ask` abstains on a direct hit.** "Which command must run before
>   every release tag?" against a store containing "Run cargo fmt --check
>   before every release tag." returns `abstained: true`, 0 citations,
>   `ask_semantic_degraded`. This is an `.11`/`.12` usefulness failure, not
>   calibration theater.
> - **Latency is 20–50× the README table on a 9-memory store.** `search`,
>   `pack`, `status`, `capabilities`, `index status` each cost ~1.6–2.5 s
>   wall; `why` 0.35 s, `memory list` 0.27 s, `db status` 0.22 s. The fixed
>   cost sits on the index/model-lifecycle path (unchanged with
>   `EE_EMBED_MODEL_DIR=/nonexistent`), not DB open. `.6` must reproduce or
>   remove the table; nobody owns the root cause.
> - **Distribution claims are false or stale.** crates.io has no
>   `eidetic-engine` crate (HTTP 404) although README and CHANGELOG say it is
>   available since `0.14.3`; Homebrew serves `0.14.2`; the `v0.14.4` manifest
>   says `signed: false` for every asset (no Sigstore/SLSA); `ee version`
>   cannot attest a commit. All three GitHub workflows are `disabled_manually`
>   (CI since 2026-08-27; 105 commits since have no hosted verdict). The last
>   CI run that executed had 8 failing jobs, of which four are still code-side
>   at HEAD: yanked `bisync 0.3.0` in `Cargo.lock` (cargo-deny), unconditional
>   `rustix::fs::flock` in `tests/memory_drift_no_mock_e2e.rs:1353` (Windows
>   compile), the Windows `handoff create` envelope smoke, and `lib-core` /
>   `targets` shards exceeding the 90-minute runner cap. No full-suite tally
>   newer than 2026-08-09 (106 reds, `bd-1eeyw`) exists anywhere.
> - **Local reproducibility is gone on this Mac.** Every sibling checkout is
>   ahead of `franken-stack.lock` (asupersync sibling `0.4.10` vs `=0.4.9`),
>   so a `--locked` local build cannot resolve; the pinned RCH lane is the only
>   compile path (12/13 workers healthy).
> - **Tracker inertia.** 2 closes in the last 7 days after an 85-close week
>   on 2026-08-17; 31/44 `in_progress` beads untouched for >14 days; 118 `bv`
>   stale alerts; `bd-reality-core-convergence-1azkt` is 0/22 closed with
>   `.5`, `.10`, `.18` sitting unclaimed in `br ready`. Three THEME epics
>   (`bd-185zb`, `bd-29xee`, `bd-2yg7d`) have every dependency closed and can
>   close now. `bd-provenance-redaction-local-reads-xisfl` (P0) is parked
>   `status=blocked` with zero blockers.
> - **Static gates are green and prove presence, not behavior.** Closure lint
>   0 violations, verification drift 0, contract-drift radar 0, vision
>   coverage 138/138 (dispatch/file mapping). `bridge-staleness` still
>   recommends "planning Part III" against this active Part III.
> - **Docs still contradict code and each other.** README carries two
>   different Mesh limitation rows, calls `serve` both "reserved" and
>   "implemented", and dates its perf table to 2026-05-13.
>   `COMPREHENSIVE_PLAN.md` still says "design plan, pre-implementation",
>   `version = "0.1.0"`, `ee.response.v1`, workspace crates, and `cargo deny`.
>   `docs/plan-sweep-report.md` (2026-05-06) still labels §16/§17 stubbed.
>   AGENTS.md describes a version-bump-triggered release workflow; the real
>   workflow is tag-only and disabled, and releases are hand-cut.
>
> Items with no owning Bead after this pass: release the `1898c975` index
> truth fix to users; the crates.io/Homebrew claim correction; the four
> concrete CI reds; the `ask` direct-hit abstention; the ~1.5 s fixed
> per-command cost; the `graph_feature_disabled` config/feature misnomer;
> `scope_metadata_unavailable` silently degrading every search when the
> user-global store needs migration; the `COMPREHENSIVE_PLAN.md` /
> `plan-sweep-report.md` refresh; and the stale `in_progress` sweep. The
> existing epic still covers every §8 row; these are execution and
> sequencing gaps, so the recommended steering is to front-load one green,
> signed `0.14.5` cut from the pinned RCH lane over the verifier-first
> critical path, rather than opening a competing plan.

### Execution pass 2026-09-03 (`bd-reality-core-convergence-1azkt.23`–`.32`)

Ten children were filed from the 2026-09-02 addendum's unowned list and wired
into the existing epic; no competing plan or epic was created. What actually
landed, with the verdict that backs each claim:

| Bead | State | Evidence |
| --- | --- | --- |
| `.23` lexical arm lost under concurrent reads | **closed, proven** | Root cause: `TantivyIndex::open` builds an `IndexWriter` and takes Tantivy's exclusive `.tantivy-writer.lock`, so a second read-only process failed the open and `resolve_source_mode_with_tiers` degraded Hybrid to SemanticOnly. Frankensearch `715a29b3` adds `open_read_only` (writer is `Option`, typed `InvalidConfig` on writes); ee uses it and pins the commit. `cargo test --locked --test concurrent_search_lexical_arm_e2e` at `551f62da` → `remote_pass`, `1 passed; 0 failed`, 114.99 s: 8 simultaneous searches and 6 simultaneous read-only packs all agree on mode, order, and hash with no lexical-loss degradation. The frankensearch-side unit test remains UNRUN (no lane for that sibling). |
| `.24` per-search DB reopen | code landed, latency unproven | The bound-workspace-id open that only labelled a trace event is now behind `tracing::enabled!`. Acceptance asks for a fresh sample against a source-built binary, which this Mac cannot produce. |
| `.25` Model2Vec re-hash per process | code landed, tests unrun | Frankensearch `715a29b3` reuses the `.verified` receipt in `ModelArtifactManifestV1::verify_dir_cached`; three unit tests added. They are **UNRUN**: the sibling is a symlink outside RCH's canonical root and frankensearch's hosted CI is disabled. |
| `.26` posture path loads the model | not started | Implementation plan recorded on the bead (verified-not-loaded state on the existing lazy embedder). |
| `.27` ship 0.14.5 | blocked | Waits on `.23`/`.28` and the `.20` human authorization. |
| `.28` hosted-CI reds | 2 of 4 | Yanked `bisync` gone via vergen-gix 10.0.3 / gix 0.87.1 (every `bisync` release is yanked, so no in-place bump existed); the `rustix::fs::flock` helper and its two scenarios are `cfg(unix)`. Windows handoff smoke and the 90-minute shard cap remain. |
| `.29` docs factual errors | **closed** | crates.io, Homebrew, Sigstore, `serve`, the perf table, the duplicate Mesh row, AGENTS release process, plan headers. Contract-drift radar clean. |
| `.30` `ee ask` abstains on a direct hit | code landed + proven | Root cause was **not** the semantic arm (ask marks it degraded unconditionally): the lexical arm was pure Jaccard, which counts a span's answer terms against it. Now the mean of question coverage and Jaccard, with interrogatives as stopwords. `cargo test --locked --lib -- core::ask::tests` passed on the pinned lane. |
| `.31` mislabelled degraded codes | implemented, partly verified | `graph_skyline_disabled` (info) replaces the build-time `graph_feature_disabled` for the `[graph.feature.skyline] enabled=false` config case; `global_lane_migration_required` (info) replaces `scope_metadata_unavailable` when the optional user-global lane is skipped pending its own migration. Both ship a fixture, a taxonomy row, and a regenerated catalog doc. `failure_mode_fixtures_validate_catalog` ok and `degraded_codes_doc_coverage` 7 passed / 0 failed (including byte-identical doc generation). The status golden and insta snapshot edits are **not** execution-verified: the `golden` target timed out compiling and three snapshot reruns died in `bd-glivu` sync failures. |
| `.33` eval gate harness red since June | filed | `eval_run_happy_path` fails on a fixture-count drift (expects 9, there are 10 since `49fdd720`) and on `fx.async_migration.v1` evaluating zero queries. This is the harness behind "failing evaluations block releases", and it blocked using the public eval surface as the CLI-level proof for `.30`. |
| `.34` status skyline unit tests red | filed | Two `core::status::tests` skyline tests fail at HEAD; one expects a disabled degradation that never fires for a bare workspace, the other expects one Louvain community and gets zero. Attributed to pre-existing state by an invariance argument over the `.31` diff, since a baseline run at the parent commit returned `proof_broker_refused`. |
| `.32` tracker hygiene | **closed** | 3 dependency-complete epics closed; 11 shipped ScarletMill beads closed with commit evidence (self-verified, scripts not re-executed); 16 pane-orphaned beads returned to open/unassigned; the parked P0 unblocked. |

Two born-red defects were found by the verification lane itself and fixed in
passing: commit `971c72b2` had added `shannon_entropy_bits_per_byte`,
`looks_like_word_shaped_identifier`, `STANDALONE_HIGH_ENTROPY_MIN_BITS_PER_BYTE`,
and `detect_secret_like_matches` plus tests that call them, without importing
them into the test module, so **every `--all-targets` build of `main` was red
with E0425** — including the one this bridge's `.5`/`.19` want to make green.

Two more red gates were found the same way and filed rather than fixed (`.33`,
`.34`). Taken together with the E0425s, the pattern matters more than any one
defect: **three independent gates this bridge depends on were failing before
this session touched anything**, one of them since June, and each surfaced only
because a change was pushed through the verification lane rather than reasoned
about. Any earlier statement that `main` was green was measuring a tree that
could not compile its own tests.

A structural limit was also confirmed: the frankensearch sibling's unit tests
cannot be executed from this Mac at all. `cargo test -p frankensearch-lexical`
fails with `package ... cannot be tested because it requires dev-dependencies
and is not a member of the workspace`, ee consumes it as a path dependency, the
sibling sits outside RCH's canonical root, and its six hosted workflows are
`disabled_manually`. Sibling changes can therefore be compiled and proven only
through an ee-level test; their own `#[test]`s stay unrun until that CI is
re-enabled or someone runs the suite on Linux.

Verdicts on the pinned RCH lane at the exact committed tree: `cargo check
--locked --all-targets` **passed** (`remote_pass`, exit 0), `cargo test
--locked --lib -- core::ask::tests` **passed**, and `cargo test --locked --test
concurrent_search_lexical_arm_e2e` **passed** (`1 passed; 0 failed`, 114.99 s).

That last one took four attempts, all three failures environmental and none a
test result: twice `bd-glivu` (30 s `sync_to_remote` timeout against a cold
pinned-bundle transfer read off the ExFAT USB drive, on two different workers)
and once `rch_verify_franken_stack_materialization_failed` because a peer had
left an untracked build artifact in the frankensqlite sibling. Exporting the
pinned tree to internal disk with `RCH_VERIFY_COMMITTED_TREE_BASE` cleared it.
That env var is the practical workaround for `bd-glivu` on this Mac.

### Fresh-eyes review of the 2026-09-03 pass

Re-reading everything this pass wrote found twelve defects, several of them
introduced by the pass itself and invisible to every lane it had run:

- **Three compile breaks behind `bench-internals`** in frankensearch. Making
  the Tantivy writer optional broke two `let Self { .. }` patterns that list
  every field with no `..`, left `benchmark_join_writer` typed to a
  non-optional writer, and left the rearm path reconstructing `Self` without
  the new field. `cargo check --all-targets` in ee builds dependencies as
  libraries only, so **no verification in this bridge compiles those paths**.
- **A Windows dead-code hazard** in ee: `cfg(unix)`-gating the flock tests
  orphaned three helpers used only by them, which `-D warnings` would fail —
  the same platform whose compile error the pass had just fixed.
- **An invalid repair command**: the new `global_lane_migration_required`
  pointed at `ee migrate run --global`, a flag that does not exist. That is
  precisely the defect class the change set out to remove.
- **A wrong assertion in a new test**: a drifted download manifest correctly
  falls through to the full hash pass and *succeeds* on correct bytes; the
  no-borrow property is only observable while the file is unreadable.
- **A root-unsafe test**: `chmod 000` is a no-op for root, so the receipt test
  would have proved nothing in a typical CI container.
- **A vacuous-pass hole** in the concurrency E2E, which compared a field
  across processes without checking it existed.
- Plus a trace target that could silently drift from its guard, an
  undocumented precondition on the new scorer, two imprecise README claims
  (the perf probe ran on an Apple M4 host, *not* the `mac-m3-pro` class the
  table was measured on), a fragile message-literal coupling now bound by a
  constant and a test, and **eleven stale section counts** in
  `docs/degraded_code_taxonomy.md` that were wrong before this pass touched
  them, one by 26 rows.

Verification at the reviewed tree: `cargo check --locked --all-targets`,
`core::global_store::tests` (20 passed), `concurrent_search_lexical_arm_e2e`
(1 passed, 196 s), and `degraded_codes_doc_coverage` (7 passed) all
`remote_pass`. The frankensearch bench paths remain **unverified by
execution** — nothing on this Mac can compile them — so they are fixed by
inspection only.

The transferable lesson is narrow and worth keeping: *a green
`--all-targets` check in ee says nothing about a sibling's feature-gated or
test-only code, and cfg-gating a test silently changes what compiles on the
platform you were trying to fix.*

### Reality-check refresh — 2026-09-04

**Verdict: the local memory product is real, but complete recovery, predictable
retrieval under concurrency, demonstrated usefulness, and release readiness
are still partial or unproven.** Closing 4,177 of 4,327 tracker records (96.5%)
does not establish any of those properties. At this audit's starting snapshot,
150 records were nonclosed: 85 open, 21 in progress, 41 explicitly blocked,
and 3 deferred. Dependency-blocked and actionable counts use different
definitions; they must not be substituted for those status counts.

This refresh read all of `AGENTS.md`, `README.md`, `COMPREHENSIVE_PLAN.md`,
and the active bridge. It examined architectural decisions, mesh acceptance,
source paths, fixtures, verification scripts, and the active bridge's complete
task descriptions. Historical design documents remain design evidence, not
proof that their scenarios execute. This is a comprehensive product and
coverage assessment, not a claim to have executed every test or audited every
line of the optional subsystems.

#### Fresh evidence and its limits

The source snapshot is `ea25b367b16a22bfc47dcc9790075b97c43cf66f` on `main`.
Evidence is retained at `/private/tmp/ee-reality-20260904.wmzHtT/`; this local
directory is an audit attachment location, not the portable release capsule.
Older dated evidence below retains its original source and date.

| Check | Observation | What it establishes |
| --- | --- | --- |
| Public macOS ARM64 v0.14.4 archive | Downloaded from the release, SHA-256 matched its published checksum; `version --json` reports clean source `b0958e42cde8f8e2cedacf1f0a7c5804880ed9e9`, release profile, and `aarch64-apple-darwin` | Reproducible released-binary identity. The old `gitCommit: null` diagnosis applies to the installed 0.14.2 binary, not this archive. Checksums and self-reported identity are not signed build attestation. |
| Isolated offline core loop | `init`, `remember`, `search`, `pack`, `why` all exit zero with v2 envelopes; exact unique memory content/ID is retrieved and packed, and `why.selection.latestPackSelection` identifies the persisted pack and ledger | The serial manual-memory loop works in the released lexical fallback configuration. Semantic download was deliberately disabled; this does not prove neural quality or concurrent behavior. |
| Negative retrieval control | An unrelated unique query returns zero results | This small fixture rejects that distractor; it is not the general retrieval-quality evaluation. |
| Persisted replay | Public `pack replay` succeeds for the exact pack ID obtained from `why`, with matching ledger/pack hash | The serial released memory-ledger path is usable. Full snapshot and mixed-entity replay acceptance remains separate. |
| Public-CLI timings | Single observations: init 5.737 s, remember 1.065 s, search 0.913 s, pack 1.242 s, why 0.826 s, minimal status 0.895 s | End-to-end cost on this host/fixture. These are neither percentiles nor a comparison to the historical M3 corpus. Pack's inner `slo.actuals.elapsedMs=1` is not whole-command latency. |
| Rust AST placeholder scan | No `todo!` or `unimplemented!` invocations under `src/` | Narrow syntactic result only. Partial restore coverage and architectural substitutes exist without either macro. |
| Vision coverage script | `pass`, no missing documented surfaces | File/registration coverage, not 100% behavioral completion. |
| Strict contract drift radar | Four dependency-document violations; 43 docs scanned, 230 schemas loaded; 577 documented degraded codes match 577 fixtures | Asupersync 0.4.9 references lag the accepted 0.4.10 profile. Catalog consistency passes; executable behavior remains separate. |
| Closure linter | `pass`, zero new violations, 94 audit-baseline matches; automatic reopening disabled for the audit | The existing baseline is honored. This is not zero historical closure debt; no tracker status was changed by the audit. |
| Existing shell walking skeleton | Seven checks execute against the explicit v0.14.4 binary: six pass, `why` exits 3 on a `/var` symlink ancestor. The identical memory/database succeeds with its physical `/private/var` workspace path | Current script contains the v2 walking skeleton. Its trusted temporary-root normalization needs correction under `.5`/`.17`; do not weaken product descendant-symlink guards or relabel the original run green. |
| Bridge staleness script | Advises “consider planning Part III” against the active Part III plan and reads only old Part II labels | A real steering defect: completion-looking metadata produces obsolete advice. |
| Public release/workflows | Latest remains v0.14.4 (2026-08-29), 16 assets without Sigstore/SLSA files; all three workflows report `disabled_manually` | The current public distribution is not a verified green candidate for current source. No workflow was enabled or release published by this audit. |
| Current-source Cargo check | Both pinned RCH attempts fail syncing Asupersync after 30 seconds; the retry sets `RCH_SYNC_TIMEOUT_MS=180000` but the prescribed sidecar still reports 30000 ms. Local fallback is refused | Infrastructure failure, no compiler verdict. `check.json` and `check-retry.json` retain both attempts; `bd-glivu` owns the blocker. No current check, Clippy, or Rust-test pass is claimed. |

#### Post-public measurement — 2026-09-17 (`bd-reality-core-convergence-1azkt.21`)

The 2026-09-04 row above is historical. Live channels on 2026-09-17:

| Channel | Observation | What it does **not** establish |
| --- | --- | --- |
| GitHub release `v0.15.2` | Published 2026-09-12T18:48:32Z, not draft. 16 assets: six `ee-{target}.tar.xz` + `.sha256`, `install.sh`, `install.ps1`, `SHA256SUMS`, `ee-v0.15.2-manifest.json`. Manifest `status=success`, `source.git_sha=1478b2f3b0a912d5302808f6dc6de9e56e589c05`, lockfile 573 packages. Every artifact `signed: false`. | Signature/provenance. No `.sigstore.json`, SLSA, in-toto, or SBOM asset names. The Release workflow is still `disabled_manually`; this is a hand-cut publish. |
| crates.io `eidetic-engine` | Newest version 0.15.2. Binary name remains `ee`. | That current `main` equals the published crate. |
| Homebrew `Dicklesworthstone/tap` `Formula/ee.rb` | `version "0.15.2"`; bottle URLs are the GitHub `v0.15.2` archives. | Formula SHA-256 re-hash on this host. |
| Hosted CI | `CI`, `Release`, and `macOS EE Artifact` remain `disabled_manually`. New workflow `CI Static` (`ci-static.yml`, id 360498922) is active. Green run [35229903877](https://github.com/Dicklesworthstone/eidetic_engine_cli/actions/runs/35229903877) on `289da4c5d` (2026-09-17T13:52:51Z): forbidden-deps, migration-registry, closure-lint, vision-coverage, MCP self-test, contract-drift-radar, `cargo fmt --check` all success (`bd-o7wh0`). | Clippy, cargo-deny, or `cargo test --workspace --lib --bins --tests --examples`. A green CI Static run is not full CI restored. |

Do not close `.27` on this inventory: that bead still requires `.20` authorization and signed provenance. Do not treat unsigned `v0.15.2` as the Part III green candidate.

#### Correct the diagnosis before assigning more work

1. **Retrieval:** `.23` has already removed the read-only Tantivy writer-lock
   cause, with focused pinned-source proof. Keep that progress. The two renames
   in `publish_staged_index_inner` still move the active directory away before
   staging becomes active; rollback on ordinary errors does not prove abrupt
   crash safety or a coherent reader snapshot. `.2`/`.3` retain those obligations.
2. **Recovery:** `src/core/backup.rs` now contains aggregate CASS session/evidence
   serialization and transactional rehydration, safe source-path omission,
   workspace rebinding, exact-count coverage checks, and rollback tests.
   Task-episode recovery already has retained proof. CASS's current code/test
   presence is progress, not a fresh passing run in this audit. Many nonempty
   durable tables—including rules, packs, impressions/outcomes, curation, and
   journals—still have `not_implemented` recovery coverage. `.13`/`.14` stay open.
3. **Architecture:** private test-only BM25 and Frankensearch global retrieval
   are not missing implementation. Production pack PPR explicitly degrades;
   the local personalized algorithm remains in direct/exported graph paths.
   `.4` must finish the call-site boundary rather than reintroduce a local scorer.
4. **Proof:** the eval and skyline failure reports are dated, source-specific
   evidence (`.33`, `.34`). Current eval tests already enumerate ten families
   and explicitly expect the async-migration empty-failure golden. The missing
   positive query workload remains `.33`; a passing error golden is not
   retrieval-quality success. The old 106-failure suite inventory is historical;
   neither that number nor a historical green check describes current HEAD.
5. **Planning coverage:** `.27`, `.30`, `.31`, `.33`, and `.34` are not in
   `.22`'s transitive blocking closure at audit start. `.24`–`.26` and `.28`
   already are. Add the missing gates at their owning quality/status/release
   stages; do not mistake parent-child membership for blocking dependencies.

#### Bridge delta and execution order

The existing owners cover the 24 vision goals in §8 in prose. The unanswered
question is executable, stage-specific coverage: the original task graph can
close while newer user-visible failures remain, dependency tests outside the
EE crate can be omitted, and an advisory script can recommend an obsolete
next phase. Those are coverage gaps even though the broad verification epic
exists. Add bounded implementation/proof children and refine existing owners;
do not create another root plan or parallel release program.

1. Repair RCH source-transfer reliability under `bd-glivu`; preserve all
   failed attempts and never substitute local Cargo or an installed binary.
2. Establish a usable evaluation gate (`.33` → `.12`) and correct status
   regression proof (`.31`/`.34` → `.19`). Keep the direct-hit ask test in
   that evaluation path (`.30` → `.12`).
3. Implement and prove the remaining native rule loop, durable recovery,
   immutable publication, library boundaries, privacy, and Maintain under
   their existing owners. Each implementation has a distinct acceptance test
   or proof owner, with exact positive and forbidden-result assertions.
4. Make bridge advice consume the active phase and distinguish metadata
   coverage from behavioral evidence. Add tests that deliberately create
   completion-looking metadata with a missing or failed proof.
5. Verify the exact pinned sibling features and changed upstream tests, then
   complete `.19`'s functional candidate. Measure that exact candidate via
   `.6`, classify every advertised claim via `.9`, and privately stage via `.7`.
6. `.20` remains the publication authority boundary; `.27` is the concrete
   release/channel deliverable, `.21` audits it, and `.22` closes last.

#### Ambition round 1 — make useful context the measured outcome

The success boundary is the first usable, provenance-bearing context returned
to a fresh agent. Measure the entire process and the complete recommended
orientation sequence, alongside—not as a substitute for—inner pack/search
timers. A fast empty pack, incorrect fallback, or unusable repair is a failed
sample. `.6` owns cold/warm command and sequence latency; `.12` owns exact
usefulness and abstention. Record corpus size, model state, source mode,
candidate count, failures, and resource use with every sample. The current
one-memory observations establish a measurement recipe, not a percentile SLO.

Improve `.33` beyond changing 9 to 10: every registered fixture must resolve
its corpus, execute its exact expected query inventory, and retain positive
and negative assertions. Derive inventory from an authoritative manifest;
cross-check actual directories to catch an unregistered addition. Repair
`fx.async_migration.v1` before treating any new evaluation threshold as a
release gate. Put `.30`'s lexical direct hit and distractor through that same
public evaluator. This joins code correctness to the user's actual task.

#### Ambition round 2 — require recovery to preserve later behavior

Recovery acceptance is observational equivalence over the five jobs, in
addition to record equality. After side-path restore and derived rebuild,
the same admitted entities must search, pack, explain, accept permitted
feedback, and continue curation/maintenance with preserved identity and audit
history. Explicit workspace remapping, secret rekeying, host-path omission,
and intentionally rebuilt caches are the named differences; none permits
dropping durable business state. Compare both durable projections and those
public observations in `.14`.

The current CASS/task-episode mechanism is stored among `derived` artifacts
but contains required durable rows. `.13` must make this distinction visible:
the default `include_derived=false` must not yield a “complete” backup of a
store containing those rows. Test both flag settings, exact nonzero counts,
missing/duplicate references, aggregate truncation, transaction rollback, and
rebackup after portable source-path omission. Define partial versus complete
restoration explicitly; transport checksum success cannot imply recoverability.
Do not weaken live denied-evidence admission to make a restored fixture pass.

#### Ambition round 3 — make proof compositional across repositories

Model acceptance as a directed graph of required claims and their evidence.
A claim passes only when every required child is present, current for the
candidate, and passing. Parent membership, byte counts, comments, and green
unrelated tests do not satisfy a missing edge. An explicitly scoped
not-applicable decision differs from missing, skipped, or infrastructure-failed
evidence. This is a small typed composition rule, not another workflow engine.

Add a dedicated test owner for the exact pinned sibling feature matrix:
downstream EE tests do not automatically execute Frankensearch's own unit
tests or compile its benches/dev targets. The recently changed read-only
Tantivy and cached verification-receipt paths need their own positive and
tamper/forbidden-write negatives. Use exact lock revisions and declared
features, with no post-capture source changes. `.18` owns effective build
identity; `.17` owns inventory/aggregation; `.19` consumes both. These tests
can develop independently of a final green product and must not create a
`.19` dependency cycle.

#### Beads and refinement record

Phase 3a used the skill's frozen prompt unchanged, retained on the root Bead.
The baseline added `.35` (active-phase advice) and `.36` (independent false-
completion proof); after the three ambition rounds it added `.37` (executing
pinned sibling/API/feature proof) and refined `.6`, `.12`, `.13`, `.14`, `.18`,
and `.33`. No new root epic was created.

The frozen Phase 5 prompt is likewise retained verbatim on the root Bead and
applied to each pass:

| Pass | Review and resulting change |
| --- | --- |
| 1 | Separate current source, released binaries, and historical failures. Correct `.27`'s false null-provenance premise; retain completed CASS, lexical, backup, and upstream-integration progress. |
| 2 | Add 11 blocking edges for evaluation, status, release authorization/delivery, local provenance, and new proof owners. All current mandatory nonclosed bridge children become reachable from `.22`. |
| 3 | Remove implicit prerequisite ambiguity: `.35` can report unknown before the full runner exists; `.36` owns the independent test oracle before `.17` integrates it; `.37` consumes `.18` and feeds `.19`, never the reverse. Keep compile-only and executed matrix rows distinct. |
| 4 | Execute the existing shell test and inspect its failure. Assign trusted-root normalization to `.5`/`.17`; correct stale walking-skeleton and fixture-count diagnoses, and require real positive eval workloads under `.33`. Preserve baseline-matched closure debt and RCH failures explicitly. |
| 5 | Final review found no further planning changes: every active mandatory bridge child is reachable through blocking edges, new implementation/proof tasks have exact positive and negative acceptance, source/release evidence remains separated, and existing ownership/status is preserved. `br dep cycles` reports zero active cycles; bounded BV triage completes. |

An implementation dependency means “must complete before closure,” not “no
planning, test design, or diagnosis can start before the dependency closes.”
The new exact edges are `.36 → .35`, `.17 → .36`, `.37 → .18`,
`.19 → .37/.31/.34`, `.12 → .30/.33`, `.27 → .20`, `.21 → .27`, and
`.19 → bd-provenance-redaction-local-reads-xisfl`, where the left side depends
on the right. Existing paths already cover `.24`–`.26` and `.28`. The local
provenance owner preserves usable local evidence locators while retaining
the established redaction boundary for exported/agent-facing material.

Final validation: the tracker contains 4,330 records, including the three new
children; no pre-existing issue changed status. The closeout blocking closure
contains 76 records and omits no nonclosed mandatory bridge child. BV computed
ranking/triage but skipped its own cycle algorithm because the graph exceeds
2,000 nodes; the explicit `br dep cycles --json` check supplies that result
(zero active cycles, one archived closed-only cycle). Required new proof
tasks remain open; this audit neither executes them nor closes the product.
`git diff --check` passes. No Rust source was edited, and current-source
compiler/test verification remains infrastructure-blocked as recorded above.

### Current execution ledger (started 2026-09-01; evidence refreshed 2026-09-04)

This is the bounded working checklist requested by the operator. It is not a
second requirements source: §§9–15 and the Part III Beads remain authoritative.
Its consumer is the implementation session, it gates claims made from this work,
and it is retired into the dated evidence summary when every item is either
proved or returned to its owning Bead with an exact blocker.

#### A. Close the direct CASS evidence loop first (`.17`, ADR 0085)

- [x] Make `tests/no_mocks_e2e.rs` place workspaces under a canonical physical
  target root so the required RCH materialization cannot trip its own symlink
  safety policy before product behavior executes.
- [x] Add a focused harness regression proving a symlinked target-root alias is
  resolved only at the trusted test-artifact boundary and descendants remain
  ordinary physical paths.
- [x] Rerun the exact no-mock CASS import/search test on pinned current-HEAD RCH
  and require exact `SessionId`, exact `EvidenceId`, ready index health, equal
  generations, and clean retry publication.
- [x] Extend that same scenario—not a synthetic substitute—from exact evidence
  search into `ee pack`, requiring selection under native `EvidenceId`,
  `entityKind=evidence_span`, exact revision, `cass_evidence` trust, redacted
  session/line provenance, and no synthetic `MemoryId`.
- [x] Query the persisted pack through repository APIs and prove the selected
  evidence row, rank, section, revision, scores, explanation, trust, and
  provenance round-trip through `pack_evidence_items`.
- [x] Replay the persisted pack and require integrity-verified typed evidence;
  missing/malformed/hash-mismatched ledger paths must remain fail-closed.
- [x] Exercise typed `ee why` for the same `EvidenceId`, including storage,
  retrieval, selection, screening, redaction, session, and line provenance.
- [x] Grade the evidence selection with `ee outcome --pack --item`; prove the
  typed impression is recorded while immutable evidence and unrelated memory
  Bayesian confidence do not mutate.
- [x] Add at least one tempting denied evidence control and prove it remains
  absent from search admission, pack selection, persistence, replay, why, and
  feedback without leaking raw path/content.
- [x] Correct README CASS wording only after the executable behavior is green;
  one canonical explanation must distinguish direct safe evidence packing from
  optional curation into a durable learned memory.

Closure evidence (2026-09-01): commits `bb20a989`, `daca312e`, `c1935d82`,
`3f57b1b5`, `19d713d1`, `9f30f8df`, `f7daea02`, `0f74e46b`, `1e106539`, and
`876df57c` connect and adversarially exercise the native `EvidenceId` lifecycle.
The pinned current-HEAD RCH invocation
`cargo test --test no_mocks_e2e no_mocks_import_cass_fixture_sessions_stores_spans_and_searches --locked -- --exact --nocapture`
ran exactly one test and passed (`1 passed; 0 failed; 8 filtered out`) in
231.22 seconds after compilation. The scenario proves real CASS import and
retry, exact typed search, direct pack persistence, verified replay, typed
`why`, evidence-target outcome recording without evidence or unrelated-memory
mutation, and fail-closed exclusion of an admission-boundary denied control.
`no_mocks_log_dir_resolves_trusted_target_root_alias` covers the test-artifact
symlink boundary, and the README CASS section now states that live-admitted
evidence is directly searchable/packable while curation is an optional,
identity-changing promotion into durable learned memory.

#### B. Make index/status truth coherent (`.10`, `.16`)

- [x] Reproduce the installed `search/pack/status` degraded-vs-`index status`
  ready contradiction against an exact current-source binary and retained
  workspace; do not infer current behavior from the stale installed release.
- [x] Identify whether the mismatch is backend selection, index path,
  generation read, capability projection, or stale diagnostic aggregation.
- [x] Add one current-source public-CLI regression asserting that the same
  workspace snapshot cannot report mutually exclusive readiness postures.
- [x] Fix the narrow authority split and retain truthful degraded behavior for
  genuinely missing, stale, corrupt, lexical-only, and semantic-only states.
- [x] Verify `search`, `pack`, `status`, `index status`, and `doctor` share the
  same generation/backend evidence while preserving command-specific posture.

Closure evidence (2026-09-01): the contradictory installed probe resolves to
`/Users/jemanuel/.local/bin/ee`, an unattested `0.14.2` binary, while current
source is package `0.14.4` at `1898c975`. Current source has no remaining
authority split to patch: `index status` and `doctor` call `get_index_status`,
aggregate `status` reuses that classifier inside its pinned snapshot, and
`search`/`pack` consume the same snapshot-aware health report. Commit
`1898c975` adds the public-CLI regression
`ready_index_posture_is_coherent_across_public_cli_surfaces`. Its exact pinned
RCH invocation ran one test and passed (`1 passed; 0 failed; 5 filtered out`)
in 332.62 seconds, proving exact source/asset watermark equality plus coherent
ready posture and recall across all five surfaces in fresh processes. Existing
no-mock stale/corrupt recovery cases and the `IndexHealth` mapping continue to
preserve missing, stale, corrupt, lexical-only, and semantic-degraded truth.
The appropriate fix was therefore to retire a stale-release diagnosis and pin
the current shared authority with executable coverage, not introduce another
status layer.

#### C. Complete durable recovery inventory (`.13`, `.14`)

- [x] Enumerate every source-of-truth table by five-job owner and classify it as
  export/restore required, derived/rebuildable, secret/rekeyed, or intentionally
  ephemeral; reconcile the inventory against migrations rather than prose.
- [ ] Complete export/restore coverage and executed proof for rules, CASS sessions/evidence,
  packs and typed selected items, outcomes/impressions, curation lineage,
  durable jobs, and any other required source-of-truth rows found by inventory.
  - [ ] Prove the implemented recovery-only exact insert paths for CASS sessions and evidence;
    restore the new workspace binding while preserving IDs, hashes, admission
    posture, revisions, timestamps, and memory/session foreign keys.
  - [ ] Prove the implemented capture of CASS sessions/evidence in bounded aggregate artifacts rather
    than one filesystem entry per span, and prove artifact row counts match the
    same-snapshot inventory before claiming either table covered.
  - [ ] Prove the implemented omission of host-private session source paths from portable artifacts while
    retaining safe upstream identity and explicit restore semantics.
  - [ ] Prove the implemented restoration of sessions before evidence after memory import, report both row
    counts, and fail closed on malformed schema, ambiguous workspace mapping,
    missing session/memory references, or duplicate identities.
  - [ ] Round-trip one admitted and one denied evidence row and prove restore
    preserves both exact stored posture and live fail-closed admission behavior.
- [ ] Preserve IDs, revisions, foreign keys, audit ordering, redaction posture,
  and pack-ledger integrity without exporting host-private or key material.
- [ ] Prove evolved-store backup → verify → restore → migrate → rebuild → query
  with manual memory, rule, evidence, pack, outcome, and curation records.
- [ ] Add negative cases for partial archive, tampered hash, wrong workspace,
  incompatible schema, missing side path, symlink traversal, and interrupted
  restore; every failure must leave the destination recoverable.

Inventory closure evidence (2026-09-01): commits `7448e76f`, `17668658`,
`c9b6faff`, and `3ca07dc5` add a live migrated-table recovery inventory to
backup create/export/manifest/verify/restore. Every table has an explicit
five-job owner, disposition, coverage posture, and snapshot row count; unknown
migration drift is high severity, absent typed schema coverage is explicit,
and any nonempty required-but-uncovered table makes the artifact `partial`
with `incomplete_source_coverage`. Exported rows and inventory counts are read
inside the same database snapshot, so the claim cannot race the archive it
describes. Commit `4fc459d1` documents the integrity-versus-coverage boundary
and adds the three required failure-mode fixtures. The exact pinned current-
source RCH invocation
`cargo test --lib recovery_inventory --locked -- --nocapture` passed both
tests (`2 passed; 0 failed; 9,294 filtered out`) in 373.54 seconds after
compilation. This closes inventory and false-completeness detection only;
typed CASS, pack, outcome, curation, durable-job, and other required restore
coverage—and lossless identity/ledger proof—remain open in the four unchecked
rows above.

Task-episode recovery closure (2026-09-02): commit `248aaf87` closes one
previously stranded durable row family. Backup collection now enumerates the
complete workspace episode table rather than truncating at 256 rows, verified
derived episode artifacts are rehydrated into the isolated side-path database,
and restore preserves episode IDs, workspace binding, references, actions,
outcome data, hashes, and the original `created_at`. The recovery inventory
only marks `task_episodes` covered when derived capture is enabled and the
captured artifact count exactly matches the same-snapshot table count; otherwise
the backup remains honestly `partial`. The restore envelope now reports
`counts.taskEpisodesRestored`. Commits `b9cdefbd` and `c421df6b` correct the
fixtures to the database's canonical episode/session ID contracts;
`f53db53d` makes the system test use physical output and side paths without
weakening the production symlink guard. To separate restore logic from the
expensive whole-backup path, `b8f79f6f` adds a focused production-path
serializer/rehydrator round trip. Its exact pinned RCH invocation passed one
test in 185.92 seconds. The original full
`restore_backup_to_side_path_materializes_derived_assets` test then passed on
the same exact commit in 193.47 seconds after compilation, proving backup
creation, verification, isolated import, derived copy, task-episode restore,
workspace remap, and exact preservation of every other episode field. The
verifier used an external committed-tree/tmp cache after local proof staging
had twice hit `ENOSPC`; one cold attempt timed out during final-crate
compilation, while the subsequent exact runs completed remotely. This closes
task-episode recovery only; the broader four recovery rows remain open.

#### D. Restore mandated dependency boundaries (`.4`, `.15`, `.18`)

- [x] Replace pack-path local personalized PageRank with the required
  FrankenNetworkX projection/API or obtain an explicit upstream capability;
  preserve deterministic ordering and cancellation semantics.
  - 2026-11-26 (`.82`): 86bc5b8e0 replaced the local ACL kernel with
    `fnx_algorithms::personalized_pagerank`, run under `run_with_budget`. In
    330b7a9a3 the context rerank, Pack DNA `pprNeighbors` and the
    suggest-links signal all use it, and `graph_ppr_upstream_unavailable`
    is retired. fb0cd3525 makes the rerank work on the read-only connection
    `ee context` opens. Without it, every real pack lost the rerank to a
    refused cache write. Verified on the pinned lane at fb0cd3525:
    - lib 520/520;
    - `ppr_context_pack` green;
    - integration_a_d 20/20.

    The parity check against networkx.pagerank has not run there: the
    workers have no networkx (bd-networkx-missing-on-lane-tb5o0).
- [x] Remove the public custom BM25 production surface once all real callers use
  Frankensearch; retain only legitimate differential test code if still useful.
- [x] Replace global-store token-overlap/substr ranking with a rebuildable
  Frankensearch lexical index, including immediate promotion/demotion lifecycle
  updates and positive/negative behavior coverage.
- [x] Delegate configured hybrid fusion weights, diagnostic RRF, and shadow
  candidate fusion to Frankensearch's weighted RRF implementation; retain only
  EE-specific orchestration and explanation projections.
- [x] Classify remaining score-changing local paths and eliminate those that
  duplicate Frankensearch responsibility; retain only the documented
  index-failure lexical fallback, policy enforcement, pack-owned hints, and the
  separately tracked PPR violation.
- [x] Disable production pack PPR score influence while the pinned
  FrankenNetworkX release lacks deterministic personalization: preserve textual
  ranking, retain non-PPR Pack DNA signals, emit one typed
  `graph_ppr_upstream_unavailable` degradation, and catalog the code. Focused
  runtime verification is still blocked by local source-staging disk pressure.
  Superseded 2026-11-26: PPR runs through fnx again (first item above).
- [ ] Pin and expose one coherent dependency/version identity across manifest,
  lock, runtime status, proof capsule, and release artifacts.
  - [x] Align the Frankensearch index-manifest/runtime constant with the
    `0.4.0` dependency and retain the existing executable manifest-parity
    contract.
  - [x] Align linked franken-stack versions and default feature posture across
    `Cargo.toml`, `Cargo.lock`, runtime dependency diagnostics, the canonical
    dependency-matrix golden, its Markdown contract, and the install audit's
    crates.io resolution inventory. Lock-backed runtime parity and
    golden-to-runtime parity tests now fail on renewed drift.
  - [ ] Refresh the older command-output dependency/doctor goldens from a
    current source-built binary, bind the proof capsule to the same matrix
    revision, and carry that identity through staged release artifacts.

BM25 boundary closure evidence (2026-09-01): repository-wide call-site search
found no caller of `search::bm25_simd`; production lexical indexing and
retrieval already use Frankensearch. Commit `58fcb914` therefore makes the
fixed-point scorer a private `#[cfg(test)]` differential module instead of a
public production API, retaining its useful scalar/chunked parity and numeric
edge-case coverage without shipping a second BM25 implementation. The exact
pinned current-source RCH invocation
`cargo test --lib search::bm25_simd::tests:: --locked -- --nocapture` passed
all seven tests (`7 passed; 0 failed; 9,289 filtered out`). This does not close
the neighboring PPR, remaining local retrieval-boundary, or
dependency-identity rows.

Frankensearch boundary progress (2026-09-02): commit `95f89c95` replaces the
user-global substring/token-overlap scorer with a dedicated Frankensearch
lexical index and wires promotion plus demotion into its write lifecycle. The
exact committed-HEAD promotion test passed through pinned RCH proof reuse, and
the global promotion schema contract executed two tests successfully. Commit
`1632b108` then removes EE's configured post-retrieval score multiplier, local
diagnostic RRF formula, and shadow-tuner RRF reconstruction. Live hybrid search
passes normalized lexical/semantic weights into
`TwoTierSearcher::with_rrf_weights`; diagnostics and shadow evaluation call
upstream `frankensearch::rrf_fuse`. The pinned `cargo test --lib fusion` proof
completed remotely with exit 0 on exact commit `1632b108`; proof reuse retained
the verdict but not individual test-count stdout. PPR and any still-unclassified
local score-changing paths remain open, so the hard dependency boundary is not
declared fully closed.

Remaining-path classification (2026-09-02): repository-wide call-site and
assignment searches found no second live BM25, vector, fusion, or RRF
implementation after the two commits above. `context::lexical_memory_fallback`
is invoked only for `IndexError`/`IndexNotFound`, emits
`context_lexical_fallback`, and is the documented degraded lexical path allowed
by the walking-skeleton acceptance gate. Mesh trust adjustment is a policy
boundary; memory-tier, changed-symbol, query-file graph, and related boosts are
pack-candidate selection hints after retrieval. `src/search/scoring.rs` exposes
a historical composite multiplier model only to unit/integration
monotonicity tests and has no production consumer; its module documentation now
says so rather than implying live wiring. This closes the duplicate-search
classification row, not the independent local PPR row or the broader score-
calibration work.

Pack-PPR boundary progress (2026-09-02): the pinned FrankenNetworkX Rust API
supports ordinary weighted PageRank but does not expose personalization; its
Python adapter explicitly rejects `personalization`, `nstart`, and custom
dangling vectors. Commit `26a7c4b8` wires the production pack rerank path to the
already-defined honest fallback instead of ee's local ACL-push reference
implementation. A nonzero requested weight with the PPR feature enabled now
preserves textual selection, emits exactly one medium-severity
`graph_ppr_upstream_unavailable`, creates no PPR score explanation/cache/witness,
and leaves non-PPR Pack DNA active; zero weight remains a silent no-op. The new
failure fixture is indexed in the generated degraded-code catalog. Rustfmt,
fixture JSON validation, generated-doc regeneration/check, and static diff
checks pass. The focused committed-source RCH test has not run because the
post-backup rerun exhausted local source/proof staging first. Direct
link-suggestion and exported/reference PPR paths still require upstream
delegation or explicit degradation, so the broader `.4` stack-boundary row
remains open even though `.15`'s production pack influence is implemented.

Dependency-identity progress evidence (2026-09-01): the search runtime had
continued writing Frankensearch `0.3.0` into new index manifests after the
workspace advanced to `0.4.0`; `ee doctor --franken-health` also called graph
feature-gated despite `graph` being default-on and reported obsolete versions
for every linked franken-stack family. Commits `a51ae376`, `1b918bef`,
`5e3edeb9`, and `c8ea16b2` align and guard these surfaces. The runtime matrix
now reports the locked versions (`asupersync 0.4.9`, FrankenSQLite `0.3.11`,
SQLModel `0.4.1`,
Frankensearch `0.4.0`, FrankenNetworkX `0.2.0`, Tru `0.2.4`, and agent detection
`0.2.2`) and treats the graph family as ready in the default profile. The
remaining identity row stays open because historical command-output goldens,
the current proof capsule, and release artifacts have not yet been regenerated
and attested together. The exact focused RCH Frankensearch contract attempt did
not execute: source sync to worker `worker-h` timed out after 30 seconds and the
required remote lane correctly refused local fallback. A concurrent exact-HEAD
all-target check reached `eidetic-engine` compilation but the remote SSH command
timed out at 900 seconds; neither infrastructure result is claimed as a green
test.

#### E. Turn component success into a releasable product (`.1`–`.7`, `.19`)

- [ ] Prove fresh-process serial determinism for stable envelopes, ordered IDs
  and scores, omissions, typed entities, provenance, and pack hash.
- [ ] Prove concurrent publication/read linearizability and bounded recovery
  across process races, cancellation, stale generations, and backend fallback.
- [ ] Finish score-calibration semantics for lexical, semantic, hybrid, reranked,
  mixed-kind, singleton, and degenerate pools; downstream admission/ask/quality
  must consume calibration identity or explicit unknown posture.
- [ ] Make the canonical readiness manifest run the exact behavioral inventory
  once, reject zero/ignored/filtered/duplicated/skipped required tests, and bind
  all evidence to source, dependency bundle, toolchain, target, and binary hash.
- [ ] Re-enable hosted CI only when it invokes that same manifest, then produce
  one immutable current-SHA green candidate capsule.
- [ ] Stage native release artifacts privately, verify install/smoke/rollback,
  checksums, minisign epoch2 signatures, and separately signed build provenance
  under `docs/security/release-signing.md`; require explicit human authorization
  before publication. Missing verifier/signature is a default-install failure.
- [ ] Replace historical performance prose with reproducible current-source raw
  samples, host fingerprint, baseline identity, countermetrics, and enforced
  regression budgets—or demote the claims until that evidence exists.

---

## 0. Premise

The 2026-08-17 mesh-campaign reality check found an inverted tracker, not an
unbuilt product:

- Unix live EE-to-EE works on `main`: create/invite/join, inbound listen,
  `TcpMeshForegroundSyncTransport` EventFetch + grant-gated BodyFetch,
  hydrate, `--memory-scope team` search/pack, `teamProvenance`, P4.4/P4.5,
  US-5 last-sync/reachability.
- README and `docs/mesh/real_tailscale_smoke.md` still said the production
  supervisor used a no-op transport. That claim is false as of this Part III
  honesty edit.
- Beads still showed ~52 open `bd-tc-epic-qzk7o.*` children. Most of those
  slices are shipped. Open-count was being misread as "not built."
- Two-human Tailscale, Windows-host soak, production IdP vendor soak, T2.7
  frame/session fuzz beyond origin properties, and the T5.7 publication fence
  were the **real remainders** at Part III opening. All now have evidence or an
  allowed product decision, including the 2026-09-17 two-host amendment (delegated authority, `.8`).
  None is an excuse to rebuild transport.

**Non-negotiables for Part III:**

- Do not rebuild shipped Unix team-confed.
- Do not steal `bd-d67os.28` (NavyLotus; T5.7 fence).
- Do not start `bd-1nl13`.
- Do not invent a T6.7 ceremony. `.7.7` waits for the remainder children.
- Do not close the epic until the remainder children close.
- ADR 0086 Context stays historical (2026-07-30). Correct the plan and
  README, not the ADR's original problem statement.
- No file deletion. No worktrees. No local Cargo on this Mac.

---

## 1. What is already true

Unix product on `main` (proof ledger:
`docs/mesh/verification_matrix.md`):

| Surface | State |
| --- | --- |
| `ee team create` / `invite` / `join` | Live signed TCP; join first-sync imports origin genesis; invite `--wait` waits for it |
| Inbound listen | `ee mesh hello-responder run` / `ee daemon --foreground`; Tailscale LocalAPI or loopback `TeamJoinLocalApi` |
| Foreground sync | `TcpMeshForegroundSyncTransport` — not `Noop` |
| Unified recall | Authorized BodyFetch hydrates stubs; search/pack/ask/why carry `teamProvenance` |
| Conflicts / insights / why | P4.4 precedence, T5.6 `peerConflicts`, P4.2 elevation, T5.8 origin-time invariance |
| Status | US-5 `lastSeenAt` + reachability (`self` / `never_synced` / `synced` / `soft_stale` / `hard_stale`) |
| Fake IdP + identity_attest | T7.1–T7.6 proven against the fake harness |
| Windows inbound compile | `x86_64-pc-windows-gnu --lib` compiles; TeamJoin TCP is not Unix-gated |

---

## 2. Original Part III remainder ledger — current disposition

| Gap | Bead | Current disposition |
| --- | --- | --- |
| Original two-human Tailscale criterion; US-4 search/pack, cursor advance, no deferred sync | `bd-tc-epic-qzk7o.3.8` (T2.6) | **Amended 2026-09-17:** the user in WildBluff's session approved “Accept two-host boundary” (Branch B, `bd-reality-core-convergence-1azkt.8`). Two independent tailnet hosts are the v1 boundary because the retained artifact exercises cross-host exchange and team-scoped recall. It remains two-host evidence, not two-human proof. Independent-operator usability is unproven; no two-human soak is promised or assigned. Authentication/privacy requirements and broader §15 criteria are unchanged. |
| Frame/session/bootstrap fuzz beyond `tests/property_origin_stream.rs` | `bd-tc-epic-qzk7o.3.9` (T2.7) | Closed with frame/session/bootstrap properties and fuzz, MAC-before-counter proof, RCH host/duration, and commit `acc230aa`. |
| Source-snapshot publication fence | `bd-d67os.28` then `.6.7` | Both closed; `.6.7` records coalesced intake plus the source-snapshot publication fence. |
| Windows-host DACL / inbound crash / owner-only key-path | `bd-tc-epic-qzk7o.12` + `.2.4` | Closed with a retained Windows-host DACL and crash/restart artifact. Current cross-platform CI remains a separate release-readiness concern. |
| Production Entra / Okta / Google IdP soak | `bd-tc-epic-qzk7o.8.8` | Closed under §5's allowed explicit decision: fake IdP is the v1 ceiling; a vendor soak is post-v1 unless that decision changes. |
| Program closeout | `bd-tc-epic-qzk7o.7.7` (T6.7) | Closed, as are the milestone parents and root epic. The `.3.8` wording mismatch was resolved 2026-09-17 by the approved two-host scope amendment (see ledger row above). |

---

## 3. Tracker policy for this bridge

1. Close a shipped `bd-tc-epic-qzk7o.*` child only with verification-matrix
   evidence (test name + isolated host + duration + commit). No abstention
   close. No "docs-only" close of an implements-surface bead.
2. Split environment remainders into explicit children instead of leaving
   fifty implementation beads open.
3. Historical instruction: keep `.3.8`, `.3.9`, `.2.4`, `.6.7`, `.7.7`,
   `.12`, `.8.8`, affected milestone parents, and the epic open until their
   proof rows were resolved. Those records are now closed; do not pretend that
   tracker state by itself amended `.3.8`'s written two-human acceptance.
4. Unblock `.2.4` from "blocked" once T5.9's body-approval consumer is on
   `main`. Remaining work is Windows key-path, not missing Unix crypto.
5. Comment `.6.7` that protocol tests passed and the fence stays
   `bd-d67os.28`.
6. After README honesty lands, close `.2.5` (T1.7). That bead existed to
   stop README from lying about mesh.

---

## 4. Docs honesty landed in this Part III opening

- `README.md` Mesh / Team / Limitations / FAQ now describe live Unix
  `TcpMeshForegroundSyncTransport` and name the remainders.
- `docs/mesh/real_tailscale_smoke.md` no longer claims a no-op transport.
- `docs/mesh/operator_onboarding.md` points at `ee team` and the ledger.
- `docs/mesh/verification_matrix.md` has an explicit remainder table.
- `docs/mesh/team_confederation_plan.md` status line matches `main`.
- ADR 0086 historical Context is **not** rewritten.

---

## 5. Original mesh close criteria, extended by the full closeout in §15

These were the mesh-only criteria at Part III opening. All rows now have an
evidence-backed disposition or approved amendment. They remain historical
inputs to §15 rather than a second, competing close gate.

Archive this file to `docs/archive/close_the_gap_2026-08.md` and start Part IV
**in this same path** only when these criteria and §15 are both satisfied:

- `.3.8`: the 2026-09-17 amendment (delegated authority, `.8`) accepts the retained two-independent-host Tailscale artifact. Independent-operator usability remains unproven; no two-human soak is promised or assigned.
- `.12` has a Windows-host soak artifact (or an explicit fail-closed
  product decision recorded in the matrix).
- `.8.8` has a production IdP soak artifact (or an explicit "fake-IdP is
  the v1 ceiling" decision).
- `.3.9` either grows the remaining fuzz or is narrowed and closed with
  the origin-slice evidence plus a filed follow-up.
- `bd-d67os.28` closes and `.6.7` reuses the fence (or `.6.7` is rewritten
  as honesty-only with a new implements-surface sibling).
- `.7.7` can then write the T6.7 rollup without inventing ceremony.
- README / smoke / matrix still match the code.

Until then, this file stays at the repo root.

---

## 6. 2026-08-23 full-project reality-check verdict

`ee` is **real, broad, and architecturally recognizable**, but it is **not
finished, not currently verified, and not yet delivering every controlling
promise end to end**.

This is not a stub-shell diagnosis. The repository contains real FrankenSQLite/
SQLModel persistence, Frankensearch integration, Asupersync runtime wiring,
FrankenNetworkX projections, stable response envelopes, provenance-rich pack
rendering, explicit degradation, audited curation/maintenance machinery, and a
large CLI/test surface. The forbidden dependency names do not appear in the
current `Cargo.lock`.

The decisive failures are at integration and proof boundaries:

1. CASS transcript spans are persisted, projected, and can enter a pack through
   a first-class positively admitted `PackEvidenceItem` path. The public
   import-to-index-to-pack proof, full job/revision coverage, README contract,
   and generic ADR 0085 entity model have not converged.
2. Applied procedural rules are persisted and partially projected, but corpus/
   reembed accounting and native rule-item hydration remain incomplete.
3. Incremental evidence/linkage jobs can stamp a derived index whose actual
   document set is absent or stale.
4. Identical concurrent search and read-only pack calls can observe different
   embedding backends, index availability, selected memories, and pack hashes.
5. The named North Star and vision gates prove file/dispatch presence more
   readily than the exact public behavior they claim.
6. Exact-HEAD pinned RCH check and strict Clippy now pass, but the proof has
   admission/source-state degradations, focused and full behavioral manifests
   remain incomplete, and hosted CI is manually disabled; no immutable current
   SHA has the required complete green readiness proof.
7. Release automation is tag-only, but its dependency/tool inputs are not yet
   hermetic and the latest release lacks the signed/provenance asset set the
   checked-in workflow claims to produce.
8. README performance numbers are historical and not reproducibly tied to the
   current baseline file, raw samples, host fingerprint, or a release-blocking
   gate.
9. Production pack ranking now explicitly degrades requested PPR influence
   instead of invoking the local ACL-push implementation while FrankenNetworkX
   lacks personalization. Direct link-suggestion and exported/reference PPR
   paths still use local code. The former public custom-BM25 residue is
   test-only; global-store recall and weighted fusion/diagnostic RRF delegate to
   Frankensearch. Release/proof dependency identity is not yet attested end to
   end.
10. The former lexical raw-BM25 clamp is fixed in current source by normalizing
    the complete pure-lexical pool and retaining raw `lexicalScore`. The public
    score contract is still query-relative without a proved calibration identity,
    and downstream floor, pack-quality, and ask-confidence semantics have not
    been shown to interpret that value truthfully across degenerate or mixed
    retrieval cases.
11. Backup now accepts legitimate targetless audit rows, uses one read snapshot,
    avoids creating authentication-key state during dry-run, and has a complete
    typed capture/restore path for task episodes. Export still omits rules, CASS
    sessions/evidence, outcomes, packs, curation lineage, and durable jobs. The
    documented recovery surface therefore remains materially incomplete.
12. CASS pack admission now implements the evidence-specific core of ADR 0085:
    a positively admitted safe evidence span is first-class and unsafe or
    unclassified spans fail closed. The general typed-entity contract, native
    rule entities, replay/outcome migration, schema version decision, public
    E2E, and README wording have not converged.
13. Effective build inputs are not hermetic: sibling trees and semantic
    checkout-time patches are incompletely represented in provenance, release
    tooling has mutable inputs, and release Cargo builds omit `--locked`.

The honest summary is therefore: **the architecture and many component
surfaces work; useful retrieval, recoverable durable memory, the five-job
product loop, and release-readiness do not yet work reliably as one cohesive
product.**

---

## 7. Evidence snapshot and authority boundary

Source base under the latest audit: `main` at
`c716ae31ecdc2628fc80f609aa453222eddd6787`
(`v0.14.4-26-gc716ae31`). The committed source tree was audited independently
from the installed binary. Pre-existing untracked tracker journals, `.ci/`, and
a Cargo manifest backup were left untouched; this refresh changes only this
plan and additive comments in the existing Part III Beads. Static claims below
are source/contract findings, not a green-candidate proof.

Operational probes used `/Users/jemanuel/.local/bin/ee` version `0.14.2`,
SHA-256
`d7e50bc8831c29437fdc23bf6ff6e57e1b2131665a01c8af937dea02323857f5`.
Its `ee version --json` reports `gitCommit: null`, `gitTag: null`, and
`targetTriple: unknown`. Therefore the live runtime results are
**released-binary evidence against the current workspace**, not proof that
commit `c716ae31` behaves identically. Source inspection contains a plausible
matching race. Bead `.10` must reproduce or refute it with a source-attested
candidate before `.2` changes the implementation.

### 7.1 Positive evidence

- The installed release binary emits `ee.response.v2` for ordinary status, capability,
  search, pack, ask, and diagnostic probes.
- `ee pack --read-only` emits item-level provenance, trust, relevance/utility,
  selection explanation, lifecycle, redaction, and degradation data.
- Offline/hash fallback is explicit rather than falsely labeled semantic.
- `ee ask` abstains when evidence confidence is inadequate.
- The store/index/status surfaces disclose stale generations and document
  counts rather than silently claiming ready.
- `Cargo.lock` contains none of `tokio`, `tokio-util`, `async-std`, `smol`,
  `rusqlite`, `sqlx`, `diesel`, `sea-orm`, `petgraph`, `hyper`, `axum`,
  `tower`, or `reqwest`.
- Core command dispatch and durable use-case implementations are real rather
  than TODO/unimplemented macros.
- Current source implements live-admitted direct CASS pack entities with stable
  `EvidenceId`, revision hash, session/span provenance, trust class, and durable
  `pack_evidence_items` persistence. This is real partial ADR 0085 delivery,
  not yet a proof that the complete CASS loop works.
- Current backup source uses a consistent DB read snapshot, accepts nullable
  audit targets, and does not create store-auth state during dry-run; focused
  inline tests cover both repaired cases.
- The active Beads dependency graph has no active cycle.
- `closure-lint --audit --json` reports no formal violation, while this plan
  explicitly records what that linter does not prove.

### 7.2 Negative evidence

- In the installed release binary, eight identical concurrent search calls
  split between two `search_index` errors, three hash-fallback/no-result
  responses, two neural one-result responses, and one neural four-result
  response.
- In the installed release binary, six identical concurrent read-only pack
  calls produced four empty packs, one two-item pack, and one three-item pack
  with three distinct hashes.
- Current source still exposes a matching two-rename publication hole and
  process-local model admission; `.10` owns source-attested attribution.
- Historical installed-binary probes rendered distinct raw BM25 values as
  `relevanceScore: 1.0`; current source instead min-max normalizes one complete
  pure-lexical pool through Frankensearch and retains raw `lexicalScore`.
  Public downstream calibration, degenerate-pool semantics, and cross-query
  non-comparability remain unproven under `.11` and `.12`.
- The installed `0.14.2` backup dry-run failed on a nullable audit target, but
  current source fixes that failure and the dry-run key mutation. The remaining
  source defect is broader: the export inventory omits durable five-job state
  and restore cannot yet prove lossless behavior across it.
- The installed release reports source rows that do not become documents: 147
  evidence spans but zero indexed evidence documents and zero rule documents.
- A live Asupersync migration query returned either no result or unrelated RCH,
  stale-binary, and tracker-process memories instead of the required runtime
  rules. A release-preparation pack likewise lacked the promised complete
  project release context.
- `scripts/vision-coverage.sh --json` reports 137/137 implemented and zero
  gaps, but its mapping is based mainly on registered surfaces/file presence;
  `bd-2mpct.1` already records this proof weakness.
- The historical plan sweep labels North Star coverage verified by checking
  that two test files exist, while its own narrative says most scenarios were
  only partial.
- The verifier's basic `e2e_test.sh` header claims the walking skeleton, but
  its actual scenarios omit init/remember/search/pack/why and still assert the
  end-of-life `ee.response.v1` schema.
- Pack candidate relevance is changed by the local `src/graph/ppr.rs`
  algorithm rather than the mandated FrankenNetworkX graph layer. The former
  public `src/search/bm25_simd.rs` surface is now test-only; global-store recall
  and weighted fusion/diagnostic RRF now use Frankensearch. Remaining local
  score-changing paths still require exhaustive classification.
- The pinned current-SHA RCH `cargo check --locked --all-targets` now passes the
  exact committed tree and pinned Franken stack. Its proof is degraded by
  unavailable local build admission and proof-broker source-state mismatch.
  Strict `cargo clippy --locked --all-targets -- -D warnings` also passes; the
  full suite, exact North Stars, and candidate capsule still require independent
  verdicts. `contract-drift-radar --json` now passes.
- Hosted `CI` / `Release` / `macOS EE Artifact` remain `disabled_manually`.
  `CI Static` is a cargo-free hosted gate with a green run on 2026-09-17
  (`bd-o7wh0`, 35229903877). That is not clippy or the full `--tests` suite.
  Public latest is `v0.15.2` (2026-09-12): six native archives + checksums +
  installers + manifest, still no Sigstore/SLSA; every manifest artifact
  `signed: false`. crates.io and Homebrew both serve 0.15.2. Unsigned
  publication does not close `.27`.

---

## 8. Vision checklist and historical status (see §25 for the current assessment)

| # | Controlling promise | Status | Evidence / gap owner |
| ---: | --- | --- | --- |
| 1 | Local-first single CLI; core commands need no daemon | **WORKING** | Real direct CLI paths and source-backed storage exist; verified on native `v0.19.0` (14/14 release smoke). |
| 2 | Franken-stack foundations; no forbidden substitute dependencies or core algorithms | **WORKING in source (clean root+fuzz; `fnx 0.4.1` live PPR & Louvain); upstream `lru` & `nightly-2026-12-02` check open** | 2026-12-02 (§24): `check-forbidden-deps.sh --strict-fuzz-lock --json` exits `0` (`root` + `fuzz` audited); `.77` closed (`ee capabilities` unified with `Cargo.toml` / `tru 0.2.4`); `4fdfc37b9` / `330b7a9a3` migrated to `fnx 0.4.1` with live production PPR (`src/core/context.rs:12552`, `src/graph/ppr.rs:376`) and Louvain (`src/graph/health.rs:6,179`). Remaining: `nightly-2026-12-02` + `curve25519-dalek 5.1.0` uncompiled (`.96`), PPR weight-0 inconsistency (`bd-ppr-zero-weight-link-reads-as-one-f11ls`), non-blocking `lru 0.16.4` (`RUSTSEC-2026-0253`, GH `#40` on `.82`) and GH `#89` (`blink-multilingual-64M`, `.99`). |
| 3 | Manual memory → DB → search → pack → why | **WORKING on `v0.19.0`; `HEAD` (`nightly-2026-12-02`) uncompiled** | 2026-12-02 (§24): 14/14 native `v0.19.0` smoke passed; 710 commits since `v0.19.0` (including `--cards`, `write_immune`, Unicode retrieval/pack fixes) require `nightly-2026-12-02` compilation & single-SHA capsule convergence (`.95` → `.96` → `.101` → `.76`). |
| 4 | CASS import makes permitted prior incident content searchable and safely packable | **PARTIAL (native real-CASS 4,009-span import & pack passed; scale/restore/retention stage open)** | 2026-12-02 (§24): `.86` closed (81/81 controls); `.88` (`in_progress` SunnyAspen, `75c8f31b7`) added checksum-enforced real-CASS harness, while candidate-SHA full real-CASS qualification, write-cost slope, generation retention, and named release stage remain open on `.88` → `.89` → `.76`. |
| 5 | Hybrid BM25 + neural-local retrieval by default | **PARTIAL (global handoff & strict-semantic/similar bugs + cold-start open)** | 2026-12-02 (§24): `bd-q1e4y` passed 8 consecutive lane runs (`.100` to execute-verify on `nightly-2026-12-02` & close); however `bd-first-execution-reds-0afeaa806-s90ms` (rehydrated global hits drop provenance/validity fields; 4 daemon missing-index contract reds) and `.83.1` (`ee similar` exit 3 nested read snapshot) are active reds now wired to block `.76`; `bd-xayfm` tokenizer cold-start stays open on `.22`. |
| 6 | Same declared snapshot gives byte-stable canonical JSON and pack hash | **WORKING (bounded `.90`/`.91` closed); single-SHA candidate proof open** | 2026-12-02 (§24): `.90` and `.91` closed with cross-process lexical & hybrid near-tie proofs (`e07bf74e3` / `3021755c6`); post-Nov-23 pack/Unicode/submodular edits require `nightly-2026-12-02` & single-SHA convergence (`.96` → `.76`). |
| 7 | Retrieval scores and pack quality mean what their names claim | **WORKING on fixtures (`.86` closed); real-CASS & `nightly-2026-12-02` proof open** | 2026-12-02 (§24): `.11`, `.12`, `.86` closed (`probe.py --self-test` 80/80 ok) and lexical pins active (2/2 passed at `962014100`); full real-CASS scale quality belongs to `.88` → `.76`. |
| 8 | Explainable packs with typed identity, provenance, freshness, trust, and score reasons | **PARTIAL (`--cards` & `why` extended; `why_conformance` static red & global-handoff provenance red)** | 2026-12-02 (§24): `bea9753a6`/`fd31ae7cb` wired `--cards` into `pack`/`why` (`bd-edh3n` reconciliation under `.100`), but `fd31ae7cb` broke `check-open-coded-success-baseline.py` at `tests/why_conformance.rs:1041` (`.95`), and `bd-first-execution-reds-0afeaa806-s90ms` #1 shows global handoff drops `provenanceChainHash`/`validity_window_kind`. |
| 9 | Learn loop turns repeated evidence into a rule used by later search/pack | **PARTIAL (`journal_capture` E2E & consolidation E2E live reds)** | 2026-12-02 (§24): `d1d6735b0` added hash-only query-miss clustering and `c7e184e3d` shipped `ee outcome calibration` (`bd-p5wa2`), but `e2e_journal_capture.sh:280` (`bd-first-execution-reds-0afeaa806-s90ms` #3) and `e2e_consolidation.sh` (`.83.2`, 3 failures) are active executed reds now blocking `.76`. |
| 10 | Maintain loop links, decays, consolidates, validates, repairs, and converges | **PARTIAL (freshness_sweep landed; 4 unwired doctor fixers, 2 staged modules, 414 local staging dirs, dead journal retention)** | 2026-12-02 (§24): `freshness_sweep` (`3cfde7e48`+) landed in source (`.95` fixes `memory_drift.rs:626` flag-only repair); `.83` shrank baseline to 4 test-only doctor fixers + 2 staged modules (`remote_evidence`, `tailscale_transport`) + 36 orphaned E2Es + 23 closure suspects; `.81` still owes native Mac cleanup of 414 abandoned model staging dirs; `bd-8ezv3` (`[journal].retention_days`) remains unenforced. |
| 11 | Complete durable backup, verify, migration, restore, and rebuild | **PARTIAL (0 `not_implemented` tables & provenance v2 in source; evolved mixed-family proof & `sqlite_master` order open)** | 2026-12-02 (§24): `src/core/backup.rs` has zero `not_implemented` tables remaining, trust-history v2 provenance recovery + redacted-rule trust capping + `V135_RECORDER_LINKS` landed in source, and 4,009-span CASS restore passed 47/47 pack parity on `3021755c6`; evolved mixed-family recovery belongs to `.88` (`.96` verifies on `nightly-2026-12-02`), and `bd-store-sqlite-master-row-order-3afo6` tracks upstream fsqlite catalog ordering. |
| 12 | Graceful offline degradation remains useful and truthful | **REGRESSED on static actionability gate (`ae0043abb`) + 17 unemitted degraded codes** | 2026-12-02 (§24): `src/core/memory_drift.rs:626` broke `check-degraded-repair-actionability.py` (`.95`); 638 fixtures match `docs/degraded_codes.md`, while `bd-uhq97` (17 unemitted codes) and `bd-brj5x` (uncompiled `preflight_token.rs` keeping 6 retired codes live) remain open P3s. |
| 13 | Stable machine envelopes and truthful repair exits | **PARTIAL (5 static contract/doc gates RED + 10 silent parsed-but-unread config keys)** | 2026-12-02 (§24): `.77` fixed `ee capabilities` metadata, but `check-boundary-inventory-coverage.py` (`recorder link add`/`recorder links list`), `check-open-coded-success-baseline.py` (`tests/why_conformance.rs:1041`), `check-readme-invariants.py` (33 failures) are RED (`.95`); `README.md:2059-2193` exposes 10 silent parsed-but-unread config keys (`.98`); `bd-kuavc` (2 phantom mesh schemas) & `bd-yostf` (dotted-path presets) remain open. |
| 14 | Exact eight North Star public-CLI scenarios | **WORKING on prior SHA; `nightly-2026-12-02` single-SHA capsule proof open** | 2026-12-02 (§24): `integration_north_star` 7/7 passed pre-Nov-20; full 8-scenario + real-CASS + multi-writer verification on one `nightly-2026-12-02` candidate SHA belongs to `.88` → `.76`. |
| 15 | Privacy/trust holds from ingest through index/model/pack/proof/backup/mesh | **PARTIAL (`write_immune` wired; 47-line fleet-ID leak in `.beads/issues.jsonl`)** | 2026-12-02 (§24): `write_immune` wired into CLI + daemon (`d3337f746`+, `.100` to execute-verify); `EE_FS_BOUNDARY` & keyed CASS commitments shipped in `v0.19.0`; however `bd-fleet-guard-misses-worker-ids-ntmlj` confirms 3 live worker IDs missed by the guard and 47 tracked `.beads/issues.jsonl` lines carry 2 of them — now explicitly wired to block `.22`. |
| 16 | Graph insight and optional adapters are real or explicitly degraded | **WORKING in source (`fnx 0.4.1` live PPR + Louvain); PPR weight-0 bug & `nightly-2026-12-02` proof open** | 2026-12-02 (§24): `fnx 0.4.1` enabled production PPR (`src/core/context.rs:12552`, `src/graph/pack_dna.rs:787`) and Louvain (`src/graph/health.rs:6,179`), retiring `.15`'s PPR stand-down in source; `bd-ppr-zero-weight-link-reads-as-one-f11ls` (PPR reads weight 0 as 1 vs Louvain 0) and `bd-networkx-missing-on-lane-tb5o0` remain open; `.96` verifies on `nightly-2026-12-02`. |
| 17 | Multi-agent local writes preserve integrity and truthful freshness | **PARTIAL (`support_bundle` & daemon contract reds; `nightly-2026-12-02` proof open)** | 2026-12-02 (§24): `.93`/`.94` closed swarm claim-gate bugs, `write_immune` wired, and `615adb606`/`571bb74c0`/`65e18f958` hardened daemon local-only/scope/profile routing — but unformatted/uncompiled on `nightly-2026-12-02` (`.95`, `.96`) and 4 daemon missing-index contract tests fail in `bd-first-execution-reds-0afeaa806-s90ms` #2. |
| 18 | Unix team-confederation and documented environment posture | **PARTIAL (`.80` closed; amended two-host boundary stands)** | 2026-12-02 (§24): `.80` (GH `#41` Claude Code/Codex hook deduplication + v2 machine counts) closed with lane proof at `73e80cc9a`; two-host mesh amendment (`.8`) stands; `bd-kuavc` tracks 2 phantom mesh schemas. |
| 19 | Canonical readiness verification and green CI | **HARD RED `main` (5 static gates + 1 untracked-dir leak) + UNVERIFIED `nightly-2026-12-02` + 4 LIVE LANE REDS** | 2026-12-02 (§24): `./scripts/verify.sh --static-only` FAILS at Stage 1 (`cargo fmt`: 31 hunks/7 files), plus 4 failing `scripts/check-*.py` gates (`boundary-inventory`, `degraded-repair-actionability`, `open-coded-success`, `readme-invariants` 33 fails) and `check-pinned-definitions.sh` scanning untracked `pinned-v1/` (`.95`). `nightly-2026-12-02` is completely uncompiled (`.96`). `.75` is parked `blocked` without a DAG edge (now wired to `bd-q1e4y`). 4 live lane test groups fail (`bd-first-execution-reds-0afeaa806-s90ms`, now blocking `.76`). `.83` reduced closure suspects `84 → 23` (`0` P0, `4` P1) and orphaned E2Es `41 → 36`. `.97` closes residual post-`.78` doc-governance blind spots (`docs/testing-strategy.md:995`, `migration-sequencing.md`, `README.md:327`). Zero populated single-SHA candidate capsules exist (`.76`). |
| 20 | Reproducible performance and usable first-agent latency | **PARTIAL (4k oracle met; ADR 0052 10k warm-daemon >=2x gate STILL UNVERIFIED; M3 table 7 months stale)** | 2026-12-02 (§24): ADR 0052 10,000-memory `>=2x` warm-daemon speedup gate (`README.md:2814`, GH `#87`) remains unverified on `.79`; `bd-xayfm` (~2.5–3s tokenizer cold-start) and `bd-l2271` remain open; GH `#89` (`blink-multilingual-64M`) now tracked non-blocking on `.99`. |
| 21 | Hermetic multi-platform release/install chain | **STALE SHIPPED (`v0.19.0`, 710 commits behind) + DSR 3-vs-6 target / 0 probe asset gap** | 2026-12-02 (§24): GitHub `v0.19.0` (2026-11-21, 22 assets, 7 `.minisig`, 0 `release-probe-*.json`, 0 manifest/Sigstore/SLSA), Homebrew `0.19.0`, and crates.io `0.19.0` lag `HEAD` by 710 commits (`Cargo.toml` still `0.19.0`). Local `dsr status` shows 0 runs recorded, 3 configured targets vs 6 published archives, and unconfigured `dsr quality` (`.7` sharpened, gated by `.89` → `.76` → `.7` → `.20` → `.27` → `.21`). |
| 22 | Canonical walking skeleton proves init → remember → search → pack → why | **WORKING on `v0.19.0`; `nightly-2026-12-02` single-SHA capsule proof open** | 2026-12-02 (§24): native `v0.19.0` release probe passed 14/14; exact `nightly-2026-12-02` candidate proof belongs to `.96` → `.101` → `.76`. |
| 23 | Recommended agent journey is coherent and fast without a daemon | **PARTIAL (`v0.19.0` 710 commits stale; Mac dev `~/.local/bin/ee` still `0.14.2`; 414 local staging dirs)** | 2026-12-02 (§24): `.80` fixed hook duplication in source (post-`v0.19.0`), `write_immune`/`outcome calibration`/`--cards` landed post-`v0.19.0`; local Mac host still has `ee 0.14.2` (`wu6ay`), 414 staging dirs (`.81`), and unmounted `/Volumes/USBNVME16TB`. |
| 24 | No-silent-mutation lifecycle, helpful/harmful feedback, decay/inversion | **PARTIAL (`outcome calibration` & `write_immune` landed; `consolidation`/replay/closure verification open)** | 2026-12-02 (§24): `bd-outcome-five-logic-reds-on-the-lane-epec9` closed (2026-11-27), `ee outcome calibration` landed (`bd-p5wa2` verified on `409f81487`, reconciled under `.100`); `.83.2` (consolidation E2E), `.83` (remaining 23 closure suspects), `bd-reject-hold-leaves-quorum-unproposed-h2h50`, and `.76` single-SHA convergence remain open before `.22`. |

---

## 9. Existing work that this bridge reuses

Do not duplicate these Beads. Their current acceptance text already describes
the implementation or proof slice needed:

| Concern | Existing Beads |
| --- | --- |
| Evidence/index generation truth | `bd-3k1mg`, `bd-index-auto-freshness-m5kwf` |
| CASS transcript search + pack hydration | `bd-16imy` |
| Applied procedural rule search + pack hydration | `bd-3h6bz` |
| Typed Memory/Rule/Evidence identity and admission design | Closed design bead `bd-12ubv`; accepted ADR 0085; implementation stays in `bd-16imy` / `bd-3h6bz` |
| Exact eight North Star flows and behavioral vision gate | `bd-2mpct`, `bd-2mpct.1` |
| Consolidation close-loop proof | `bd-1oep7` |
| Current red contracts/lib suites | `bd-g3yh5`, `bd-2yz9p`, `bd-1eeyw` |
| Stable doctor/Windows machine contracts and repair safety | `bd-34l8k`, `bd-3ak9b`, `bd-vv2dw`, `bd-aav4p`, `bd-5k6k7` |
| Fresh-workspace model cache resolution | `bd-fresh-workspace-hash-fallback-kvltg` |
| Remaining real insight sections | `bd-2pos6` and children |
| Installer matching-version repair/verification | `bd-xww0x` |
| Broad performance-gate hygiene | `bd-je0nb` |
| Warm public-search latency | `bd-search-warm-latency-0bh05` |
| Stable-surface maturity choices | `.9` must close the relevant blocker or demote the advertised surface; examples include `bd-rs4cm`, `bd-d67os.27`, `bd-resume-verb-v0f57`, `bd-orient-fast-content-iubub`, `bd-fyack`, `bd-3ap2m`, `bd-multiplicity-aware-trust-p0u7g`, `bd-d67os.19`, and `bd-degraded-advisory-noise-vfx8u` |

---

## 10. Newly uncovered work

The end-to-end reality check filed one self-contained bridge epic,
`bd-reality-core-convergence-1azkt`, with these dependency-linked children:

| Label | Priority | Gap | Required outcome |
| --- | ---: | --- | --- |
| `bd-reality-core-convergence-1azkt.1` | P0 | Determinism promise lacks a complete snapshot/numeric/serialization domain | Freeze canonical product payload versus telemetry/state-creation; version snapshot identity and pack hashing. |
| `bd-reality-core-convergence-1azkt.2` | P0 | Plausible reader-visible index hole and cross-process model race | Immutable content-addressed generations, atomic DB pointer, reader leases, publisher fences, bounded model admission, zero-mutation read-only. |
| `bd-reality-core-convergence-1azkt.3` | P1 | Equality-only tests miss invalid concurrent histories | Post-fix no-mock linearizability, crash, privacy, cache, platform, and resource matrix. |
| `bd-reality-core-convergence-1azkt.4` | P0 | Local PPR, still-unclassified score-changing paths, and incomplete release/proof identity violate the hard stack boundary | Exhaustive call-site classification; only Frankensearch/FrankenNetworkX changes retrieval/metrics. |
| `bd-reality-core-convergence-1azkt.5` | P0 | No single executable manifest/pinned composite RCH/proof-capsule contract | Build the verifier now; final green truth belongs to `.19`, avoiding a dependency deadlock. |
| `bd-reality-core-convergence-1azkt.6` | P1 | Public latency/SLO claims lack reproducible correct-output evidence | RCH-built attested candidate, local M3 black-box driver, raw samples/correctness, explicit reproduce-or-remove decision. |
| `bd-reality-core-convergence-1azkt.7` | P1 | Release staging is non-hermetic and publication currently precedes native installer proof | Private draft/local staging only; locked signed/provenance-complete assets and native smoke before human publish. |
| `bd-reality-core-convergence-1azkt.8` | P1 | Original two-human criterion exceeded the retained two-host evidence | Two-host boundary accepted on 2026-09-17 on delegated authority (the earlier "user approved" provenance was struck as unverifiable); preserve artifact identity and residual independent-operator risk, without an ownerless roadmap promise. |
| `bd-reality-core-convergence-1azkt.9` | P1 | Shipped claims, maturity, primary journey, docs, and release copy disagree | Pre-release stable/beta/experimental/reserved ledger; close blocker or demote claim; generated truthful copy. |
| `bd-reality-core-convergence-1azkt.10` | P0 | Live race evidence lacks source authority | Build exact attested candidate and reproduce or refute before `.2` changes code. |
| `bd-reality-core-convergence-1azkt.11` | P0 | Raw BM25 saturates public relevance and contaminates quality/admission | Frankensearch-backed calibration or explicit unknown; correct per-source domains and every downstream consumer. |
| `bd-reality-core-convergence-1azkt.12` | P1 | No product oracle rejects plausible irrelevant retrieval | Adversarial no-mock quality fixtures, calibrated abstention, MRR/nDCG/precision and false-admission gates. |
| `bd-reality-core-convergence-1azkt.13` | P0 | Backup create fails, dry-run can mutate, and durable state is omitted/lost | Complete versioned five-job snapshot and lossless side-path recovery contract. |
| `bd-reality-core-convergence-1azkt.14` | P1 | Backup contract lacks evolved-store runtime proof | Tamper/failure/migration/restore/rebuild/query E2E with exact durable-state comparison. |
| `bd-reality-core-convergence-1azkt.15` | P0 | FrankenNetworkX lacks personalized seed PageRank required to remove local PPR | Add/pin upstream capability or disable/degrade pack PPR influence. |
| `bd-reality-core-convergence-1azkt.16` | P1 | Generation/model lifecycle can amplify disk/RSS/latency and privacy risk | Bounded admission, lease-aware GC, secure paths, operator inspection/repair, large-corpus proof. |
| `bd-reality-core-convergence-1azkt.17` | P0 | Existing release oracles can pass empty/OR/ignored/file-presence evidence | Adversarial exact assertions, mutation tripwires, linearizability model, exact shard/test inventory. |
| `bd-reality-core-convergence-1azkt.18` | P0 | Effective Franken-stack/release inputs and tools are not hermetic/provenance-complete | No semantic post-checkout rewrite; pin/bind every tree/tool/container/action; locked builds and least privilege. |
| `bd-reality-core-convergence-1azkt.19` | P0 | Verifier implementation is not itself a green product verdict | One immutable clean main candidate receives a complete, tamper-detecting `ee.release_candidate_proof.v1` capsule. |
| `bd-reality-core-convergence-1azkt.20` | P0 | Publication is a separate external authority boundary | Record exact human approval; publish only the verified private draft; no authority is inferred from the bead. |
| `bd-reality-core-convergence-1azkt.21` | P1 | Public assets/channels/links can drift after publish | Read-only post-public audit and generated evidence reconciliation. |
| `bd-reality-core-convergence-1azkt.22` | P0 | Prose/related edges can permit premature epic closure | Final graph-encoded evidence-ledger closeout blocked by every mandatory child and reused blocker. |
| `bd-reality-core-convergence-1azkt.35` | P1 | Bridge advice still targets Part II and recommends the already-active Part III | Active-phase advice distinguishes source coverage, behavioral proof, and tracker activity; unknown remains explicit. |
| `bd-reality-core-convergence-1azkt.36` | P1 | Metadata-complete input and missing blocking edges can imply false completion | Independent positive/negative graph/evidence fixtures plus real shell advisory tests, integrated through `.17`. |
| `bd-reality-core-convergence-1azkt.37` | P1 | Downstream tests omit changed sibling unit tests and dev/bench feature targets | Execute exact pinned upstream API negatives and the supported matrix; source identity from `.18`, acceptance consumed by `.19`. |
| `bd-reality-core-convergence-1azkt.41` | P0 | Main red on 4 `CI Static` steps; unlanded delivery-patch test file | Green main at one SHA, plus a guard for the class |
| `bd-reality-core-convergence-1azkt.42` | P0 | Every write keeps a full index copy; hard failure after 1,000 | Bounded, lease-safe retained generations; audited vacuum; cap recovery |
| `bd-reality-core-convergence-1azkt.43` | P0 | No real-shape oracle; every fixture is clean | Schema-faithful CASS corpus, scale generator, split judgments |
| `bd-reality-core-convergence-1azkt.44` | P1 | cass refused at its standard path; `[cass].binary` dead code | Hash-pinned explicit trust wired everywhere; doctor check |
| `bd-reality-core-convergence-1azkt.45` | P0 | Evidence is raw JSONL envelopes | Typed transcript projection; turn-level units; UTR ≥ 0.95 |
| `bd-reality-core-convergence-1azkt.46` | P0 | Session proposals are junk | Projected, correctly detected, corroboration-weighted, abstaining proposals |
| `bd-reality-core-convergence-1azkt.47` | P0 | Evidence-scale latency | Materialized verdicts (I-1), scale invariance (I-2), SLOs |
| `bd-reality-core-convergence-1azkt.48` | P1 | Import about 18 s per session | Profiled, batched, ≥ 5× throughput |
| `bd-reality-core-convergence-1azkt.49` | P1 | Over-broad instruction-risk quarantine | Contextual, measured screening (FPR ≤ 5%, FNR 0%) |
| `bd-reality-core-convergence-1azkt.50` | P0 | No real-data release gate | Real-corpus gate in ENFORCE mode; one Real-Data Suite stage |
| `bd-reality-core-convergence-1azkt.51` | P1 | README and AGENTS claims vs real behavior | Docs truth after the fixes |
| `bd-reality-core-convergence-1azkt.52`–`.56` | P2/P3 | why-not typed ids; eval outside repo; hits-profile code; leaked model staging; pack timing noise | Small truth fixes |
| `bd-reality-core-convergence-1azkt.57` | P0 | Incremental intake regressed to full rebuild per write | LSM-style delta generations inside safe publication; WCS ≤ 0.15 |
| `bd-reality-core-convergence-1azkt.58` | P0 | Unreachable tests and publishing workflows | Inventory drift check in CI Static; shard runners; recorded retirement decision |
| `bd-reality-core-convergence-1azkt.59` | P1 | Packs carry fragments, not incidents | Derived incident cards as typed evidence entities (ADR amendment) |
| `bd-reality-core-convergence-1azkt.60` | P1 | Error-fingerprint store never fed by CASS | Failure arcs → fingerprints + repair links |
| `bd-reality-core-convergence-1azkt.61` | P1 | About 1.1 s model cold start per process | mmap plus compiled tokenizer cache upstream; ≤ 0.2 s |
| `bd-reality-core-convergence-1azkt.62` | P1 | Swarm never runs ee on its own history | Redacted own-corpus dogfood reports |
| `bd-reality-core-convergence-1azkt.63` | P0 | Gate would be built last | Report-mode probe first; v0.16.0 baselines |
| `bd-reality-core-convergence-1azkt.64` | P0 | Triple admission scans plus N+1 | No-contract-change read-path hotfix |
| `bd-reality-core-convergence-1azkt.65` | P1 | 0.16.0 users carry R1/R4/R5 | 0.16.1 candidate; publication only with explicit human approval |
| `bd-reality-core-convergence-1azkt.71`–`.74` | P0/P1 | Rule backup rebinding, DSR-only policy reconciliation, constant-green closure-lint guard, 7 unwired Python static gates | Closed in 2026-11-11 execution pass (§21.7) |
| `bd-reality-core-convergence-1azkt.75` | P0 | RED `main` static gates (`check-degraded-repair-actionability.py`, `check-open-coded-success-baseline.py`), 7 uncompiled 2026-11-20 commits, stale `#[ignore]` on `.11` lexical pins | Green `verify.sh --static-only`, clean pinned RCH `check`/`clippy -D warnings`, passing tests for all 7 commits + `2 passed / 0 ignored` lexical pins |
| `bd-reality-core-convergence-1azkt.76` | P0 | `.19` closed prematurely on 56 tests while `emit_proof_capsule.py` still hardcodes `completeness.populated = False` | Cryptographic `--populate-candidate` + `--verify-capsule` enforcement wired into `release_binary_probe.sh` + full single-SHA green convergence (`--lib`, `contracts`, `integration_*`, `mcp`, `clippy`, `probe.py --enforce`, local `dsr`/`act`) |
| `bd-reality-core-convergence-1azkt.77` | P1 | Live `ee capabilities --json` lies (`tru 0.2.3 path`, phantom features) & stale `docs/dependency-contract-matrix.md` missed by 2 gates (GH `#74`) | Single source of truth for dependency/feature metadata + fail-closed `dependency_contract_matrix` and `contract-drift-radar.sh` version checks |
| `bd-reality-core-convergence-1azkt.78` | P1 | 7 internal doc/governance contradictions (`AGENTS.md`, `README.md`, `CHANGELOG.md`, `PUBLISH_CHECKLIST.md`, `feature_flag_registry.md`, `COMPREHENSIVE_PLAN.md`, stray `master` branch) | Reconcile all 7 doc/governance surfaces + wire `scripts/check-doc-governance-invariants.py` into `verify.sh` |
| `bd-reality-core-convergence-1azkt.79` | P1 | ADR 0052 10,000-memory `>=2x` warm-daemon speedup gate explicitly unverified (GH `#87`) | Paired randomized `N=10,000` release-profile benchmark (`>=20` pairs, `servingPath != in_process_fallback`, 100% `packHash` parity, 95% CI lower bound `>=2.0x`), profiling & fixing hotspots if below target |
| `bd-reality-core-convergence-1azkt.80` | P1 | Claude Code hook reinstall duplicates legacy unmanaged EE hooks undetected by `ee hook status` (GH `#41`) | Conservative legacy EE signature recognizer + in-place deduplication on `ee hook claude-code --install` (exact `--undo` backup) + `ee hook status` duplicate detection across `claude-code`/`codex` twins |
| `bd-reality-core-convergence-1azkt.81` | P1 | `check-forbidden-deps.sh` silently skips stale `fuzz/Cargo.lock` (GH `#75`) + 414 leaked model staging dirs with no `ee doctor` visibility/reclamation | `--strict-fuzz-lock` fail-closed mode (`exit 4`) + `ee doctor` / `ee doctor --fix` safe reclamation of empty and aged dead-PID model staging dirs |
| `bd-reality-core-convergence-1azkt.82` | P2 | Upstream `lru 0.16.4` (`RUSTSEC-2026-0253`, GH `#40`), `fnx =0.3.0` pin blocking `0.3.1+` Louvain (GH `#73`), and no open upstream PPR tracker after `.15` closed | Non-blocking (`external-upstream`) modernization tracker for `lru`, `fnx 0.3.1+`, and upstream weighted PPR |
| `bd-reality-core-convergence-1azkt.83` | P1 | 84 compile-only/uncited behavioural closures (`.closure-quality-report.json`, 2 P0 + 33 P1), 6 unwired doctor fixers + 6 staged modules, 41/210 orphaned E2Es | Clear P0/P1 suspects with executed behavioral test proof (or reopen), wire or propose RULE-1-compliant retirement of baseline/orphan debt |
| `bd-reality-core-convergence-1azkt.84` | P2 | 30/40 (75%) non-closed beads are external RCH / `br` / `bv` / Agent-Mail fleet infra bugs drowning `bv --robot-triage` | Non-blocking tracker-hygiene quarantine (`external-infra` + `deferred`/handoff) restoring 100% actionable `ee` top-10 triage signal |
| `bd-reality-core-convergence-1azkt.85` | P1 | Cross-surface twins can silently break across `.75`, `.77`, `.78`, `.80`, `.81` | Companion black-box E2E + cross-surface twin-sweep verification suite (`ee.test_event.v1` JSONL + namespaced `EE_RC20261120_85_RC=`) gating `.76` |
| `bd-reality-core-convergence-1azkt.95` | P0 | Five live red local static gates on `main` (`cargo fmt`, `boundary-inventory`, `degraded-repair-actionability`, `open-coded-success`, `readme-invariants` 33 fails) + `check-pinned-definitions.sh` untracked-dir leak | Green `verify.sh --static-only` + structural `--resync-anchors` for `check-readme-invariants.py`, tracked-tree scoping in `check-pinned-definitions.sh`, and fast local pre-commit static chain |
| `bd-reality-core-convergence-1azkt.96` | P0 | `nightly-2026-12-02` toolchain bump (`681db4e36`), `curve25519-dalek 5.1.0` (`e09b0f64e`), and 648 post-Nov-23 commits have zero compile/clippy/test proof | Pinned RCH `check --all-targets`, `clippy --all-targets -- -D warnings`, `--no-run --lib --tests`, and focused regression suite across all newly landed Nov-24..Dec-02 modules |
| `bd-reality-core-convergence-1azkt.97` | P1 | Post-`.78` doc & governance regressions (`README.md:327` Chroma/Qdrant vector-only, `docs/testing-strategy.md:995` hosted Actions dispatch, `migration-sequencing.md` V134 vs V135, `AGENTS.md` v0.19.0 asset table, empty `CHANGELOG.md [Unreleased]`, GH `#73` stale open) | Reconcile all 6 doc/governance surfaces + harden `scripts/check-doc-governance-invariants.py` mechanically against `testing-strategy.md` Actions drift and `migration-sequencing.md` tail drift |
| `bd-reality-core-convergence-1azkt.98` | P1 | Ten silent parsed-but-unread config keys & 2 env vars in `README.md:2059-2193` (`[storage].*`, `[runtime].*`, `[pack].default_format`, `[curation].*`, `[trust].default_class`) | Wire legitimately useful keys with outcome-inverting tests or explicitly reject/retire obsolete keys, backed by a mechanical config-consumption test preventing future silent no-op keys |
| `bd-reality-core-convergence-1azkt.99` | P2 | GH `#89` (`blink-multilingual-64M` embedder upgrade, 2026-11-26) has zero tracking bead (`external-upstream`, non-blocking) | Non-blocking upstream Frankensearch pinning + opt-in fetch + paired bootstrap-CI retrieval/cold-start/RSS qualification vs `potion-multilingual-128M` and `potion-base-8M` |
| `bd-reality-core-convergence-1azkt.100` | P1 | Six stale open beads already implemented in source (`bd-q1e4y`, `bd-p5wa2`, `bd-write-immune-inert-in-production-qnc87`, `bd-edh3n`, `bd-49mts`, `bd-yostf`) distorting `bv` triage + 84 workflow-hygiene warnings (`macos-ee-artifact.yml` missing probe, retired one-off YAMLs) | Execute-verify on `nightly-2026-12-02` and close or re-scope all 6 stale beads honestly, fix `macos-ee-artifact.yml` surface probe, and record RULE-1/DSR-only workflow disposition |
| `bd-reality-core-convergence-1azkt.101` | P1 | Cross-surface and mutation-proof verification needed for `.95`–`.98` and `.100` before `.76` seals the candidate capsule | Companion no-mock E2E & negative-control test suite (`ee.test_event.v1` JSONL + namespaced `EE_RC20261202_101_RC=`) proving every repaired static gate, config key, and new CLI surface |

**2026-12-02 coverage result (§24).** All 7 newly uncovered `NO_BEAD` gaps are now owned by `.95`–`.101` (with `.99` cleanly non-blocking `external-upstream`), 4 previously unlinked live failure/security blockers (`bd-first-execution-reds-0afeaa806-s90ms`, `.83.1`, `.83.2`, `bd-fleet-guard-misses-worker-ids-ntmlj`) are wired directly into the `.76`/`.83`/`.22` blocking closure, `bd-q1e4y` is explicitly wired onto `.75`, and `.7` is sharpened with the DSR 3→6 target / `dsr quality` / `release-probe-{target}.json` gap. Zero active dependency cycles (`br dep cycles --json` → `count: 0`).

**2026-11-20 coverage result (§22, historical).** Every empirical gap uncovered at `HEAD = 60f756136` received an explicit owner (`.75`–`.85`); `.77`, `.78`, `.80`, `.84`, `.86`, `.87`, `.90`–`.94` subsequently closed.

**2026-08-24 coverage result (historical).** At that audit's start, closing all 122 nonclosed records would
still have left determinism attribution, score truth, complete recovery,
verification authority, reproducible performance, supply-chain hermeticity,
release staging/publication separation, and two-human disposition without
complete owners. The bridge epic plus `.1`–`.22` now gives every §8 row an
implementation, proof, decision, or maturity-demotion owner. That means the
*plan* is covered; it does not mean the product gaps are implemented or green.
The final closeout child encodes mandatory edges, and `br dep cycles --json`
reports zero active cycles after refinement.

**2026-09-04 coverage result.** The refreshed 24-goal checklist retains the
existing implementation owners and adds `.35`–`.37` for concrete steering and
proof omissions. Eleven blocking edges now connect newer evaluation, status,
provenance, and release work to the right completion gates. Completing all
open work would close the enumerated vision only if the exact behavioral
acceptance and retained current-candidate evidence also pass. Task closure
alone, or completion of the former `.1`–`.22` range, remains insufficient.

---

## 11. Dependency-ordered bridge

### T0 — Establish authority, contracts, red oracles, and decisions

1. Implement canonical verifier/proof-capsule machinery `.5` while the product
   is still red; it must not depend on already-green product evidence.
2. Freeze determinism `.1`, create the source-attested pre-fix oracle `.10`,
   harden test-oracle integrity `.17`, and bind hermetic inputs `.18`.
3. Resolve the external personalized-PageRank path `.15`: upstream capability
   or explicit disabled/degraded influence.
4. Two-human scope `.8` was amended by the user on 2026-09-17 to two independent
   tailnet hosts; keep documentation and evidence identity aligned.
5. Record the performance branch in `.6`: reproduce each stable claim or
   remove/narrow it; measurement happens after a candidate exists.

**Gate:** every later result can name exact source/binary/dependency authority,
the released-binary race has a red-or-green current-source oracle, and no
verification or scope decision is circularly blocked on final success.

### T1 — Fix source-of-truth, retrieval, durability, and security boundaries

1. Land immutable-generation/model admission `.2` and bounded lifecycle `.16`.
2. Complete `bd-3k1mg`, `bd-index-auto-freshness-m5kwf`, `bd-16imy`, and
   `bd-3h6bz`: every **eligible, positively admitted** native entity has a
   canonical document, truthful generation, and ADR-0085 typed hydration.
3. Complete stack conformance `.4` and relevance semantics `.11`.
4. Complete full durable recovery `.13`; keep derived indexes/cache rebuildable.
5. Enforce redaction/admission before index persistence, embedding, trace,
   proof, backup, or mesh egress; recheck live authorization/revision/security
   epoch within the pinned snapshot.

**Gate:** core code has no known partial-publication, local core-algorithm,
uncalibrated-confidence, stranded-rule/evidence, or lossy-recovery path.

### T2 — Prove the five jobs, quality, recovery, and eight North Stars

1. Run post-fix linearizability/determinism `.3`, retrieval-quality `.12`, and
   evolved-store recovery `.14` through adversarial oracle `.17`.
2. Complete public manual-memory, CASS, rule, and consolidation loops under
   `bd-16imy`, `bd-3h6bz`, and `bd-1oep7` with exact entity/content/provenance,
   audit, generation, retry, and why assertions.
3. Complete `bd-2mpct` and `bd-2mpct.1` only after Learn and Maintain behavior exists;
   all eight scenarios use public commands and no hand-seeded substitute.
4. Exercise cancellation, contention, offline semantic/CASS, stale graph,
   corrupt derived state, denied content, and harmful/helpful lifecycle paths.

**Gate:** all eight North Stars plus durability and quality pass; empty output,
abstention, OR assertions, ignored tripwires, and file presence cannot pass.

### T3 — Produce the functional green candidate, then measure it

1. Close current red contract/lib/doctor/security/platform prerequisites named
   by `.19` and run the canonical manifest on one clean immutable main SHA.
2. Produce and independently verify the content-addressed green candidate
   capsule `.19`; local `dsr` / `act` workflow execution (per `AGENTS.md`
   *Standing Policy: DSR Only — Never GitHub Actions*) and pinned RCH must agree.
3. Use that exact returned binary for `.6` on the claimed M3 host. Retain
   correctness digests with latency/resource samples, then generate or remove
   public rows according to the T0 decision.

**Gate:** a functionally green, source-attested candidate exists and every
remaining performance claim has reproducible evidence or has been demoted.

### T4 — Make claims truthful and stage a private release

1. Complete pre-release maturity/docs ledger `.9`: every stable claim closes
   its blocker or is demoted; one canonical agent journey remains.
2. Build the hermetic private draft/staging pipeline `.7` from the exact `.19`
   candidate and `.18` effective inputs.
3. Require the `.7` / `.27` artifact set from
   `docs/security/release-signing.md`: archives and SHA-256 sidecars,
   per-archive and aggregate `.minisig` signatures under the pinned epoch2
   Ed25519 key, installers, a signed asset manifest, signed build provenance,
   and per-target release probes. Staging must bind the exact git SHA,
   Cargo.lock digest, dependency inputs, target, and artifact digest; a
   signature alone is not proof of those build claims. No SBOM is claimed or
   generated. This is the next-release acceptance contract, not a claim that
   v0.19.0 already contains the missing metadata.
4. Verify native or explicitly emulated platform behavior and both installers'
   normal, strict-provenance, explicit opt-out, offline, missing-verifier,
   missing-signature, wrong-key, and tampered-artifact outcomes before any
   public mutation. Default installs fail closed; opting out of authentication
   retains checksum verification and cannot satisfy strict provenance.
5. Keep the release private on every failure; draft asset mismatch fails rather
   than clobbers.

**Gate:** the exact asset set and release copy are privately verified and no
credentialed publication has happened.

### T5 — Human publication, public audit, and closeout

1. `.20` records explicit human authorization for the exact candidate/tag and
   only then publishes the already verified draft and explicitly authorized
   channels.
2. `.21` performs the post-public read-only asset/channel/link/provenance audit
   and regenerates public evidence state.
3. `.22` checks every enumerated checklist row and dependency, runs the final
   cycle/closure/evidence audit, and is the sole Part III rollup.
4. Only after `.22` closes may Part III archive and this path become Part IV.

**Gate:** code, candidate capsule, public release, README/AGENTS/plans/ADRs,
matrix/coverage/CHANGELOG, release page, and Beads describe one coherent state.

---

## 12. Required proof matrix

| Proof | Required assertions |
| --- | --- |
| Source/binary authority | Clean immutable main tree; exact sibling/dependency/toolchain/target/features; candidate binary hash and `ee version` provenance; installed historical evidence never masquerades as current-source proof. |
| Serial determinism | At least 100 identical fresh-process requests pin the same source snapshot, backend/model identity, ordered result IDs/scores, admitted items, provenance, and pack hash. |
| Concurrent linearizability | Multi-process reads/writes/crashes map wholly to one committed DB/index/model/security snapshot; no missing/partial generation, stale fence publication, or mixed-epoch recovery. |
| Retrieval calibration/quality | Raw source score and kind remain truthful; calibration identity or unknown posture; distinct BM25 values do not saturate; distractors fail admission; MRR/nDCG/precision/false-admission/abstention gates pass. |
| CASS closed loop | Import unique positively screened phrase → emitted jobs only → search exact `EvidenceId` → ADR-0085 typed admission or exact denial → pack/why/replay/outcome preserve redacted session/span provenance; no synthetic memory. |
| Rule closed loop | Curate/apply unique rule → emitted jobs only → search exact rule → pack correct procedural section → why resolves source memories/evidence. |
| Maintain closed loop | Duplicates → dry-run no mutation → candidate → validate/apply → lineage/audit → emitted jobs → one retrieval result → idempotent retry. |
| Data durability and upgrade recovery | Evolved historical store → non-mutating dry-run → atomic backup → tamper verification → isolated restore/migrate → derived rebuild → identical durable inventory, audit/trust/provenance, and continued five-job behavior. |
| Privacy/trust boundary | Denied/secret/path-bearing content is absent from index staging/retained generations, model input, result/pack ledgers, stderr/logs, proof/support artifacts, backups/restores, and mesh egress. |
| Harmful/helpful lifecycle | Outcome → audited confidence/decay/demotion/inversion decision → later search/pack behavior; no silent or target-type-confused mutation. |
| North Stars | All eight §4 command sequences, exact good-output fields, and exact success signals; no hand-seeded substitute for CASS/rule flow. |
| Oracle integrity | Mutation/kill-switch proof makes each release scenario fail when its required behavior is broken; empty/OR/ignored/file-presence/degraded alternatives cannot pass. |
| Test inventory | Exact test IDs appear once across shards; zero/omitted/duplicate/filtered/ignored counts and all retries are explicit. |
| Verification truth | Required stage cannot be skipped, tracked-red, infra-failed, timed out, cancelled, OOM-killed, bypassed, or run against another binary and still yield overall pass. |
| Stack conformance | Pack graph influence comes through FrankenNetworkX; retrieval/scoring comes through Frankensearch; no exported custom BM25/PPR core substitute remains; version identity is exact. |
| Hermetic inputs | Effective ee/sibling trees, locks/config/toolchain/linker/SDK/features/tools/actions/containers/advisories are pinned and provenance-bound; clean-cache rebuild matches. |
| Candidate capsule | Tamper-detecting `ee.release_candidate_proof.v1` binds all identities, stage/test inventory, attempts, results, binaries, performance, and CI/RCH evidence. |
| Native packaged behavior | Every advertised archive runs on its native target or is labeled compile/emulated; packaged walking skeleton, model claim, glibc/musl, Windows stdout, macOS targets, and installer modes pass before publish. |
| Performance and first-agent journey | Correct-output raw samples + sufficient count + host/power/thermal/workload/source identity + variance/RSS/disk/backlog; stable core journey meets declared SLO without daemon or claim is demoted. |
| Documentation preflight | Executed snippets/schema selectors, explicit maturity, one primary journey, no contradictions/historical proof theater/ownerless promise, generated release copy. |
| Post-public audit | Exact tag/checks/assets/hashes/signatures/provenance/manifest/install/channel/link state (no SBOM claimed or produced) matches the candidate and generated public docs. |

Every E2E emits structured `ee.test_event.v1` logs, preserves stdout/stderr
separation, uses no mocks where the acceptance is a live integration, and runs
Cargo only through the repository RCH wrapper on this Mac.

Safe deterministic failpoints are permitted for crash/partial-write testing;
"no mocks" means the real FrankenSQLite, Frankensearch, filesystem publication,
and public binary paths remain in use. Proof output goes to an unpredictable,
owner-only, redaction-aware, content-addressed sink.

---

## 13. Architecture and product invariants for implementation

### 13.1 Immutable derived-state publication

- Derived index generations are immutable and content-addressed. Tier files and
  manifests are durable before one atomic SQLModel/FrankenSQLite pointer commit.
- Readers pin DB, generation, model, config, authorization, and security epoch
  before retrieval and hold the generation lease through hydration and hashing.
- Publisher fencing prevents a paused/stolen owner from publishing. GC never
  reclaims a leased or currently eligible generation.
- Recovery never prefers a structurally complete but privacy-stale generation.
- Model admission is cross-process and resource-bounded for the whole semantic
  operation; core CLI correctness never depends on a daemon.

### 13.2 Score semantics and library ownership

- Raw backend scores remain raw and source-typed. A number is called relevance
  or confidence only with a named valid calibration artifact.
- Unknown calibration produces unknown/abstaining quality, not synthetic `1.0`.
- Frankensearch owns lexical/vector/fusion/rerank/calibration math.
  FrankenNetworkX owns core graph metrics. EE owns policy, eligibility, packing,
  provenance, and rendering, but does not recreate dependency algorithms.

### 13.3 Typed CASS/rule admission

ADR 0085 is controlling: `MemoryId`, `RuleId`, and `EvidenceId` remain distinct
pack identities. A safe undistilled span or sourceless advisory rule may enter a
typed pack after live fail-closed admission. Search metadata is never
authorization. Instruction-like, secret-bearing, stale-revision, malformed,
scope-mismatched, unscreened, or wrong-workspace evidence is denied. Curated
memory/rule remains the preferred durable interpretation; no synthetic memory
is invented merely to satisfy a pack schema.

### 13.4 Durable versus rebuildable state

FrankenSQLite/SQLModel is the source of truth. Backup must enumerate and round
trip every durable five-job table and audit/provenance ledger. Search indexes,
embeddings, graph snapshots, and caches are derived and are either omitted or
verified as optional accelerators, then rebuildable. Persistent-data migration
is a durability obligation, not an obsolete public-API compatibility shim.

### 13.5 Verification and release authority

- Building a verifier is different from proving a candidate green.
- Historical/released-binary evidence is different from a current source-
  attested candidate.
- Private staging is different from credentialed publication.
- An open publication bead is not authorization. `.20` requires explicit human
  approval for the exact candidate/tag before any external mutation.
- Post-public audit is independent evidence, not release-job self-attestation.

---

## 14. Complexity, risk, and sequencing rationale

| Workstream | Complexity | Primary risk if rushed | Risk control |
| --- | --- | --- | --- |
| Snapshot/determinism/index/model (`.1`–`.3`, `.10`, `.16`) | Very high | Mixed-generation reads, privacy rollback, memory/disk herd | Immutable generations, SQL pointer, leases/fences, linearizability and resource proofs |
| Franken-stack/relevance (`.4`, `.11`, `.12`, `.15`, `.18`) | High + upstream | A second algorithm or fake confidence survives under a new name | Upstream dependency boundary, call-site/type enforcement, calibrated/unknown score contract |
| Typed CASS/rule and Maintain (existing P0/P1 work) | Very high | Trust laundering, invented identity, false closed loop | ADR 0085 live admission, exact entity/provenance, adversarial public E2Es |
| Backup/recovery (`.13`, `.14`) | Very high | Silent durable-history loss or mutating dry-run | Table inventory, consistent snapshot, atomic create, side-path restore, evolved-store comparison |
| Verification/oracles (`.5`, `.17`, `.19`) | High | Green theater from skips, wrong binary, empty output, incomplete shards | Declarative manifest, mutation tests, exact inventory, immutable proof capsule |
| Performance (`.6`) | Medium-high | Fast incorrect output or irreproducible marketing number | Correctness digests, source-attested local driver, reproduce-or-remove decision |
| Release/docs (`.7`–`.9`, `.18`, `.20`, `.21`) | High + external | Public broken/misrepresented release or unauthorized channel mutation | Hermetic private staging, maturity preflight, explicit human publish, independent audit |
| Mesh criterion (`.8`) | Low code / external | Endless blocker or dishonest retroactive closure | Early literal proof-or-amend decision with approver and residual risk |

The dependency graph intentionally front-loads decisions, contracts, and red
oracles; then implementation; then behavioral proof; then green convergence;
then performance/docs/private staging; and only finally human publication. This
is the shortest honest critical path because it avoids building tests after a
fix, blocking verifier construction on already-green tests, or publishing
before the copy/assets they advertise are verified.

---

## 15. Part III final close criteria

The bridge may archive only when all of the following are simultaneously true:

- The two-human criterion is satisfied or explicitly amended with a recorded
  product decision and an owned post-v1 follow-up if still promised.
- `bd-3k1mg`, `bd-16imy`, and `bd-3h6bz` are behaviorally closed.
- Every mandatory child in the current evidence ledger, including later
  implementation/proof additions, is closed with its required artifacts and
  is reachable through blocking edges from `.22`, the final rollup. Parent-child
  edges and a historical `.1`–`.22` numeric range are insufficient. Publication `.20` closes only
  after exact written human authorization if publication remains in scope.
- `bd-2mpct` and `bd-2mpct.1` prove all eight exact North Stars and no ignored core-loop
  tripwire remains.
- `bd-1oep7` proves the public Maintain loop.
- One evolved real store backs up, verifies, restores to an isolated side path,
  migrates, rebuilds, and resumes all five jobs without durable-state loss.
- Lexical, semantic, hybrid, reranked, and degraded relevance/quality fields
  remain truthful; irrelevant distractors do not become maximal relevance.
- CASS evidence follows ADR 0085 live admission and privacy policy end to end.
- The documented primary first-agent journey works within its declared latency
  posture without requiring a daemon.
- The real-corpus gate (`.50`) runs in ENFORCE mode on the candidate and is
  green for UTR, TTFUC, PAP, FAR, WCS, bounded retention and the hook budget on
  the real-shape oracle corpus (`.43`). Clean-fixture proofs alone are
  insufficient (2026-10-01).
- One immutable current SHA is green for format, clippy `-D warnings`, complete
  required tests, exact North Stars, representative E2Es, dependency audit,
  and the canonical readiness manifest.
- Local `dsr` / `act` workflow verification (under `AGENTS.md` *Standing Policy:
  DSR Only — Never GitHub Actions*; hosted GitHub Actions is permanently
  prohibited as of `3b79854c9`, 2026-11-01) and the `dsr` release dry-run agree
  with that same pinned-RCH verdict (`.72`).
- README performance/release/Windows/Homebrew/crates.io/mesh claims match
  retained evidence.
- Active Beads have no dependency cycles and every remaining vision promise
  in the enumerated §8 checklist has an active owner, maturity demotion, or an
  explicit approved non-goal decision. Unrelated experimental tracker history
  is not silently promoted into the close gate.

Bead-count percentage, file presence, command registration, an abstention
sentinel, a scheduled CI success with substantive jobs skipped, or a remote
run that timed out/OOMed is not sufficient closure evidence.

---

## 16. 2026-10-01 reality check: real-data re-baseline

**Verdict.** On the small, clean data its own tests use, `ee` now works. Use
the shipped `v0.16.0` binary on real Claude Code transcripts, though, and two
of its five jobs break down. Ingest (CASS) and Learn produce mostly noise and
slow down sharply with corpus size. Retrieve and Pack slow down too, and Pack
fills the token budget with JSON scaffolding. Main is red again, and no single
gate can say otherwise.

That is a different failure shape from every earlier pass. The 2026-09-04 gaps
in concurrency determinism, backup coverage and `ask` usefulness are closed in
the shipped binary. The failures the swarm cannot see are the ones that only
show up on real-shaped data at realistic scale. Every committed acceptance
fixture is clean, synthetic, and small.

### 16.1 Evidence authority

| Item | Value |
| --- | --- |
| Source HEAD | `552f7ba4f` (2026-10-01 20:38Z), package `0.16.0`, 243 commits after `v0.16.0` |
| Shipped binary | public `v0.16.0` `ee-aarch64-apple-darwin.tar.xz`, SHA-256 verified against its published `.sha256`; `ee version --json` attests clean `b445401ac`, release profile, `aarch64-apple-darwin` |
| Probe isolation | Private `XDG_*` roots under the gitignored `.ntm/reality-check-2026-10-01/`. The pinned Model2Vec model came from the local cache, with `EE_EMBED_DOWNLOAD=off`. The real CASS corpus was used through an explicit `EE_CASS_BINARY` opt-in. |
| Hosted CI | `CI`, `Release` and `macOS EE Artifact` have been `disabled_manually` since 2026-08-27. `CI Static` now also runs `clippy --all-targets -D warnings`, `cargo xwin check` for `x86_64-pc-windows-msvc`, and cargo-deny. It was last green on `b979c1777` (2026-09-29) and has been red from 2026-09-30 through `552f7ba4f`. |
| Distribution | GitHub `v0.16.0`: 6 native targets plus checksums, installers, and `release-probe-aarch64-apple-darwin.json` (12 checks, `verdict: pass`). crates.io `eidetic-engine` 0.16.0. Homebrew formula 0.16.0, whose SHA matches the release asset. Unsigned: no Sigstore, SLSA, or `ee-v0.16.0-manifest.json` asset, although AGENTS.md lists the manifest as expected. |
| Tracker | 4,767 records: 268 open, 46 `blocked`, 2 in progress, 3 deferred. 261 records closed since 2026-09-17. Bridge epic children: 15 closed, 25 open, 2 blocked. |
| Velocity | 2,754 commits on main since 2026-09-04. Since 2026-09-17, 1,385 were not tracker syncs, and their top scopes are `ask` 79, `backup` 78, `search` 70, `e2e` 48, `pack` 41, `doctor` 41. |

Static gates at HEAD all pass locally:
- vision coverage: 142 surfaces, 135 behaviorally exercised, 0% gap
- closure lint
- contract-drift radar: 601 fixture codes, 0 violations
- bridge staleness, which now names Part III correctly

They still prove presence, not behavior.

### 16.2 What works in the shipped binary

Black-box on `v0.16.0`, each with retained JSON under `probe/out/`:

1. **Walking skeleton.** `init → remember ×8 → search → pack → why → pack
   replay → outcome → ask` works. Provenance, trust, and selection reasons are
   present, and `why` resolves the persisted pack selection.
2. **Determinism and concurrency (closes the `0.14.x` failure).**
   - 8 concurrent identical searches: one result order and `rrf_fused` throughout.
   - 6 concurrent read-only packs: one hash, equal to the serial hash.
   - 6 packs and 4 searches racing one `remember`: all report one coherent
     snapshot with a truthful `search_index_stale`.
   - Serial reruns are byte-stable.
3. **Backup and recovery.** `recoveryInventory` reports
   `schemaCoverageComplete=true`, `uncoveredRequiredTableCount=0`. Verify
   passes, side-path restore completes (6.6 s), and the restored store selects
   the identical pack items. The component digests differ only in request,
   rendered-text and degraded, which are legitimate path and index-freshness
   differences.
4. **`ask`.**
   - A direct hit is answered with the exact memory span cited (confidence 0.68).
   - An unrelated question abstains (`no_confident_answer`).
   - A native rule is cited by `RuleId`.
5. **Honest posture.**
   - A distractor query is flagged `weak_query_recall`.
   - `status`, `index status` and `doctor` agree.
   - A stale model receipt is named, with a working repair (`ee model fetch`
     re-minted it, and `status` dropped from 0.49 s to 0.17 s).
6. **Distribution.** GitHub, crates.io and Homebrew agree at 0.16.0, and the
   binary self-attests its commit.

### 16.3 What does not work: new failures found on real data

| # | Finding (measured) | Status | Owner |
| --- | --- | --- | --- |
| R1 | **CASS is refused by default.** `cass` at `~/.local/bin/cass` (its standard install path) is outside ee's auto-trust allowlist, which holds only `/usr/local/bin`, `/usr/bin` and `/opt/homebrew/bin` (`src/cass/client.rs:233`). README Quick Start step 2 therefore fails with `cass_unavailable`. README never mentions `EE_CASS_BINARY`, which works. The documented `[cass].binary` config opt-in is dead code: config parses it (`src/config/merge.rs:52`), but `ee import cass`, `status` and output discovery all call `discover_import_binary(None)` (`src/cli/mod.rs:24270`, `src/core/status.rs:1386`, `src/output/mod.rs:10038`). The security rationale (EE-3qgw) is sound; the onboarding is not. | NOT WORKING (first run) | NO_BEAD at audit → `.44` |
| R2 | **Evidence is raw transcript JSONL.** Every Claude Code span is the verbatim `cass view` line, envelope included: `{"parentUuid":…,"isSidechain":…,"promptId":…,"message":{…}}`. This is by design (`src/cass/ingestion.rs:5-7`). Search shows it, and a 3,000-token pack spent 2,949 tokens on six such lines, about 35% of them scaffolding characters. A role and text extractor exists (`curate_session_arc_text.rs:18`), but only session-arc curation uses it. | WRONG_APPROACH (usefulness) | NO_BEAD at audit → `.45` (+ `.59` cards) |
| R3 | **Learn from sessions produces junk.** `ee review session <id> --propose` on a real session returned 10 candidates. Six read "For \`formatting\` work, follow the evidence-backed procedure shown in this session: {\"parentUuid\":…" at confidence 0.85. `review_candidate_content` takes the first 180 characters of two raw excerpts, which is all metadata. `review_candidate_confidence` is `0.45 + 0.08 × span_count` (`src/core/curate.rs:4111-4150`). Its unit test uses the clean excerpt "Run golden tests / Keep JSON stable". The other four candidates came from the existing session-arc proposer (`curate_session_arc*.rs`). It projects text, but it read "bridge suite passed … (21 passed, 0 failed …)" as a failure and proposed the generic "use the observed repair for this failure". | WRONG_APPROACH (Learn job) | NO_BEAD at audit → `.46` (quality across both proposers; `bd-2vq2z.9` keeps the linked-pair schema) |
| R4 | **Retrieval scale cliff.** Importing 3 sessions (4,919 spans: 970 admitted, 3,949 quarantined) took `search` from 1.25 s to **11.1 ± 0.35 s**, `pack` to 8.7 ± 0.7 s and `status` to 3.0 s, all CPU-bound. A warm daemon does not help (pack 9.4 s, search 13.3 s). The cause: each search runs the full evidence admission scan three times (pre-read reconcile, search status, model lifecycle). Each scan reruns classification, hashing, JSON parses and screening on every row, quarantined rows included (`index.rs:8656`, `db/mod.rs:15470-15580`). Evidence hits are then hydrated with two point queries each (`search.rs:13733-13763`). HEAD raised that pool from 10 to 100 (`search.rs:9496`), so unreleased source may be worse. No benchmark seeds evidence spans. README's table (38 ms search on 120k docs) is about 300× off. | REGRESSED at realistic scale | root cause NO_BEAD at audit → `.64` (hotfix slice) + `.47` |
| R5 | **Retained index generations never reclaimed.** Every publication, including each `remember`, keeps a full index copy (`index.previous.NNN`); the probe store had 12 after 12 writes. `allocate_retained_index_dir` gives up after 1,000 (`index.rs:5540-5556`), after which every publication fails. `ee index vacuum` only previews. Disk use grows as writes × index size. | LATENT HARD FAILURE | `.42` (P0); `.16` now depends on it |
| R6 | **Main is red now on four `CI Static` steps at `552f7ba4f`.** (a) Module reachability: `src/pack/facility_cache_budget_tests.rs` (11 `#[test]`, added in `fe4c6c7cc`) is declared by no `mod` and cannot compile against HEAD. It calls `with_byte_limit`, `dense_cell_count` and `fallback_signatures`, which exist only inside the `facility-cache-budget-20260930.yml` delivery patch. (b) `cargo fmt --check` fails on 5 files (`ask_candidate_saturation.rs`, `backup_evidence_export.rs`, `backup_evidence_metadata.rs`, `recall_admission.rs`, `pack/binary_validation.rs`). (c) The include!-only format gate fails too. (d) `clippy --all-targets -D warnings` fails on a duplicated `#[test]` at `src/graph/skyline.rs:746` (from `552f7ba4f`). CI Static was last green on `b979c1777` (2026-09-29). | REGRESSED (main) | NO_BEAD at audit → `.41`; class guard `.58`; lane analysis `bd-fy92m` |
| R7 | **Native rules cannot be packed.** A sourceless `ee rule add` rule is the top search hit and is cited by `ask`, but `pack` drops it (`context_rule_hit_unhydrated`, `context.rs:13588`). ADR 0085 slice c (`ee.pack.v3` typed `RuleId` items) has not landed; `PackEntityRef` is "deliberately not wired" (`src/pack/mod.rs:1200`). `ee why rule_<id>` fails in `v0.16.0` but is fixed on main (`1f7d8df78`). `ee why-not` rejects rule ids at HEAD. | PARTIAL | `bd-vp087` (P1) |
| R8 | **Verification is fragmented and partly untestable.** There are 80 per-feature workflows. 44 publish to main (`contents: write` or `git push`), and 38 apply patches or assert blob hashes at runtime. Most of their latest runs are red, and the tested tree is often not a main tree. The proof capsule emitter never populates (`manifestHash: None`). There is no list of required test IDs; `verify-budget.toml` lists 119 stages, not tests. | PARTIAL / proof hole | `bd-fy92m` (P0), `.5`, `.19` |
| R9 | **Pack admits off-topic memories when the budget allows.** "prepare release" packed all 9 memories, including "The office espresso machine needs descaling" (relevance 0.47, floor 0). An unrelated search returned 9/9 hits, correctly flagged `weak`. | PARTIAL | `.11`, `.12` |
| R10 | **Stack boundary.** Local ACL-push PPR still runs in production through `ee graph suggest-links` (`src/cli/mod.rs:36410`); production pack PPR correctly degrades. FrankenNetworkX 0.3.0 still has no personalization. Local cosine ranks semantic spans in `ask` (`src/core/ask_semantic.rs:262-279`), and causal ancestry uses a local BFS (`src/graph/causal.rs:401`). | PARTIAL | `.4`, `.15` |
| R11 | **Ingest throughput.** `ee import cass --limit 3` took 54 s, about 18 s per session. README claims 4.1 s p50 for `--limit 50`. | NOT MEETING CLAIM | NO_BEAD at audit → `.48` |
| R12 | **Small truth defects.** `ee eval list` exits 2 outside the ee repo (`Fixture directory does not exist: tests/fixtures/eval`). `graph_feature_disabled` is still emitted for the `graph.feature.hits_profiles.enabled=false` config case. 414 empty `.potion-multilingual-128M-download-*` staging dirs have leaked into the model root. `pack_assembly_elapsed_over_budget` fires on every pack because model load counts as assembly time. `review_stopword`/kind detection use substring heuristics. The over-broad instruction-risk phrase `curl` (Medium) quarantines any span containing "curl" (`policy/mod.rs:1533-1538`). | MINOR / PARTIAL | NO_BEAD at audit → `.49` (curl), `.52`–`.56` |
| R13 | **Every write rebuilds the whole index (regression).** Incremental intake shipped in June (`bd-d67os.6`, `.7`, closed 2026-06-18, ADR 0078). On 2026-08-06, `a968f7f44`/`a7b486d63` made the incremental apply paths `#[cfg(test)]` (`src/core/index.rs:3220-3300`) when cancellation-safe staged publication landed. Production now labels single writes `single_document_as_full_rebuild` (`index.rs:3988`). Measured on v0.16.0: `remember` costs 1.7–2.6 s on 10 memories but 6.5–6.8 s on 983 indexed documents, and each write adds a full retained copy (R5). Write cost and disk growth are both O(corpus). Frankensearch supports incremental upsert and soft-delete on both tiers, so this is an ee wiring choice. | REGRESSED (closed bead, lost property) | NO_BEAD at audit → `.57` |
| R14 | **About 1.1 s Model2Vec cold start in every process.** A JSON trace of one search shows a 1.17 s gap between "model verification receipt accepted" and "Model2Vec model loaded". Every search, pack, ask and remember process pays it (the receipt only skips re-hashing). Harnesses call `ee` many times per session, so this is the floor of every interaction. Static embeddings are a lookup table, so an mmap'd vocabulary plus a pre-compiled tokenizer cache should load in tens of milliseconds. The fix belongs upstream in Frankensearch. | NOT MEETING CLAIM | NO_BEAD at audit → `.61` (upstream) |

Fixed per-command cost is unchanged in kind. `remember` takes 1.7–2.6 s, because it loads the model and publishes a full index generation synchronously. `init` takes 2.1 s, and search/pack about 1.25 s on 10 memories, of which about 1.1 s is model load. This remains `.6`, `.26` and `bd-search-warm-latency-0bh05`.

### 16.4 Answers to the five reality-check questions

1. **Working now:** everything in §16.2. Concurrent determinism, complete
   small-store recovery, cited `ask`, and coherent posture were all `PARTIAL`
   or `UNPROVEN` on 2026-09-04.
2. **Not working:** R1–R14. The decisive ones are R2, R3 and R4. Together they
   mean a user who follows the README's headline flow ("mines your existing
   cass corpus") gets a slow store that packs JSON scaffolding and proposes
   nonsense rules.
3. **Blocking:**
   - **No real-shape oracle.** Every acceptance fixture is clean and small, so
     nothing executes the product on the data it exists for.
   - **No canonical proof of main.** Full CI has been off for five weeks, and
     delivery workflows publish trees that differ from what they tested. As a
     result, main can be red (R6) while 80 workflows run.
   - **Effort concentrated on hardening already-working paths.** Since 09-17,
     backup has had 78 commits and ask 79, while first contact with real data
     was never measured.
4. **Would closing every open bead close the gap? No.**
   - R1, R2, R3, R6, R11, R13 (a regression behind closed `bd-d67os.6`/`.7`), R14 and most of R12 had no owner.
   - R4's root cause and R5's severity were not owned. They are now `.64`/`.47` and `.42`.
   - §8 row 4 ("CASS … WORKING") and row 9 rest on clean-fixture proofs, so
     the checklist itself overstated the state.
5. **Vision goals with no bead:**
   - Useful CASS mining at realistic scale (README *What You Get*, *CASS
     Integration*; COMPREHENSIVE_PLAN §15; North Stars 1, 3, 4 and 7, which
     need imported-session content an agent can read).
   - Learn that yields reviewable rules from real sessions (Five Core Jobs #4;
     North Stars 3 and 7).
   - Interactive latency once CASS history is imported (README *Quick Example*:
     "fast enough to use before ordinary agent work").
   - Bounded disk growth under ordinary writes (Product Principles: derived
     assets are rebuildable and bounded).

### 16.5 Product thesis and outcome metrics

`ee` exists to put the right prior experience in front of an agent, within a
token budget, quickly enough that the agent asks for it every time. Every Track R
item is judged by five outcome metrics. Each is measured black-box by the
real-corpus gate (`.50`) on the real-shape oracle corpus (`.43`), and, when
opted in, on the developer's own corpus:

| Metric | Definition | v0.16.0 measured | Target |
| --- | --- | --- | --- |
| **UTR** useful-token ratio | Pack tokens that are human-meaningful content (not envelope keys, ids or JSON escapes) ÷ pack tokens | about 0.65 on CASS evidence (35% scaffolding) | ≥ 0.95 |
| **TTFUC** time to first useful context | Wall time for one cold `ee pack` on a store holding the oracle's 5k-span variant | 8.7 s at 4.9k spans | ≤ 2 s cold, ≤ 0.4 s warm |
| **PAP** proposal acceptance precision | Judged-acceptable `review session --propose` candidates ÷ all candidates | 0/10 on one real session | ≥ 0.7 with recall ≥ 0.7 |
| **FAR** false-admission rate | Judged distractors admitted into packs ÷ packed items | 1/9 (espresso) on a 10-memory store; uncalibrated | ≤ 0.05 at the calibrated floor |
| **WCS** write-cost scaling | Slope of log(remember wall) against log(corpus docs) over {1k, 5k, 50k} | O(corpus): 2.0 s → 6.6 s for 10 → 983 docs | slope ≤ 0.15 (near-constant) |

Two invariants follow. They are encoded as tests, so the swarm cannot regress
them silently:
- **I-1 (no read-path re-screening).** Interactive read commands never re-run
  content screening or classification. Admission is decided once per row per
  policy epoch, at write time.
- **I-2 (scale invariance).** For every read command, statement count and rows
  scanned grow at most logarithmically with corpus size. A harness runs each
  read command at 1k, 5k and 50k documents and fails if the log-log slope of
  statements executed exceeds 0.2.

### 16.6 Bridge delta: Track S (stability), Track R (real data), Track T (truth)

These are new children of `bd-reality-core-convergence-1azkt`. Existing owners
keep their scope, and every new P0–P2 child is graph-reachable from `.22`.

**Track S — make main and its proof trustworthy.**
- **S1 `.41` (P0, R6).** Main green on every `CI Static` step:
  - land the facility-cache companion source, or allowlist the file with a reason;
  - fix the formatting drift and the duplicate `#[test]`;
  - add a guard against test files that depend on unlanded delivery-patch symbols.
- **S2 `.42` (P0, R5).** Bounded retained generations:
  - keep the newest K plus every leased generation, garbage-collecting on publish;
  - audited `index vacuum --apply`;
  - one-time migration cleanup;
  - a library-level 1,100-publication test, a 60-write black-box E2E, and a seeded-999 cap-recovery E2E.
- **S3 `.57` (P0, R13).** Restore incremental intake inside the cancellation-safe
  publication model. Build the staged generation as the previous generation plus
  a delta: copy-on-write or hard-linked immutable segment files, Frankensearch
  `VectorIndex::append`/`soft_delete` and `TantivyIndex::index_document`/
  `delete_document` on the staged copy, then validate and publish atomically as
  today. Periodic full rebuild becomes `compact`/`vacuum` maintenance.
  Acceptance: WCS slope ≤ 0.15. Cancellation leaves no partial active
  generation (reuse the existing cancellation tests). Each single-write
  generation's retained delta costs O(delta) bytes, not O(index). Byte-identical
  search results versus a full rebuild of the same corpus on the oracle.

- **S4 `.58` (P0, R8; needs an orchestrator/human decision).** `.5` already
  owns the declarative manifest, exact test inventory and shards, and the
  capsule skeleton. `.58` adds three things:
  1. A test-file inventory drift check in `CI Static`, so a test file
     unreachable from any cargo target reds the one hosted gate that executes.
  2. Per-feature workflows turned into `.5` manifest-shard runners on exact
     main SHAs, with no runtime patching.
  3. A recorded orchestrator or human decision on retiring the 44
     source-publishing workflows; only after that decision are the push steps
     removed.

  `bd-fy92m` keeps the delivery-lane analysis.

**Track R — the five jobs on real data.**
- **R-oracle `.43` (P0).** A real-shape corpus. Schema-faithful, authored
  Claude Code and Codex transcripts with failure→fix arcs, rules, decisions,
  noise, secrets and injection bait. Plus a scale generator (5k/50k/500k) and
  judgments (retrieval, proposals, admission). This is the oracle for all of
  Track R.
- **R-trust `.44` (P1, R1).** Wire the dead `[cass].binary` override into every
  discovery site, with hash-pinned explicit trust, a doctor check, a structured
  `recovery[]` and README coverage. EE-3qgw is preserved.
- **R-project `.45` (P0, R2).** A typed transcript projection, so search, pack,
  ask and learn use role, text and tool fields, not envelopes. Also change the
  *retrieval unit*. One JSONL line (`#L553-553`) is a fragment, so index at
  turn level (user ask plus assistant answer) with exact line-range
  provenance and a projected text budget. Tool calls and results contribute only
  structured metadata (tool name, exit status, shell-parsed redacted command)
  under the derivation policy in §16.6a.
- **R-learn `.46` (P0, R3).** Proposal quality across both existing proposers.
  - The topic-template proposer must stop emitting raw excerpts.
  - The session-arc proposer must stop reading "0 failed" as a failure and must state the actual repair.
  - Confidence comes from corroboration, with abstention and dedup.
  - There is one arc detector, improved in place in `curate_session_arc_sequence.rs`.
  - `bd-2vq2z.9` keeps the linked-pair schema.
- **R-cards `.59` (P1).** Derived **incident cards**: symptom, failed attempt, fix, verifying command, with exact spans, in about 60–120 tokens. They are packable as a typed evidence entity, need an ADR amendment, and depend on `bd-vp087`'s typed pack identity. They serve North Stars 1, 3 and 4 directly.
- **R-fingerprint `.60` (P1).** Feed CASS failure arcs into the existing
  error-fingerprint store (`src/core/error_recall.rs` canonicalizers,
  `src/core/error_diagnosis.rs::record_error_fingerprint`, V072
  `error_fingerprints`) with repair links to the arc's fix spans or incident
  card. Today the store is populated only by a manual
  `ee diagnose-error --record`. After this, `ee diagnose-error "<log>"` and
  `ee pack --error-log "<log>"` recall how the same `(tool, canonical_code)`
  failure was fixed in prior sessions, with exact provenance. North Star 3
  becomes automatic: the repeated CI failure is recognised by its canonical
  code, not by fuzzy text.
- **R-scale hotfix `.64` (P0).** One admission scan per command, cheap rejects first, batch hydration. No contract change, so it is eligible for 0.16.1.
- **R-scale `.47` (P0, R4; extends `.64`).** Materialized admission verdicts
  (I-1) via a migration that preserves the admitted set exactly, a policy epoch, evidence benchmarks, and the I-2
  harness.
- **R-coldstart `.61` (P1, R14, upstream).** Frankensearch Model2Vec cold load ≤
  150 ms on an M-class Mac: mmap the safetensors embedding table, cache a
  compiled tokenizer artifact beside the verified receipt, and keep verification
  semantics intact. Consume it in ee through the sibling-crate release flow.
  Acceptance: a `remember`/`search` cold-process floor (model portion) ≤ 0.2 s,
  measured black-box.
- **R-ingest `.48` (P1, R11).** Profile first, then batch, aiming for ≥ 5×
  throughput. Re-measure README import claims.
- **R-admit `.49` (P1).** Contextual instruction-risk patterns, measured
  false-positive ≤ 5% and false-negative 0% on the oracle's bait set.
- **Probe scaffold `.63` (P0).** The gate's script in REPORT mode, built first so every Track R bead shows its before/after numbers. It records the v0.16.0 baselines.
- **R-gate `.50` (P0).** A black-box real-corpus gate (trust → import → index →
  retrieve → pack → learn → recover → retention) that computes UTR, TTFUC, PAP,
  FAR and WCS. It flips each metric from REPORT to ENFORCE as the metric's owner
  closes. It owns ONE new `verify.sh` "Real-Data Suite" stage, which needs a
  budget ruling because `verify-budget.toml` has no headroom, plus the
  `release-probe` checks.
- **R-dogfood `.62` (P1).** Continuous own-corpus mode. A scheduled local job on
  the developer machine runs the R-gate scenario against the swarm's own CASS
  history using the current candidate binary. It posts a redacted metrics
  summary (counts, latencies, metric values, hashes, never content) as a
  comment on the bridge epic. The swarm's own installed `ee` is still 0.14.2.
  The product's heaviest real user is the swarm, and it is not using the
  product.

**Track T — truth and small defects.**
- **T1 `.51` (P1).** README and AGENTS truth after the fixes: CASS opt-in,
  measured performance, release assets, why/eval scope, Learn wording.
- **T2 `.52`–`.56` (P2/P3).** `why-not` typed ids; `eval list` outside the
  repo; the `graph_hits_profiles_disabled` code; leaked model staging plus a
  precise receipt-stale reason; `pack_assembly_elapsed_over_budget` measuring
  assembly only.

**Reclassify (proof-owed, not code-owed).**
- `.13`: complete small-store coverage in the shipped binary. Remaining is `.14`.
- `.35`: bridge staleness is now Part III-aware.

Both were commented with evidence on 2026-10-01.

### 16.6a Governance and reuse

**Derived incident cards are not memories.** AGENTS.md requires no silent
memory mutation, and curation is how an excerpt becomes durable memory. So
incident cards (R-learn) are **derived, rebuildable evidence entities**:
- they pack as a typed entity under ADR 0085's model (for example
  `entityKind: evidence_card`, its own id, a derivation version, and the exact
  source span ids);
- they are recomputed from admitted spans plus the extractor version, and
  dropped and rebuilt like indexes;
- they are never written as memory rows;
- they become durable only through `review session --propose → curate apply`.

This needs an ADR amendment (0085, or a new ADR) before implementation.
Cards inherit the most restrictive trust and redaction class of their source
spans, and never include text from a quarantined span.

**Derivation policy** (shared by `.45`, `.46`, `.59` and `.60`).

| Quarantine class | What it covers | May feed derivations? |
| --- | --- | --- |
| (A) Kind/role | tool_call, tool_result, metadata and system/developer records. Not indexable for retrieval; already secret-screened at ingest. | Yes, masked and structured only: arc features, shell-parsed redacted commands, Drain-masked error templates. Any derived text that enters search or pack must itself pass instruction-risk screening and redaction. |
| (B) Instruction-risk | Injection-like or medium/high instruction-risk content. | Never. |

**Reuse map (no second implementations).**

| Need | Existing machinery to reuse |
| --- | --- |
| Command-position and pipe-to-shell detection (R-admit) | `parse_shell_command_segments` in `src/core/preflight_guard.rs:2035`, so preflight and admission classify a command identically |
| Incident-card sentence selection under a token budget (R-learn) | pack's facility-location / `submodular` objective |
| Near-duplicate tool output and proposal dedup | `src/search/simhash.rs` (SimHash) |
| Independent-session corroboration (R-learn confidence) | `ee ask` session-aware corroboration grouping (`src/core/ask_candidate_diversity.rs`) |
| Failure-class recall (R-fingerprint) | `error_recall` canonicalizers + `error_fingerprints` store |
| Latency regression decisions (R-scale, R-coldstart, R-gate) | `ee perf compare` / `ee perf budget check` with `ee.perf.v1` artifacts |
| Release-level black-box checks (R-gate) | `release-probe-*.json` (`ee.release_probe.v1`) |
| Message text extraction (R-project) | `message_text` (`src/core/curate_session_arc_text.rs:18`), moved and generalized |

**Hook budget.** Managed SessionStart and pre-edit hooks are where TTFUC
matters most. After R-scale and R-coldstart, the hook path must meet its own
budget (cold ≤ 1 s, warm ≤ 0.3 s) on the 5k-span oracle variant, or degrade
to lexical-only memory recall within budget and say so in `degraded[]`.

### 16.6b Algorithmic spine (round 3)

Each method below was chosen because it gives a stated guarantee or complexity
bound the product needs, stays deterministic, and reuses existing machinery
where it can. None needs an LLM or a paid API.

| Problem | Method | Why this one | Owner | Proof |
| --- | --- | --- | --- | --- |
| Pack and search admit off-topic items (FAR) | **Conformal risk control / Learn-then-Test** (Angelopoulos et al. 2021–22). Choose the smallest admission threshold λ whose upper confidence bound (Hoeffding–Bentkus) on false-admission rate over calibration queries is ≤ α = 0.05 with probability ≥ 1−δ. Persist it as the `calibrationId` that search results already expose. | A finite-sample, distribution-free guarantee on exactly the quantity users feel. The 0.16.0 "heuristic_uncalibrated" label then becomes a real calibration. | `.11`, `.12` (calibration set: `.43` judgments) | Held-out oracle queries keep FAR ≤ α. A recalibration run is byte-reproducible. |
| No calibration yet (fresh store) | **Unsupervised per-query cutoff.** Largest normalized gap in the sorted relevance scores (elbow), or a 2-component mixture split, used only as an explicitly labelled fallback. | Stops "budget fills with tail" on small stores without pretending to be calibrated. | `.11` | On a 10-memory store, the espresso memory is excluded from "prepare release" and the fallback is labelled. |
| Find failure→fix arcs in a session | **PELT change-point detection** (Killick et al. 2012) over per-turn features: error-line density, non-zero exit, test-fail tokens, user-correction cues. BIC penalty. | Exact optimal segmentation, O(n) expected, deterministic. Better for byte-stable output than Bayesian online detection. | `.46` | Every scripted oracle arc boundary is recovered within ±1 turn. |
| Rule confidence that means corroboration | **Beta-Binomial lower bound with a session design effect.** Effective n = n/(1+(m−1)ρ) for m spans per session. Rank candidates by a one-sided **hypergeometric (Fisher) enrichment test**: is the action over-represented in success-terminated arcs versus failure-terminated ones? Apply **Benjamini–Hochberg FDR** at q = 0.1 across a run's candidates. | Span count is not evidence. This gives "the command that actually correlates with fixes", with false discoveries bounded across many candidates. | `.46` | Single-session confidence ≤ 0.6. Monotone in independent sessions. BH keeps planted noise candidates out at the stated q. |
| Incident card in about 100 tokens | **Budgeted submodular maximization**: facility location plus facet coverage (symptom / attempt / fix / verify) under a token knapsack, using cost-benefit greedy plus the best singleton (Lin & Bilmes 2011). | A provable (1−1/e)/2 approximation, and it reuses pack's `submodular` objective. | `.46` | Each card covers all four facets when present. Token budget is respected. Deterministic tie-breaks. |
| Canonical error classes from raw tool output | **Drain log-template mining** (He et al. 2017): fixed-depth parse tree that masks numbers, paths and hashes. Feeds the existing message-template layer of `error_recall`. | O(n), deterministic, and exactly the "message-template" key that ADR 0057's layered fingerprint already reserves. | R-fingerprint | The same rustc or cargo failure across 3 sessions maps to one template and one fingerprint. |
| Near-duplicate tool output and proposals | **MinHash LSH** with b = 10 bands × r = 10 rows (S-curve threshold ≈ 0.79 Jaccard) on top of SimHash for exact-ish dupes. | Bounded false-merge rate at a tunable threshold, and sublinear candidate generation. | `.45`, `.46` | Planted 0.85-similar duplicates collapse. 0.5-similar pairs do not. |
| Write cost O(corpus) and retained-copy bloat | **LSM-style delta generations.** A staged generation = hard-linked immutable base segments (Tantivy segments, FSVI main) + a small delta (Tantivy upsert, FSVI WAL append/soft-delete). Size-tiered compaction when the delta ratio exceeds a threshold. | O(delta) per write, amortized O(log N) merge. Retained generations share base inodes, so retention costs O(delta). This fixes R5's disk growth at the root and keeps the atomic exchange. | S3 (+ `.42`) | WCS slope ≤ 0.15. Retained bytes per write ≈ delta size. Results are byte-identical to a full rebuild. |
| Recovery breadth with bounded retention | **Exponential (grandfather-father-son) retention.** Keep generations at publication distances 1, 2, 4, 8, …, so O(log n) retained still covers long recovery windows. | Bounded disk with no loss of the snapshot-bounded recovery feature. | `.42` | Retained count stays ≤ ⌈log2 n⌉+K over 1,100 writes. |
| Statement count grows with corpus (I-2) | **Empirical complexity regression**: OLS slope of log(statements) and log(wall) against log(N) for N ∈ {1k, 5k, 50k}, with a bootstrap CI. Fail if the CI lower bound > 0.2. Statement count is the primary signal because it is deterministic. | Catches the whole class (any new full scan) rather than one instance. | `.47` | A planted per-search full scan fails the gate (negative control). |
| Perf regressions versus noise | **Mann–Whitney U + Hodges–Lehmann shift** with a minimum effect of 10%, a bootstrap CI on the p50 and p95 ratios, and SPRT to stop sampling early. | Honest regression calls on 10–30 noisy samples. | `.47`, R-coldstart, `.6` | A 2× synthetic slowdown is flagged. A same-binary rerun is not. |
| 1.1 s tokenizer and model load per process | **mmap'd embedding table + a minimal perfect hash** (for example PtrHash) over the 500k-token vocabulary, compiled once and cached beside the verified receipt. | O(1) lookups with near-zero load time, and no 18 MB JSON parse per process. | R-coldstart (Frankensearch) | Model portion of a cold `search` ≤ 0.2 s. Vectors are byte-identical to the current embedder. |
| Admission precision | **Asymmetric-cost operating point on a ROC** over interpretable structural features (shell-parse command position, pipe-to-shell, imperative mood, role). Fixed weights are frozen in code with a test. Hard constraint FNR = 0, minimize FPR. | Transparent, deterministic, and measured instead of guessed phrase lists. | `.49` | Oracle bait FPR ≤ 5%, FNR 0%. |

### 16.7 Order and release steering

```
.41 main green ─┬─► .58 inventory drift + shard runners (+ .5) ─────────────────────────────┐
                └─► .65 0.16.1 hotfix ◄── .42 retention, .44 cass trust, .64 read-path hotfix │
.43 oracle ─┬─► .63 probe scaffold (REPORT mode, v0.16.0 baselines) ─► .62 dogfood         │
            ├─► .45 projection ─► .46 proposal quality ─┬─► .59 incident cards (+ bd-vp087) ├─► .50 gate (ENFORCE) ─► .19 ─► .27/.20 ─► .21 ─► .22
            │                                           └─► .60 CASS error recall           │
            ├─► .47 evidence scale (needs .64) ; .57 incremental intake (needs .42) ────────┤
            ├─► .48 ingest, .49 admission ──────────────────────────────────────────────────┤
            └─► .12 quality thresholds (calibration half of judgments)                      │
.61 cold start (Frankensearch upstream) ────────────────────────────────────────────────────┘
.51 docs after .44/.45/.46/.47/.48/.57/.61 ; .52–.56 any time.
```

Ready now (`br ready`): `.41`, `.42`, `.43`, `.44`, `.61`, `.64` (all P0/P1) and the small `.52`–`.56`.

Release steering:
- Users on 0.16.0 carry the retention time bomb (R5) and the dead config opt-in
  (R1). A **0.16.1 hotfix**, gated by `.41` and the existing release probe plus
  the S2 E2E, is worth cutting before the larger contract-changing Track R work
  (projection changes pack content and hashes, so it ships as 0.17.0).
- Publication remains the `.20` human authority boundary.

### 16.8 Beads, ambition and refinement record

The workflow ran in the skill's order, applied in place, with no competing plan
or epic created:
- **Phase 1 (reality check).** The black-box v0.16.0 probe, a source audit of
  every probe failure (three read-only investigation agents), static gates, and
  tracker coverage.
- **Phase 2 (bridge).** Sections 16.1–16.4 plus the first bridge delta.
- **Phase 3a (frozen bead prompt).** Baseline children `.41`–`.56` (16 beads),
  36 blocking edges, and dated evidence comments on `.13`, `.35` (both
  proof-owed signals), `.4` (local-algorithm census), `.12` (off-topic
  admission repro), `.16`, `.19`, `bd-vp087`, `bd-fy92m` and
  `bd-search-warm-latency-0bh05`, plus the epic root.
- **Phase 4 (three ambition rounds, revised in place).**
  - Round 1: outcome metrics (UTR / TTFUC / PAP / FAR / WCS), invariants I-1
    and I-2, turn-level retrieval units, the R13 incremental-intake
    regression, R14 cold start, the 0.16.1 hotfix, and dogfooding.
  - Round 2: S4 one proof of main, R-fingerprint, incident-card governance,
    the reuse map, and the hook budget.
  - Round 3: the algorithmic spine in §16.6b.
- **Phase 3a again.** `.57`–`.62` were created, and existing children were
  revised with ambition content.
- **Phase 5 (frozen refinement prompt), seven passes:**

| Pass | Finding → change |
| --- | --- |
| 1 | `.42` acceptance contradicted its own retention policy; 1,100 black-box writes would take ≥ 37 min, so tests were split into library-level, small black-box and seeded-999 variants. The oracle got a calibration/held-out judgment split and a cass discovery layout. A shared **derivation policy** separates kind/role quarantine (tool records may feed masked derivations) from instruction-risk quarantine (never feeds anything). `.47` materialized verdicts gained a migration-equivalence guarantee, so evidence cannot vanish on upgrade, plus a policy epoch. `.50` gained profiles and pinned cass provisioning. `.44` gained effect, help-prelude, schema and fixture obligations. |
| 2 | `br ready` hides blocked beads, so the gate would have been built last. Split out `.63` (report-mode probe scaffold, depends only on `.43`) and `.64` (no-contract-change read-path hotfix), and filed `.65` (0.16.1 candidate, human authorization required). `.62` was re-pointed from `.50` to `.63`. |
| 3 | Non-vacuity. Every absence or bound assertion (`.42`, `.45`, `.46`, `.47`, `.49`, `.57`, `.59`, `.62`, `.64`) is paired with a presence or liveness assertion, so empty output cannot pass. |
| 4 | `verify-budget.toml` has no headroom and the unmeasured-stage allowance is a ratchet. All Track R E2E scripts therefore run under ONE "Real-Data Suite" stage owned by `.50`, after a recorded budget ruling. Unnamed E2E scripts were named. |
| 5 | Duplication audit. `.58` overlapped `.5`, so it was re-scoped to the inventory drift check, shard runners and the publishing-workflow decision. `.46` overlapped `bd-2vq2z.9` and the existing session-arc code, so it was re-scoped to proposal quality across both proposers, improving the detector in place. The real-session evidence showed the arc path misreading "21 passed, 0 failed" as a failure. |
| 6 | `.57` gets a copy fallback where hard links are unsupported (ExFAT/FAT/network filesystems; the dev Mac's external drive is ExFAT). `.44` accepts `cass.exe` on Windows. `.65` release notes cover existing stores near the 1,000-generation cap. `.46`'s title was updated. |
| 7 | No further material change. Stop condition met. |

**Final validation.**
- 25 new children (`.41`–`.65`); 4,792 tracker records.
- `br dep cycles` reports 0 active cycles.
- `bv --robot-triage` ranks `.5` and `.43` among the top picks, and `bv --robot-plan --label reality-check` names `.43` the highest-impact unblocker.
- Every P0–P2 child except `.65` is reachable from `.22`. `.65` (a release) and the P3 cosmetic items `.53`, `.54` and `.56` are children only, by design.

**What closing these beads would and would not mean.** Closing every new
child closes the real-data gap only if `.50`'s metrics are in ENFORCE mode
and green on a candidate from a green main (`.41`/`.58` → `.19`). Bead count,
report-mode numbers, or green unit tests on clean fixtures do not meet that
bar. That is the exact failure this pass found.

---

## 17. 2026-10-22 reality check: Track R landed; the instruments did not

**Verdict.** The real-data work of the last three weeks worked. On the data
`ee` exists for, the shipped `v0.18.0` now does what the README says: it mines
a CASS corpus, packs readable incident text inside a token budget, proposes
usable rules, and answers with citations — fast, at 4k spans, with bounded
disk. Five of the six headline 2026-10-01 failures are fixed and two of the
five §16.5 outcome metrics meet their targets.

What did not improve is the project's ability to *see* any of that. The gate
that measures Track R cannot run on the developer's platform and reports zeros
for a product that retrieves correctly. Hosted verification has produced no
verdict in fourteen days and ~994 non-tracker commits, for a configuration
reason nobody had diagnosed. And one new product defect lets a fully populated
store answer every query with nothing while `status`, `index status` and
`doctor` all report it healthy.

That is a different failure shape again. 2026-08 was "the loops are open".
2026-10-01 was "the loops break on real data". 2026-10-22 is **"the loops
work and nothing can prove it"** — three independent measurement surfaces are
broken, and each one fails in the direction that hides good news and would hide
bad news equally.

### 17.1 Evidence authority

| Item | Value |
| --- | --- |
| Source HEAD | `2bad70949` (2026-10-22 22:51:50 -0400), `v0.18.0-940-g2bad70949`, package `0.18.0`. 1,892 commits since the 2026-10-01 pass (`552f7ba4f`), 994 of them not tracker syncs; top scopes `index` 76, `cass` 70, `e2e` 52, `ci` 44, `recall` 40, `learn` 37 |
| Shipped binary | public `v0.18.0` `ee-aarch64-apple-darwin.tar.xz`, SHA-256 verified **OK** against its published `.sha256`. `ee version --json` attests clean `969f0cbf19a5fdaa367328350c937cf566063efc`, tag `v0.18.0`, release profile, `aarch64-apple-darwin`, and the full franken-stack version list |
| Probe isolation | private `HOME` / `XDG_*` roots under `/private/tmp`. **Physical paths only**: on macOS `/var` and `/tmp` are symlinks and ee's CASS path guard correctly refuses a binary path with a symlink component |
| CASS provisioning | the `.43` emulator (`scripts/real_shape_corpus/cass_fixture.py`, every line prefixed `stub`). **Real `cass` could not be used: this host has no cass index** — `cass sessions` exits 3 `missing-db`, "Run 'cass index --full'". So no claim here rests on real transcripts; it rests on the committed real-shape oracle |
| Oracle corpus | `tests/fixtures/real_shape_cass`, 311 files, graded `judgments.json` with distractors, secret bait and injection bait. Served 308 sessions / 4,009 spans; ee admitted 988 and quarantined 3,021 (`tool_call` 1,434, `tool_result` 1,434, `metadata` 90, `record_projection:unavailable` 63) |
| Tracker | 4,918 records: 4,611 closed, 255 open, 33 blocked, 16 in progress, 3 deferred. Bridge epic: 68 records — 18 closed, 40 open, 8 in progress, 2 blocked |
| Hosted CI | **Actions is `enabled: false` repo-wide.** Last run of any workflow: 2026-10-08T22:58Z (`CI Static`, failure). 88 workflow files, 47 carrying `contents: write` or `git push`, 31 applying patches or asserting blob hashes at runtime |
| Distribution | GitHub `v0.18.0` (2026-10-14), crates.io `0.18.0`, Homebrew formula `0.18.0` — all coherent. 7 `.minisig` signatures (v0.16.0 had none). No Sigstore, SLSA, or manifest asset. **No `release-probe-*.json` asset on v0.17.0 or v0.18.0**, although v0.16.0 published one |

Static gates at HEAD, all green locally: `cargo fmt --check`; forbidden-deps
(root and fuzz trees); vision coverage 144 surfaces, 0 stubbed, 0 missing, 0%
gap; contract-drift radar ok (43 docs, 241 schemas, 606 documented codes
against 608 fixtures, 0 violations); verification-drift 0; closure lint 231
beads, 0 violations, 86 baseline matches; bridge staleness now names Part III
correctly and emits one low `vision_coverage_gap_low`; plan drift 0 warnings.

They still prove presence, not behavior — and §17.3 N1 is a defect that every
one of them passes over.

### 17.2 What works, measured on the shipped binary

1. **Walking skeleton.** `init` (1.34 s) → `remember` ×10 → `search` → `pack`
   → `why` → `status` → `index status` → `capabilities` → `doctor`, all exit 0
   with v2 envelopes. `why` resolves the persisted pack selection in 0.079 s.
2. **Two outcome metrics now meet their targets.**

   | Metric | v0.16.0 (2026-10-01) | v0.18.0 (2026-10-22) | Target | Verdict |
   | --- | --- | --- | --- | --- |
   | **UTR** | ~0.65 | **1.0000** (29 evidence blocks, 5,255 content bytes, zero JSON keys / uuids / message ids / escapes) | ≥ 0.95 | **MET** |
   | **PAP** | 0/10 | **precision 1.00, recall 0.833** (5 proposals, 0 polluted by `must_not_propose` substrings) | ≥ 0.70 / ≥ 0.70 | **MET** |
   | **TTFUC** | 8.7 s at 4.9k spans | **1.14 s** pack at 4,009 spans (0.35 s p50 on the 123-record base corpus) | ≤ 2 s cold | **MET at this scale** |
   | **WCS** | 2.0 s → 6.6 s for 10 → 983 docs | `remember` 0.92–1.07 s at 10 memories, **1.24–1.33 s at 4,009 spans** (log-log slope ≈ 0.04) | slope ≤ 0.15 | **MET at this scale; 50k point unmeasured** |
   | **FAR** | 1/9, uncalibrated | **1/10, uncalibrated** | ≤ 0.05 at a calibrated floor | **unchanged — see N4** |

3. **The CASS loop produces readable incidents.** Evidence now arrives as
   projected transcript text, not envelopes: `assistant: Published vault 1.2.0.
   Lesson for next time: bump the version in Cargo.toml and commit it before
   running cargo publish; crates.io rejects a…`. A persisted `reader_text`
   column, `src/db/evidence_reader_projection.rs`, and `TRANSCRIPT_PROJECTION_VERSION = 2`
   back it; `src/search/mod.rs:1098` and `src/core/context.rs:15437` both
   consume `span.reader_text()`. R2 is fixed in the surfaces that matter.
4. **Scale cliff gone.** At 4,009 spans / 988 admitted evidence / 308 sessions:
   search 0.83–1.19 s (was 11.1 s), pack 1.14 s (was 8.7 s), status 0.37 s (was
   3.0 s), `ask` 0.89 s. Import 0.603 s per session (was ~18 s), about 30×.
5. **Retention is bounded.** 2 retained generations after 11 writes, and still
   2 after an explicit rebuild — against one full index copy per write and a
   hard failure at 1,000 in v0.16.0. `index_retention_gc` keeps the newest 2
   valid generations, `reclaim_after_publish` runs inside the exclusive
   generation fence, and `ee index vacuum --apply` is audited. Store size 54 MB
   for the 4k-span corpus.
6. **CASS trust is wired and honest.** The `[cass] binary` override is live at
   all three former dead sites (`src/cli/mod.rs:24501`, `src/core/status.rs:1395`,
   and `src/output/mod.rs`, which no longer discovers on its own) and it
   **executes**. A standard `~/.local/bin/cass` is still refused by default, but
   the refusal now names the path, both opt-ins, and carries
   `repairKind: "actionable"`.
7. **`ask` is honest and useful.** A direct hit answers with the exact span
   cited at confidence 0.678 and `confidenceCalibration.status =
   "heuristic_uncalibrated"`, `calibrationId: null`. An unrelated question
   abstains (`no_confident_answer`, confidence 0.218). Oracle rates:
   negative-abstain 1.00, negative-query flag rate 1.00. A distractor search
   returns results but flags `weak_query_recall`.
8. **Three §15 archive criteria closed.** `bd-3k1mg`, `bd-16imy` and
   `bd-3h6bz` are all closed. `.43` closed today on executed evidence with a
   mutation control and a non-vacuous determinism verdict.

### 17.3 What does not work

| # | Finding (measured) | Status | Owner |
| --- | --- | --- | --- |
| **N1** | **A populated store returns zero results while every health surface reports it healthy.** Reproduced three times from a clean root: import the oracle under the **default** model-download policy, then `ee search` returns **0 results** with `index_incompatible` and `ee pack` **0 items**, while `ee index status` reports `health: ready`, `degradationCode: null`, 988 evidence + 308 session documents, equal generations (4368/4368) and equal corpus revision; `ee status` reports `posture.overall: ok`; and **`ee doctor` reports `posture: ok` with zero non-ok checks**. The search-side degraded entry is correct and actionable ("the stored vector producer identity cannot be verified against the active embedder", repair `ee index rebuild --workspace .`) and both `ee index reembed` and `ee index rebuild` restore full retrieval (10 results, `degraded: []`). The trigger is the documented default path: with no model present, `ee` builds the index with `deterministic_hash`, then acquires and verifies the real 507 MB model during the same run, after which the existing index is no longer compatible. Setting `EE_EMBED_DOWNLOAD=off` is coherent and returns results with an honest `embed_model_unavailable`; the **default** is the broken case. A memory-only store is unaffected, so this is specific to CASS-populated stores. Adjacent to closed `bd-fresh-workspace-hash-fallback-kvltg` and outside the coherence test `ready_index_posture_is_coherent_across_public_cli_surfaces` that closed §B. | **NEW — total retrieval loss, silent to every health surface** | NO_BEAD at audit → `.66` (P0) |
| **N2** | **The Track R measuring instrument is broken three ways and publishes false reds.** `scripts/real_shape_corpus/probe.py` (`.63`): (a) it allocates its root with `tempfile.mkdtemp()`, which on macOS yields `/var/folders/…`; `/var` is a symlink, so ee's CASS path guard refuses the emulator and the probe dies at the import step — **the identical defect was diagnosed and fixed for `tests/no_mocks_e2e.rs` in §A on 2026-09-01 and not carried over**; (b) its harness reports only `stderr`, while `ee` writes error envelopes to **stdout**, so the failure message is the empty string `"ee import cass failed (5): "` and the real reason is only in `import.json`; (c) its model passthrough sets **`EE_MODEL_DIR`**, which appears **0 times** in `src/config/env_registry.rs` and `docs/env_vars.md` — the registered name is `EE_EMBED_MODEL_DIR`. Run as shipped against v0.18.0 it reports `UTR: null`, `FAR: null`, `recall_at_5: 0.0` across 40 judged queries and 0 packed items. With a physical `TMPDIR` and a real model dir the same binary and corpus return 10 results per query and UTR 1.0000. **Every Track R metric in §16.5 is gated on this script, which is why no Track R bead carries a before/after number three weeks on.** | **NEW — false-red gate; (c) is R1's dead-config shape reproduced inside the gate** | NO_BEAD at audit → `.67` (P0) |
| **N3** | **Hosted verification has been dark for 14 days, for a configuration reason.** Actions is `enabled: false` repo-wide; the last run of anything was 2026-10-08T22:58Z and its root cause is **not** code: `##[error]The actions actions/checkout@v4, dtolnay/rust-toolchain@nightly, and embarkstudios/cargo-deny-action@… are not allowed … because all actions must be from a repository owned by Dicklesworthstone`. An allowed-actions policy restricted to owner-owned actions fails every job before checkout. ~994 non-tracker commits have landed with no hosted verdict. `.41` closed legitimately on a specific green (`CI Static` run 37056106739 on `c211215a7`, 2026-10-02) — that green is now 20 days and ~994 commits stale and cannot be re-established while the policy stands. | **NEW root cause on an owned gap** | `bd-actions-disabled-repo-wide-33mfm` (P0, open) + `bd-479c6`; policy cause recorded by this pass |
| **N4** | **Relevance does not discriminate at the tail, so FAR cannot be fixed by a threshold.** "prepare release" on a 10-memory store packs **10/10** items, `omittedCount: 0`, at **4.2%** budget utilization — so nothing was forced in by budget pressure. The office-espresso distractor ranks **4th** with relevance **0.1906**, inside a band of 0.1743–0.1936 that also contains "clippy warnings are errors" (0.1848) and "forbidden dependencies" (0.1821). The separation between a distractor and a genuinely relevant rule is 0.006. `.11`'s conformal-risk plan chooses a threshold λ; **no λ separates that band**, so a discriminative score is a prerequisite, not a consequence, of calibration. | **UNCHANGED (1/10 vs 1/9), sharper diagnosis** | `.11`, `.12`; evidence comment added |
| **N5** | **Published releases carry no black-box evidence.** `.7.1` closed 2026-09-23 delivering `scripts/release_binary_probe.sh`, and `ci-static.yml:515` runs it `--self-test`. v0.16.0 published a `release-probe-aarch64-apple-darwin.json` (12 checks, `verdict: pass`); **v0.17.0 and v0.18.0 publish none.** The gate exists and is self-tested; nothing in either release proves it ran against the artifact users install. | **NEW regression in release evidence** | NO_BEAD at audit → `.68` (P1) |
| **N6** | **Two releases shipped past an open authorization boundary.** v0.17.0 (2026-10-03) and v0.18.0 (2026-10-14) were published while `.20` ("human-authorize publication only after verified private staging"), `.27` (signed/attested release) and `.65` (the 0.16.1 hotfix candidate those two overtook) are all still open. §13.5 says an open publication bead is not authorization. The releases are good — coherent across three channels, signed with minisign, self-attesting their commit — which is exactly why the gap is procedural rather than harmful, and why `.20`/`.27` need to be reconciled to what actually happens rather than left as unmet gates. | **NEW process gap** | `.20`, `.27`, `.65`; reconcile or demote |
| **N7** | **ee discards a precise upstream repair.** When `cass sessions` fails with `kind: "missing-db"` and the upstream hint "Run 'cass index --full' to create the database", ee reports `repair: "run cass health --json"` with `repairKind: "unknown"`, dropping the one instruction that fixes it. The structured `subprocessDiagnostics` are good and the DB path is correctly redacted. | **NEW small truth defect** | NO_BEAD at audit → `.69` (P2) |
| **N8** | **Delivery-lane topology grew.** 88 workflow files (was 80), **47** carrying `contents: write` or `git push` (was 44), 31 patching or hash-asserting at runtime (was 38). All 88 are currently inert because of N3, so `.58`'s "turn them into manifest-shard runners" cannot be validated until Actions returns. | **WORSE** | `.58`, `bd-fy92m`, `bd-5glwp` |
| **N9** | **Unchanged small defects, each re-measured.** 414 leaked `.potion-multilingual-128M-download-*` staging dirs in the real model root — **exactly the 2026-10-01 count** (`.55`). `ee eval list` outside the repo still errors `Fixture directory does not exist: tests/fixtures/eval` with the repair "Ensure tests/fixtures/eval/ exists" (`.53`). `pack_assembly_elapsed_over_budget` still fires on an ordinary successful 29-item pack (`.56`, in progress). Local `cosine` still ranks semantic spans in `src/core/ask_semantic.rs:332`, local BFS still walks causal ancestry in `src/graph/causal.rs:390`, and PPR signals still surface through `graph suggest-links` (`.4`; `.15` remains blocked on upstream personalization). `single_document_as_full_rebuild` is still the label for single-document intake (`src/core/index.rs:4485`), so `.57`'s wiring is unlanded even though wall-clock write cost no longer scales with the corpus at this size. | **UNCHANGED** | `.53`–`.57`, `.4`, `.15` |

### 17.4 Answers to the five reality-check questions

1. **Working now:** everything in §17.2. Four of five outcome metrics meet
   their targets at the measured scale, three §15 criteria closed, and the
   product does the job the README advertises on the corpus it advertises.
2. **Not working:** N1–N9. The decisive ones are N1 (a healthy-looking store
   that answers nothing) and N2 (the gate that would have caught N1 reports
   zeros for everything, so a real zero and a harness zero are indistinguishable).
3. **Blocking:**
   - **Measurement, not implementation.** Three independent surfaces that are
     supposed to tell the truth about the product cannot: the Track R probe
     (N2), hosted CI (N3), and `doctor`/`status`/`index status` for the N1
     condition. The implementation outran all three.
   - **No discriminative relevance.** N4 means `.11`/`.12` cannot be closed by
     calibration alone.
   - **The oracle is served by an emulator here.** The host has no cass index
     (`cass sessions` → `missing-db`), so nothing in this pass measured real
     transcripts. `.62`'s premise is now literal: the product's heaviest
     potential user cannot use it without `cass index --full`.
4. **Would closing every open bead close the gap? No.** N1, N2, N5 and N7 had
   no owner at audit, and N1 is the kind of defect that would ship: it is
   invisible to `fmt`, forbidden-deps, vision coverage (144/144, 0% gap),
   contract-drift, closure lint, `status`, and `doctor`. N3's root cause was
   unrecorded on its own P0 bead. §8 rows 4, 5, 9, 20 and 23 were also stale in
   the pessimistic direction and are revised below.
5. **Vision goals with no bead:** retrieval that is *provably* non-empty on a
   store the product itself reports healthy (README *Graceful Degradation*:
   "Each degradation surfaces in the JSON `degraded` array with a repair
   command" — true per-response, false on the three health surfaces); and a
   measurement instrument that fails closed rather than reporting zero
   (AGENTS.md *Control Markers*, "constant-green, constant-red, and cannot-pass
   assertions are the same defect"). Both are now `.66` and `.67`.

### 17.5 Bridge delta — Track V (make the instruments tell the truth)

New children of `bd-reality-core-convergence-1azkt`, all graph-reachable from
`.22`. Existing owners keep their scope; no competing plan or epic was created.

- **V0 `.70` (P0, the generalization).** Ambition round 1 asked what N1, N2 and
  N3 have in common, and the answer is one defect in three subsystems: **every
  verdict surface in this project can emit a value indistinguishable from the
  healthy case without saying which.** `doctor` renders an unevaluated dimension
  as `posture: ok`; the probe renders a dead harness as `recall_at_5: 0.0`; a CI
  conclusion renders a policy refusal as `failure`. So the standing property is
  a **tri-state verdict contract** — *measured healthy*, *measured unhealthy*,
  *could not measure* — with a code-derived census of every health, gate and
  metric surface, a declared third state for each, a cargo-free gate that fails
  when a surface cannot express it, and a terminator classification for verdicts
  that come from a subprocess or a remote lane. AGENTS.md already names the
  class in the abstract (bd-2phcw: constant-green, constant-red and cannot-pass
  are the same defect); this makes it enumerable. `.66` and `.67` land first and
  become its positive control; its negative control is a legitimately two-state
  surface that must NOT be flagged, so the gate cannot become noise and get
  exempted wholesale. No new posture layer — the third state lives inside the
  existing `posture` / `degraded[]` / capability contracts.
- **V1 `.66` (P0, N1).** One coherent readiness answer, and a `doctor` check
  that sees `index_incompatible`. `ee search`, `ee pack`, `ee index status`,
  `ee status` and `ee doctor` must not be able to report mutually exclusive
  readiness for one snapshot; the condition must appear as a non-ok `doctor`
  check carrying the working `ee index rebuild` repair; and acquiring the model
  mid-run must either re-stamp the index or declare the store degraded at every
  surface. Acceptance is adversarial and non-vacuous: a positive control that
  reproduces the zero-result state and fails before the fix, a negative control
  on a memory-only store, and an explicit assertion that `doctor` has at least
  one non-ok check whenever retrieval returns zero on a non-empty index.
- **V2 `.67` (P0, N2).** Make the probe scaffold fail closed. Canonicalize its
  root to a physical path (reuse the §A trusted-target-root resolution rather
  than re-deriving it), report `stdout` envelopes in harness errors because
  that is where `ee` writes them, use `EE_EMBED_MODEL_DIR`, and add a
  self-test that asserts a *known-good* corpus produces non-zero recall — so a
  harness fault can never be published as a product zero. `.63` depends on this.
- **V3 `.68` (P1, N5).** Publish the release probe's capture as a release asset
  for every tag, and make a missing capture fail the release rather than the
  release succeed silently. Reuses `scripts/release_binary_probe.sh`.
- **V4 `.69` (P2, N7).** Carry the upstream repair when a subprocess supplies
  one, instead of substituting a generic hint.
- **N3** is recorded on `bd-actions-disabled-repo-wide-33mfm` with the policy
  error text and the three rejected actions; the fix is an allowed-actions
  policy decision (allow the three, or vendor them), not code.
- **N4** is recorded on `.11`/`.12` with the measured 0.1743–0.1936 band, and
  ambition round 3 adds a **feasibility precondition** before any λ is fitted:
  compute the ROC of the relevance projection over the `.43` oracle's judged
  relevant-versus-distractor items and report AUC plus the *minimum achievable
  FAR at the target recall*. If that minimum exceeds α, **no threshold
  satisfies the target** and the work is upstream of calibration — better
  features, a different fusion, or reranking — so the calibration step must
  fail with that explicit reason instead of emitting a λ. The judgments,
  distractor labels (`distract_espresso`, `distract_lunch`) and
  `negative_queries` already exist in
  `tests/fixtures/real_shape_cass/judgments.json`, so this is cheap and it turns
  "calibration is pending" into a decidable question. Sequence the unsupervised
  elbow fallback first: on the measured distribution the largest normalized gap
  falls between rank 2 (0.3968) and rank 3 (0.1936), which cuts the "prepare
  release" pack to exactly the two correct items.
- **N6** is recorded on `.20`/`.27`: reconcile the authorization gate with the
  hand-cut release practice, or demote the claim.

### 17.6 Order and steering

```
.66 coherent readiness + doctor check ──┬─► .70 tri-state verdict census + gate ──┐
.67 probe fails closed ─────────────────┴─► .63 report-mode baselines ─► .50 (ENFORCE) ──┤
bd-actions-disabled-repo-wide-33mfm (policy decision) ──► .58 shard runners ──► .19 ─────┼─► .20/.27 ─► .21 ─► .22
.11 ROC feasibility ─► .11 elbow ─► .11 λ ─► .12 quality thresholds ─────────────────────┘
.68 release-probe asset ; .69 upstream repair ; .53–.57 any time
```

`.66` is deliberately **not** blocked on `.10`. Refinement pass 3 removed that
edge: `.10` owns a general source-attested retrieval/index oracle, and gating a
user-facing P0 behind it is the dependency deadlock this plan warns about (the
same reason `.5` was allowed to proceed while the product was red). `.66`'s own
acceptance requires a positive control that fails at the parent commit, which is
the source attribution for this defect, and that control becomes an input to
`.10` rather than waiting on it.

### 17.7 Beads, ambition and refinement record

The skill ran in its documented order, applied in place, with no competing plan
or epic created. Both frozen prompts are retained verbatim on the root bead.

- **Phase 3a.** `.66`–`.69` filed with blocking edges to `.22`, `.19` and `.63`.
- **Phase 4, three ambition rounds.** Round 1 produced `.70` (the tri-state
  verdict contract above). Round 2 hardened it with a code-derived enumeration,
  an empty-world guard, and a negative control for legitimately two-state
  surfaces. Round 3 produced the `.11`/`.12` ROC feasibility precondition.
- **Phase 5, five refinement passes.**

| Pass | Finding → change |
| --- | --- |
| 1 | `.66`'s own invariant was wrong as first written: "doctor must be non-ok whenever retrieval returns zero against a non-empty index" would fire on every legitimate no-match query and turn `doctor` red for any unanswerable question — the noise-then-blanket-exemption failure that `degraded[]` nearly suffered before E5. Narrowed to key on an index/embedder-caused degradation rather than on the absence of results. |
| 2 | Both new E2E scripts must emit `ee.test_event.v1` per step with stdout/stderr separation, as every other E2E in §12 does; otherwise a future CI failure is as unreadable as the probe failure this pass fixed. |
| 3 | Removed the `.66 → .10` edge as over-coupling (see §17.6). |
| 4 | Paired every absence assertion with a presence assertion — the exact 988 admitted-evidence count and at least one exact span id — so an empty corpus or a dead harness cannot pass. That is precisely how N2 passed. |
| 5 | Scope: no new posture layer, no new report family, and the honest `EE_EMBED_DOWNLOAD=off` degradation path explicitly preserved. No further material change; stop condition met. |

**Final validation.** 4,923 tracker records. Five new children (`.66`–`.70`),
all graph-reachable from `.22`. `br dep cycles` reports **0 active cycles**.
`bv --robot-triage` completes and ranks `.5`, `.15` and `.18` as its top picks.
Dated evidence comments were added to `.4`, `.11`, `.12`, `.20`, `.27`, `.42`,
`.44`–`.48`, `.53`–`.57`, `.63`–`.65`, `bd-xayfm` and
`bd-actions-disabled-repo-wide-33mfm`. **No pre-existing issue changed status
and nothing was closed by this pass.** Cargo was not run locally (tripwire) and
no RCH dispatch was launched; every product claim above is a black-box
measurement of the published v0.18.0 archive.

### 17.8 Steering

Steering: **fix the two instruments before funding more product work.** N1 is
the proof that the current gate set cannot see a total retrieval failure, and
N2 is the proof that the one gate aimed at real data would have reported the
same zeros whether the product worked or not. Both are small, bounded, and
they are what makes every later number believable. The product work of the
last three weeks does not need more ambition; it needs a measurement it can be
graded by.

## 18. 2026-10-23 execution pass: the instrument now works, and it found things

Not a new reality check. This is the execution record for the steering in
§17.8, kept here because §17's findings are only honest while their
dispositions are visible beside them. Same evidence authority as §17.1 — the
sha256-verified shipped v0.18.0 archive, black-box, isolated `HOME`/`XDG_*`
roots on physical paths — plus, for the first time in this bridge, **numbers
produced by the project's own instrument rather than by a hand-rolled probe**.

### 18.1 N2 is closed, and the first real baselines exist

`.67` closed on an execution at `ce034a12b`. `scripts/real_shape_corpus/probe.py`
now carries all four required outcomes with both directions of every control:
`--self-test` runs 24 binary-free arms and 28 with a binary. The repaired probe
produced the oracle-scale v0.18.0 baselines `.63` had been blocked on for three
weeks (308 sessions / 4,009 spans / 988 admitted / 3,021 quarantined):

| §16.5 metric | measured | target | verdict |
| --- | --- | --- | --- |
| UTR | **0.9998** | ≥ 0.95 | MET |
| TTFUC (pack p50) | **0.571 s** (max 0.759 s) | ≤ 2 s cold | MET |
| PAP | **1.00 precision / 0.833 recall**, 5 proposals, 0 polluted | ≥ 0.70 both | MET |
| FAR | **0.0** over 335 packed items | ≤ 0.05 | MET |
| WCS slope | **0.437** over 502 → 4,009 records | ≤ 0.15 | **MISSED** |

Supporting readings: search p50 0.253 s; import 0.171 s/session (but see the
correction in §18.7 — the 30× import claim in §17.2 does NOT survive
instrument measurement); negative-query
flag rate 1.0; `ask` negative-abstain rate 1.0; `scenario_hit_at_5` 0.925.

**WCS is the one new red, and it is the first measurement of invariant I-2 on
real shape.** `remember` p50 went 0.372 s at 502 records to 0.923 s at 4,009 —
an 8× corpus for a 2.5× write cost, slope 0.437 against a ≤ 0.15 target. Two
points only, so the figure is directional rather than final; a third point is
needed before it is quoted as the verdict. Note it supersedes nothing: §17's
≈0.04 was measured from 10 memories to 4,009 spans, a range dominated by fixed
cost, and over that range the slope genuinely is flat. The 502 → 4,009 band is
where the growth lives.

**Two readings on this corpus must never be quoted without their reason.**
`recall_at_5` fell 0.4583 → 0.0375 → 0.0 across 502 → 4,009 → 12,009 records on
a product that retrieved correctly the whole way up, because the oracle reaches
scale by seeding copies of each judged scenario while judgments label only the
authored core. `scenario_hit_at_5` is the scale-invariant form of the same
question and stayed 1.0 / 0.925. **Anyone promoting `.50` to ENFORCE must gate
on `scenario_hit_at_5`, not `recall_at_5`.** This cost a correction to the
probe's own fail-closed guard (`cb246f91e`): as first shipped it keyed on
`recall_at_5` and therefore false-fired at 12,009 records — the constant-red
half of `bd-2phcw`, reintroduced inside the gate written against it. The arm
that now pins it is a twin that must NOT fire.

**And the honest limit on every number above: they are the LEXICAL
configuration.** The default download policy cannot be measured, because it
returns zero results (N1). The only embedding configuration in which ee's own
outcome metrics can be measured today is the one that turns the model off.

### 18.2 N1 is attributed to exact source, and deliberately not yet fixed

Reproduced exactly — `init` → `import cass` → `search`, nothing written between,
so all five surfaces observe one immutable snapshot: search 0 results with
`index_incompatible`; `ee index status` health **READY**, `degradationCode`
null, `repairHint` null, generations equal (139/139), 60 docs; `ee status`
`posture.overall` **OK**; `ee doctor --full` **posture OK** with
`search_index = ok "Search index is ready"`.

The chain, with lines: a hash-tier build records `storedModelId`,
`storedDimension`, `storedModelRevision` and `storedModelHash` as **null**;
`embedding_space_compatibility_error` (`src/core/index.rs:5936`) opens
`let (stored_model_id, stored_dimension) = stored?;` and so returns
*compatible* whenever the stored side declares nothing — its doc comment states
the assumption ("a lexical/hash-tier index legitimately carries no
fingerprint") that frankensearch contradicts by binding a producer revision
regardless of tier; `determine_health` therefore receives
`compatibility_error = false`; and `check_search_index`
(`src/core/doctor.rs:3616`) maps `IndexHealth` over only four states, so
`Ready → CheckResult::ok` and doctor has no finding and no repair to offer. The
decisive identity lives in frankensearch's own index header
(`index.embedder_revision()` vs `query.identity_fingerprint()`), which **no
readiness surface consults**.

Two corrections to §17's N1 row. Doctor does not report "zero non-ok checks" —
it reports posture OK with five warnings, and the relevant one,
`embedding_posture`, **misdiagnoses** this store as a quality degradation
("deterministic-hash fallback … Explicit memories remain available through
lexical or anchored retrieval"). Zero are. So the condition is not merely
unreported; it is reported as something an agent would reasonably act on
differently.

Recommended fix recorded on `.66`: resolve a **workspace-scoped** embedder stack
in the readiness path and compare fingerprints, never touching the process
global — the mechanism `src/core/index.rs:18557` already uses for exactly this
divergence. Not implemented in this pass: it changes the readiness contract,
needs a degraded-code fixture plus its `docs/degraded_code_taxonomy.md` row in
the same commit, and will move goldens. None of that could be graded locally.

### 18.3 The unification: one divergence, three symptoms

N1 is not a reporting bug on its own. **Which embedder a process resolves
depends on which code path asked first, and nothing binds the answer per
snapshot.** Measured on one store at one instant: `index status` reports
`semantic false / source frankensearch_hash_fallback / available_model_count 0`
while a complete, `.verified` 489 MB potion model sits in the model root and
`search`, in its own process, resolves a producer that rejects the stored
vectors.

Three symptoms, same fact:

1. **`.66`** — the readiness surfaces resolve the non-semantic side, so they
   see no conflict and report healthy.
2. **`.56`** — the model-load subtraction added in `cf8c95030` (which **did**
   ship in v0.18.0) reads the process-global `DEFAULT_SEARCH_EMBEDDER_LOAD`
   OnceLock on both halves of its guard. On a store whose model comes from the
   workspace registry that global is never initialised, so it subtracts **zero**
   and `pack_assembly_elapsed_over_budget` still fires on **6 of 6** packs
   (assembly 894/564/550/553/629/633 ms against a 500 ms threshold). The proof
   is arithmetic: the cold pack paid ~330 ms more than the warm ones and its
   reported assembly rose by the same ~330 ms, which cannot happen if the load
   is being subtracted. Control: with the model absent the warning fires on
   2 of 40, and 0 of 20 at 502 records — the threshold is not the problem.
   Raised P3 → P2, not for latency (contents are unaffected and the message
   says so) but because a warning on 100% of the primary command's invocations
   trains agents to ignore `degraded[]`, which is the channel the honesty
   contract runs on.
3. **`bd-3k1mg` / `bd-qf3l4`** (closed) — the same divergence broke coalesced
   drains with a `producer_revision` mismatch, and was repaired **pointwise** at
   one call site rather than as a property.

This already has an owning P0 — **`.2`, "make index publication and embedder
selection deterministic across CLI processes"**, whose acceptance includes
"equal snapshots choose one backend/model and semantic result across
processes". No new bead was filed; the evidence went onto `.2` and `.66`/`.56`
are linked to it as `related`. Its EVIDENCE STATUS block previously rested on a
provenance-less 0.14.2 binary; the divergence now has a reproduction on a
binary with a known commit plus two downstream symptoms carrying numbers.

### 18.4 bd-betm5: the Learn loop's last link

Three conjuncts govern gap coverage — not tombstoned, `created_at >
cluster.last_seen_at`, and carrying the exact `knowledge-gap:<clusterId>` tag.
Executed with the new third diagnostic in `scripts/e2e_memory_debt.sh`
(27 steps, this bead's the only failure):

- **tag conjunct: satisfied.** `coverTags` is literally
  `["docking","knowledge-gap:gap_80bd12d26846daceb312"]` against a cluster
  whose `clusterId` is `gap_80bd12d26846daceb312`.
- **recency conjunct: satisfied, and the suspected mechanism is eliminated.**
  The worry was that the second `ee learn gaps` re-observes the misses and
  advances the window past the answer. It does not: `lastSeenAt` is
  byte-identical before and after (`2026-10-23T05:11:53.826655000+00:00`) with
  `scannedMissCount` 3 both times, and the remember landed ~1 s later.
- **so the cause on that binary is that the predicate is not in it.**
  `5c3392996` ("let hash-only gaps close via explicit coverage tags") landed
  **2026-10-14 18:14, eight hours after the v0.18.0 release commit**, and
  `GAP_COVERAGE_TAG_PREFIX` exists only in it and its test commit. The shipped
  binary proves it from outside: its `suggestedCommand` carries **no `--tags`
  at all**, so an agent following the product's own suggestion could not bind
  an answer to a gap even in principle.

**The trap that hid this, and it generalises.** The suite's staleness guard
passed and printed `binary_version=0.18.0 source_version=0.18.0`, which reads
like an attestation. It is semver equality, not commit identity, and the two
sides differed by the one commit implementing the feature under test — exactly
what its own header warns about (`bd-smxdr`). **Any measurement in this bridge
must name the commit, not the version.**

**The dispatched HEAD verdict came back and the pre-registered prediction held.
`bd-betm5` is CLOSED.** Base `7f765483b`, `BUILD_EXIT=0`, `E2E_EXIT=0`, remote
exit 0 in 32m25s, `remembered_demand_marks_cluster_covered: pass` with 12 of 12
labels green, graded against a binary that job compiled. The pass predicate
requires `status == "likely_covered"` **and** `coveredBy != null`, so the
coverage link is established.

So the shape of that bead was: real when filed against 0.17.0, fixed
2026-10-14, open for nine days because no verdict existed. **The second instance
of §18.5 confirmed by execution today.**

`a55b8c75e` fixes the reason the literal `coveredBy` id was unavailable: the
suite printed a rich diagnosis on the FAIL path and *nothing* on the PASS path,
so the one value the bead's acceptance asked for was the one value no passing
run emitted. A `[witness]` line now prints it beside the pass event — not
through `event()`'s third argument, which lands in `first_failure_diagnosis`, a
field other suites read as "why it failed". Both directions were observed before
committing, since v0.18.0 cannot take the pass path locally.

The `createdAt` hole is now **`bd-h1f81`** (P2) rather than a loose note: ee's
own suggested command tells an agent to write a memory whose `created_at` must
beat a timestamp ee publishes, and then does not report the `created_at` it
wrote. Four validity-window fields are exposed and the row's own creation time
is not.

**One process lesson from the aborted first dispatch, which is mine and not the
tooling's.** It synced `ce034a12b` and spent 33 minutes to report
`BUILD_EXIT=101` with the `read_fence` duplicate-initializer errors — i.e. it
rediscovered §18.5's broken-main window the expensive way. Two guards worth
keeping: run `git merge-base --is-ancestor <last-compile-fix> HEAD` *before*
dispatching, and never read a dispatch's fate from the wrapper's exit status —
I ended the command with `; echo "dispatch exit=$?"`, which masked a remote
exit of 90 as a local 0. Read `BUILD_EXIT`/`E2E_EXIT` out of the log.

Smaller finding, separately actionable: `ee remember --json` returns 39 data
fields — `audit_id`, `confidence`, `revision_number`, `valid_from`, `valid_to`,
`version`, `tags` and more — and **no `createdAt` in either spelling**. So the
timestamp the recency conjunct turns on is not observable from the write that
is supposed to close the gap, and neither an agent nor a test can confirm that
conjunct from outside the process.

### 18.5 The pattern this pass exposes, which is bigger than any one bead

Three of the beads examined today were **already fixed in source and still
open**, because the only artifact anyone can measure is a published binary that
predates the fix: `.56`'s subtraction shipped and is inert, `bd-betm5`'s
predicate landed eight hours after the tag, and `.44`/R1's config override was
fixed and verified only by source reading. With hosted Actions off
(`bd-actions-disabled-repo-wide-33mfm`), cargo tripwired locally, and — until
`ce034a12b` — the real-corpus probe constant-red, **the project's default
outcome for a correct fix is that it stays open.** That is the same shape as
§17's N1/N2 one level up: the work is not the bottleneck, the verdict is.

Concretely, two cheap changes would move this more than any single product fix:
decide the Actions allowed-actions policy (configuration, not code), and give
the repaired probe a home in the gate set once `bd-2di61` settles the
gated-stage exclusion. Until then every claim in this bridge rests on one
developer's laptop and a hand-verified archive.

### 18.6 Dispositions

| §17 finding | 2026-10-23 disposition |
| --- | --- |
| N1 readiness incoherence | attributed to exact source; `.66` holds the recommended fix; linked to `.2` |
| N2 probe false reds | **CLOSED** (`.67`, `ce034a12b`); baselines captured; guard sentinel corrected (`cb246f91e`) |
| N3 Actions disabled | unchanged; now identified as the single highest-leverage non-code decision (§18.5) |
| N4 FAR / relevance band | **FAR measured 0.0** over 335 items on the oracle; the λ-feasibility precondition on `.11`/`.12` stands |
| N5 release-probe asset | unchanged (`.68`) |
| N6 open beads across releases | sharpened: §18.5 explains the mechanism, not just the count |
| N7 upstream repair hint | unchanged (`.69`) |
| N8 workflow sprawl | unchanged |
| N9 leaked staging dirs | unchanged; the probe no longer adds to it (controls use auto-cleaned roots) |

### 18.7 One instrument, both releases — and a correction to §17.2

With the probe repaired, **v0.16.0 and v0.18.0 were measured by the same
instrument on the same corpus** (the `.43` oracle at 308 sessions / 4,009 spans,
both archives sha256-verified against their published `.sha256`). Until now
every Track R delta in this bridge compared a hand-measurement against a
different hand-measurement. These are comparable:

| metric | v0.16.0 | v0.18.0 | target |
| --- | --- | --- | --- |
| UTR | 0.4994 | **0.9998** | ≥ 0.95 |
| TTFUC pack p50 | 4.102 s | **0.571 s** | ≤ 2 s |
| pack max | 14.232 s | 0.759 s | — |
| search p50 | 3.766 s | 0.253 s | — |
| PAP precision / recall | 0.0 / 0.0 | **1.00 / 0.833** | ≥ 0.70 |
| PAP proposals | 11, none acceptable | 5, all acceptable | — |
| FAR | 0.0 | 0.0 | ≤ 0.05 |
| packed items | 678 | 335 | — |
| `ask` answered / cited-relevant | 0.0 / 0.0 | 0.625 / 0.625 | — |
| negative-query flag rate | 0.333 | 1.0 | — |
| `remember` p50 | 3.624 s | 0.923 s | — |
| evidence admission | *surface absent* | 988 admitted / 3,021 quarantined | — |

Two readings deserve stating. **Packed items halved while UTR doubled** — the
pack got smaller and better at once, which is §16.5's thesis in two numbers. And
**PAP improved by proposing less, not more**: eleven proposals none of which
were acceptable became five that all were, across the same six judged arcs. The
entire remaining 0.167 recall gap is one arc (`rustc-borrow-error`) that now
yields no proposal at all. `ee ask` answering nothing at all on v0.16.0 was
never previously quantified anywhere in this bridge.

**THE CORRECTION.** §17.2 and the `ce034a12b` commit message report import at
"~18 s/session → 0.603 s/session, about 30×". **That does not survive
instrument measurement.** On this corpus the instrument puts v0.16.0 at
0.213 s/session and v0.18.0 at 0.171 s/session — **1.25×, not 30×**. The two
figures are not comparable rather than one being fabricated: the 18 s/session
came from a configuration with the embedding model ACTIVE, where import pays
per-span embedding cost, and both runs above have `EE_EMBED_DOWNLOAD=off`, which
removes that cost from both sides. So the defensible claim is narrower, and it
should replace the old one wherever quoted:

> With embedding disabled, import throughput improved 1.25× between v0.16.0 and
> v0.18.0. The large import speedup attributed to Track R is a property of the
> **embedding** path and has **not** been reproduced by this instrument, because
> the only configuration the instrument can measure is the one with embedding
> off (`.66`).

That is a genuine hole in the Track R evidence, not a bookkeeping nit: the
headline import number cannot be re-derived until `.66` makes the default policy
measurable. It is the second place in this bridge where `.66` is the thing
standing between a claim and its proof, the first being every §16.5 metric in
§18.1.

`.63` is consequently **2 of 4 acceptance items done, 1 partial, 1 not done** —
both published versions measured, HEAD not (no dispatch was launched for it),
and the `real_corpus_cass_unavailable` code its self-test bullet names is not
actually emitted by the probe, which is the same dead-code shape `.67` was filed
for and must be either emitted or restated.

### 18.8 The default backup level is not recovery-grade for evidence, and nothing says so

**Heading corrected twice, and the second correction overturns my own
conclusion.** This section first said "a restore reports success while denying
95% of a store's evidence", then "the backup is written already 95% denied". The
*measurements* in both were right. **Both attributions were wrong: the denial is
intentional.** The settling evidence and the narrowed defects are at the end of
this section — read that before quoting anything above it.

`.13`'s ninth acceptance bullet asks to "replace planned-only coverage with
executed current-candidate evidence". Executed today, create → verify → restore
on the shipped v0.18.0, and it found a **data-safety defect in the recovery
path**:

| surface | source | restored |
| --- | --- | --- |
| `dbEvidenceCount` | 123 | 123 |
| `dbEvidenceAdmittedCount` | **46** | **6** |
| `dbEvidenceQuarantinedCount` | 77 | 0 |
| `dbEvidenceDeniedCount` | 0 | **117** |
| `indexDocumentCounts.evidence` | 46 | 6 |
| `dbGeneration` | 139 | 139 |

The restore reported `status: "completed"`, `degraded: []`, `issues: 0`,
`cassSessionsRestored: 14`, `evidenceSpansRestored: 123`. So the span **count**
round-trips perfectly and the admission **verdicts** do not. Two things make it
worse than a count mismatch. It is a **severity escalation**: the source's 77
*quarantined* spans return as *denied*, along with 40 of the 46 *admitted* —
quarantine is reviewable, denied is terminal. And **it does not heal**: `search`,
`pack` and a full `ee index rebuild` against the restored store leave it at
6 admitted / 117 denied, so this is not a lazy rebuild catching up on first use.

Control: the same procedure on a memory-only store restores 3 of 3 memories with
full fidelity, so the defect is specific to evidence admission, not to restore.

The manifest's own inventory shows the fault line. `evidence_spans` is
`export_restore_required` and comes back intact; **every table that decides
whether a span may be packed** — `evidence_reader_projections` (123 rows),
`evidence_admission_verdicts` (46), `evidence_admission_counts` (2),
`evidence_admission_count_state` (1) — is `derived_rebuildable /
rebuild_on_restore`. Since R2 established that search and pack read
`reader_text` from `evidence_reader_projections`, the likely chain is that those
projections are not actually rebuilt, admission cannot read text it cannot
project, and so it denies. The confirming measurement is the projection row
count in the restored store, which this pass had no public surface for — so the
mechanism is a hypothesis while the behaviour above is measured.

**This is the same class as `.56` and `.66`:** something classified as
rebuildable whose rebuild does not happen, with no surface reporting the gap. It
is the third instance recorded on `.2` today, and the first where the
consequence is lost user data rather than a wrong number.

Also found, smaller: `counts.issues` does not reach `degraded[]` in either
direction — the restore that lost nothing reported `issues: 3`, the restore that
denied 117 spans reported `issues: 0`, and neither produced a degraded entry.

**THE HYPOTHESIS ABOVE IS REFUTED, and the real finding is worse.** The
pre-registered test — count the projections in the restored store — was run
with `sqlite3 "file:<db>?immutable=1"`:

```
source    evidence_spans 123 | evidence_reader_projections 123 | verdicts 46
restored  evidence_spans 123 | evidence_reader_projections 123 | verdicts  6
```

Projections are **123 in both**. They restore perfectly. So the loss is not a
missing rebuild, and `pack_eligibility` is a column on `evidence_spans`, which
is `export_restore_required` — carried by the artifact, not rebuilt. Reading the
artifact itself:

| | admitted | quarantined | denied |
| --- | --- | --- | --- |
| source DB `evidence_spans.pack_eligibility` | 46 | 77 | 0 |
| exported `derived/cass/evidence-spans-0000.json` | **6** | — | **117** |
| same manifest, `recoveryInventory` verdict rowCount | **46** | — | — |

**One backup artifact contains two mutually inconsistent records of the same
fact**, and the restore is faithful to the wrong one. Re-creating the backup
from the unchanged store reproduces 6/117 exactly, so it is deterministic, not a
timing artifact. The 6 it keeps are a true subset of the DB's 46, and the 46 are
indistinguishable on `producer_kind` (`cass_import`), `instruction_risk`
(`none`) and `search_eligibility` (`admitted`) — the one clean separator is the
excerpt's shape: all 40 dropped spans begin `{"parentUuid":…` (ordinary
conversation messages) while the 6 kept are summary/timestamp records. Note also
that `evidence_admission_verdicts` has `CHECK (verdict IN ('admitted','denied'))`
— **no `quarantined`** — so a three-state column is being round-tripped through
a two-state channel, which accounts for the 77 exactly.

So the correct framing is: **`ee backup create` writes a backup whose evidence
is already 95% denied, and reports success.** The damage is baked into the
artifact operators keep and ship, which is why nothing on the restore side could
recover it. It is not confined to disaster recovery either — any handoff,
migration or shared-corpus workflow that round-trips a store loses 95% of its
packable evidence, at `--redaction minimal`, the gentlest setting.

### 18.8.1 Settled: the denial is intentional, and two narrower defects remain

**Both attributions above are wrong.** `redact_evidence`
(`src/core/backup_evidence_export.rs:60-118`) returns early for
`RedactionLevel::None` and otherwise ends:

```rust
if excerpt != row.excerpt || !provenance_admitted || auxiliary_changed {
    …
    row.search_eligibility = "denied".to_owned();
    row.pack_eligibility  = "denied".to_owned();
}
```

So **if the export redacted the excerpt, it denies the span** — defensible, since
a redacted excerpt is not the evidence. Swept across all five levels on one
store at one instant:

| `--redaction` | artifact `packEligibility` | `secretRedactionStatus` |
| --- | --- | --- |
| `none` | **admitted 46 / quarantined 77** | redacted 109 / clean 14 |
| `minimal` *(default)* | denied 117 / admitted 6 | redacted 117 / clean 6 |
| `standard` | denied 117 / admitted 6 | redacted 117 / clean 6 |
| `strict` | denied 123 | redacted 123 |
| `paranoid` | denied 123 | redacted 123 |
| *source DB* | *admitted 46 / quarantined 77* | — |

`--redaction none` round-trips eligibility **exactly**, including the
`quarantined` state — which also kills the "two-state channel" theory above
(that was reasoning from the `evidence_admission_verdicts` CHECK constraint
instead of measuring). Denial tracks redaction one-for-one at every level. And
note the `none` row: 109 spans were *already* redacted upstream by import-time
secret screening and keep their eligibility, so the export correctly
distinguishes "redacted upstream" from "redacted by me".

**What is still a defect, narrowed to three things:**

1. **The manifest contradicts its own artifact.** At `minimal` the
   `recoveryInventory` reports `evidence_admission_verdicts rowCount 46` while
   the span artifact in the same file holds 6 admitted. One describes the source
   store, the other what was exported, and nothing distinguishes them. Not a
   design decision — an inconsistency inside a single file, detectable with no
   second store.
2. **Nothing says the backup is not recovery-grade for evidence.** At the
   default level `backup create` reports `status: "completed"`, `degraded: []`,
   `issues: 0`, and restore reports `evidenceSpansRestored: 123`. All true, all
   reading as full fidelity, with no signal that 117 of 123 spans will be
   unpackable and that `ee index rebuild` cannot recover them. `degraded[]`
   exists for exactly this, and the response *was* affected.
3. **The default is the lossy one.** `--redaction` defaults to `minimal` while
   this bead's goal is "lossless, privacy-preserving recovery". Those are in
   real tension for evidence excerpts and the default silently picks privacy;
   the configuration that meets the goal is neither the default nor signposted.

Cheapest arms: emit a degraded entry naming the counts and the
`--redaction none` repair; assert the manifest's internal invariant; and pin
both measured properties — that `none` reproduces the source histogram exactly,
and that at `minimal` the denied count equals the redacted count, since that
equality is what makes the denial defensible rather than arbitrary.

**Method note on myself.** Three write-ups, two wrong attributions, and the same
move corrected both: stop reasoning about the mechanism and measure one more
variable. The projection count killed version 1; the five-level sweep killed
version 2. Each was one command, and `--redaction` was visible in
`backup create --help` the entire time. The instrument was fine here — the
theory kept outrunning the data.

What is genuinely good and retires part of `.13`'s PROBLEM statement: the
dry-run non-mutation contract **passes**, measured with the control that makes
it non-vacuous (two pure filesystem snapshots with nothing between are
identical; a read-only `ee audit timeline` moves `.ee/ee.write.lock`; `backup
create --dry-run` moves *nothing at all*, so it perturbs the store less than a
read does). The `db.check_integrity` dry-run failure in the PROBLEM statement
does not reproduce. The durable-vs-rebuildable inventory exists and is good —
108 tables, each with `owner`, `disposition`, `coverage`, `rowCount` and
`schemaCovered`. And export is understated rather than incomplete: all 14
sessions and all 123 spans ship under `derived/`, not in `records.jsonl`.

### 18.9 Two P0 test suites executed for the first time, and the runbook was inside the test

The dispatch lane costs ~32 minutes and is idle most of the time, so the highest
-leverage use of it is grading suites that nobody has ever run. Two P0 beads own
test files named after themselves. Both files compile, both are mounted into
live shard targets, and neither had a recorded execution.

**Finding: the test target names are not the file names.** A first dispatch
failed instantly with `error: no test target named 'index_retention_e2e' in
default-run packages`. Files under `tests/` are `#[path]`-mounted into shard
targets in `tests/suites/`, so a test's real id is `<file_stem>::<fn>` and the
target is the shard. Six test files are named for still-open beads; all six need
the shard+module-prefix form, not their own name.

#### `.42` (retained index generations): 3/3 green, three of six acceptance bullets

`--test integration_g_m -- index_retention_e2e::`, announced 3, passed 3,
failed 0, reconciled, one `Running` line, one summary, 132.33s. The arms are
real product behaviour, not self-tests: `vacuum` previews 5 planted stale
copies and deletes none, `--apply` reclaims exactly those 5 and writes an audit
row, a second `--apply` reclaims nothing, and 8 consecutive `remember` calls
each hold retained ≤ 2 **while the live generation strictly advances** — that
second conjunct is what stops the bound being satisfied by publications that
stopped happening.

Not proven, and not rounded up: the write count is 8, not the acceptance's
1,100, so the allocator's 0..1000 ceiling — the bead's actual hard-failure mode
— is untouched. The 28 inline GC unit tests, which are where every negative
bullet lives (never reclaim the active generation, a leased one, live staging,
or a rejected-quarantine dir), have also never been executed; they sit in the
lib target, whose unfiltered run exits 101 on 11 chronic failures, so they need
a module filter to be gradeable at all. And `scripts/e2e_index_retention.sh`,
which the acceptance names, does not exist — it is the only item with nothing
behind it, and also the only one that would produce the per-write BYTES series
the disk-bound claim is about. The integration test counts directories.

#### `.10` (source-attested retrieval oracle): the instrument passes its own calibration, and has never been pointed at anything

`--test integration_n_r -- retrieval_index_regression_oracle::`, announced 55,
passed 53, failed 0, **ignored 2**, reconciled. Read the 2:

    concurrent_retrieval_over_one_generation_is_classified
      ... ignored, "oracle: point it at a candidate deliberately"
    read_only_window_attribution
      ... ignored, "attribution probe for the durable-mutation red; run it deliberately"

The 53 green are `classifier::*`, `attestation::*`, `build_environment::*`,
`model_cell_controls::*` — the oracle's self-tests. They prove the instrument
works, and the module header is explicit that this is deliberate: the live probe
is `#[ignore]` because under swarm load `Inconclusive` is the likely outcome and
a load-dependent red in a shared suite is the manufactured-wrong-answer failure
the design exists to prevent. That reasoning is correct. The consequence is that
the bead's decisive bullet — "reproduce or fail to reproduce the released-binary
divergence; either outcome becomes the implementation baseline" — has no
evidence either way, and a green on 53 calibration tests must not be read as
one. That would be bd-2phcw's three-shapes defect from the other side: a
verdict that does not vary with the property, because the property is never
read.

**The dispatch this bead needed was written into its own refusal path.**
`tests/retrieval_index_regression_oracle.rs:756` — the message `attest_fields`
emits when `ORACLE_REQUIRE_ATTESTATION=1` finds an unattested candidate — spells
out the whole command: which `VERGEN_*` to forward, why `VERGEN_GIT_DIRTY=false`
is honest only under a no-overlay baseline, and that `scripts/rch_verify.sh`
spells the same thing `--treeish <sha> --committed-tree`. Somebody wrote the
runbook into the error text and nobody ran it. Dispatched now on the pinned
lane, which is acceptance bullet 1 verbatim, with `--event-log` for bullet 6 and
a pre-registered reading of all four verdict classes recorded on the bead before
the result returns.

**Mechanical finding worth keeping: `rch exec --job` can never carry a committed
baseline.** `--job` is mutually exclusive with `--clean-overlay` (exit 2) while
`--base`/`--no-overlay` *require* `--clean-overlay` (exit 1). So the lane that
gives you `--result-dir` and a shell body is working-tree-sync only, and cannot
satisfy a source-attestation bullet at all. That is why the test prescribes a
plain `rch exec`; it is not a flag combination to work around. The gradeable
form of two ignored arms is one cargo invocation, because libtest accepts
several filters after `--`.

#### The pattern, now measured twice more

§18.5 said the project's default outcome for a correct fix is that it stays
open, because there is no local cargo, Actions is off repo-wide, and the probe
is red. These two beads sharpen it: the code was written, the tests were
written, the runbook was written, and the only missing step was somebody
spending 32 minutes of an idle lane to turn any of it into a verdict. `.42` was
already carrying two independent readings — a source audit on 2026-10-20 and a
black-box measurement on the shipped v0.18.0 — and still needed a third before
anyone would close it. Writing the test is not the expensive part here.

### 18.10 The arithmetic behind §18.5, and the single action that answers it

§18.5 described the pattern — a correct fix's default outcome here is that it
stays open — as an observation. It is measurable, and the number is larger than
the two beads §18.9 happened to find.

**26 open beads have a test file that names them. Six are P0. The 38 citing
files land in only 14 cargo test targets.** Measured at cf0df2719 by matching
every open/in_progress/blocked bead id against the text of all 531 files under
`tests/`, requiring the character after the id not to continue it — a bare
substring test credits `…1azkt.1` for every citation by `.10`, `.11`, `.13` and
`.18`. The targets concentrate hard: `integration_a_d` alone carries seven
beads, `integration_g_m` five, `integration_s_z` five, `integration_n_r` four.

So one dispatched `cargo test --locked --no-fail-fast --tests` run grades every
one of them, for the price of one build.

**The prior for what that run returns is already in the tracker, and it is
emphatic.** bd-hwye2 enumerated 33 red rows in `integration_s_z`, split them by
a two-host two-base intersection, and re-measured its 16-row Group B at HEAD on
2026-10-17: **15 were already fixed; 1 was real.** Its author's own summary is
"Group B is clear." A 94% stale-red rate in the only sample anybody has taken
is the argument.

Filed as **bd-z368i** (P1), `related` to bd-hwye2 (the prior), bd-lkizl (85
closed beads citing a compile as behavioural proof — the same delivery
mechanism), and to `.10` and `.42`.

What the bead deliberately does NOT claim is that 26 beads become closeable. The
counter-example is `.10` from §18.9: its named target ran, 53 passed, 0 failed,
and the bead correctly stays open because the 53 are the instrument's own
calibration and the two product-pointing arms are `#[ignore]`d. **A test file
citing a bead is not a test proving it.** The deliverable is therefore a
per-bead evidence table with ignored counts reported separately and never
folded into passed, and "its test does not test it" admitted as a third
legitimate outcome beside green and red.

Two grading constraints are load-bearing rather than stylistic, and a
multi-target run is more exposed to both than the single-target runs in §18.9.
`--no-fail-fast` is mandatory, because cargo stops at the first failing target
while the command still reads as the broader check. And `tail -1` is wrong by
construction: several `ee` tests spawn children that emit their own complete
libtest summaries onto the same stream, sometimes before the parent target
finishes, so the summaries must be summed and reconciled against the `running N
tests` announcements per target. `--lib` stays out of the same invocation
entirely — its 11 chronic failures make the run's exit status uninterpretable,
and it needs its own filtered dispatch.

### 18.11 The oracle fired: RACE_REPRODUCED, and the cause is not what the shape suggests

§18.9 reported that `.10`'s instrument had never been pointed at a candidate. It
has now, and it returned a verdict: **`RACE_REPRODUCED`** on `pack.hash`, at an
attested commit. This is the first product classification this bridge has for
the retrieval/index divergence, and `.10`'s gate — "no code fix lands before
this classification" — is discharged.

    base          cf0df2719        gitDirty false   sourceState clean
    target        x86_64-unknown-linux-gnu   profile debug   version 0.18.0
    featureSet    embed-fast,fts5,graph,json,lexical-bm25
    binarySha256  503054924fea…7e7bde2
    franken-stack version-identical to franken-stack.lock, 9/9 declared
                  families, 0 mismatches (checked, not assumed)
    run           announced 2, 1 passed 1 failed, reconciled, one summary, 828s

Pack only. Search was `RACE_ABSENT` in all three rounds with 8/8 probes agreeing
and `results.order` byte-identical between the warm and cold serial reads;
`indexInvisible: []` throughout, so the `.66`-shaped condition did not occur
here. `read_only_window_attribution` PASSED, so the durable-mutation-under-
read-only red does not reproduce either.

**The whole run contains exactly two pack hashes**, and which windows got which
is the finding:

    serial baseline (serialIsFirstTouch)  65aac94e…
    round 0, 8 concurrent probes          65aac94e…   agree
    round 1, 8 concurrent probes          cd61f5a5…   diverge
    round 2, 8 concurrent probes          cd61f5a5…   diverge

So it is **not** a race among simultaneous readers — all eight concurrent probes
agree with each other in both failing rounds — and it is **not**
serial-vs-concurrent either, because round 0 was concurrent and agreed. The
shape is **early vs late**: the first two pack windows produce one hash and
every later one produces the other, stably. Filed as **bd-wubqf** (P0), since
"same workspace → byte-identical context pack hash" is listed in AGENTS.md
under Determinism (non-negotiable), and the failure is a function of how many
packs a workspace has already served — which is how a test that passes in
isolation fails in a suite and makes the suite look like the problem.

**I nearly attributed this to the wrong bead, and the discipline that caught it
was the one §18.8.1 cost three write-ups to learn.** `bd-ve7c6` ("pack hash
binds live runtime measurements: `queue_depth` and `retry_after_ms` are
interpolated into hash-bearing degradation prose") predicts this signature
almost exactly, and it is filed twice over as "found by reading, not by
execution" — so this run looked like its missing proof. The data refuses it: the
hash-bearing degraded set is byte-equal on both sides of the divergence
(`embed_model_unavailable,pack_assembly_elapsed_over_budget` on the serial
baseline and on every concurrent probe), and neither code `bd-ve7c6` names fired
anywhere. An identical canonical input cannot carry a hash difference. That
negative result is recorded on `bd-ve7c6` itself, because the dangerous outcome
was not being wrong for an hour — it was leaving a dispatch on the record that a
later reader would cite as confirmation.

**The cheap discriminator is pre-registered rather than theorised**: re-run the
serial baseline *after* the concurrent rounds. If it reports `cd61f5a5`, the
variable is accumulated state and "race" is the wrong frame entirely; if it
reports `65aac94e`, the concurrent context really is the variable and round 0 is
the anomaly. Nothing else in the captured evidence separates those, and they
need opposite fixes. The oracle already takes a cold serial read and stamps
`serialIsFirstTouch`; it simply never re-baselines at the end.

**Two instrument defects, found by using the instrument.** The final verdict
reports "round 3" and "round 5" when only rounds 0–2 ran — those are flat
indices over the six (round, kind) windows, so a reader who trusts the verdict
looks for rounds that do not exist. And the verdict diffs hashes without diffing
selections: it captured `pack.selection` for the serial baseline and none for
the concurrent probes, so it can say the hashes differ but not what differs,
which is exactly what attribution needs next.

**`.56` got independent confirmation for free**, and in the configuration that
settles it: **25 of 25** pack invocations emitted
`pack_assembly_elapsed_over_budget` — one serial plus 3 × 8 concurrent, at
1.6–2.0 s against a 500 ms budget — while every probe ran
`embed_backend: hash_fallback` with `embed_model_unavailable` and the index
reported `embeddingMode: deterministic_hash`. There was no model to load, so the
alternative story that the warning honestly reports a one-off model load is
closed off: there is nothing to subtract and the warning is still universal.

**`.10` is NOT closed, and that departs from what I pre-registered.** I wrote on
the bead that a semantic red would close it as the baseline. Two acceptance
bullets are unmet: the cold/warm MODEL cells were never exercised (`cell:
"none"` throughout — `ORACLE_MODEL` was deliberately left unset because the
model cells need worker network and "no network is INFRA_ERROR", which would
have bought an unattributable non-verdict instead of this classification), and
bullet 1's pinned-Franken-stack lane is blocked by **bd-zpr8x**. The
franken-stack came back version-identical to the lock, but `rch exec` does not
materialise siblings at lock *revisions*, so the revisions stay unattested.
Saying so beats closing on partial acceptance, which is the pattern the
honesty-only / implements-surface taxonomy exists to prevent.

### 18.12 Correction to §18.11: the oracle had fired before, and the test written to catch it samples the wrong side of the split

§18.11 says the oracle had never been pointed at a candidate. That is wrong, and
the refutation was inside the bead §18.11 is about. `bd-reality-core-convergence-1azkt.10`'s
own description, bullet B4, records it:

> The live oracle HAS gone red before, organically: RACE_REPRODUCED at 294d9ca95
> on 1azkt.2 (pack.hash, serial vs concurrent, stable across rounds 1/3/5).
> Today packs agreed.

There are at least four live runs on the record — 294d9ca95 RED, b0b011c8 GREEN,
f1cbd63 GREEN, cf0df2719 RED — so yesterday's was the second red on this leaf,
not the first run of the instrument. Every measurement in §18.11 stands; its
framing as a first observation does not. Corrections are on `.10`, `bd-wubqf`
and `bd-ve7c6`.

**The September cause is ruled out for the October run, which matters because
"it regressed" is the obvious wrong first guess.** The 2026-09-17 sequence on
`bd-...1azkt.2` is a complete closed loop inside three hours: `RACE_REPRODUCED`
at 18:51, an always-on sequential probe written at 19:02, a *vacuous miss* at
19:49 (`cargo TESTNAME --exact` matched nothing, 649 filtered, zero tests ran —
CLAUDE.md's trap 2, caught by its own author), the real signal at 20:06 (green
on hash, **red on mutation**: the first `--read-only` pack created
`.ee/pack-slots/standard-00.lock`), the fix at 897250ccd, and the concurrent
oracle re-run `RACE_ABSENT` at 20:49. Yesterday's evidence records
`workspaceFiles` 152 → 152 with `rowFindings: []`, so no lockfile was written by
any of its 25 packs. Different mechanism, same leaf, five weeks later.

**And the comparison refutes §18.11's "early vs late" reading.** September split
at flat windows 1/3/5 — every concurrent round disagreed with the serial
baseline, which is serial-vs-concurrent. October had flat window 1 *agree* and
only 3 and 5 diverge, which is early-vs-late. One run each, pointing opposite
ways, so neither concurrency nor accumulation is established and the
discriminator is more necessary than when it was pre-registered. (Both runs
print flat (round, kind) indices as round numbers, which is why September reads
as "rounds 1/3/5" when only rounds 0–2 ran. That instrument defect has been
misleading readers since September, not since yesterday.)

#### The part worth more than either run

`sequential_read_only_packs_are_byte_identical_and_do_not_mutate_the_workspace`
is **not** `#[ignore]`d — it runs in the ordinary `integration_n_r` suite. It was
written within the hour of the September red, explicitly to isolate this leaf.
It takes **exactly two packs**.

October's run locates the fork: packs 1–9 share one hash, packs 10–25 share the
other, exactly two distinct values in 25 packs. A two-pack probe samples only the
agreeing side, so it reports `ok.` whether or not the defect is present — and it
did, staying green for the five weeks between the two red runs, on the one
always-on target that would have caught this. That is bd-2phcw's constant-green
case: the verdict does not vary with the property.

It is also the cheapest repair in this document, because nothing had to be
built. The harness, the tree digest, the mutation diff and the assertion all
existed; only the call count was wrong. `SEQUENTIAL_PACK_CALLS = 12` crosses the
measured boundary, the loop now reports every hash and the 1-based index of the
first fork (which call diverges *is* the discriminator, and a message that omits
it costs another dispatch), the per-call mutation diff is retained so the
September lockfile symptom would still be caught and attributed, and a **negative
control** is added that the two-pack version never had: after the twelve agreeing
packs a second relevant rule enters the corpus, the index is rebuilt, and the hash
is required to move. Without that arm, deleting inputs from the hash would satisfy
every other assertion in the test.

This runs with **no concurrency at all**, so it is a cleaner discriminator than
the one pre-registered on `bd-wubqf` (re-baseline serially after the concurrent
rounds), and that substitution is stated on the bead rather than made quietly.
Both branches keep their pre-registered readings: a fork means accumulated state
and "race" is the wrong frame; agreement means the concurrent context is the
variable and round 0's September/October disagreement becomes the thing to
explain.

Unverified as of this entry: `cargo fmt --check` passes, so it parses, but cargo
does not run locally and the in-flight 14-target `bd-z368i` dispatch froze its
snapshot before the edit. No verdict on this change can be read off that run.

## 19. Comprehensive reality check — 2026-10-31 to 2026-11-01

### 19.1 Verdict and evidence boundaries

**The memory product is real; convergence is not demonstrated.** This is no
longer a walking-skeleton implementation problem. The remaining critical work
is to make retrieval identity, recovery, quality, operational limits, and the
verification path agree on one reproducible candidate. More command surfaces
will not establish those properties.

This pass read all 1,838 lines of `AGENTS.md`, all 3,495 lines of `README.md`,
all 3,721 lines of `COMPREHENSIVE_PLAN.md`, and the complete prior 2,969-line
bridge. It applied the reality-check skill and all five of its references,
then inspected the critical implementation, test, dependency, release and
tracker paths. It did not exhaustively review every Rust function or establish
a comprehensive security proof.

The audit separates three populations:

| Population | Identity | What evidence about it means |
| --- | --- | --- |
| Source baseline for the remote run | `0a626d91277c08df3f5aff472cffe0c1cee1d41b` | Explicit immutable input, not a moving `HEAD` |
| Published native artifact | v0.18.0, source `969f0cbf19a5fdaa367328350c937cf566063efc`, clean, release, aarch64 Darwin | Shipped behavior only; 1,326 commits behind the source baseline |
| Installed PATH executable | v0.14.2, source provenance unavailable | Environment admission only; never current product evidence |

Peers advanced the checkout during the audit. Source readings and local static
checks therefore describe the observed checkout, while the remote command
retains the explicit baseline above. The README delta was read too: 35 new
lines describe daemon routing, feedback-triggered local fallback and resident
search contracts. Those changes have no behavioral verdict from this run.
A later moving tip cannot inherit the run's verdict automatically.
The audit began October 31 in the local timezone and the remote verification
continued into November 1. Retained evidence timestamps use UTC.

The published archive's SHA-256 was independently checked against the GitHub
release asset digest:
`6e8cfd66997be4a631e30125ea86b3a86a01958dbc6abf33ce795d32813eec87`.
All behavioral probes used a fresh workspace and private HOME/XDG directories with
`EE_EMBED_DOWNLOAD=off`. They did not inspect or modify the operator's memory
database. Raw commands, responses, errors and reports are retained locally at
`/private/tmp/ee-reality-20261031.m9d4VS`; the measured facts below are retained
in this tracked document so the conclusions do not depend solely on temporary
files. That directory contains no claim of a complete candidate capsule.

### 19.2 Fresh runtime evidence about the shipped release

The small offline experiment seeded two release-related memories and an
unrelated gardening memory. Assertions inspected result and pack item arrays,
not echoed queries or a substring anywhere in the response.

| Experiment | Observed result | Scope of conclusion |
| --- | --- | --- |
| `init`, then three `remember` calls | All successful; three indexed documents | Manual capture persists and indexes on the release |
| Search for formatting before release | Exactly the two relevant memory IDs; gardening excluded | Useful lexical retrieval on this controlled corpus |
| Nonsense query | `resultCount: 0`, empty results | An honest no-match, not a missing-index error |
| `pack "prepare release" --source-mode lexical_only --max-tokens 1500` | Two relevant items, provenance on both, 23 content tokens within budget | Core packing is useful; this is not a whole-envelope token bound |
| `why` on the remembered rule | Found; latest pack selection names the same pack hash and a stored replay ledger | Explanation connects durable memory to the actual pack |
| Helpful `outcome` | Recorded event, audit ID, positive count 1 | Feedback recording works; it does not prove calibrated future ranking |
| Native validated rule with a source memory | Stored and indexed; later pack contains an item with `entityKind: rule` | Typed rules reach production packing alongside memory entities |
| Backup create → verify → side-path restore → search | Three memories, one feedback event, one pack and its two items restored; relevant memory IDs searchable again | Small memory/history recovery works; no CASS evidence was in this backup |
| Twelve sequential read-only packs with one fixed `--as-of` | All twelve return one non-null hash; file content, size and mtime snapshots unchanged | Stable fixed-clock, serial, lexical packing in this small release fixture |
| Change selected corpus under the same future `--as-of` and request | Selection and hash change | The repeated-hash check is not satisfied by a constant hash |
| `preflight check` on a destructive-command string | Exit zero; risk match with builtin provenance | Advisory behavior works; the command string was never executed |
| `maintenance status` | Real job/history response | Discoverability only; maintenance execution is not proved here |

Single observed command durations were approximately 0.21–0.25 seconds for the
three initial writes, 0.17 seconds for relevant search, 0.38 seconds for the
first valid pack and 0.06 seconds for `why`. These are diagnostic observations,
not percentiles, SLO evidence, neural performance, or a replacement for the
shape-corpus series in §18.7.

The failed exploratory invocations were retained too. `lexical` is not the
accepted source-mode spelling (`lexical_only` is); a validated rule requires
source evidence; `maintain` is not the command (`maintenance` is). These are
probe corrections, not product defects. The twelve-pack result does not close
`bd-wubqf`: its failing concurrent conditions and later source candidate differ.

A second, broader offline release experiment ran the current shape-corpus
probe with `--target-records 0`, retained workspaces and output, and downloads
off. This means the generator's **123-record base corpus**, not an empty
corpus. Its fixture CASS adapter supplied 14 sessions: 46 spans were admitted
and 77 quarantined by record/projection policy. The default seed is 43 and
the query split is `all`, so this is not a held-out quality estimate.
Across 40 judged queries:

| Measurement | Fresh result | Meaning / limit |
| --- | --- | --- |
| Scenario hit in top five | 39/40, **0.975** | Retrieval usually finds the judged scenario |
| Exact labeled recall@5 | **0.7000** mean | Different from finding any span in that scenario |
| Pack session/scenario precision | 88/247 items, **0.3563** | Most items are outside the oracle's judged-relevant sessions; this is a session-level proxy, not exhaustive human relevance annotation |
| Explicit-distractor FAR | 5/247, **0.0202** | Counts named distractors, not every unrelated session |
| UTR | **0.9996**, 36,468 content characters | The instrument's character-based scaffolding proxy; readable content is not necessarily relevant content |
| Proposal quality | Five proposals; precision **1.0**, recall **5/6** arcs, zero marked pollution | Synthetic incident arcs; not operator-history generalization or completed apply/retrieve proof |
| `ask` | 14/40 answered, all with a judged-scenario citation; all negative queries abstained | Selective usefulness on this corpus; not universal answer coverage |

The relevance gap is visible in the retained output, not only a metric: query
`q01`, “how do I release a crate to crates.io”, packs an espresso-descaling
answer alongside useful release evidence. Therefore UTR/PAP/FAR meeting their
current numeric targets must not close `.11`/`.12` or `.50` while pack
precision and downstream usefulness remain unproved. Existing owners now
carry this example and must preserve held-out relevance/recall/abstention
controls; an empty pack cannot fix precision. Do not claim that every item
outside a judged session is necessarily wrong without auditing that judgment.

The positive probe exits zero in **report** mode. A matched negative run
deliberately skips import, then exits **2** with an explicit harness-error reason
instead of presenting the empty store as measured product recall. Its output
still contains diagnostic zero/null fields, so consumers must honor the error
and exit code. Both runs use the same verified release and retained 123-record
corpus shape; neither uses a genuine CASS executable or private history.
Observed pack/search medians were 0.241/0.191 seconds; the two controls ran
concurrently, so these are diagnostic series, not a controlled performance
baseline. A single corpus size establishes no write-cost slope.

A third isolated release experiment copied the four explicit memories from
the North Star release-advice fixture. The exact task, “what should I know
before releasing this project?”, returns the test-before-release rule but
omits “Never force-push to main branch during release.” It uses only 10 of
4,000 content tokens. Search with the same question also returns only the
first rule; search for “release” retrieves the exact missing ID alongside two
other release records. This localizes the observable loss to retrieval for
that task, rather than a missing record or pack budget. The run uses the
honestly reported offline hash fallback; it is not a model-present verdict.
Existing `.11` and `bd-2mpct` now carry the exact fixture, positive direct-search
control and acceptance. The expected essential rule must not be weakened away.
`why-not` correctly reports the record absent from the candidate set, but its
provenance note contradictorily says “selected for context pack”; explanation
oracles must check that prose against the structured `selected: false` field.

### 19.3 Vision checklist, with implementation and proof kept separate

`WORKING` below applies only to the bounded experiment stated. `PARTIAL` means
a remaining product or coverage gap. `UNPROVEN` means a complete matching run
is absent from this audit, even where source and tests are substantial. A
command parser entry is never promoted to behavioral proof.

Owner suffixes such as `.13` refer to `bd-reality-core-convergence-1azkt`.
The promise column's “plan” references mean `COMPREHENSIVE_PLAN.md`; “bridge”
references mean this document. Current README scope and accepted amendments
take precedence over historical implementation examples in the older plan.

| # / Promise and source | Status | Evidence / remaining acceptance | Owner |
| --- | --- | --- | --- |
| 1. Local CLI without daemon or paid APIs — README, Design Philosophy 1–3 | WORKING, bounded fixtures | Fresh release loop executed with model downloads off; pinned-source core workflow test passes | `.19` consumes broader proof |
| 2. Rust/nightly, no unsafe core, required foundations — AGENTS, Toolchain; plan §§6–7 | PARTIAL proof | `src/lib.rs` forbids unsafe; SQLModel `FrankenConnection`, Asupersync command runtime and Frankensearch APIs are real; root/fuzz forbidden-dependency audits pass; selected pinned test targets compile | `.4`, `.18`, `.37` |
| 3. Ingest explicit facts, failures and rules — README, Quick Example; plan §30.4 | WORKING, small fixture | Persisted records and retrieved exact IDs; large/batch/cancel paths need candidate evidence | `.19`, `.17` |
| 4. Ingest CASS without duplicating its store — README, CASS Integration; plan §15 | PARTIAL | Fresh release imports 14 sessions / 123 spans from the fixture adapter; current trust, default-model activation, genuine-CASS and scale proof remain open | `.44`, `.45`, `.48`, `.66` |
| 5. Retrieve relevant material with honest scores — README, Explainable Retrieval; plan §27.5 | PARTIAL | Scenario retrieval succeeds on 39/40 queries, but only 88/247 packed items come from judged-relevant sessions; uncalibrated posture is honest, quality remains insufficiently established | `.11`, `.12`, `.30`, `.33` |
| 6. Neural default plus honest offline fallback — README, Graceful Degradation / Choosing a local embedding model | PARTIAL | Offline fallback named; current status now checks selected producer headers; no neural model/transition verdict from this pass | `.2`, `.16`, `.66`, `.70` |
| 7. Pack memories, native rules and evidence with provenance — README, Context pack controls; plan §19 | PARTIAL | Memory and native-rule release paths executed; current typed CASS, admission and generic entity contracts need full proof | `.45`, `.59`, `.60`, `bd-vp087` |
| 8. Reproducible pack identity and read-only behavior — README, Deterministic By Default / Pack replay evidence | PARTIAL | Twelve fixed-clock release reads and pinned-source L2 identity test pass; a separate family assertion has attributed timing-normalization drift; concurrent hash failure remains unresolved | `.2`, `.3`, `.10`, `bd-wubqf`, `bd-ve7c6` |
| 9. Explain selection and non-selection across typed entities — README, Explainable Retrieval; plan §21.5 | PARTIAL | Memory `why` traced to stored selection; typed `why-not` owner remains open | `.52`, `.17` |
| 10. Learn from sessions, feedback and corroborating evidence — README, Curation & rules; plan §§16–17 | PARTIAL | Feedback recorded; §18 demonstrates improved proposal quality; audited current end-to-end proposal → validate → apply → retrieve still required | `.46`, `.50`, `.59`, `.60` |
| 11. Maintain with bounded storage, decay and consolidation — README, Diagnostics / Limitations; plan §§16, 18, 30.11 | PARTIAL | Retention tests/history show progress; do not equate status output or eight writes with 1,100-write and byte-bound acceptance | `.16`, `.42`, `.55`, `.57`, `bd-1oep7` |
| 12. Recover all durable five-job state safely — README, Backup & Restore; plan §30.14 | PARTIAL | Small release round trip and all 24 pinned-source backup/restore tests pass, including tamper, redaction, history and CLI-family checks; evolved mixed CASS-store acceptance remains open | `.13`, `.14` |
| 13. Report evidence withheld during redacted recovery — README, Backup & Restore / Privacy & Trust | IMPLEMENTED, candidate proof pending | `backup_evidence_export.rs` now has source/export histograms, `rowCountBasis`, integrity checks and `backup_evidence_admission_reduced` | `.13`, `.14` |
| 14. Secrets, provenance, trust and workspace boundaries survive every path — README, Privacy & Trust; plan §22 | UNPROVEN as a universal property | Policy gates are present; this audit's public fixture is not an adversarial privacy/security campaign | `.12`, `.14`, `.17` and existing boundary owners |
| 15. PPR uses the required graph foundation — README, Graph-derived insights; plan §§7.5, 14 | PARTIAL, honest production degradation | `context.rs` explicitly disables production PPR influence when the pinned FNX API is missing; local reference tests are not upstream implementation proof | `.4`, `.15` |
| 16. Cancellation/crash safety and concurrent-writer integrity — plan §§4.8, 8, 10.2, 27.3 | UNPROVEN at this baseline | Requires killed/interleaved operations with durable-state and publication assertions, not compilation | `.3`, `bd-37r5a`, `.17` |
| 17. Stable JSON, schemas, renderers and consumed goldens — README, JSON output; plan §§20.3–20.5, 27.4 | PARTIAL | Exercised responses parse; source inventories and schema files are present, but many golden/byte contracts lack executed consumption | `.17`, `bd-qzr0v`, `bd-byte-compared-contracts-never-executed-feftl` |
| 18. Reproducible latency, import and growth targets — README, Performance; plan §28; bridge §16.5 | UNPROVEN for current candidate | Use §18's corrected lexical comparison, not the withdrawn 30× import claim; rebuild raw, same-config series | `.6`, `.47`, `.48`, `.50`, `.57` |
| 19. Independent team/mesh operation within accepted scope — README, Team confederation; bridge §15 | PARTIAL proof carried forward | Delegated two-host amendment stands; no new two-human, Windows or external-IdP proof is invented | `.8`, mesh verification matrix |
| 20. Optional daemon/MCP/serve/science capabilities — README, Configuration / MCP / Limitations; plan §§23–24 | PARTIAL / explicit scope | Inspect actual feature registry and production handlers; empty Cargo feature arrays are not implementation proof; core success remains independent of adapters | existing adapter owners, `.9` |
| 21. Health distinguishes ready, broken and unmeasured — README, Diagnostics / Troubleshooting; plan §21 | PARTIAL proof | Small release hash-tier index is ready and searchable; current producer-header checks address the old mechanism but need attributable acceptance | `.66`, `.70` |
| 22. One source-attested green verification candidate — README, Development & Verification; plan §27; bridge §15 | UNPROVEN | Current binary guard accepts stale same-version source; hosted Actions off; complete capsule not established | `.5`, `.18`, `.19`, `bd-sxalp` |
| 23. Install/release claims match downloadable artifacts — README, Installation status / Limitations | PARTIAL | Native archive verified and executed; published release lacks manifest/probe/SLSA/Sigstore assets named by remaining claims/gates | `.7`, `.9`, `.20`, `.21`, `.27`, `.68` |

The eight North Stars remain outcomes, not eight command names:

| North Star | Fresh evidence in this pass | What remains before full acceptance |
| --- | --- | --- |
| 1. Release advice | Exact release fixture misses the force-push rule in release offline mode and pinned-source neural mode | Recover essential advice for the natural-language task; prove the complete candidate scenario including imported evidence and verification history |
| 2. Async migration advice | Pinned-source North Star test passes | Broader Cx/Scope/cancellation guidance with exact positive/negative controls |
| 3. CI failure → reusable procedure | Both pinned-source manual promotion/search and promotion/pack tests pass | Actual CASS failure/fix arc → reviewed promotion → future retrieval |
| 4. Cold onboarding | Pinned-source conventions scenario passes | Broader useful first-task context and cold-start acceptance |
| 5. Dangerous-action advice | Advisory preflight works; pinned-source pack scenario misses the required `rm -rf` warning | Recover essential warnings; prove provenance under missing/failed optional stores |
| 6. Offline usefulness | Release retrieval/pack/why and pinned-source forced-degradation scenario pass | Larger corpus and all offline degradation branches |
| 7. Post-session learning | Feedback persisted and restored | Bounded proposal/apply audit, quality controls and future usefulness |
| 8. Concurrent agents | No new concurrency verdict from release probe | One immutable snapshot's integrity, visibility and cancellation histories |

`tests/suites/integration_north_star.rs` contains seven tests exercising scenarios
1–6, including two variants of scenario 3. Their manually seeded promotion loop
also exercises part of scenario 7. The full post-session learning scenario and
scenario 8 must remain explicit entries in the manifest, using their existing
learning and multi-writer suites; the shard's name does not establish all eight.

Two stale diagnoses should not drive new implementation. Current
`read_index_metadata_for_selection` resolves the selected workspace producer,
and `verify_selected_index_producers` compares the full vector-header producer
revision and dimension, including hash indexes. This addresses the mechanism
described in `.66`'s October 23 comment; reproducing that old comment alone is
not a reason to write the fix again. Similarly, the current backup inventory
explicitly distinguishes source and artifact histograms and checks the
authenticated artifact bytes. Both are implementation progress with acceptance
proof still to reconcile, not evidence that the old defective source remains.

The quality-gate distinction is equally concrete: the current
`scripts/real_shape_corpus/probe.py` constructs `mode: "report"` and identifies
its CASS provider as the fixture adapter. `verify.sh` invokes its **self-test**,
not a candidate corpus evaluation. That is useful instrument coverage but does
not discharge `.50`'s enforced, pinned-CASS release suite or `.62`'s own-history
measurement. The generated shape corpus, a genuine CASS executable, and private
own-history evaluation are three separate evidence populations.

### 19.4 Verification reality: green checks answer different questions

Fresh checks passed: `cargo fmt --check`, the root/fuzz forbidden-dependency
audit, vision coverage, and eleven Python guards covering action pins,
degradation classification, spawn isolation, golden consumption, production
reachability, shard coverage, step assertion isolation, graph routing,
boundary inventory, RCH remediation guidance and RCH documentation examples.
The external toolchain volume was mounted before trusting the format result.
The shape-probe self-test also passed **34/34 binary-free arms**, including
positive and negative platform, environment, diagnostic, metric and shape
controls. It explicitly skipped its end-to-end controls because no `--ee`
was supplied; those skipped controls are not included in this pass count.

**The separate closure audit is RED.** With automatic reopening disabled,
`scripts/closure-lint.sh --audit --json` exited 1 after auditing 232 relevant
closures, matching 122 existing baseline exceptions and finding one remaining
violation: closed `.67` lacks `tests/golden/probe-fail-closed.snap`. This is a
closure-contract failure, not evidence that the repaired probe is broken.
It is recorded on existing owner `bd-qzr0v`. The repair must demonstrate a
consumed behavioral contract (or a deliberately specified alternative for this
Python instrument); adding a decorative snapshot is not acceptance. The audit
did not reopen any bead or expand the exception baseline.
The verification-drift guard separately exits zero with `count: 0`: the red
gate has an open tracking owner. That is a tracking verdict, not a successful
closure audit. `verify.sh` can continue past tracked closure drift, so its
stage result must not erase the underlying violation from candidate evidence.

Three denominators prevent these passes being misread:

- Vision coverage: **146/146 documented surfaces present**, zero parser gap;
  **140/146 have source-level invocation witnesses**, six accepted unwitnessed
  surfaces. Witness discovery is not execution or assertion quality.
- Golden consumption: **2/113 files in `tests/golden/` have identified
  byte-consuming calls**; 111 do not. This is a source census of that directory,
  not execution proof or a claim about all snapshot locations. The guard
  deliberately enforces the existing floor of two.
- Spawn isolation: **270 unisolated spawn functions across 206 files** remain
  at the accepted baseline. Green means no growth, not universal isolation.

Live GitHub inspection found **88 workflows: 85 individually active and three
manually disabled**, while repository Actions permissions still report
`enabled: false`. Individual workflow state does not override that setting.
The newest run is the failed CI Static run from October 8 at `341586ed4`:
[retained GitHub run](https://github.com/Dicklesworthstone/eidetic_engine_cli/actions/runs/37856761808).
No repository settings or workflow dispatches were changed by this audit.

The existing same-version guard was executed directly with its documented
`REPO_ROOT` environment. It returned zero for the published 0.18.0 binary
against the newer 0.18.0 source. This confirms `bd-sxalp` without running a
current-source suite or regenerating a golden under the wrong artifact.

The pinned candidate command for this pass is:

```bash
scripts/rch_verify.sh --pinned-franken-stack \
  --treeish 0a626d91277c08df3f5aff472cffe0c1cee1d41b \
  --build-admission-ee-bin /Users/jemanuel/.local/bin/ee -- \
  cargo test --locked -j 2 --no-fail-fast \
    --test e2e_core_workflow --test e2e_backup_restore_roundtrip \
    --test pack_quality_contracts --test integration_north_star
```

It uses the existing APFS export image on the external drive and retains
wrapper proof plus an event log. The installed binary is used only for build
admission. This command covers four targets, not all targets/features, clippy,
the ignored concurrency oracle, all eight North Stars or a complete release
capsule. Remote compilation completed in **56 minutes**. The command completed
on November 1 UTC with exit **101**, `timed_out: false`, and an attributed
remote test failure. All four target announcements were present and every
announcement reconciled with its terminal summary:

| Target | Announced | Passed | Failed | Ignored / filtered | Runtime |
| --- | ---: | ---: | ---: | ---: | ---: |
| `e2e_backup_restore_roundtrip` | 24 | 24 | 0 | 0 / 0 | 1,379.65 s |
| `e2e_core_workflow` | 13 | 12 | 1 | 0 / 0 | 569.82 s |
| `integration_north_star` | 7 | 5 | 2 | 0 / 0 | 1,084.80 s |
| `pack_quality_contracts` | 8 | 3 | 5 | 0 / 0 | 37.08 s |
| **Total** | **52** | **44** | **8** | **0 / 0** | |

The all-target log grader correctly returns non-green. Its FIFO target labels
lag when Cargo's stderr `Running` lines arrive after buffered stdout; those
labels are advisory. The table above reconciles the actual named test blocks,
distinct target inventories and all four announcements, rather than trusting
the shifted labels or the final summary alone.

The retained `ee.rch.verify.v1` proof resolves the requested source exactly,
verifies remote materialization of all seven pinned dependency repositories,
and records an unchanged Cargo lock and zero local Cargo processes. Source
manifest hash is
`sha256:6181de9501678ad98a48d355b22537cfb93ca5efe5bc16e9d2d0ee2f4c225e67`;
dependency manifest hash is
`sha256:357d7eef68d68095c662c7ffc22815b415b7e322001bce4920a99b411e900ffb`.
The separate structured oracle channel reports `not_observed`; the retained
libtest output supports these counts, not a complete candidate capsule.

The core failure is precisely attributable. The family scenario's later
fresh-versus-cached comparison normalizes the three SLO fields but omits the
already registered timing-degradation channel. Structural comparison finds
exactly four differing leaves: the message and severity of
`pack_assembly_elapsed_over_budget` in both degraded arrays (1,101 ms/low
versus 15,210 ms/medium). Pack hash, canonical snapshot digests, items, family
metadata and rendered text match. The companion L2 identity test uses both
shared normalizers and passes in this run. This is test-contract drift, not
evidence that family logic or canonical identity failed; it remains a red test
until repaired and rerun. `.17` and `bd-z368i` now contain the reproduction and
specific acceptance: retain raw hash, resource/admission, deterministic
degradation and read-only invariants, normalize only the registered channel,
and prove a non-timing mutation still fails. The timings do not establish a
controlled performance comparison.

The North Star release failure is a product-quality observation on the pinned
source, not just the older offline release: output reports `neural_local` and
hybrid selection, retains only the test-before-release rule, and explicitly
omits all three other memories as `below_relevance_floor`. The reported
heuristic elbow cutoff is 0.3999; weak semantic evidence is 0.3426 against
0.3500. This identifies admission as the observed exclusion stage; it does not
prove which scoring/calibration repair is correct. The cleanup scenario fails
because `rm -rf` is missing from the warning pack; its test omits the full pack
from the failure diagnostic. Existing `.11`, `.12` and `bd-2mpct` own the
quality/coverage repair, preserving exact essential-rule assertions and
irrelevant/denied controls. Model-present and offline evidence stay separate;
this run does not attest a hermetic model artifact.

The five pack-quality reds need two kinds of repair. Four tests—stable fields,
artifact paths, lexical branch and outcome feedback—discard JSON stdout when
the evaluator exits nonzero and report only empty stderr. The evaluator can
return a valid regression/inconclusive report with a nonzero status, so the
retained failure text alone does not establish a process error or its product
cause. Preserve both streams, exact exit status, report and evidence artifacts
before attributing them. The fifth compares complete consecutive reports but
does not normalize the fresh `ee-eval-pack-quality-*` artifact/workspace paths;
source inspection establishes a sufficient source of inequality, not the full
unretained runtime diff. `.17`, `.12`, `bd-z368i` and existing isolation owner
`bd-ku1lx` carry the follow-up. Assert meaningful semantic equality and exact
membership, validate artifact existence/content independently, and retain a
real selected-ID mutation that must fail. Do not accept arbitrary nonzero
results, scrub whole reports, or regenerate the golden before attribution.
The three passing pack-quality tests cover schema registration, diagnostic
format and allowed verdict strings; their passes do not establish pack quality.

### 19.5 Bridge refinement: converge existing owners

Initial tracker snapshot: **4,948 records**, comprising 4,628 closed, 268 open,
16 in progress, 33 explicitly blocked and three deferred. The 320 nonclosed
records include 27 P0, 90 P1, 166 P2, 36 P3 and one P4. The ready/blocked query
counts use different predicates and must not be substituted for these status
counts. No completion percentage is inferred from historical closures.

The substantive gaps already have owners. Finishing them **against their full
behavioral acceptance** can close the scoped vision. Closing the previously
linked children alone was insufficient: the blocks-only closure of `.22`
contained 108 nodes but omitted several later mandatory owners.

Nine explicit `.22` blocking edges were added:

- `bd-wubqf`: unresolved pack identity failure.
- `bd-fy92m`: delivery coverage, transitively including
  `bd-actions-disabled-repo-wide-33mfm`.
- `bd-no-compile-gate-before-a-commit-lands-qdxc0`: compile library and test
  targets before publishing a source verdict.
- `bd-no-runnable-current-ee-binary-on-the-mac-wu6ay`: provide an executable
  source-matched native verification route, or an explicit scoped equivalent.
- `bd-z368i`: execute and reconcile the existing acceptance tests; retain
  ignored/ungrounded outcomes separately.
- `bd-qzr0v` and `bd-byte-compared-contracts-never-executed-feftl`: consume the
  contracts that closures and claims rely upon.
- `bd-sxalp` and new child `bd-sxalp.1`: source-bound binary admission and
  independent proof using genuine matching and stale same-version binaries.

The blocks-only closure now contains **120 nodes**. `br dep cycles` reports
zero active cycles; one all-closed historical cycle is reported separately.
`bv --robot-plan` completed with complete source authority but explicitly
skipped cycle computation, so it is not the cycle proof. An attempted child
blocking on its containing parent was rejected by `br` before mutation; the
final graph uses direct rollup prerequisites and parent containment instead.
The final `bv --robot-triage` also completed against all 4,949 records with
complete, non-stale source authority. Its leading picks were the canonical
verification owner `.5`, repository-wide Actions restoration, and hermetic
inputs `.18`, consistent with the first workstream below.

The existing `bd-sxalp` description was revised in place. Its former
release-bump/development-version alternatives only shortened the stale interval.
The new acceptance binds independently expected source, build state, target,
features and dependency proof to the executed binary, accepts legitimate exact
source cache reuse, refuses unknown identities, and detects replacement after
admission. It preserves environment-only admission and explicitly labeled
published-artifact audits. The companion tests must fail both a semver-only
guard and a guard that refuses everything. No product bead was closed.

Work order and concrete completion evidence:

| Order | Existing files / owners | Required outcome |
| --- | --- | --- |
| 1. Trust the execution path | `scripts/lib/ee_binary_resolution.sh`, `scripts/verify.sh`, `scripts/rch_verify.sh`; `bd-sxalp`, `.5`, `.18`, native/compile/delivery owners | A verdict names one source and actually executes its required tests; absent infrastructure is unmeasured |
| 2. Resolve identity/readiness defects | `src/core/index.rs`, `src/core/search.rs`, `src/core/context.rs`, model lifecycle and doctor; `.2`, `.3`, `.10`, `.66`, `bd-wubqf` | Reconcile already-landed producer checks first; reproduce remaining failures, attribute canonical inputs, then pass serial/concurrent/model-transition positive and negative controls |
| 3. Prove recovery semantics already implemented | `src/core/backup.rs`, `backup_evidence_export.rs`, `tests/e2e_backup_restore_roundtrip.rs`; `.13`, `.14` | Mixed evolved store preserves required durable families; source/artifact histograms are distinguished; privacy withholding is explicit and authenticated |
| 4. Finish usefulness and scale | `scripts/real_shape_corpus/probe.py`, existing CASS/curation/index tests; `.11`, `.12`, `.42`, `.46`–`.50`, `.57`, `.62` | Same-config real-corpus UTR/TTFUC/PAP/FAR/WCS plus held-out pack precision, recall and abstention, with nonempty denominators, stable scenario IDs and enforced thresholds |
| 5. Reconcile and ship only proved claims | Existing README/AGENTS/bridge, manifest, release staging and probe; `.9`, `.19`–`.22`, `.51`, `.68` | One immutable complete capsule, matching native artifacts and assets, explicit publication authorization, post-public comparison |

Orders 2–4 can proceed while the general proof machinery is being completed;
they are not blocked behind an infrastructure epic merely for administrative
convenience. Each still needs attributable local acceptance. Restoration must
not promote withheld evidence to make counts match, and readiness must not
treat every legitimate zero-result query as unhealthy.

### 19.6 Ambition and refinement passes

Three ambition passes changed the plan's emphasis:

1. **Usefulness:** keep exact relevant IDs, irrelevant/denied controls and
   downstream agent decisions as the objective; command count is only an
   inventory. Preserve all five jobs and eight North Stars.
2. **Trustworthy delivery:** make candidate identity and executable proof a
   prerequisite of convergence. A new version label is not a substitute for
   knowing which source ran.
3. **Durable invariants:** use a fixed input snapshot for determinism,
   source-to-artifact conservation for recovery, monotone privacy restrictions,
   and tri-state measurement for health. These strengthen existing owners
   without adding another policy layer or a new orchestration product.

Five refinement passes then checked: (1) current scope versus historical plan
and approved amendments; (2) duplicate owners and stale diagnoses; (3) positive,
negative and mutation controls; (4) real blocking reachability and cycles;
(5) executable budgets, source attribution and the boundary between audit,
implementation and publication. The frozen bead-generation and refinement
prompts from the skill were applied without replacing their requirements with
smaller feature scope. Existing detailed owners were reused; only the missing
independent source-identity proof child was added.

The important corrections were substantive: current backup honesty is
source-implemented, serial release stability is not concurrency closure, a
version bump does not fix identity, PPR's production degradation is explicit,
seven north-star tests are not eight scenario proofs, readable scaffolding-free
content is not necessarily relevant, and a green inventory ratchet is not a
completed product. Part III remains active under §15.

## 20. Reality check and remediation — 2026-11-05

### 20.1 The convergence signal: 43 commits, zero closures

§19 baselined at `0a626d91` on 2026-10-31. Five days later, measured against
the same tracker:

| | §19 (10-31) | 11-05 |
| --- | ---: | ---: |
| Closed | 4,628 | **4,628** |
| Open | 268 | 266 |
| In progress | 16 | 19 |
| Blocked / deferred | 33 / 3 | 33 / 3 |
| P0 nonclosed | 27 | **27** |

Forty-three commits landed in that window, twenty of them `fix`, and the
closed count did not move. `br stats` reported `total_changes: 0` over the
preceding 24 hours.

**This is not stalled work, and reading it as such would send the next pass
in the wrong direction.** The fixes target §19's own findings precisely.
`f25f546c7` removes the `"selected for context pack"` prose that §19 caught
contradicting `selected: false`, and adds the oracle §19 asked for —
`assert!(!report.selected)` plus `!note.contains("selected") &&
note.contains("evidenceFreshness=")`, where the second clause is a positive
control so the assertion cannot pass vacuously on an empty provenance list.
`b69f9f424`, `0020c40a6` and `29422691c` address the lexical-admission miss,
the pack-quality isolation red and source-bound binary admission.

What cannot happen is CLOSURE. Close criteria here require an execution, not
a compile, and the tracker commits name the cause themselves: "pending
verification", "blocked Rust verification". **The binding constraint has
moved from implementation to verification capacity.**

### 20.2 Four rails, measured, zero verdicts

| Rail | Measured state |
| --- | --- |
| `scripts/verify.sh` | Refuses before stage one in every mode including `--ci-smoke`. It correctly identifies `CARGO_TARGET_DIR/debug/ee` as `ELF 64-bit LSB pie, x86-64`. Zero stages ran. |
| Hosted Actions | `enabled: false` repo-wide. Last run of any workflow 2026-10-08, `conclusion=failure`. |
| Pinned `rch_verify.sh` | Blocked by a NEW failure: the APFS export volume is `Not Mounted` and `mount_apfs` returns `Input/output error`, with 140.6 GB of cached bundles stranded. `~/.zshenv:62` then silently supplies the ExFAT base, which the wrapper correctly refuses as the AppleDouble shim. |
| `rch exec --job` | Works, with friction. Three refusal classes observed in one session: namespace-init `status Some(73)`, `RCH_SYNC_LIVE_CHECKOUT_REFUSED`, and `RCH-E330 remote_build_disk_budget_exceeded`. One dispatch sat 12 minutes in `state=queued phase=admission` before admission. |

Also measured, and stated precisely because the first version of this sentence
conflated two different counts: of **12** durable leases, **11 had dead wrapper
PIDs** and **8 of those sat in `running/finalize`** — the condition `bd-6d6c8`
describes. Re-measured later the same day after this session's own dispatches
added rows: **18 leases, all 18 with dead wrapper PIDs, 10 in
`running/finalize`**, the remainder `finished/finished` (4),
`failed_before_admission` (3) and `queued/admission` (1). The condition is
pre-existing; this session added to it rather than discovering it. `/` held
7.4 GiB free.

**Mid-session the external USB volume dropped**, taking the toolchain symlink
with it, so `cargo` died with the EEXIST-through-dangling-symlink error AGENTS.md
documents. That makes `bd-export-base-apfs-volume-eio-reverts-to-exfat-w4sb2`
unfixable from this host for now: a replacement sparse image needs that volume,
and `/` cannot hold a 27 GB export root against 7.4 GiB free.

### 20.3 One positive verdict, and why its denominator mattered

`cargo check --locked --all-targets -j 2` at `59aa07a13`, dispatched remotely:
`Finished dev profile ... in 19m 40s`, exit 0, **zero** error lines, 187
`Checking` + 97 `Compiling` units. No test or bench target was broken at that
sha — the failure `bd-g3obb` exists to catch.

Two readings that the status alone would have gotten wrong:

- `Checking eidetic-engine` appears **0** times, which reads as "the crate's own
  targets were skipped". The crate has a `build.rs`, so cargo logs `Compiling
  eidetic-engine v0.18.0`. A wrong-spelling zero, not an absence. Proof that
  `--all-targets` reached non-lib targets is in the warning attributions:
  `(test "integration_a_d")` and `(bench "daemon_round_trip")`.
- A LATER dispatch returned `Finished: 0, errors: 0, warnings: 0` and was
  **unrun** — refused by `RCH-E330` with rch still exiting 0. Zero warnings
  without a `Finished` line is not a clean gate; it is no gate. The
  pre-registered "0 warnings = fixed" tell was void and the `Finished` count is
  what said so.

### 20.4 A dated lint regression, and the fix that was not a deletion

The same green run emitted 6 real warnings in two targets. CLAUDE.md dates the
lint gate green at `2f5e6fa21` (2026-10-30, subject "clearing the lint gate")
with zero warnings; `git merge-base --is-ancestor` confirms it is an ancestor,
and nine commits since then touched exactly those two files. The gate runs
`-- -D warnings`, which denies all six. Filed as
`bd-lint-gate-regression-daemon-targets-since-2f5e6f-pwmeo`.

**The obvious repair would have destroyed live fixtures.** Five warnings were
`function ... is never used` in `benches/daemon_round_trip.rs`. Those functions
have 13, 10, 6, 3 and 2 real call sites. `Cargo.toml` declares the bench
`harness = false`, so when the bench target itself is checked the
`#[cfg(all(test, ...))] mod pack_benchmark_contracts` block compiles, its 23
`#[test]` functions are never collected for want of a harness, and the fixtures
they call look unreachable. The same module IS harnessed through
`tests/bench_contracts.rs`, which `#[path]`-includes this file and 16 sibling
benches. Deleting the "dead" code would have deleted fixtures for 23 executing
tests. Repaired with the file-level `#![allow(dead_code)]` that
`benches/context.rs` and `benches/remember.rs` already carry for the same
structural reason.

The sixth was not a cycle but a recursion-limit exhaustion: proving
`DaemonServerHandle: Send` walks `Arc<DaemonReadPools>` → `Mutex<State>` →
`BTreeMap<PathBuf, (Instant, Arc<ProcessReadPoolResidency>)>` →
`Mutex<Vec<Arc<ReadConnectionPool>>>` → "and so on". rustc emitted
`recursion_depth_exceeding_limit`, which is `future_incompatible` and "will
become a hard error in a future release" (rust-lang/rust#159228), is attached to
the whole crate, and cannot be silenced per function. Repaired with
`#![recursion_limit = "256"]` on the shard — the value `src/lib.rs` and
`tests/contracts.rs` already declare. That raises the limit so the solver
discharges the obligation rather than masking the lint.

### 20.5 Remediation landed

| Change | Verification |
| --- | --- |
| Regenerated `docs/degraded_codes.md` | `--check` exit 1 → 0; one line at 4312; 615 fixtures indexed |
| Dropped two CI badges; added a factual verification paragraph | Nine doc-scanning gates re-run green |
| Corrected the PPR capability claim + a Limitations row | `context.rs` pushes `graph_ppr_upstream_unavailable` unconditionally when PPR is requested; no branch computes it |
| Documented exit codes 9 and 130 in all three tables | Descriptions copied from the `EXIT_CODES` registry, not paraphrased |
| **New gate** `scripts/check-exit-code-docs.py` | 9/9 self-test; red direction proven end-to-end against the real README, restored SHA-256 identical; wired into verify.sh with measured budget rows; drift guard green at 137/136/136 |
| Corrected a 49-day-stale blocker note in the orphan baseline | `e2e_invocation_audit` unchanged at 52/212, `--self-test` 17/17 |

Checked and found CLEAN, recorded so it is not re-derived: AGENTS.md's claim
that every `EE_*` variable is both registered and documented holds — 133
registry names, 137 documented, zero registry-only, and the four documented-only
names (`EE_BUILD_TARGET`, `EE_FRANKEN_STACK`, `EE_RELEASE_CHANNEL`,
`EE_TRACE_BEAD_ID`) are compile-time stamps in their own documented block,
legitimately outside a runtime `std::env::var` registry.

### 20.6 Two reds deliberately NOT repaired, with reasons

**`search_deterministic_golden`.** `src/core/search.rs:15577` emits
`provenanceChainHashVersion` (landed `673487f93`, 2026-10-29); the byte-compared
golden was last touched 2026-10-22 and contains zero occurrences. Red for seven
days. It was not repaired here because the value is a per-memory DB field, not a
constant, so hand-editing is guessing, and CLAUDE.md records that regenerating
under the released v0.18.0 binary writes the PRE-field shape — locally green,
red on the lane, and wrong in a way that looks reviewed. The clean path for
whoever holds a source-matched binary: `assert_golden` emits `line_diff` into
the failure message, so a dispatched run prints the exact needed line. The
repair is coupled to `bd-sxalp` / the native-binary owner, not independent of it.

**The closure-audit violation.** `closure-lint.sh --audit` still exits 1 with the
single violation §19 found: closed `.67` carries `implements-surface:probe-fail-closed`
and `tests/golden/probe-fail-closed.snap` does not exist. Not repaired here
because the correct fix is a design decision interacting with three separate
rules at once — closure-lint's existence requirement, `check-golden-consumption`'s
deliberately enforced floor of two, and §19's "a decorative snapshot is not
acceptance". closure-lint's own comments record that 22 of 113 files in
`tests/golden` are empty, 21 read by nothing, and all arrived in one commit
"precisely the closure an existence-only check rewards". Adding a 114th unread
snap would reproduce that. It belongs to `bd-qzr0v`, which already owns the
redesign.

### 20.7 What would most move convergence

Unchanged from §19's work order, now with measurements behind the ranking:

1. **Restore an export base and a source-matched native binary.** These are the
   same blocker wearing two hats: the golden cannot be regenerated, `verify.sh`
   and its 34 callers cannot start, and no behavioural closure can cite an
   execution. The APFS recreation is one `hdiutil create` once the USB volume is
   back.
2. **Make the degraded-codes `--check` cheap enough to be unconditional.** It
   costs 84s today because it regenerates 524 KB to diff; a fixture-set
   fingerprint recorded in the generated doc would make it milliseconds and fit
   the 608s ceiling.
3. **Prefer Python gates for doc-and-registry contracts.** Both drifts found this
   pass were invisible locally for exactly one reason: their only enforcement was
   a Rust assertion behind a dispatch. The exit-code gate demonstrates the
   alternative at 56ms.

---

## 21. Comprehensive reality check — 2026-11-10

> **Baseline:** `HEAD = f56c48099627170f956ae3e489124e3c05d8efa1` on `main`
> (111 commits since the 2026-11-05 §20 baseline `59aa07a13`, including 49
> `src/` product commits; 92 commits since the 2026-11-05 native macOS debug
> binary `a1e0a079b`).
> **Mount & toolchain state:** `/Volumes/USBNVME16TB` (ExFAT) mounted;
> `/Volumes/EERCHExport` (APFS sparseimage) mounted (`bd-w4sb2` closed);
> `~/.rustup/toolchains/nightly-2026-08-31-aarch64-apple-darwin` mounted.

### 21.1 Executive verdict — the five reality-check questions

1. **What specifically IS working right now?**
   - **Every local non-Cargo verification rail in `scripts/verify.sh` and `.github/workflows/ci-static.yml` is green at `f56c48099`:**
     - `cargo fmt --check` (`EXIT=0`), `./scripts/check-format.sh --self-test` (`7/7`), `./scripts/check-include-fmt.sh` (`7/7 include!-only files`).
     - `./scripts/check-forbidden-deps.sh` (`EXIT=0` across root `Cargo.toml` and `fuzz/Cargo.toml`; `wasm-bindgen-futures` capped at `0.4.45`).
     - `./scripts/vision-coverage.sh --json` (`status: "pass"`, `147/147` documented commands implemented, `0` stubbed, `0` missing; `141/147` behaviorally exercised, `6` baselined).
     - `./scripts/contract-drift-radar.sh --quiet` (`EXIT=0`: 250 schemas, 43 docs, 30 examples, 617 documented degraded codes vs 617 fixtures, 0 violations).
     - `./scripts/build_degraded_codes_doc.sh --check` (`EXIT=0` in `0.25s` via the `bd-i4tv6` fixture fingerprint header; down from ~84s in §20).
     - **34/34** wired Python gates and `--self-test` suites in `scripts/verify.sh`, **14/14** shell/golden/fixture suites in `verify.sh` / `ci-static.yml`, and **7/7** currently unwired `scripts/check-*.py` scripts (156 additional `--self-test` arms) pass with `0` failures.
   - **A runnable native `aarch64-apple-darwin` `ee` binary built at `a1e0a079b` (`2026-11-05`, `v0.18.0-1389-ga1e0a079b`, `gitDirty: false`, `state: "clean"`, migrations `1..133`) is present at `/Volumes/USBNVME16TB/temp_agent_space/cargo-target/debug/ee`.** Every reality check from §17 through §20 had only the `v0.18.0` binary (`969f0cbf`, 2026-10-14, 1,389 commits older) to execute locally on macOS. Running black-box probes against `a1e0a079b` on an APFS workspace (`/Volumes/EERCHExport`) proves that major post-`v0.18.0` fixes work in executable code:
     - **`probe.py --self-test --ee .../debug/ee` (`bd-reality-core-convergence-1azkt.67`):** **39/39 arms pass (`EXIT=0`)**, including the 5 end-to-end positive and negative controls against the real binary (`recall_at_5 mean = 0.70`, `UTR = 0.9995`, negative control exits `2` with `scenario_hit_at_5 measured 0.0 ... must not be empty`).
     - **Current-binary source-commit guard (`bd-sxalp`):** `ee_require_current_binary` in `scripts/lib/ee_binary_resolution.sh` refuses `a1e0a079b` against `HEAD` `f56c48099` with exit 1 (`expected_source_commit=f56c48099... binary_source_commit=a1e0a079b... refusing source identity: binary commit does not match the independently expected source commit`) even though both report `version = "0.18.0"`. The same-version stale-binary loophole identified in §19.5 is closed and proven live.
     - **`ee why-not` across `MemoryId`, `RuleId`, and `EvidenceId` (`.52`) and non-selection prose (`f25f546c7`):** On `v0.18.0`, `why-not` rejected `rule_` and `ev_` IDs with `invalid_id` and printed `"selected for context pack"` when `selected: false`. On `a1e0a079b`, `why-not` accepts all three entity families (`rc=0`) and returns truthful exclusion reasons: at `--max-tokens 15`, `MemoryId` returns `selected: false`, `retrievalStageReached: "selection"`, `primaryReason: "omitted_by_token_budget"` (`increase maxTokens by at least 61`); `RuleId` returns `selected: false`, `retrievalStageReached: "selection"`, `primaryReason: "omitted_by_token_budget"`, `reasonCodes: ["context_filtered_results"]`, `message: "The target could not fit the shared budget while retaining higher-priority selected items."`; `EvidenceId` returns `selected: false`, `retrievalStageReached: "retrieval"`, `primaryReason: "not_retrieved"`.
     - **Backup evidence-withholding disclosure and dual histograms (`.13` / §18.8.1) prior to rule packing:** On a 123-span CASS workspace before any rule is selected into a pack, `ee backup create --redaction minimal --json` exits `0`, emits `degraded: ["backup_evidence_admission_reduced"]`, and populates `recoveryInventory` (`ee.backup.recovery_inventory.v2`) with `rowCountBasis: "source_snapshot"` and explicit `evidenceAdmission` dual histograms (`sourceSearch: {admitted: 46, quarantined: 77, denied: 0}` vs `exportedSearch: {admitted: 43, quarantined: 0, denied: 80}`), while `--redaction none` emits `degraded: []` and preserves all `46` admitted + `77` quarantined spans (`exportedSearch == sourceSearch`).
     - **`ee import cass` `missing-db` hint classification (`.69`):** When `cass` exits `0` with `{"hits": [], "count": 0, "error": {"code": 3, "kind": "search-db-missing", "hint": "missing-db", ...}}`, `ee import cass --json` on `a1e0a079b` exits `0` cleanly (`error: null`, `degraded: []`).
     - **`ee status` with `graph.feature.hits_profiles.enabled = false` (`.54`):** `ee status --json` no longer emits `graph_hits_profiles_disabled` (`degraded: ["graph_skyline_disabled", "search_lexical_only"]`).

2. **What is NOT working or not yet implemented?**
   - **NEW P0 Product Bug (`.71`): `ee backup create` crashes with exit 5 (`"rebound selection has no stored item"`) on any workspace where `ee pack` has selected a procedural rule (`rule_`).**
     - In `src/db/mod.rs:36440-36446`, `StoredPackHistory::validate` constructs `expected` by chaining `items`, `rules` (`pack_ledger_selected_rule_item`), and `evidence`.
     - In `src/db/mod.rs:36558-36568`, `StoredPackHistory::rebind_recovery_ledger` constructs `rows` from `self.item_inputs()` and `self.evidence_inputs()` only — omitting `.chain(self.rule_inputs().iter().map(pack_ledger_selected_rule_item))` even though lines `36591-36595` inside the same loop inspect `self.rule_items`.
     - Measured black-box on `a1e0a079b` (`2026-11-10`): on the same workspace where `ee backup create` succeeded with `rc=0`, running `ee rule add "WHEN cutting a release..."` followed by `ee pack "How should we verify and cut a release?"` (which selects the rule into `pack_rule_items`) causes every subsequent `ee backup create` to fail hard with exit 5:
       `{"code": "import", "message": "could not recover workspace work history: database execute returned malformed row: rebound selection has no stored item"}`.
   - **Three-way readiness coherence split (`.66`) still reproduces on `a1e0a079b` (and in `src/` at `f56c48099`), now in a post-`v0.18.0` shape:**
     - On a populated 123-span CASS workspace with `EE_EMBED_DOWNLOAD=off` (`embedding.mode = "deterministic_hash"`, `semantic = false`):
       - `ee index status --json` reports `health: "ready"`, `degradationCode: null`, **`degraded: []`** (even though `embedding.semantic == false` and `available_model_count == 0`).
       - `ee status --json` reports **`degraded: ["graph_skyline_disabled", "search_lexical_only"]`**.
       - `ee doctor --full --json` reports top-level **`degraded: []`**, while `checks[embedding_posture]` emits a warning whose prose names **`embed_model_unavailable`**.
       - `ee pack --json` reports **`degraded: ["embed_model_unavailable", ...]`**.
     - Three health surfaces (`index status`, `status`, `doctor --full`) plus `pack` still give four different degraded-code answers for the same workspace and embedder state.
   - **Previously cataloged open product defects still reproduced on `a1e0a079b`:**
     - **`.53`:** `ee eval list --json` invoked outside the repository root (`/Volumes/EERCHExport/...`) still exits `2` (`Fixture directory does not exist: tests/fixtures/eval`).
     - **`.55`:** `~/.local/share/ee/models/` still contains **414** orphaned `.potion-multilingual-128M-download-*` directories.
     - **`.56`:** `ee pack` on a 123-span workspace with `EE_EMBED_DOWNLOAD=off` still emits `pack_assembly_elapsed_over_budget` (`554ms` vs `500ms` threshold).
   - **Local verification defects at `HEAD` (`f56c48099`):**
     - **`./scripts/closure-lint.sh --audit --json` exits 1** on closed `.67` (`implements-surface:probe-fail-closed` missing `tests/golden/probe-fail-closed.snap`; owned by `bd-qzr0v`).
     - **`scripts/verification-drift-guard.sh --gate=closure-lint` has a `bd-2phcw` constant-green excuse defect (`.73`):** `check_closure_lint_drift()` (`scripts/verification-drift-guard.sh:116-159`) does not check whether `.closure-lint-report.json` `violations[].bead` has an open tracking bead; instead it runs `has_open_bead_for "closure.*lint|lint.*closure|closure.*violat"`, which regex-matches `.description` across all non-closed beads. Because 5 open beads (`bd-1vhpw`, `bd-coik3`, `bd-ncbi0`, `bd-qzr0v`, `.66`) mention `"closure"` and `"lint"` on the same line, `closure_lint_or_tracked_drift()` in `scripts/verify.sh:1725` silently excuses any unbaselined `closure-lint.sh --audit` failure forever.
     - **7 of 19 `scripts/check-*.py` static gates (37% of the Python gate fleet, 156 self-test arms) are unwired from `verify.sh` and `ci-static.yml` (`.74`):** `check-adr-evidence-citations.py` (`bd-2cdum` closed!), `check-boundary-inventory-coverage.py`, `check-dead-exit-code-handlers.py`, `check-deleted-symbol-orphans.py`, `check-e2e-execution-coverage.py` (`bd-e2d1q` closed on 2026-11-09!), `check-freshness-vocabulary.py` (`bd-6zxuu`), and `check-open-coded-success-baseline.py` (`bd-mv9j7`), plus `build_degraded_codes_doc.sh --self-test` (18 arms), have zero callers in `verify.sh` or `ci-static.yml` because `scripts/verify-budget.toml` is at `605/608` integer seconds (`expected_seconds_p50: Option<u64>` floor of 1s per stage) and `24/24` unmeasured stages.

3. **What is blocking us from getting there?**
   - **Blocker 1 — Unreconciled Policy Contradiction (`.72`): `AGENTS.md` Standing Policy "DSR Only — Never GitHub Actions" (`3b79854c9`, 2026-11-01) vs `bd-actions-disabled-repo-wide-33mfm`:**
     - `AGENTS.md` permanently prohibits GitHub Actions for any purpose and mandates `dsr` / local `act` execution of workflow YAML. Both `dsr` (`0.1.0`) and `act` (`0.2.89`) are installed on this Mac.
     - Yet `bd-actions-disabled-repo-wide-33mfm` remained the #1 top pick in `bv --robot-triage` (score `1.30`, blocking `bd-fy92m`, `bd-g3obb`, `bd-up1hk`, and transitively `.22`), instructing agents to re-enable hosted GitHub Actions. Reconciling `bd-actions-disabled-repo-wide-33mfm` and `.5` / `.7` / `.19` / `.41` / `.58` to local `dsr` / `act` + pinned RCH removes an impossible-by-policy blocker.
   - **Blocker 2 — Source-matched binary & dispatched test execution for `a1e0a079b..f56c48099` (92 commits):**
     - The native debug binary on disk is at `a1e0a079b` (`2026-11-05`); `HEAD` is `f56c48099` (`2026-11-09`, 92 commits newer, including `.11` lexical/score-domain landings `8ec0a2715`, `e2319ba58`, `beed1555b`, `0c4d37fb6`, pack v6 policy binding `1a2a9ca37`, and reflect procedure/conflict drafts `f56c48099`). Because `ee_require_current_binary` (`bd-sxalp`) rightly enforces exact `gitCommit == HEAD`, running `scripts/verify.sh` end-to-end and regenerating `search_deterministic_golden` requires a pinned-Franken-stack RCH build/test run at `HEAD`.
   - **Blocker 3 — Open product & verification blockers on the critical path to `.22`:**
     - `.71` (backup crash after rule pack), `.66` (readiness coherence across `index status` / `status` / `doctor`), `.11` / `.12` (North Star 1 release-advice pack ranking & retrieval quality proof at `HEAD`), `.57` (incremental index publication), `.64` (evidence read-path single-scan hydration), `bd-qzr0v` + `.73` (closure-lint golden contract & drift-guard fix), and `.74` (wiring the 7 orphaned Python static gates into `verify.sh` and `verify-budget.toml`).

4. **If we were to implement all open and in-progress beads, would we close the gap completely? Why or why not?**
   - **Before this audit: NO**, for four concrete reasons:
     1. **`.71` (`NO_BEAD`):** No bead tracked `StoredPackHistory::rebind_recovery_ledger` omitting `rule_inputs()` (`src/db/mod.rs:36558-36572`). Every open bead could have closed while `ee backup create` still crashed with exit 5 on any workspace that ever packed a procedural rule.
     2. **`.72` (`Policy Contradiction`):** Implementing `bd-actions-disabled-repo-wide-33mfm` and `.5` / `.7` / `.19` / `.58` as written ("re-enable hosted GitHub Actions and pass hosted CI") directly violated `AGENTS.md` §"Standing Policy: DSR Only — Never GitHub Actions", creating a permanent deadlock where closing the tracker required breaking repository law.
     3. **`.73` (`NO_BEAD`):** No bead tracked the `bd-2phcw` constant-green regex in `scripts/verification-drift-guard.sh` (`check_closure_lint_drift`), leaving `verify.sh` blind to unbaselined `closure-lint.sh --audit` failures.
     4. **`.74` (`NO_BEAD`):** Two beads (`bd-2cdum` and `bd-e2d1q`) were closed after writing `scripts/check-adr-evidence-citations.py` and `scripts/check-e2e-execution-coverage.py` without wiring either script (or 5 sibling `scripts/check-*.py` scripts) into `scripts/verify.sh` or `.github/workflows/ci-static.yml` because `scripts/verify-budget.toml` hit its `605/608` integer-second ceiling.
   - **After filing `.71`–`.74` and reconciling `bd-actions-disabled-repo-wide-33mfm` and §11/§15 in this pass: YES.** Every vision requirement, durability invariant, verification rail, and release gate now has an explicit, policy-consistent bead on the `.22` dependency graph.

5. **What goals from the vision are NOT covered by ANY existing bead (`NO_BEAD` gaps)?**
   - All four `NO_BEAD` / policy-deadlock gaps discovered in this audit are now captured and wired into `bd-reality-core-convergence-1azkt` and `.22`:
     - **`bd-reality-core-convergence-1azkt.71` (P0):** Fix `StoredPackHistory::rebind_recovery_ledger` (`src/db/mod.rs:36558-36572`) omitting `rule_inputs()` so `ee backup create` and `ee backup restore` round-trip workspaces whose pack history includes selected procedural rules (`StoredPackRuleItem`).
     - **`bd-reality-core-convergence-1azkt.72` (P1):** Reconcile `.5`, `.7`, `.19`, `.41`, `.58`, `bd-actions-disabled-repo-wide-33mfm`, `bd-fy92m`, `bd-g3obb`, and `bd-up1hk` with `AGENTS.md` *Standing Policy: DSR Only — Never GitHub Actions* (`dsr` + local `act` workflow verification + pinned RCH).
     - **`bd-reality-core-convergence-1azkt.73` (P1):** Fix `scripts/verification-drift-guard.sh` (`check_closure_lint_drift`) so `--gate=closure-lint` checks `.closure-lint-report.json` (`violations[].bead`) for per-bead tracking (or fails closed on unbaselined violations) instead of matching `closure.*lint` across open bead descriptions.
     - **`bd-reality-core-convergence-1azkt.74` (P1):** Resolve the `scripts/verify-budget.toml` integer-second (`Option<u64>`) floor deadlock, wire all 7 orphaned `scripts/check-*.py` static gates + `build_degraded_codes_doc.sh --self-test` into `scripts/verify.sh` and `.github/workflows/ci-static.yml`, and enforce in `check-e2e-execution-coverage.py` that every `scripts/check-*` script has an active caller in `verify.sh`.

---

### 21.2 Empirical local gate & static-fleet scorecard at `HEAD` (`f56c48099`, 2026-11-10)

| Gate / Suite | Command | Exit | Measured Output / Notes |
| --- | --- | --- | --- |
| Mount & toolchain precheck | `/sbin/mount \| grep -E 'USBNVME16TB\|EERCHExport'` | `0` | Both volumes mounted (`/Volumes/USBNVME16TB` ExFAT, `/Volumes/EERCHExport` APFS); `nightly-2026-08-31` active |
| Rustfmt gate | `cargo fmt --check` | `0` | Clean across workspace |
| Format wrapper self-test | `./scripts/check-format.sh --self-test` | `0` | `7 of 7 arms passed` |
| Include-fragment rustfmt | `./scripts/check-include-fmt.sh` | `0` | `7 include!-only file(s) formatted` |
| Forbidden dependencies | `./scripts/check-forbidden-deps.sh` | `0` | Root and `fuzz` clean; `wasm-bindgen-futures` capped at `0.4.45` |
| Vision coverage | `./scripts/vision-coverage.sh --json` | `0` | `147/147` documented commands implemented (`0` stubbed, `0` missing); `141/147` behaviorally exercised (`6` baselined, `4.08%`) |
| Contract drift radar | `./scripts/contract-drift-radar.sh --quiet` | `0` | 250 schemas, 43 docs, 30 examples, 617 degraded codes vs 617 fixtures, 0 violations |
| Degraded-codes doc check | `./scripts/build_degraded_codes_doc.sh --check` | `0` | `0.25s` via `bd-i4tv6` fixture fingerprint header (`617` fixtures) |
| Degraded-codes doc self-test | `./scripts/build_degraded_codes_doc.sh --self-test` | `0` | `18/18 arms ok` (currently unwired from `verify.sh`; tracked in `.74`) |
| Closure linter (direct) | `CLOSURE_LINT_AUTO_REOPEN_EXPIRED=false ./scripts/closure-lint.sh --audit --json` | **`1`** | `count: 1` unbaselined violation on `.67` (`missing tests/golden/probe-fail-closed.snap`; 232 audited, 122 baselined) |
| Verification drift guard | `./scripts/verification-drift-guard.sh --json` | `0` | `status: "pass"`, `untracked_drifts: 0` — **false green on `closure-lint`** due to `has_open_bead_for "closure.*lint"` matching 5 open bead descriptions (`.73`) |
| Wired Python gates & `--self-test` in `verify.sh` | All 34 `python3` stages in `scripts/verify.sh` | `0` | **34/34 PASS** (including `check-exit-code-docs.py` 9/9, `check-env-var-docs.py`, `check-cli-flag-docs.py`, `check-readme-Commands-table.py`, `check-fleet-identifier-census.py`, `probe.py --self-test` 34/34 binary-free) |
| Wired shell/golden/fixture suites in `verify.sh` & `ci-static.yml` | All 14 shell/static suites | `0` | **14/14 PASS** (`e2e_repo_hygiene.sh` 9/9, `e2e_event_contract_radar_golden.sh`, `panic_helper_radar_golden.sh`, `ci_proof_lane_snapshot_fixture_test.sh`, `ci_proof_lane_hygiene.sh`, `e2e_release_provenance.sh --static` 8/8, `beads_export_repair.sh --fixture-suite` 4/4, `test_fake_tailscale.sh`, `e2e_invocation_audit.sh` 52/212 + 17/17 self-test, `check-toolchain-pins.sh` 4/4, `check-migration-registry.sh` 1..133, `bead-obsolescence.sh` 9/9, `check-pinned-definitions.sh` 25/25, `bead-evidence-triage.py` 13/13) |
| **Unwired** `scripts/check-*.py` fleet (7 scripts, `.74`) | All 7 unwired `scripts/check-*.py` + `--self-test` | `0` | **7/7 PASS (156/156 self-test arms in ~2.0s):** `check-adr-evidence-citations.py` (16/16), `check-boundary-inventory-coverage.py` (8/8), `check-dead-exit-code-handlers.py` (28/28), `check-deleted-symbol-orphans.py` (21/21), `check-e2e-execution-coverage.py` (38/38), `check-freshness-vocabulary.py` (31/31), `check-open-coded-success-baseline.py` (14/14) |

---

### 21.3 Native `aarch64-apple-darwin` black-box re-baseline (`a1e0a079b`, 2026-11-05)

Unlike §17–§20, which could only execute `v0.18.0` (`969f0cbf`, 2026-10-14) locally on macOS, this pass discovered and probed `/Volumes/USBNVME16TB/temp_agent_space/cargo-target/debug/ee`:
- **Binary provenance (`ee version --json`):** Mach-O 64-bit arm64 executable, `version: "0.18.0"`, `gitCommit: "a1e0a079b86d9f8802c8a919445fdeca66602ee3"`, `gitTag: "v0.18.0-1389-ga1e0a079b"`, `gitDirty: false`, `state: "clean"`, `supportedMigrationRange: 1..133`.
- **Operational note on macOS scratch filesystems:** `ee init` on `/Volumes/USBNVME16TB` (ExFAT) exits `3` with `Store-authentication key store I/O failed at .../.ee/keys/store_auth_root.json: Operation not supported (os error 45)` because ExFAT does not support the POSIX file operations required by the key store. All local macOS black-box probes must allocate workspaces on APFS (`/Volumes/EERCHExport` or `os.path.realpath(tempfile.mkdtemp())` when `TMPDIR` is unset).

| Surface / Bead | `v0.18.0` (`969f0cbf`, 2026-10-14) | Native `debug/ee` (`a1e0a079b`, 2026-11-05) | Verdict & Remaining Gap |
| --- | --- | --- | --- |
| `bd-sxalp` (`ee_require_current_binary`) | Passed stale `v0.18.0` binary because `0.18.0 == 0.18.0` (§19.5) | **Refuses `a1e0a079b` at `HEAD` `f56c48099` with exit 1** (`binary commit does not match the independently expected source commit`) | **FIXED & PROVEN LIVE.** Needs RCH test closure on `bd-sxalp`. |
| `.67` (`probe.py --self-test --ee`) | Died on macOS `/var` symlink; `EE_MODEL_DIR` unregistered; empty error reason | **39/39 arms pass (`EXIT=0`)**, including E2E positive (`recall_at_5 = 0.70`, `UTR = 0.9995`) and negative (`exit = 2`, `zero_guard` fires) controls | **PROBE FIXED & PROVEN LIVE.** Only `.67`'s `closure-lint` golden annotation (`bd-qzr0v` / `.73`) remains. |
| `.52` & `f25f546c7` (`ee why-not` on `mem_`, `rule_`, `ev_`) | Rejected `rule_` and `ev_` with exit 1 `invalid_id`; printed `"selected for context pack"` when `selected: false` | **Accepts `MemoryId`, `RuleId`, and `EvidenceId` (`rc=0`)**; at `--max-tokens 15`, excluded `MemoryId` and `RuleId` report `selected: false`, `primaryReason: "omitted_by_token_budget"`, and truthful non-selection prose/hints; excluded `EvidenceId` reports `selected: false`, `primaryReason: "not_retrieved"` | **FIXED & PROVEN LIVE ON `a1e0a079b`.** Needs dispatched test verdict at `HEAD` to close `.52`. |
| `.13` (`ee backup create` evidence withholding & histograms) | Silent 75.7% evidence drop at `minimal` (`degraded: []`, single histogram) | Before rule packing: `--redaction minimal` exits `0`, emits **`degraded: ["backup_evidence_admission_reduced"]`**, `rowCountBasis: "source_snapshot"`, `sourceSearch: {46, 77, 0}` vs `exportedSearch: {43, 0, 80}`; `--redaction none` exits `0`, `degraded: []`, `exportedSearch: {46, 77, 0}` | **`.13` DISCLOSURE FIXED, BUT `.71` DISCOVERED:** once a pack selects a `rule_`, `ee backup create` crashes with exit 5 (`"rebound selection has no stored item"`). |
| **`.71` (NEW P0):** `ee backup create` after `ee pack` selects a `rule_` | Untested in §17–§20 | **Exits 5 (`code: "import"`):** `"could not recover workspace work history: database execute returned malformed row: rebound selection has no stored item"` (`src/db/mod.rs:36558-36572`) | **OPEN P0 BUG (`.71`).** `StoredPackHistory::rebind_recovery_ledger` omits `self.rule_inputs().iter().map(pack_ledger_selected_rule_item)`. |
| `.69` (`ee import cass` with `missing-db` hint) | Treated `cass` `missing-db` hint as generic failure / dropped repair hint | **Exits `0` cleanly** (`degraded: []`, `error: null`) when `cass` returns `error.hint == "missing-db"` | **FIXED ON `a1e0a079b`.** Verify remaining non-zero stderr hint propagation in `.69` before closing. |
| `.54` (`ee status` with `hits_profiles.enabled = false`) | Emitted `graph_hits_profiles_disabled` on `ee status` | `ee status --json` emits only `["graph_skyline_disabled", "search_lexical_only"]` (no `graph_hits_profiles_disabled`) | **FIXED ON `a1e0a079b`.** (Note: `why-not` still surfaces `graph_hits_profiles_disabled` inside `counterfactualHints` from `pack`). |
| `.66` (Readiness coherence across `index status`, `status`, `doctor`) | All three reported green while search failed (`index_incompatible`) | On 123-span store with `EE_EMBED_DOWNLOAD=off` (`deterministic_hash`): `index status` → `degraded: []`; `status` → `["search_lexical_only"]`; `doctor --full` → `degraded: []` + check warning prose `embed_model_unavailable`; `pack` → `["embed_model_unavailable"]` | **STILL OPEN (`.66`).** Four different degraded vocabularies across the four surfaces for one embedder posture. |
| `.53` (`ee eval list --json` outside repo root) | Exited `2` (`Fixture directory does not exist: tests/fixtures/eval`) | **Still exits `2`** with the same relative-path error when invoked outside the repo root | **STILL OPEN (`.53`).** |
| `.55` (Model download temp-dir leak) | 414 orphaned `.potion-multilingual-128M-download-*` dirs in `~/.local/share/ee/models/` | **Still 414 orphaned dirs** (and `src/` at `HEAD` has not yet added stale temp-dir sweeping) | **STILL OPEN (`.55`).** |
| `.56` (`pack_assembly_elapsed_over_budget`) | Fired on cold pack (`565ms` vs `500ms`) | **Still fires** on 123-span pack (`554ms` vs `500ms` threshold on debug binary) | **STILL IN PROGRESS (`.56`).** |

---

### 21.4 Newly discovered gaps (`NO_BEAD` / policy deadlocks) & tracker reconciliation

1. **`bd-reality-core-convergence-1azkt.71` (`[reality-check][P0] Backup recovery ledger rebind omits procedural rule items: ee backup create fails with exit 5 after any pack selects a rule`):**
   - **Root cause:** `StoredPackHistory::rebind_recovery_ledger` (`src/db/mod.rs:36558-36568`) builds `rows` from `self.item_inputs()` and `self.evidence_inputs()` without `.chain(self.rule_inputs().iter().map(pack_ledger_selected_rule_item))`, unlike `StoredPackHistory::validate` (`src/db/mod.rs:36440-36446`).
   - **Fix:** Chain `self.rule_inputs().iter().map(pack_ledger_selected_rule_item)` into `rows` in `rebind_recovery_ledger` (and verify `entity_id`, `entity_kind`, `entity_revision`, `why`, and `provenance` rebinding for `StoredPackRuleItem`), plus add unit and end-to-end backup/restore round-trip tests on a workspace whose pack history contains selected memory, rule, and evidence items simultaneously.

2. **`bd-reality-core-convergence-1azkt.72` (`[reality-check][P1] Reconcile CLOSE_THE_GAP_PLAN and release/CI beads with AGENTS.md permanent DSR-Only Standing Policy`):**
   - **Root cause:** Commit `3b79854c9` (`2026-11-01`) added `## Standing Policy: DSR Only — Never GitHub Actions` to `AGENTS.md`, permanently forbidding GitHub Actions for any purpose and mandating `dsr` and local `act`. However, `bd-actions-disabled-repo-wide-33mfm` remained open as a P0 blocker asking to re-enable GitHub Actions in repo settings (ranking #1 in `bv --robot-triage` at score `1.30`), and `.5`, `.7`, `.19`, `.41`, `.58`, `bd-fy92m`, `bd-g3obb`, and `bd-up1hk` still required hosted Actions runs.
   - **Fix:** Re-scope `bd-actions-disabled-repo-wide-33mfm` and dependent CI/release beads so local workflow definitions in `.github/workflows/*.yml` are verified via `dsr` / `act` + pinned RCH without ever enabling or invoking the GitHub Actions service.

3. **`bd-reality-core-convergence-1azkt.73` (`[reality-check][P1] Fix verification-drift-guard.sh constant-green excuse defect on closure-lint`):**
   - **Root cause:** `check_closure_lint_drift()` in `scripts/verification-drift-guard.sh:116-159` calls `has_open_bead_for "closure.*lint|lint.*closure|closure.*violat"`, which searches `.description` across all non-closed beads in `.beads/issues.jsonl`. Because 5 open beads (`bd-1vhpw`, `bd-coik3`, `bd-ncbi0`, `bd-qzr0v`, `.66`) contain `"closure"` and `"lint"` on the same line, `verify.sh`'s `closure_lint_or_tracked_drift()` (`scripts/verify.sh:1725`) always exits `0`, masking `.67`'s unbaselined `closure-lint.sh --audit` failure (and any future closure-lint violation).
   - **Fix:** Parse `.closure-lint-report.json` (`violations[].bead`) in `check_closure_lint_drift()` and require every violating closed bead ID to be explicitly referenced in an open tracking bead's `title` or structured metadata (or remove the drift-guard excuse wrapper around `closure-lint.sh --audit` since `tests/fixtures/closure_lint/audit_baseline.json` already baselines historical violations), with positive/negative `--self-test` twin arms.

4. **`bd-reality-core-convergence-1azkt.74` (`[reality-check][P1] Wire the 7 orphaned scripts/check-*.py static gates into verify.sh & ci-static.yml and resolve verify-budget.toml 1s integer floor deadlock`):**
   - **Root cause:** `scripts/verify-budget.toml` is at `605/608` integer seconds (`expected_seconds_p50: Option<u64>`) and `24/24` unmeasured stages. Because every new stage in `verify.sh` must declare at least `1` full second in `verify-budget.toml`, 7 Python static gates created between 2026-10-27 and 2026-11-09 (`check-adr-evidence-citations.py`, `check-boundary-inventory-coverage.py`, `check-dead-exit-code-handlers.py`, `check-deleted-symbol-orphans.py`, `check-e2e-execution-coverage.py`, `check-freshness-vocabulary.py`, `check-open-coded-success-baseline.py`) plus `build_degraded_codes_doc.sh --self-test` were left with zero callers in `verify.sh` and `ci-static.yml`.
   - **Fix:** Add sub-second budget support (or a consolidated `Static Python Contract Gates` stage with sub-stage timing) to `scripts/verify-budget.toml` and `tests/verify_budget_contract.rs`, wire all 7 `scripts/check-*.py` scripts (and their `--self-test` arms + `build_degraded_codes_doc.sh --self-test`) into `scripts/verify.sh` and `.github/workflows/ci-static.yml`, and extend `scripts/check-e2e-execution-coverage.py` so any `scripts/check-*` file not invoked by `verify.sh` fails closed.

---

### 21.5 Ambition rounds (× 3) & Plan-space refinement passes (× 5)

#### Phase 4 — Three Ambition Rounds

- **Ambition Round 1 (From point-fix bug patching to structural invariants across entity families):**
  - *Observation:* Both `.52` (`why-not` originally handling only `MemoryId` and rejecting `RuleId`/`EvidenceId`) and `.71` (`StoredPackHistory::rebind_recovery_ledger` handling `items` and `evidence_items` while omitting `rule_items`) are instances of the exact same structural anti-pattern: open-coded `Memory` + `Evidence` dispatch that forgets `Rule` (the third packable entity family introduced under ADR 0085).
  - *Upgrade incorporated into `.71` and §13.3:* Audit every `StoredPackHistory`, `PackSelectionLedger`, `why-not`, `outcome`, and `backup` consumer for exhaustive 3-family coverage (`MemoryId`, `RuleId`, `EvidenceId`) so no consumer can compile or pass unit tests while handling only 2 of the 3 pack entity kinds.

- **Ambition Round 2 (From writing static gates to self-enforcing gate-runner closure):**
  - *Observation:* In `bd-e2d1q`, an agent wrote `scripts/check-e2e-execution-coverage.py` (38 self-test arms) specifically to prevent tests from existing in-tree without an executing runner — and then closed `bd-e2d1q` without adding `check-e2e-execution-coverage.py` to any runner! Six other `scripts/check-*.py` scripts suffered the same fate because `verify-budget.toml` forces a 1-second minimum budget per stage (`605/608s`).
  - *Upgrade incorporated into `.74`:* `check-e2e-execution-coverage.py` must audit `scripts/check-*` itself (refusing any `scripts/check-*` script that is not wired into `scripts/verify.sh`), and `verify-budget.toml` must support sub-second millisecond budgets (`expected_ms_p50` or consolidated static-gate accounting) so adding a 50ms Python gate never deadlocks on integer-second rounding.

- **Ambition Round 3 (From prose-grepping drift guards to structured, per-violation accountability under DSR-Only verification):**
  - *Observation:* `scripts/verification-drift-guard.sh` (`check_closure_lint_drift`) used a broad regex (`closure.*lint`) over `.description` across 300 open beads, creating a `bd-2phcw` constant-green gate that silently excused `.67`'s unbaselined violation. Meanwhile, `bd-actions-disabled-repo-wide-33mfm` kept hosted GitHub Actions at the top of `bv --robot-triage` ten days after `AGENTS.md` permanently banned GitHub Actions.
  - *Upgrade incorporated into `.72` and `.73`:* Drift guards may only excuse a failing gate when the exact structured violation identifier (`violations[].bead` in `.closure-lint-report.json`) is bound to an active owner bead, proven by twin positive/negative `--self-test` arms; and all CI/release verification beads (`bd-actions-disabled-repo-wide-33mfm`, `.5`, `.7`, `.19`, `.58`) now target local `dsr` / `act` + pinned RCH exclusively.

#### Phase 5 — Five Plan-Space Refinement Passes

- **Refinement Pass 1 (Cross-cutting gap check — `GAP-ANALYSIS.md`):**
  - Checked CLI → Core → Storage → Index → Output → Error handling → Config → Security/Redaction → Tests across all five jobs. Verified that the ExFAT `store_auth_root.json` `os error 45` behavior on macOS scratch paths is documented in §21.3 so future agents never misdiagnose an ExFAT scratch workspace failure as a product regression.
- **Refinement Pass 2 (Dependency & blocker hygiene — `br dep cycles` & `.22` rollup reachability):**
  - Wired `.71` → `.13`, `.14`, `.22`; `.72` → `.5`, `.7`, `.19`, `.58`, `.22`; `.73` → `.5`, `.22`; `.74` → `.5`, `.22`. Confirmed `0` active dependency cycles via `./scripts/br_retry.sh dep cycles --json`.
- **Refinement Pass 3 (Verification & twin-arm rigor — `bd-2phcw` compliance):**
  - Every new bead (`.71`–`.74`) specifies both a positive arm and a negative twin arm that must fail when the guarded invariant is broken, plus namespace-prefixed control markers (`EE_GRADE_RC=`).
- **Refinement Pass 4 (Tracker vs source truth alignment):**
  - Recorded dated `2026-11-10` empirical measurements on `.11`, `.13`, `.52`, `.53`, `.54`, `.55`, `.56`, `.66`, `.67`, `.69`, `bd-sxalp`, and `bd-actions-disabled-repo-wide-33mfm` so no agent re-investigates already-proven `a1e0a079b` behaviors from scratch.
- **Refinement Pass 5 (Static & hygiene audit of plan + tracker edits):**
  - Re-ran `contract-drift-radar.sh --quiet`, `vision-coverage.sh --json`, `check-fleet-identifier-census.py`, `br dep cycles --json`, and `bv --robot-triage` after all edits to confirm zero regressions and zero private fleet identifiers.

---

### 21.6 Updated critical path to Part III convergence

1. **Fix `.71` (`StoredPackHistory::rebind_recovery_ledger` missing `rule_inputs()` in `src/db/mod.rs:36558-36572`)** so `ee backup create` and `ee backup restore` round-trip workspaces that have packed procedural rules.
2. **Fix `.73` (`verification-drift-guard.sh` constant-green `closure-lint` regex) and `bd-qzr0v` (`.67` `probe-fail-closed` golden/taxonomy contract)** so `closure-lint.sh --audit` exits `0` without a drift-guard excuse.
3. **Fix `.74` (`verify-budget.toml` sub-second accounting + wire the 7 orphaned `scripts/check-*.py` scripts and `build_degraded_codes_doc.sh --self-test` into `verify.sh` and `ci-static.yml`)** so 100% of the static Python gate fleet actually executes in `verify.sh`.
4. **Build and test `HEAD` via the pinned-Franken-stack RCH lane (`scripts/rch_verify.sh --pinned-franken-stack --treeish HEAD`)** to:
   - Regenerate `tests/golden/cli/search_deterministic_golden.json` (`provenanceChainHashVersion`) and close `bd-sxalp`.
   - Verify the `2026-11-05..2026-11-09` `.11` lexical/score-domain commits (`8ec0a2715`, `e2319ba58`, `beed1555b`, `0c4d37fb6`) against North Star 1 and the `.43` real-shape corpus.
   - Close `.52` (already proven working black-box on `a1e0a079b`) with a current-SHA test verdict.
5. **Close `.66` (unify `index status`, `status`, `doctor --full`, and `pack` degraded codes under `deterministic_hash` / `embed_model_unavailable`), `.53` (`eval list` outside repo root), `.55` (model temp-dir sweep), and `.56` (`pack_assembly_elapsed_over_budget` timer scope).**
6. **Execute local `dsr` / `act` workflow verification (`.72`, `bd-actions-disabled-repo-wide-33mfm`) + `.19` green candidate capsule + `.50` enforce-mode real-corpus gate** to reach `.22` Part III rollup.

---

### 21.7 Gap-closure execution pass — 2026-11-11

Following the §21.1–§21.6 reality check, the highest-leverage verification and product gaps were executed directly on `main`:

1. **`.73` (CLOSED — `scripts/verification-drift-guard.sh` constant-green `closure-lint` defect):**
   - Removed `.description` prose matching from `has_open_bead_for` and implemented `has_open_closure_lint_bead_for_violation` + per-violation `{bead, surface}` verification in `check_closure_lint_drift`.
   - Added `--self-test` with 5 positive/negative twin arms (`./scripts/verification-drift-guard.sh --self-test` → `5/5 arms passed`, `EXIT=0`) and updated `tests/verification_drift_guard.rs` (`drift_guard_recognizes_open_closure_lint_tracking_bead` + negative twin `drift_guard_refuses_untracked_closure_lint_violation_even_when_unrelated_open_bead_mentions_closure_lint`).
2. **`bd-qzr0v` / `.67` (CLOSED `bd-qzr0v` — `implements-surface:probe-fail-closed` golden contract):**
   - Created `tests/golden/probe-fail-closed.snap` (`ee.real_corpus_probe.fail_closed_contract.v1`), wired `read_to_string` consumption and `fail_closed_contract_snapshot()` verification plus 3 positive/negative `--self-test` arms into `scripts/real_shape_corpus/probe.py` (`37/37 arms ok`, `EXIT=0`), raised `READ_FLOOR = 3` in `scripts/check-golden-consumption.py` (`12/12 arms passed`), and verified `CLOSURE_LINT_AUTO_REOPEN_EXPIRED=false ./scripts/closure-lint.sh --audit --json` → `status: "pass", count: 0, unbaselined: []` (`EXIT=0`).
3. **`.74` (CLOSED — Wired all 7 orphaned `scripts/check-*.py` static gates into `verify.sh`, `verify-budget.toml`, and `ci-static.yml`):**
   - Wired `check-adr-evidence-citations.py`, `check-boundary-inventory-coverage.py`, `check-dead-exit-code-handlers.py`, `check-deleted-symbol-orphans.py`, `check-e2e-execution-coverage.py`, `check-freshness-vocabulary.py`, and `check-open-coded-success-baseline.py` (and their `--self-test` suites) into `scripts/verify.sh`, `scripts/verify-budget.toml` (`146` stages, `602/608s`), and `.github/workflows/ci-static.yml`.
   - Added `check_python_gate_wiring` + 3 positive/negative `--self-test` twin arms to `scripts/check-e2e-execution-coverage.py` (`35/35 arms passed`, `EXIT=0`). All 19 `scripts/check-*.py` static gates and self-tests execute and exit `0`.
4. **`.72` & `bd-actions-disabled-repo-wide-33mfm` (CLOSED — DSR-Only Standing Policy reconciliation):**
   - Reconciled `bd-actions-disabled-repo-wide-33mfm`, `bd-fy92m`, `bd-g3obb`, `bd-up1hk`, `.5`, `.7`, `.19`, and `.58` with `AGENTS.md` §"Standing Policy: DSR Only — Never GitHub Actions" (`3b79854c9`).
5. **`.71` (Implemented & typechecked via RCH — `StoredPackHistory::rebind_recovery_ledger` rule-item support):**
   - Chained `.chain(self.rule_inputs().iter().map(pack_ledger_selected_rule_item))` into `rows` and rebound `selected.evidence_span_id` and `selected.entity_revision` in `src/db/mod.rs:36558-36590`.
   - Added positive + negative twin unit test `pack_recovery_rebinds_ledger_across_memory_rule_and_evidence_items_and_rejects_unbacked_rank` in `src/db/mod.rs:68492-68620`.
6. **`.53` (Implemented & typechecked via RCH — `ee eval list --json` outside repo root):**
   - Added `DEFAULT_WORKSPACE_FIXTURE_DIR = ".ee/eval"` and `list_fixtures_allowing_missing_default` in `src/eval/runner.rs`, wired `--fixture-dir` (`alias = "fixtures"`) into `EvalCommand::List` and `resolve_eval_fixture_dir` in `src/cli/mod.rs`, and added unit tests (`src/eval/runner.rs:4941`, `src/cli/mod.rs:88865`) plus E2E assertions `16-eval-list-non-repo` and `16b-eval-list-explicit-missing` in `scripts/e2e_ask.sh`.
7. **`.55` (Implemented & typechecked via RCH — Cancelled/cached model download staging cleanup):**
   - Updated `src/core/index.rs:8945` and `src/core/model.rs:3126` so cancelled downloads and cached model fetches always sweep `.potion-multilingual-128M-download-<pid>-*` staging directories, with updated unit test `staging_cleanup_removes_only_this_process_dirs` in `src/core/index_download_backoff.rs:316`.
8. **`.56` (Implemented & typechecked via RCH — `pack_assembly_elapsed_over_budget` timing scope):**
   - Added `pack_slo_observed_elapsed_ms` in `src/core/context.rs:3027-3036, 4407-4419, 4920-4943` to subtract pre-read index reconciliation, embedder preparation, and write-connection open from `PackAssemblySlo` evaluation, with positive/negative twin assertions in `src/core/context_test_module.rs:4298-4330`.
9. **`.66` (Implemented & typechecked via RCH — `ee index status --json` top-level `.degraded` mirroring):**
   - Updated `src/cli/mod.rs:25476-25486, 25917-25927, 25976-25986` so top-level `ee.response.v2` `.degraded` mirrors `.data.degraded` instead of hardcoding `"degraded": []`, with positive/negative twin unit test `index_status_json_mirrors_data_degraded_into_top_level_envelope` in `src/cli/mod.rs:88932-88993`.
10. **Pre-existing `HEAD` compile regressions fixed & verified via pinned-Franken-stack RCH (`cargo check -j 2 --locked --lib --bins --tests` → `EXIT=0` on `worker-01`):**
    - Replaced broken `format!("{:x}", sha2::Sha256::digest(...))` calls (`E0277: LowerHex is not implemented for hybrid_array::Array`) with `crate::models::sha256_hex(...)` in `src/core/verify.rs:2520,3401`, `src/core/outcome_harvest.rs:1339`, and `src/cli/outcome_harvest_tests.rs:139`.
    - Updated `src/cli/cass_import_proposal_tests.rs:87,171,172` to pass `&Cx` and await `reconcile_cass_import_index` via `reconcile_index_for_test`.
    - Fixed unused variable warning `_workspace_path: &Path` in `src/core/context.rs:12514`.

---

## 22. Comprehensive reality check — 2026-11-20

**Audit baseline:** `HEAD = 60f756136969e0c6b9c55f52037b448e9afc1705` (2026-11-20, `main`), **1,642 commits ahead of shipped `v0.18.0`** (`2026-10-14T16:25:25Z`; `Cargo.toml` still `0.18.0`). Both external volumes (`/Volumes/USBNVME16TB` ExFAT and `/Volumes/EERCHExport` APFS) are mounted, `dsr 0.1.0` and `act 0.2.89` are installed, and the RCH daemon (`2.1.36`, 11/12 workers healthy, 21/28 slots) is live.

### 22.1 The five brutal reality-check questions

1. **Where does the project REALLY stand relative to its full vision (separating Code vs Verification vs Shipped Reality)?**
   - **Code Reality:** `ee` is a remarkably complete, genuine Rust codebase (~1.32M LOC across `src/`, `0` `todo!()`/`unimplemented!()`, `148/148` documented CLI surfaces implemented and behaviorally exercised in `vision-coverage.sh`, clean root and fuzz forbidden-dependency trees, 247 KB `src/mcp.rs`, 255 KB `src/serve.rs`, ADR 0085 typed identity, and `4,922/4,962` closed beads).
   - **Verification Reality (RED & UNCONVERGED):** `main` is **currently RED** on `./scripts/verify.sh --static-only` (`check-degraded-repair-actionability.py` fails with 3 violations from `a2a99dabd`) and `scripts/check-open-coded-success-baseline.py` fails (3 grown rows / 7 sites from `4f926dd1d`). Seven consecutive 2026-11-20 commits (`586441516..60f756136`, ~3,500+ LOC) landed on `main` completely uncompiled and untested. Worse, `bd-reality-core-convergence-1azkt.19` closed on 2026-11-17 citing only 4 targets (56 tests out of ~12,000+) while `scripts/lib/emit_proof_capsule.py` STILL never sets `completeness.populated = true` (`populated: False`, `manifestHash: None`, `logicalTests: None`, `shards: []`). Zero populated single-SHA candidate proof capsules exist.
   - **Shipped & Local Binary Reality (STALE):** Every public channel (GitHub `v0.18.0`, Homebrew `0.18.0`, crates.io `eidetic-engine 0.18.0`) is **1,642 commits behind `HEAD`**, shipping 22 assets / 7 `.minisig` and 0 manifests/SLSA/Sigstore bundles. On this Mac dev host, `~/.local/bin/ee` is `0.14.2` (Aug 22, missing V119..V133), `$CARGO_TARGET_DIR/debug/ee` is Nov 5 `a1e0a079b` (**246 commits stale**, rightly refused by `ee_require_current_binary`), and `$CARGO_TARGET_DIR/release/ee` is a Linux x86_64 ELF binary (`exec format error`).
2. **What actually works end-to-end RIGHT NOW if a user or agent runs it?**
   - On the Nov 5 native `debug/ee` (`a1e0a079b`), read-only JSON contracts (`version`, `capabilities`, `diag dependencies`, `analyze science-status`, `mcp manifest`, `lens list`) execute cleanly in pure stdout `ee.response.v2` (with `fsqlite` tracing on stderr) and `probe.py --self-test` passes 43/43 binary-free arms.
   - However, **running live `ee capabilities --json` exposes active production lies** (`tru 0.2.3` from path `"/data/projects/toon_rust"` contradicting `ee diag dependencies --json` in the exact same binary, plus phantom features `embed-quality`/`mesh` and closed `bd-17c65.5.5`), upgrading Claude Code users still hit unmanaged hook duplication (`#41`), `v0.18.0` users still hit unverified `--use-daemon` regressions (`#87`) and pre-`.66`/pre-`#71`/pre-`#88` gaps, and current `HEAD` has not even compiled.
3. **What is broken, stubbed, unverified, or silently drifting despite passing gates?**
   - **2 live static gate failures:** `check-degraded-repair-actionability.py` (exit 1, `a2a99dabd`) and `check-open-coded-success-baseline.py` (exit 1, `4f926dd1d`).
   - **3 false-green gate blind spots:** (a) `emit_proof_capsule.py` self-test asserts `populated is False` while `.19` closed anyway; (b) `dependency_contract_matrix.rs` only checks `docs.contains(name)` and `contract-drift-radar.sh` reported `dependencyProfileViolations: 0` despite `capabilities.rs` saying `tru 0.2.3 path` and `docs/dependency-contract-matrix.md` saying `fsqlite 0.4.1`/`frankensearch 0.6.0`/`FAD 0.2.3`; (c) `check-forbidden-deps.sh:559` returns exit `0` on stale `fuzz/Cargo.lock` with no strict release flag.
   - **Hidden legacy debt:** `tests/lexical_relevance_contract.rs` still `#[ignore]`s both now-passing `.11` tests; `.closure-quality-report.json` flags **84 suspect closed behavioural beads** (2 P0, 33 P1, 39 P2, 10 P3); `scripts/production-reachability-baseline.txt` freezes 6 unwired `ee doctor --fix` fixers + 6 staged modules; `tests/fixtures/e2e_invocation/orphan_baseline.txt` grandfathers **41/210 orphaned E2E scripts (19.5%)**; `~/.local/share/ee/models/` holds **414** empty abandoned staging dirs; and **30/40 (75%)** of non-closed beads are external RCH/`br`/`bv`/Agent-Mail infra bugs drowning `bv --robot-triage`.
4. **What internal documentation & governance contradictions exist?**
   - Seven concrete contradictions across tracked governance docs: `AGENTS.md:1040` hosted `CI Static` claim vs `AGENTS.md:3-14` DSR-Only policy; stray `master` and `origin/master` branches violating `AGENTS.md:140`; `README.md:316` green PPR `✅` vs lines 78/3578 degraded notice + closed `.15`/`.48` cited as open trackers + missing `EE_FS_BOUNDARY`; `CHANGELOG.md:29-49` frozen on `v0.15.2` (2026-09-12) omitting `0.17.0`/`0.18.0`; `PUBLISH_CHECKLIST.md:31` phantom manual-release manifest claim contradicting `AGENTS.md:1077` & live `v0.18.0`; `docs/feature_flag_registry.md:38` claiming `serve` is unimplemented in v0.1 + 180-day expired reserved flags; `COMPREHENSIVE_PLAN.md:7` frozen on `0.14.x`.
5. **What is the shortest, honest critical path to a verified, shippable Part III convergence?**
   - Fix RED `main` and compile/test the 7 unverified commits + un-ignore `.11` pins (`.75`, P0) → in parallel close capabilities/doc/hook/fuzz-lock/daemon-10k gaps (`.77`, `.78`, `.80`, `.81`, and `.79` after `.75`) → run companion black-box cross-surface E2E verification (`.85`) → implement `completeness.populated=true` & `--verify-capsule` and execute ONE clean single-SHA green convergence across `--lib`, `contracts`, `integration_*`, `mcp`, `clippy -D warnings`, `probe.py --enforce`, and local `dsr`/`act` (`.76`, P0) → stage hermetic signed/attested draft (`.7`) → human publish authorization (`.20`) → signed/attested publish (`.27`) → post-public audit (`.21`) + clear P0/P1 legacy closure/reachability/orphan debt (`.83`) → archive Part III (`.22`).

---

### 22.2 Empirical verification, live binary, & GitHub issue scorecard (`HEAD = 60f756136`)

| Surface / Gate | Command / Source | 2026-11-20 Observed Result | Owner |
| --- | --- | --- | --- |
| Local formatting | `cargo fmt --check` | **PASS** (exit 0) | — |
| Forbidden dependencies | `./scripts/check-forbidden-deps.sh` | **PASS** (root + fuzz clean; `wasm-bindgen-futures` `0.4.45`; caveat: stale fuzz lock non-fatal) | `.81` |
| Full static gate runner | `./scripts/verify.sh --static-only` | **FAIL (exit 1)** at `ee Spawn Isolation Ratchet` (`check-degraded-repair-actionability.py`) | `.75` |
| Python static fleet (25 scripts) | `scripts/check-*.py` (all 25 run individually) | **23 PASS / 2 FAIL**: `check-degraded-repair-actionability.py` (3 problems, `a2a99dabd`) and `check-open-coded-success-baseline.py` (3 grown rows / 7 sites, `4f926dd1d`) | `.75` |
| Shell & fixture static gates (17 suites) | `closure-lint`, `verification-drift-guard`, `contract-drift-radar`, `vision-coverage`, `build_degraded_codes_doc` (623 fixtures), `emit_proof_capsule --self-test`, `probe.py --self-test` (43/43), `e2e_invocation_audit` (41/210 baselined), `check-migration-registry` (V133), `check-toolchain-pins` (84/84), etc. | **17/17 PASS** (with documented blind spots on `emit_proof_capsule` `populated=False` and `contract-drift-radar` version check) | `.76`, `.77`, `.83` |
| Live binary (`debug/ee` `a1e0a079b`) | `capabilities`, `diag dependencies`, `analyze science-status`, `mcp manifest`, `lens list`, `version` | Runs clean stdout `ee.response.v2` (246 commits stale); **exposes `tru 0.2.3 path` + phantom features lie in `capabilities`** | `.77`, `wu6ay` |
| Open GH `#88` (`EE_FS_BOUNDARY`) | `a2a99dabd` (2026-11-20) | Landed in source, **UNCOMPILED/UNTESTED**, broke `check-degraded-repair-actionability.py` | `.75` |
| Open GH `#87` (`--use-daemon` slow) | `README.md:2697-2698`, `benches/daemon_round_trip.rs` | Routing telemetry landed, **10k `>=2x` gate explicitly UNVERIFIED** | `.79` |
| Open GH `#76` (rerank Sigstore) | `src/data/rerank_model_manifest.json` | Fixed in source (`"status": "unavailable"`), **unreleased** (`v0.18.0` stale) | `.7` / `.20` |
| Open GH `#75` (`fuzz/Cargo.lock` stale) | `fuzz/Cargo.lock`, `scripts/check-forbidden-deps.sh:559` | Lock refreshed in-tree, **residual non-fatal skip blind spot** remains | `.81` |
| Open GH `#74` (dependency matrix drift) | `src/core/capabilities.rs`, `docs/dependency-contract-matrix.md` | **HALF-FIXED** (`doctor.rs` updated; `capabilities.rs` & markdown doc still lie) | `.77` |
| Open GH `#73` (`fnx 0.3.1+` Louvain) | `Cargo.toml` (`fnx-* = "=0.3.0"`) | Still hard-pinned at `=0.3.0` | `.82` |
| Open GH `#72` (`contracts` 420s timeout / 11.5s fsync) | Full `contracts` suite | **Not executed at `HEAD` or in `.19`** | `.76` |
| Open GH `#71` (unsalted CASS hash) | `src/cass/import.rs`, `src/cass/refresh.rs` | Fixed in source (keyed `ee.cass.source.v2` `sourceCommitment`), **unreleased** | `.7` / `.20` |
| Open GH `#41` (Claude Code dup hooks) | `src/hooks/installer.rs:3139-3195`, `README.md:356-358` | **OPEN & UNFIXED** (had zero open bead!) | `.80` |
| Open GH `#40` (`lru 0.16.4` `RUSTSEC-2026-0253`) | `Cargo.lock:3559`, `fuzz/Cargo.lock:3455` | Still resolves `lru 0.16.4` via `tantivy` | `.82` |
| Open GH `#29` (`--lib` SIGSEGV / exit 139) | Full `--lib` suite (~9,800+ tests) | **Not executed at `HEAD` or in `.19`** | `.76` |

---

### 22.3 Newly uncovered gaps (`.75`–`.85`) & premature `.19` closure analysis

Prior to this audit, **8 of the 12 active gaps had `NO_BEAD`** (only `.7`/`.20`/`.27`/`.21`/`.22`, `bd-no-runnable-current-ee-binary-on-the-mac-wu6ay`, `bd-xayfm`, and `bd-l2271` existed). All newly uncovered gaps are now tracked in `bd-reality-core-convergence-1azkt.75`–`.85`:

- **`.75` (P0, bug):** Fix the 3 `EE_FS_BOUNDARY` actionability violations (`src/core/journal.rs:2678,2687`, `src/core/workspace.rs:2755`), fix the 7 open-coded success assertions in `tests/cli_loop_e2e.rs`, un-ignore both passing `.11` lexical pins (`tests/lexical_relevance_contract.rs:135,185`) and retire `(tracked red)` stage labels, and compile/clippy/test all 7 unverified 2026-11-20 commits via pinned RCH.
- **`.76` (P0, task — supersedes `.19`'s partial 56-test closure):** Implement `--populate-candidate` (`completeness.populated = true` ONLY when every mandatory stage passes at one clean `HEAD` SHA with `terminatorClass == "product_verdict"` and matching log digests) and `--verify-capsule` in `scripts/lib/emit_proof_capsule.py`, wire mechanical capsule verification into `scripts/release_binary_probe.sh`, and execute full single-SHA green convergence (`verify.sh --static-only`, `clippy -D warnings`, full `--lib`, full `contracts`, `integration_a_d..s_z`, `e2e_*`, `mcp_lib_tests.sh`, `probe.py --enforce`, local `dsr`/`act` dry-run).
- **`.77` (P1, bug — GH `#74`):** Eliminate 4-way metadata drift structurally by deriving `ToonDependencySource` and `CapabilitiesReport.features` from shared canonical definitions matching `Cargo.toml` / `DEPENDENCY_CONTRACT_ENTRIES`, update `docs/dependency-contract-matrix.md` rows 36/38/43/44, and close the version-check blind spots in BOTH `tests/contracts/dependency_contract_matrix.rs` and `scripts/contract-drift-radar.sh`.
- **`.78` (P1, docs):** Reconcile all 7 internal doc/governance contradictions (`AGENTS.md`, `README.md`, `CHANGELOG.md`, `PUBLISH_CHECKLIST.md`, `docs/feature_flag_registry.md`, `COMPREHENSIVE_PLAN.md`, and stray `master`/`origin/master` branch disposition under RULE 1) and wire a fast (<100ms) mechanical `scripts/check-doc-governance-invariants.py` gate into `verify.sh --static-only`.
- **`.79` (P1, task — GH `#87`):** Execute a statistically rigorous paired randomized `N = 10,000`-memory cold vs warm `--use-daemon` release-profile benchmark (`>= 20` pairs, `servingPath != in_process_fallback`, 100% `packHash` parity, RSS `<= 1.5 GB`, 95% bootstrap CI lower bound `>= 2.0x`), profiling and fixing any bottleneck if below target, and replacing the `README.md:2697-2698` unverified caveat.
- **`.80` (P1, bug — GH `#41`):** Add conservative legacy unmanaged EE hook signature recognition, in-place deduplication on `ee hook claude-code --install` (preserving custom user hooks byte-for-byte with exact SHA-256 `--undo` restoration), duplicate detection with actionable repair in `ee hook status --json`, and cross-surface twin audit across `ee hook codex`.
- **`.81` (P1, task — GH `#75`):** Add `--json` and `--strict-fuzz-lock` (`exit 4` on stale `fuzz/Cargo.lock`) to `scripts/check-forbidden-deps.sh` wired into release preflight/local `act`, plus `ee doctor` / `ee model status` visibility and `ee doctor --fix` safe reclamation of empty and aged dead-PID non-empty model staging directories (clearing the 414 orphaned local Mac dirs once rebuilt).
- **`.82` (P2, `external-upstream` — GH `#40`, `#73`, post-`.15` PPR):** Non-blocking upstream dependency modernization tracker (`lru > 0.16.4`, `fnx >= 0.3.1` 7-arg `PythonSum` + `Option` native-decline Louvain, upstream weighted PPR).
- **`.83` (P1, task):** Clear the 84 compile-only/uncited behavioural closures in `.closure-quality-report.json` (starting with 2 P0 + 33 P1 via executed test proof or reopen — never rubber-stamping), and wire or propose RULE-1-compliant retirement for the 6 unwired doctor fixers, 6 staged modules (`scripts/production-reachability-baseline.txt`), and 41 orphaned E2E scripts (`tests/fixtures/e2e_invocation/orphan_baseline.txt`).
- **`.84` (P2, chore):** Non-blocking quarantine of the 30 external RCH / `br` / `bv` / Agent-Mail fleet infra beads (`external-infra` + tool label + `deferred` / verified upstream handoff) so `bv --robot-triage` top-10 recommendations are 100% actionable `ee` work.
- **`.85` (P1, task — companion verification suite):** Black-box, no-mock E2E and cross-surface twin-sweep suite (`bd-p1b4e`) proving `.75`, `.77`, `.78`, `.80`, and `.81` together against a single compiled `HEAD` binary with `ee.test_event.v1` JSONL logs and namespaced `EE_RC20261120_85_RC=` control markers.

---

### 22.4 Bridge plan summary & architectural principles

1. **Restore baseline truth first (`.75`):** Never layer new verification or release work atop a red `main` or 7 uncompiled commits.
2. **Eliminate structural duplication instead of patching strings (`.77`, `.78`):** Single-source dependency/feature metadata and enforce doc-governance invariants mechanically so closed-bead README drift and `capabilities` vs `Cargo.toml` drift become impossible to reintroduce silently.
3. **Turn proof capsules from self-test stubs into cryptographic release gates (`.76`):** `completeness.populated = true` + `--verify-capsule` bound into `scripts/release_binary_probe.sh` makes partial 56-test closures structurally impossible to stage as release candidates.
4. **Separate mandatory Part III release/product blockers from external schedules:** `.75`–`.81`, `.83`, and `.85` block `.22` (with `.75`–`.81`, `.85` also gating `.76`/`.7` release staging), while `.82` (`external-upstream`) and `.84` (`external-infra` tracker hygiene) stay non-blocking so external crate/tool schedules cannot deadlock `ee`.

---

### 22.5 Three Ambition Rounds (Phase 4)

- **Ambition Round 1 (Single Source of Truth for Capability, Dependency, and Doc Governance — `.77` & `.78`):**
  - *Original plan:* Hand-edit `"0.2.3"` → `"0.2.4"` in `src/core/capabilities.rs` and update 7 stale prose passages across `AGENTS.md`/`README.md`/`CHANGELOG.md`/`PUBLISH_CHECKLIST.md`/`docs/feature_flag_registry.md`.
  - *Upgraded vision:* Eliminate the 4-way duplication structurally by deriving `ToonDependencySource` and `CapabilitiesReport.features` from shared canonical metadata checked against `Cargo.toml`, strengthen BOTH `dependency_contract_matrix.rs` and `contract-drift-radar.sh` to parse pinned versions fail-closed, and ship a fast (<100ms) `scripts/check-doc-governance-invariants.py` gate catching closed-bead open-tracker refs, stale CHANGELOG headers, hosted-CI contradictions, and expired feature reservations on every `verify.sh --static-only` run.
- **Ambition Round 2 (Cryptographic, Tamper-Verifiable Release-Candidate Proof Gating — `.76` & `.81`):**
  - *Original plan:* Run the missing `--lib`/`contracts`/`clippy` shards manually and paste counts into a close comment.
  - *Upgraded vision:* Upgrade `scripts/lib/emit_proof_capsule.py` with `--populate-candidate` (binding `headSha`, `manifestHash`, `cargoLockSha256`, `frankenStackLockSha256`, `candidateBinarySha256`, per-stage `terminatorClass`, log SHA-256s, and shard test-count reconciliation) and `--verify-capsule`, mechanically require `--proof-capsule` inside `scripts/release_binary_probe.sh --verify-release-dir`, and require `./scripts/check-forbidden-deps.sh --strict-fuzz-lock` (`exit 4` on stale `fuzz/Cargo.lock`) before release staging.
- **Ambition Round 3 (Statistically Rigorous Paired Performance Proof & Honest Legacy Debt Clearance — `.79`, `.83`, `.85`):**
  - *Original plan:* Run one daemon timing check for `#87` and leave the 84 `.closure-quality-report.json` suspects and 41 orphaned E2Es grandfathered in baselines forever.
  - *Upgraded vision:* Enforce a paired randomized `N=10,000` release-profile harness with 95% bootstrap CI `>= 2.0x`, mandatory `servingPath != in_process_fallback`, and 100% `packHash` parity (fixing bottlenecks if `< 2.0x`); drive `.closure-quality-report.json` P0/P1 `suspectTotal` to `0` via executed tests (or explicit reopenings) while triaging all 6 unwired doctor fixers, 6 staged modules, and 41 orphaned E2Es under RULE 1; and enforce a dedicated black-box cross-surface twin-sweep suite (`.85`) before `.76` seals the candidate capsule.

---

### 22.6 Five Plan-Space Refinement Passes (Phase 5)

Executed across all 11 newly created beads (`.75`–`.85`) BEFORE writing any implementation code:

- **Refinement Pass 1 (Full `br show` completeness & CLI/target accuracy audit):**
  - *Real defects caught & fixed:* (a) `scripts/br_retry.sh create --description-file -` dropped stdin through the retry wrapper, leaving `.81`–`.85` with `0`-byte descriptions — repaired by writing full specs to scratch files under `/Volumes/USBNVME16TB/temp_agent_space/` and loading via `br update --description-file <path>`; (b) corrected `.85` from invented `ee hook install --target claude-code` to real `HookCommand` CLI syntax (`ee hook claude-code --install` / `--print` / `--undo` and `ee hook status --json` verified in `src/cli/mod.rs:12428-12473`); (c) verified exact Cargo test targets (`tests/suites/integration_a_d.rs`, `integration_n_r.rs`, `integration_s_z.rs`, plus standalone `harness_hook_install_audit`, `lexical_relevance_contract`, `verification_drift_guard`, `contracts`) across all 11 beads.
- **Refinement Pass 2 (Dependency DAG tightening & deadlock avoidance):**
  - *Real defects caught & fixed:* Wired `.79 -> .75` (`.79` needs a compiling `HEAD` binary before benchmarking) and `.76 -> .79` (so the immutable single-SHA candidate proof capsule captures `.79`'s final daemon code and `README.md` updates before `.7` release staging). Verified `.83` blocks `.22` (preventing premature Part III archive) without blocking `.76`/`.7`, and `.82`/`.84` remain non-blocking. Confirmed `0` active cycles via `scripts/br_retry.sh dep cycles --json`.
- **Refinement Pass 3 (Structured acceptance checklists, pinned RCH commands, & `bd-2phcw` control markers):**
  - Added explicit `- [ ]` `--acceptance-criteria` checklists, exact `scripts/rch_verify.sh --pinned-franken-stack --treeish HEAD -- ... --locked ...` commands, namespaced control markers (`EE_RC20261120_*_RC=`, `EE_CAPSULE_RC=`, `EE_DAEMON_10K_RC=`, `EE_MAIN_GREEN_RC=`), structured `ee.test_event.v1` JSONL logging, and positive + negative twin arms to all 11 beads.
- **Refinement Pass 4 (Cross-surface twin sweeps `bd-p1b4e`, DSR-Only, & RULE 1 safety audit):**
  - Verified cross-surface twin coverage across `ee capabilities`/`ee diag dependencies`/`ee version`/`docs/dependency-contract-matrix.md` (`.77`), `claude-code`/`codex`/`status` hooks (`.80`), `ee doctor`/`ee doctor --fix`/`ee model status` (`.81`), and `EE_FS_BOUNDARY` modules (`.75`); confirmed DSR-Only policy (zero hosted Actions) in `.76`/`.78`/`.85` and explicit RULE 1 no-deletion boundaries in `.78` (`master` branch), `.83` (unwired files/scripts), and `.84` (beads).
- **Refinement Pass 5 (Automated convergence & hygiene verification):**
  - Re-read all 11 beads via `br show --json` after `br sync --flush-only` → **11/11 PASS (`0/11` failures)** across description completeness, acceptance checklists, twin arms, structured logging, namespaced markers, and pinned RCH/static verification; `check-fleet-identifier-census.py` clean (`0` private identifiers); `br dep cycles --json` → `0` active cycles; `plan-drift.sh`, `bridge-staleness.sh`, and `bv --robot-triage` verified cleanly.

---

### 22.7 Updated critical path & DAG to Part III convergence (`.22`)

```text
Parallel Track 1 (Immediate Leaves):
  .75 (P0: Green main static gates + compile/test 7 Nov-20 commits + un-ignore .11 pins)
  .77 (P1: Single-source capabilities/dependency-matrix truth, GH #74)
  .78 (P1: Reconcile 7 doc/governance contradictions + doc-governance gate)
  .80 (P1: Deduplicate Claude Code legacy unmanaged EE hooks + status check, GH #41)
  .81 (P1: Strict fuzz/Cargo.lock audit + doctor model staging dir reclamation, GH #75)
  .83 (P1: Clear 84 compile-only/uncited closures + 6 fixers + 6 staged + 41 orphan E2Es)

Wave 2 (Post-.75 Compile):
  .79 (P1: ADR 0052 10k-memory >=2x warm-daemon paired proof/fix, GH #87)  [depends on .75]
  .85 (P1: Companion black-box E2E & cross-surface twin suite)             [depends on .75, .77, .78, .80, .81]

Wave 3 (Single-SHA Cryptographic Proof Capsule):
  .76 (P0: completeness.populated=true capsule + full HEAD convergence)    [depends on .75, .77, .78, .79, .85]

Wave 4 (Hermetic Release & Human Publish Boundary):
  .7  (P1: Private DSR release draft + native smoke)                       [depends on .76, .81]
  .20 (P0: Explicit human publication authorization)                       [depends on .7]
  .27 (P1: Signed & attested release publication)                          [depends on .20]
  .21 (P1: Post-public asset/channel/link reconciliation)                  [depends on .27]

Final Archive Gate:
  .22 (P0: Final Part III evidence-ledger closeout)                        [depends on .75–.81, .83, .85, .21, bd-xayfm, ...]

Non-Blocking Parallel Hygiene (Parented to 1azkt, do NOT block .7 or .22):
  .82 (P2: Upstream lru RUSTSEC-2026-0253 / fnx 0.3.1+ / weighted PPR)
  .84 (P2: Quarantine 30 external RCH/br/bv/Agent-Mail infra beads)
```

Part III remains active under §15.

### 22.8 Core safety implementation follow-through — 2026-11-21

The current source already contained much of `.80` and `.81`; this pass checked
those implementations against their acceptance criteria and repaired concrete
remaining defects instead of repeating the original implementation work.

- **`.80` / `.75` — hook ownership (`f894e274`).** Explicit custom group and
  child ownership now takes precedence over an exact EE command match or an old
  managed singleton marker. Claude Code and Codex share the classifier. Added
  regression coverage for status, mixed groups, repeat installation, and exact
  undo, and corrected two existing test arguments from `&str` to `&Path`.
- **`.81` — recoverable model staging (`cd85d3ea`).** Both automatic sweeping
  and doctor inspection preserve live or unknown owners, including old empty
  directories. Doctor moves confirmed abandoned trees into audited quarantine;
  each move has a content fingerprint and an inverse. Undo refuses changed or
  missing recovery artifacts, occupied destinations, and legacy deletion-only
  receipts. Quarantine preserves bytes rather than freeing their disk space;
  cross-filesystem moves refuse without deleting the source.
- **`.83` — private state permissions.** Doctor now inspects the canonical
  `.ee` directory and `.ee/ee.db` file, reports external-access drift, and routes
  explicit repair through the existing action ledger. The new tightening
  primitive removes permissions without granting owner permissions. Unsafe
  paths receive a separate finding and no automatic repair. The previously
  test-only file-permission fixer is now reachable, with detection, repair,
  repeat-run, and exact permission/content undo regression coverage.

Targeted nightly formatting, diff checks, and independent source review were
completed. Rust compilation and behavioral execution are **not** claimed: the
working environment has no RCH client, and the repository forbids local Cargo
verification as a fallback. The `.80`, `.81`, and `.83` Beads therefore remain
open pending their required executable evidence; the native Mac staging
inventory/cleanup criterion and the broader `.83` debt are also still open.

### 22.9 Core harness and repair follow-through — 2026-11-22

This pass read the comprehensive plan and current Beads before selecting work.
The deferred single-memory indexing path and much of `.77`, `.80`, and `.81`
were already implemented. The remaining baselined doctor fixers also require
real detectors or mutation implementations; adding dispatch entries alone would
not deliver their advertised repairs. Work therefore targeted three concrete
defects in the existing core harness and maintenance paths.

- [x] **`.83` — preserve configurations when inspection fails**
  (`3c96f335`). Workspace-config read failures now emit `EE-E104` /
  `CONFIG_UNAVAILABLE`, remain unresolved core findings, and never authorize
  malformed-TOML quarantine. Confirmed syntax errors retain their existing
  audited repair. Regression cases cover invalid UTF-8, an oversized valid
  comment, exact byte preservation, manual guidance, and both dispatch outcomes.
- [x] **`.81` — repair relative model-cache paths** (`c382c6c4`). The shared
  staging-root resolver makes relative `EE_EMBED_MODEL_DIR` overrides absolute
  without following symlinks or creating missing directories. Inspection,
  fixer selection, and the default repair boundary now use the same location.
  Regression cases cover relative, missing, and symlinked roots.
- [x] **`.80` — serialize ambient-context deduplication.** Pre-edit recall,
  session-start orientation, and session-end suggestions now share one locked
  read/claim/write operation and atomic cache publication. The production lock
  wait is bounded at 200 ms; storage or lock failures preserve fail-open hook
  behavior. Regression cases cover concurrent same-session claims, independent
  session and surface keys, complete JSON publication, timeout/recovery,
  malformed cache recovery, and recognition of the preceding unmanaged hooks.

The checked boxes above record implementation and regression coverage,
**not completed cross-surface acceptance**. The workspace volume was full and
the execution environment repeatedly disconnected. After it returned, the
exact embedded Python probes ran on Linux with Python 3.12.14 against hook blob
`1119971aed022c71ceb3817b497f1f651e3a3021`: concurrent claims and lock/storage
failure recovery both exited successfully with empty stdout/stderr; all four
complete generated bodies passed syntax compilation; malformed, scalar, and
truncated cache recovery passed 15 cases across the three consumers; all four
previous-body hashes matched the existing allowlist and differed from the new
bodies. These are direct Python executions, not Rust test or CLI install runs.

Independent source review, remote diff scope, unchanged-base checks, and
whitespace checks were also completed. RCH, Cargo, rustc, and rustfmt were not
available; Rust formatting, compilation, Rust behavioral tests, and Windows
execution remain unrun. No local-Cargo fallback or GitHub Actions run was used.
Concurrent commits on `main` were preserved through expected-head updates.

Remaining execution and implementation work stays open:

- [ ] Run the new configuration/read-recovery tests and existing malformed-TOML
  repair/undo fixtures through the pinned RCH lane.
- [ ] Run `index_download_backoff` tests and an audited repair/undo scenario with
  a relative model-cache override.
- [ ] Run the ambient hook regression tests and both harness install/undo suites,
  including prior unmanaged-body migration.
- [ ] Complete `.85` cross-surface execution before closing `.80`, `.81`, or
  `.83`; the Beads were deliberately left open without runtime proof.
- [x] Implement `.81` direct model-directory staging discovery and audited
  repair/undo under exact sibling-path authority (see §22.10). Execution
  evidence remains pending; the broader Bead is still open.
- [ ] Profile and prove the `.79` warm-daemon performance target on a compiled,
  source-matched binary. The existing opt-in `remember --defer-index` path
  remains available; changing the default would weaken freshness guarantees
  when live-snapshot fallback is unavailable.

### 22.10 Source authority, deferred retrieval, and direct-model recovery — 2026-11-22

Three follow-through changes address correctness and usability in the core
capture, retrieval, and repair paths:

- **Authoritative memory admission** (`061788cb`). Lifecycle admission now
  performs bounded local source seeks even when a preload covers every hit.
  Global-only rows keep their provenance; actual local rows win ID collisions,
  tombstones and seals remain authoritative, and an unreadable local source
  cannot be replaced by cached success. New cases extend the existing collision
  and failed-read regressions.
- **Explicit lexical retrieval** (`54a7200d`). Read-time index reconciliation
  now respects the effective source mode at Default and Quality speed. Deferred
  memories can be retrieved through the existing bounded complete-source path
  without preparing embedding models or consuming queued publication jobs.
  Regressions exercise ordinary search and persisted context packs, with missing
  and stale indexes, queue preservation, and a hybrid reconciliation control.
  Source-size limits and historical/corrupt-source refusal paths still apply.
- **Direct-model staging recovery.** Canonical built-in model destinations now
  include matching sibling downloads in inspection while preserving discovery
  inside the configured root and its `model2vec` child. Default repair authority
  includes only inspected reclaimable sibling paths, never their parent. Undo
  revalidates absent quarantined paths against the current model configuration;
  explicit operator boundaries remain restrictive. Regressions cover mixed
  model layouts, fresh/live/unknown owners, symlinks, exact-path quarantine and
  restoration, changed scope, and forged ledger authority. Arbitrary-basename
  installed-model destinations remain outside this extension.

Source/API review and `git diff --check` passed. RCH, Cargo, rustc, and rustfmt
are unavailable in this environment, so Rust formatting, compilation, and
behavioral execution remain unrun. These implementation records do not close
`.79`, `.81`, `.83`, or `.85`. Run the new search/preload, unpublished-source,
staging, and audited repair/undo tests through RCH before claiming acceptance.

### 22.11 Retry completion and model-free daemon packs — 2026-11-22

This pass targeted source durability and usable retrieval within the existing
`.75`, `.79`, `.85`, and `bd-l2271` work rather than adding another release gate.

- **Bounded daemon worker shutdown** (`75e9284`). When active request workers
  exceed their drain timeout, shutdown retains the write actor, producer, and
  runtime and returns the timeout before joining a channel those workers still
  hold open. Accepted work can settle and a later shutdown can retry. A real
  channel/worker regression covers retention, settlement, and retry; the
  separate case of an actor wedged after all workers drain remains open.
- **Single-write replay completion** (`d9d1285`). Keyed local and global
  `remember` retries finish pending index publication after source ownership is
  released. Replay status is checked against durable jobs and source/index
  generations. Regressions preserve memory IDs, creation audits, dry runs,
  explicit deferral, conflicting-key refusal, and live publisher ownership.
- **Read-only daemon source retrieval.** Eligible hybrid packs can reuse a
  complete current lexical source snapshot without an already-loaded model,
  including during daemon warm-up. Core admission stops model-requiring paths
  before preparation; server, CLI, and pack assembly share the same handoff
  acceptance. Strict, historical, oversized, incomplete, and integrity-rejected
  inputs keep their existing refusal or fallback behavior. Regression coverage
  includes missing/stale indexes, queued writes, wire round trips, snapshot
  validation, warm-up, and unchanged source/model/index state.

Independent source review, whitespace checks, commit hygiene, production
reachability, and degraded-repair actionability checks passed. Rustfmt, Cargo,
rustc, and RCH are absent; the attempted pinned RCH preflight also timed out
while reading the Git tree during an execution-environment interruption.
Rust compilation and behavioral execution are not claimed. Run the affected
`memory::tests::remember_idempot*`, `search_unpublished_tests`,
`search_quality_tests`, daemon cached-only/warm-up tests, and
`daemon_shutdown_worker_timeout_retains_write_actor_until_retry` through the
pinned RCH lane before closing the associated Beads. The 10,000-memory daemon
speedup target remains unmeasured.

## 23. Comprehensive reality check — 2026-11-22

The public `v0.19.0` release is a usable local memory product. It earns that
assessment on the five-job loop with bounded fixtures, including repeatable
retrieval and useful CASS evidence. Part III remains open. The release evidence
does not establish a full-size recovery, the documented performance envelope,
or the complete same-SHA release gate in §15.

The review started at `657f10728`. Concurrent work advanced `main` to
`bd869c07c` during the review, 44 commits beyond `v0.19.0` (`7869e47e8`).
Runtime results below name their binary. The PATH binary on this Mac still
reports `0.14.2` with no Git commit. The native release was downloaded to a
scratch directory and verified against the checksum sidecar and the repository's
`signing/minisign-epoch2.pub`. The published archive reports a clean release
build at `7869e47e8bf720cc1131e75b025ad5b0fd48b791`.

### 23.1 Executed evidence

| Check | Observed result | Boundary |
|---|---|---|
| `scripts/verify.sh --static-only` | 64/64 attempted stages passed and four were gated off in the first run. The previous actionability and open-coded-success reds cleared. The strict root and fuzz lockfile audit passed. A repeat at `bd869c07c` failed its first gate with 39 Rustfmt diff regions in 14 files. | The checkout advanced during the first run. The coverage stage counts 148 documented surfaces with ledger evidence and zero stub/missing surfaces. It does not rerun those 148 runtime contracts. |
| Pinned RCH library tests at `657f10728` | `cargo test --locked --lib -- --test-threads=2` reached remote compilation, then the wrapper terminated at 1,800 seconds with exit 124 and an absent remote terminal marker. | `capacity_or_timeout`. The captured output never reached the Rust test runner. |
| Pinned RCH Clippy at `bd869c07c` | The APFS export base and an explicit native release admission binary let the job reach remote Cargo. The worker's SSH command reached its 900-second cap after dependency processing and output `RCH-E104`. | `rch_environment_failure` with `rch_verify_remote_transport_timeout`. There was no source-level Clippy verdict. |
| `scripts/release_binary_probe.sh` on public `v0.19.0` ARM64 macOS | 14/14 passed with the neural precondition met. Covered init, remember, search, pack, why, native-rule inclusion, unrelated-query abstention, extractive ask, parallel determinism, fallback, journal-to-curation Learn, and concurrent durable writes. | One native release artifact and the probe's small corpus. |
| Near-tied candidates after the probe's writer phase | Twelve sequential `pack --read-only --speed instant` calls at the same 1,000-token budget produced three hashes (2/7/3) and swapped a selected lexical item. The primary database digest and the reported request, reference-time, scoring, configuration, and store scope digests stayed equal. With a single explicit `--as-of`, all twelve hashes matched. | The two arms exercise live and explicitly time-bounded retrieval. They establish an observable live divergence, while the first scoring or selection divergence needs attribution. The fixed-time responses still differed in optional elapsed timing. |
| Public backup, verify, side-path restore, and search | 16 memory records, 158 audit records, 109 inventoried tables, zero uncovered required rows in this store, verified archive, completed restore, three restored search hits. The store had already persisted a pack selecting a native rule. | The backup reports coverage against this populated store. Untouched tables and a large corpus with live-admitted CASS evidence need separate recovery proof. |
| Actual `cass` with `v0.19.0` | The checksum-verified `cass` 0.8.0 pin indexed 308/308 generated conversations and 3,780 messages, with 122 `cargo publish` hits. `ee` imported all 308 sessions and 4,009 spans via the documented explicit binary path. It reported 988 admitted and 3,021 quarantined spans. Index rebuild and a live pack returned 57 typed evidence items. | One pack query on the full corpus. A 0.11.0 portability arm used the version-drift override and imported 12/12 sessions with 154 spans. Full judged-corpus qualification through the real connector still needs the named candidate stage. |
| Authenticated recovery of the 154-span real-CASS store | The default backup reported `backup_evidence_admission_reduced`, retaining 28 admitted spans and recording the 126 quarantined spans as denied. `--redaction none` preserved both eligibility populations, verified and restored, and selected the same five evidence IDs in the same order with provenance. | Applies to the isolated sample and one query. The coverage inventory explicitly distinguishes row recovery from evidence eligibility. |
| Authenticated recovery of the full 4,009-span real-CASS store | `--redaction none` preserved all 988 admitted and 3,021 quarantined spans in the coverage inventory. The archive verified and restored. Both live packs selected 57 evidence items, with 55 IDs in common. A matched explicit `--as-of` arm was repeatable within each store and still selected 55 common IDs out of 57. The explanations changed for 48 of those 55 items, including printed relevance changes. | Exact selection parity failed on this query after restore and index rebuilding. The stable admission inventory does not establish identical retrieval behavior. `.88` must trace the first selection divergence and qualify the promised recovery contract. |
| Advisory preflight, default MCP manifest, explicit Maintain preview, and Ask evaluation | The release emitted `ee.preflight.guard.v1` with exit 0 and three relevant memory matches, `ee.mcp.manifest.v1` with the disabled adapter gap, and one successful `decay_sweep` preview. `ee eval run ask_v1 --json` passed all seven judged cases. | The Ask result covers its committed fixture. The maintenance preview reported no durable mutation. The candidate must separately exercise lifecycle writes and the feature-enabled MCP adapter. |
| `probe.py --target-records 4000 --queries all --enforce --enforce-latency` on public `v0.19.0` | Exit 1. Imported 308 sessions and 4,009 spans in 55.356 s, with 988 admitted and 3,021 quarantined. Pack p50 0.755 s and search p50 0.409 s. Scenario hit@5 38/40, judged pack-scenario precision 0.6056, learn proposal precision 1.00 and recall 0.8333, 3/3 unrelated asks abstained. Six of seven enforced arms passed. | Uses the CASS emulator by design. The failing pack floor counted four exact labeled core examples against a requirement of 20. Single-scale write p50 of 0.851 s provides no write-cost slope. |
| Public distribution | GitHub, Homebrew, and crates.io report `0.19.0`. The release lists six archives with checksum and minisign sidecars, two installers, and aggregate checksum and signature files. All four Homebrew checksums match the verified signed aggregate. The registry package matches its registry checksum and declares the same source SHA. | No published `release-probe-{target}.json`, release manifest, SLSA, or Sigstore bundle appears in the 22-asset inventory. Native execution in this review covered Apple Silicon. |
| Local workflow and DSR configuration | `act -l` enumerated the static, Clippy, and Windows cross-check jobs. Docker could not connect to its local daemon. `dsr quality --tool eidetic_engine_cli --dry-run` reported no configured checks. The installed DSR registry lists three targets against the six archives in the public release. | No local workflow or full DSR qualification verdict. `.7` owns the hermetic release configuration. Its historical wording about enabling a workflow is superseded by the standing DSR-only policy. |

The structural checks include the retained coverage denominator. The invocation
audit found 37 baselined E2E scripts out of 210, down from 41. The closure audit
reports 41 premature closures and 43 reopened beads over 4,922 closed records.
These are signals for `.83` to adjudicate with executions. The code spot checks
traced actual dispatch through `src/cli/mod.rs`, the write owner in `src/db/mod.rs`,
Frankensearch in `src/core/search.rs`, live evidence admission in `src/cass/import.rs`
and `src/core/context.rs`, curation apply in `src/core/curate.rs`, and authenticated
recovery in `src/core/backup.rs`. A `todo!`/`unimplemented!` scan under `src/`
returned zero calls, with the known PPR degradation emitter serving as a
positive control for implemented abstention paths.

`vision-coverage.sh` derives `behavioral_evidence.last_verified_commit` from
`EE_VERIFICATION_SOURCE_COMMIT` or the checkout's `HEAD`. Its per-surface
witnesses identify caller files and reachability. The candidate gate needs
executed same-SHA receipts for those witnesses under `.76` and `.83`.

### 23.2 Vision checklist and ownership

| Goal and source | Current status | Remaining proof and owner |
|---|---|---|
| Local-first, single CLI, no daemon in the main loop (AGENTS walking skeleton) | Working on the native release. | Exact current source and cross-platform builds under `.75`, `.76`, `.7`. |
| Durable manual capture and safe local concurrency (Plan §4.8, §10) | Working on the native smoke population. Current source extends idempotent recovery and shutdown. | Test current write-owner cleanup, retry publication, restart and contention with real persisted rows under `.75`, `.85`, `.76`. |
| CASS import, typed spans, admission, and evidence recall (README CASS, Plan §4.3 and §15) | The pinned real adapter imported and packed from the 4,009-record corpus. Full-judgment release proof is partial. | Run the judgment suite with the real connector after index repair and evolved restore, then retain exact candidate identity and output. New bridge work below. |
| Hybrid retrieval, strict relevance, extractive answers and abstention (README Design Philosophy, Plan §13) | Working on the smoke and scenario-family measures. Exact span quality at scale is unproven. | Separate true span correctness from dilution by unlabeled copies, bind judgments to exact provenance, and keep unrelated negative controls. `.11` and `.12` are historical proof, with new scale work below. |
| Budgeted deterministic packs, provenance, and `why` (README pack, Plan §§4 and 19) | Typed items and several fixed release snapshots worked. Default-time instant packing diverged on a near tie. | Trace the effective decision snapshot and prove both live and explicit-time stability through the public CLI. Re-run exact North Stars and token-budget witnesses under `.76`. |
| Evidence-gated learning and audited maintenance (Plan §§4.7, 16–18) | Working on journal-to-learn and CASS proposal fixtures. Evolved-corpus maintenance is partial. | Include curation and decay safety, evidence admission, applied consolidation, and retrieval after recovery. `bd-1oep7` retains the historical Maintain proof. `.85` and the candidate gate repeat current execution. |
| Local-first degradation, privacy, and advisory risk (AGENTS advisory policy, Plan §§4.5–4.6 and 22) | Offline model fallback passed. CASS admission counters and typed provenance passed on bounded inputs. | Repeat source, seal, redaction, and scope tests on the candidate. Carry a fail-open hook control and test public fields without matching echoed query text. `.75`, `.80`, `.85`. |
| Derived search/graph assets, authenticated recovery (README Backup & Restore, §15 of this bridge) | Row and admission coverage passed on the full CASS sample. Small-sample selection parity passed, while full-corpus selection parity failed on the tested query. | Populate each durable family needed by the five jobs, trace changes in ranking/index and stable identities after restore, and report any dropped admission or unsupported row. `.88`. |
| Dependency boundaries and governed CLI contracts (AGENTS Rails, README Architecture and JSON) | Static forbidden-dependency checks passed including strict fuzz lock. Published version names `tru` 0.2.4 and the manifest's feature population. | Full runtime contract sweep and matrix parity under `.77`, `.85`, `.76`. Pinned PPR remains explicitly unavailable under `.82`. |
| Operator usability, graph, hooks, and optional adapters (README integrations and Limitations) | Graph and adapters have real handlers. Unix mesh evidence remains on the accepted two-host boundary. | Current hook migration, staging recovery and doctor reachability remain `.80`, `.81`, `.83`, `.85`. Live independent-operator and vendor IdP exercise retain their stated boundary. |
| Reproducible performance (Plan §28 and ADR 0052) | Cold sampled latency met the probe's 2 s bound. It did not qualify the 5k-memory budget, 10k paired daemon gain, or multi-scale write trend. | Use the paired 10k proof in `.79`, cold-start owner `bd-xayfm`, and scale verification below. Keep historical README rows labeled as historical. |
| Releasable, verifiable candidate (README installation and this bridge §15) | Shipped native binary passed the release smoke. Exact candidate, DSR workflow and public proof assets remain incomplete. | `.75`, `.76`, `.7`, `.20`, `.27`, `.21`, `.22` and the release admission work below. |

### 23.3 What completing the pre-audit backlog would miss

The pre-audit tracker showed 16 open, four in progress, 31 deferred, and 4,922
closed, with ten dependency-blocked issues. Most live gaps already have owners. Four flags in
the preceding audit were too pessimistic for the current tree. The lexical
contract tests are active, strict fuzz lock checking is wired, capabilities
derive TOON metadata from the dependency contract, and populated capsule code
exists. The latter three still need their own promised execution evidence.

The missing pack-proof work is visible across `scripts/real_shape_corpus/`
and `tests/fixtures/real_shape_cass/`. `generate.py::vary` strips all exact
labels before inserting noisy turns. `probe.py::evaluate_enforced_metrics`
already uses scenario families for search but uses original-only hit counts
for the pack floor. The previous audit measured the same 0.0375 original-only
recall@5 at 4,009 records. Current output therefore establishes a failing
release check and a scale-dependent denominator. It does not establish a new
ranking regression. Simply accepting any same-scenario span would also pass
irrelevant chatter. The fix requires record-level judgments projected onto
copies, with separate counts for exact concept, scenario, and distractor.

The closed `.50` describes a required real-CASS gate with repeatable retention
and recovery. Current `scripts/verify.sh` only wires the binary-free probe
self-test, and `scripts/release_binary_probe.sh` only executes the bounded
release smoke. The authored shapes and emulator remain valuable fast controls.
Neither demonstrates a complete end-to-end run with the real connector,
preserved admission on restore, or the cross-scale write cost. Those gaps had
historical coverage on `.50` but no active implementation or execution owner.

The candidate capsule's `requiredStages` can come from the manifest being
validated, stage commit is optional, and candidate assembly accepts reported
counts without deriving them from the retained stage logs. The staged archive
verifier makes the capsule optional and, when supplied, passes just an expected
commit to `--verify-capsule`. It does not pass the binary digest or require log
availability. Its capture predicate checks the aggregate verdict and a minimum
number of rows, without verifying each required check ID and result. Source
search covered capsule population, verification, release-directory calls and
the publish checklist. `.76` owns candidate execution, with no separately
owned regression test for the independent release policy or archive binding.

The live near-tie case has no active owner in the pre-audit tracker. The
previous determinism contract and search/pack concurrency beads `.1`–`.3` are
closed. The normal release smoke measures its parallel determinism before
adding the later concurrent writer population that exposed this case. The
remaining work is to reproduce from a fixed fixture, detect the first
retrieval, clock, or pack-score divergence, and check semantic contract
stability independently from elapsed-time telemetry. Preserve honest expiry
behavior and bind any decision-relevant clock input to the replayable identity.
`hash_pack_reference_time` in `src/core/context.rs` hashes only `wall_clock`
in the default case, while the search and context scoring paths can sample
`Utc::now`. This explains why the reported reference-time digest can stay
equal across runs. Narrowing the cause of the item swap still requires scoring
and admission traces.

The README comparison also still calls Chroma and Qdrant vector-only. Both
document hybrid retrieval. Include a source-backed comparison correction in
the `.78` documentation sweep. [Chroma hybrid search](https://docs.trychroma.com/cloud/search-api/hybrid-search), [Qdrant hybrid search](https://qdrant.tech/documentation/search/hybrid-queries/).
The same sweep should mark the hosted scratch-run instruction in
`docs/testing-strategy.md` (Central Verification Runner) as historical and
point readers at the local workflow path. The standing policy controls.

### 23.4 Bridge and acceptance

1. Preserve concept identity through corpus generation. Keep unique exact
   locators for every variant, stable concept IDs, explicit noise and distractor
   labels, and exact source-id/line bindings. Verify seed and order independence
   with original, transformed equivalent, adjacent noise, and distractor arms.
2. Make a single composed exact-candidate real-CASS lane. Populate an isolated
   evolved corpus, pin and verify CASS, exercise the declared onboarding and
   normal index action, evaluate usefulness and admission, and run before/after
   restore parity for all five jobs. Measure actual cross-scale write cost and
   bounded retention, and report when a required operation cannot execute.
3. Trace the live pack's near-tie divergence under identical reported input
   digests. Preserve score semantics and validity transitions. Add unit and
   public-CLI controls for equal score, fixed reference, and genuinely changed
   decision inputs across processes.
4. Give release admission an independent policy and evidence sources. Derive
   mandatory stages, shards, target profiles and allowed exceptions from the
   candidate's checked-in authority. Bind stage receipts, lockfiles, logs,
   binary and archive digests, and public probe identities to that commit. Make
   the strict gate an actual DSR release prerequisite. Keep checksum-only
   inspections explicitly diagnostic.
5. Prove the new gates with negative controls, then qualify one immutable
   candidate with `.75`–`.85` and the existing release blockers. Treat routine
   cold-start and `.79` warm-latency measurements as separate workloads with
   their own denominators. Retain deterministic functional parity and timing
   samples. `.7` can stage only after the required proof. `.20` retains the
   human publication decision. `.21` reconciles all advertised assets and
   channels, then `.22` checks §15.

### 23.5 Refinement and tracker wiring

Three design passes changed the bridge. First, judgment identity follows the
evidence span through corpus expansion, with noise near a positive span as a
negative control. Second, the real-CASS qualification follows the full state
transition from ingest and curation through authenticated restore and checks
that admissible evidence still reaches the consumer. Third, release readiness
uses an independently fixed stage inventory and ties qualification to each
artifact's executable bytes. These changes let each proof count toward the
same candidate while preserving the scope of fixtures, connector health and
checksum validation.

Five refinement passes covered the bridge and Beads.

1. Traced every remaining checklist goal to a current owner or explicit
   boundary. Kept the two-host mesh amendment and PPR's explicit upstream gap.
2. Compared the new work against `.50`, `.76`, and `.85`. Kept the closed
   evidence historical, reused the candidate rollup, and gave the missing
   producer and release-admission work separate testable owners.
3. Audited negative controls and denominators. Added original/variant
   identity controls, restore admission checks, independent stage receipts,
   and row-level archive and executable proof.
4. Checked order and authority. The corpus grader and release-policy work can
   proceed in parallel. Real-CASS evidence feeds strict admission. DSR-only
   verification and the publication decision remain explicit in the tracker.
5. Re-read the exported Beads, checked scope and acceptance criteria against
   the bridge, and ran bounded graph validation. The dependency graph and
   acceptance criteria held on this pass.

| Bead | Responsibility | Blocking dependencies |
|---|---|---|
| `bd-reality-core-convergence-1azkt.86` | Exact-span judgment identity under corpus expansion and fixture controls | — |
| `bd-reality-core-convergence-1azkt.87` | Independently fixed release policy and exact receipt, executable and archive evidence | — |
| `bd-reality-core-convergence-1azkt.88` | Real-CASS, evolved restore, scale and retention execution | `.86` |
| `bd-reality-core-convergence-1azkt.89` | Strict DSR admission and refusal tests | `.87`, `.88` |
| `bd-reality-core-convergence-1azkt.90` | Live near-tie determinism and decision-snapshot contract | — |
| `bd-reality-core-convergence-1azkt.91` | Public-CLI near-tie and temporal control tests | `.90` |
| `bd-reality-core-convergence-1azkt.76` | Complete candidate qualification and capsule | `.75`, `.77`, `.78`, `.79`, `.85`, `.88`, `.89`, `.91` |

The release staging task `.7` now records the DSR-only requirement directly.
The new work reaches the existing `.22` Part III closeout through `.76` and
`.7`. The active blocking graph reports zero cycles.

### 23.6 Retrieval and shutdown follow-through — 2026-11-23

This pass read the comprehensive plan and active Beads before selecting two
remaining defects in the core retrieval and durable-write paths.

- **Accepted writes after daemon destruction** (`0bc147ca`). A worker-drain
  timeout previously left the actor and runtime on the server handle, whose
  destructor could then discard the runtime needed to drive accepted work.
  Destruction now transfers that ownership to the existing drain thread with
  no additional wait. The regression uses a real queued actor operation and
  checks bounded destruction, successful settlement, runtime retirement, and
  retention of the endpoint lease until the write finishes. Concurrent endpoint
  ownership changes on `main` were retained.
- **Order-independent component-score ties.** The old in-place pairwise maximum
  was sensitive to candidate order when approximate component ties formed a
  non-transitive chain. Canonicalization now sorts immutable component tuples
  and forms contiguous groups bounded in every component, reducing its cost
  from quadratic to `O(n log n)`. Raw components, provenance, and caller order
  remain intact. Regression cases cover permutations, idempotence, full-range
  bounds, incompatible intervening tuples, source and missing-value boundaries,
  nonfinite values, and signed zero. This does not establish full restored-index
  parity or close the `.90`/`.91` public-CLI acceptance criteria.

Whitespace, commit hygiene, production reachability, and degraded-repair
actionability checks passed. Independent source reviews were completed. Rust
formatting, compilation, and behavioral execution remain unrun: the environment
has no Rust toolchain, RCH, or DSR, and the attempted remote verification wrapper
refused its source preflight with missing sibling repositories. The affected
Beads remain open pending their required executable evidence.

**Recovery follow-up for `.88`: preserve provenance verification history.**
Source inspection found that `ExportMemoryRecord` omits the memory provenance
chain hash, version, verification status, verification timestamp, and note.
Restore currently regenerates a chain and sets `unverified`, so source
`mismatch`, `missing`, or `skipped` warnings disappear and a later verification
can certify the regenerated commitment. This is an integrity-history loss;
no hard admission or ranking bypass was demonstrated. Recovery needs an
authenticated typed carrier, verification against the actual restored
projection, and explicit handling of redaction and legacy archives. Preserve
negative source evidence and test create/verify/restore/reverify before claiming
the gap closed. No partial recovery-format change was made in this pass.

### 23.7 Pack lifecycle and selection proof — 2026-11-23

`ee pack --include-tombstoned` now returns explicitly requested historical
matches after the live index is rebuilt. The direct, build, and legacy
query-file routes pass the option to the same pack builder. The builder
reads omitted tombstones from its pinned source snapshot and runs the
existing revision, validity, scope, and quality admission.

The pinned standalone build at `e07bf74e3` ran all three routes against
unpublished, healthy empty, and healthy mixed index states. The checks
required the exact live and tombstoned IDs, default exclusion, lifecycle
timestamps, and provenance. The executable SHA-256 was
`62c9d5c9e602f3c4287180453f2e4b9ea9aaf7f4e63771c321b15c102af3c6b0`.
The same binary reproduced the separate standalone search omission on
that mixed index, now tracked in `.92`.

`.90` closed on the executable evidence. Earlier runtime runs at
`a6cd1cd44` supplied 27 passing controls across temporal validity, decision
identity, recency, lexical cutoff ties, fallback admission, and hook status.
The first tombstone unit stopped at an incorrect setup assertion. The
corrected fixture verifies that a successful empty publication reports
`NoDocuments` and writes a genuine empty generation. The locked pinned
retry at `e07bf74e3` executed the corrected test with one pass and zero
failures.

#### Remaining qualification

- [x] Execute the lexical cross-process selection arm against the exact
  standalone build. The fixture produced a 20-way lexical tie. Twelve live
  invocations and four concurrent reads agreed on one decision vector.
  Twelve explicit-reference invocations agreed on one vector. Each vector
  includes the ordered selected IDs, scores, explanations, omissions,
  provenance, pack hash, and rendered text. Nine items were selected and
  twelve omitted. The expiry control changed selection and identity at the
  validity boundary, and the store bytes and index generation remained
  stable during read-only retrieval.
- [x] Execute the verified-hybrid selection arm at `e07bf74e3`. The
  fixture returned 22 hybrid hits with a 20-way lexical tie. Twelve
  explicit-time processes agreed on one decision vector. In a separate
  synchronized run, twelve fresh live processes agreed within one
  reported recency minute. The broader 16-process live sample kept one
  ordered selection, omissions, hash and rendered text across three
  recency minutes. Score changes aligned with those minute boundaries,
  and source bytes remained stable. The exact `3021755c6` candidate
  reproduced both the broader result and the twelve-process
  same-minute result.
- [ ] Register `.91` in the release-stage inventory after the CLI
  edit-scope collision clears.
- [x] Run the `.80` reinstall cycle on the standalone build for Claude Code
  and Codex. Each status command reported four duplicate events, each
  with two EE commands. Installation preserved all four custom hooks per
  harness. A repeat install left the bytes unchanged, and undo restored
  the original bytes exactly. Findings carry event names and repair
  commands. Duplicate totals currently appear in message text.
- [ ] Finish `.80` with machine-readable per-event duplicate counts and
  the full release-stage audit.
- [x] Execute `.81`'s strict root and fuzz audit and the three stale-lock
  controls at `e07bf74e3`. Both locks remained unchanged. The same
  source-built CLI quarantined two abandoned staging directories,
  preserved three fresh or live controls, and restored the original
  payload on undo.
- [ ] Qualify staging diagnostics and reversible repair with a current
  native artifact. The native cache still contains 414 empty staging
  directories.
- [x] Compare original and restored packs for 308 authored sessions
  indexed by pinned CASS 0.8.0 on `3021755c6`. The import exceeded the
  debug test budget after committing all 4,009 spans. The authenticated
  archive verified and recovered all 988 admitted and 3,021 quarantined
  spans. A longer restore completed after the first timed out. After
  both index rebuilds, fixed-time packs matched on all 47 ordered
  evidence IDs, scores, explanations, and provenance. A one-byte
  change in a copied archive caused both verification and restore
  to exit 5, and the rejected side path contained no database.
- [ ] Finish `.88` with evolved mixed-family recovery, a bounded
  import verdict, write-cost slope, generation retention, and the
  named release stage.
- [x] Fix `.92` on the direct search surface. At `3021755c6`, the public
  CLI returned the exact requested retired ID from a bounded read of
  the source snapshot after empty and mixed index rebuilds. The mixed
  case retained the live hit. The fixture exercised lifecycle metadata,
  seal exclusion, expiry, scope and kind filters, and matched the
  published index generation and file hashes before and after search.
  With a verified neural model, strict semantic and strict hybrid
  searches returned the live ID. Best-effort hybrid returned both IDs
  and marked the retired hit as lexical. The locked pinned build,
  all-target check, and all-target Clippy with warnings denied passed
  at the same source commit.
- [ ] Complete `.75` with the existing formatting debt and the
  remaining suite at one source revision.
- [ ] Qualify the embedder upgrade in `bd-xayfm` with measured parity. On
  identical admitted local model bytes, `ee model fetch embedding-default`
  minted a receipt with no download and reduced median preparation from
  359.29 to 136.05 ms across four fresh processes per arm. The tokenizer
  cache first appears in a crate release that also changes the shared
  Asupersync version. Qualify the matching stack or a compatible backport
  with multilingual token parity and bit-identical vectors.
- [ ] Run `.89` and the full `.76` candidate capsule under DSR after their
  remaining prerequisites earn execution verdicts.

### 23.8 Authenticated memory provenance recovery — 2026-11-23

Implemented the provenance-history gap identified in §23.6 for `.88`.
Trust-history v2 now carries the original chain, version, verification status,
timestamp, and note for every exported memory, including tombstones and old
revisions. Recovery restores all five columns atomically and compares them
against an immutable authenticated expectation at both publication fences.
Missing, duplicate, foreign, and substituted carrier rows are rejected. A
positive verification state cannot survive changes to the committed fields,
and recovery never generates a replacement commitment.

Redacted exports omit commitments to withheld fields and sanitize verification
notes and malformed timestamp text. This prevents the original digest from
becoming a guessing oracle for private content. Historical negative states
remain visible. Existing signed v1 archives retain their exact authentication
encoding; legacy archives without provenance restore null commitments with an
explicit warning in previews and real restores. Emergency unsigned memory
exports still work when keys are unavailable, without publishing an authority
carrier; durable trust decisions still require source keys.

Added regression coverage for repeated backup/restore and actual reverification,
all five source states, tombstoned and superseded rows, redaction, legacy MAC
compatibility, missing legacy history, and count-preserving corruption at both
publication fences. These Rust tests remain unexecuted in this environment.
Whitespace, migration registry, degraded-code classification, repair-actionability,
and generated-fixture documentation checks passed. The remote verification
wrapper refused source admission before Cargo ran because all seven dependency
repositories were unavailable; no Rust compiler, formatter, or RCH worker was
available locally. This implementation does not close `.88` or establish its
remaining evolved-recovery, scale, and release-stage acceptance.

Public `backup verify` and restore previews now enforce the same provenance
admission boundary before any destination writes. They authenticate each
trust-history chunk, validate its scope and complete chunk population, and
compare the exact carrier identities with the importer's canonical memory
identities from manifest-bound primary bytes. An authenticated manifest and
the right row count cannot conceal a substituted or incomplete carrier.
Reads remain bounded and parse the same buffers whose hashes were checked.

Real recovery reuses that immutable primary projection after checking the
copied records, avoiding an additional full-corpus parse. A changed source
key window falls back to preparing against the freshly admitted keys, retaining
the existing native-trust cap when records-footer authentication is unavailable.
Added public verification, preview, and real-restore rejection controls for
malformed populations, scope/version/status changes, missing chunks, unsigned
carriers, and stale family signatures, plus redacted-ID and legacy positives.
These tests are also unexecuted here; the pinned verification attempt timed out
during dependency materialization before Cargo or a remote worker ran.

### 23.9 Atomic imports and current authority checks — 2026-11-23

This implementation pass read the comprehensive plan and active Beads before
prioritizing data integrity, usable recovery, and the remaining structured
hook audit gap. It adds source fixes and regression coverage; it does not
supply the executable evidence needed to close the acceptance Beads.

- **Atomic playbook import.** Preview and apply now validate the same complete
  candidate plan. Apply checks duplicates against the entire destination
  population, including rules beyond the first 1,000-row display page, and
  commits the workspace registration, rules, tags, audits, and durable index
  jobs in one writer-fenced transaction. A later storage error leaves no
  committed prefix. The existing index publisher runs once after the batch
  commits; publication failures remain visible in JSON, human output, and
  per-rule decisions while durable jobs remain retryable. Tests cover
  invalid later input, a real later primary-key failure, missing workspace
  registration, large-store deduplication, immediate search, duplicate-only
  retries, and a real publication refusal. No throughput claim is made.
- **Quarantine release revalidates current admission** (`43e0f811`).
  Release checks native ownership and live evidence/session admission after
  winning the pending review claim, inside the same transaction as accepted
  feedback and learning. Refusal rolls back the claim and all effects.
  Preview shares validation; rejection and accepted-receipt replay remain
  available. A matching typed learning envelope preserves external experiment
  support but cannot override the ownership of an existing native candidate.
  Regressions cover withdrawn evidence, content and workspace drift,
  invalidation at the claim boundary, and receipt replay.
- **Redacted native rules require fresh review** (`e22c5ace`, supporting
  `.88`). Newly captured backups turn changed live instructions or scope
  into authenticated unprotected drafts, cap trust without raising lower
  classes, and clear prior positive validation authority. Negative history,
  applied feedback markers, source links, tags, and identities remain.
  Unchanged and retired states stay intact. Five tests cover the trust and
  lifecycle matrix, scope-only changes, truncation, two recovery generations,
  and a late attempt to restore validated/protected authority. Older archives
  lack enough authenticated information to retroclassify prior redaction.
- **Machine-readable hook counts** (`505de530`, supporting `.80`).
  Harness-install v2 reports managed, legacy, total and extra EE commands per
  event, plus aggregate duplicate counts. Malformed or unreadable settings
  report unavailable counts, while confirmed absence reports zero. Custom
  hook ownership stays intact. The registry, schema, agent recipes, docs,
  golden contract and shell schema assertions use v2; the v1 schema remains
  as historical documentation.

Independent source/API reviews and whitespace checks passed. Hook schema
metaschema validation, relative-reference resolution, count-contract controls,
registry/reference consistency and shell syntax checks passed. The degraded
catalog was regenerated from 630 fixtures and its fingerprints checked.
Rust compilation, formatting, behavioral tests and E2E execution remain
unrun: Cargo, rustfmt, RCH and DSR are unavailable, and the workspace also
experienced full storage and transport interruptions. No Actions workload
was invoked and no behavioral Bead was closed.

The next executable checks are the new `core::rule::tests::playbook_import_`
and `core::outcome::tests::quarantine_release_rechecks_` controls,
`core::backup::history_recovery_tests::rule_redaction_recovery`, existing
backup compatibility tests, and `harness_hook_install_audit`. The full
`.80` release audit, `.88` evolved mixed-family recovery/scale/retention,
`.75` exact-source suite, and `.79` paired daemon measurement still require
their recorded execution evidence before `.89` and `.76` qualification.

---

## 24. Comprehensive reality check — 2026-12-02

**Audit baseline:** `HEAD = acc494851` (`2026-12-02`, `main`), **710 commits ahead of shipped `v0.19.0`** (`2026-11-21T12:42:07Z`; `Cargo.toml` still `0.19.0`) and **648 commits since §23 (2026-11-23)**. `rust-toolchain.toml` and 84 workflows were bumped TODAY (`681db4e36`) from `nightly-2026-08-31` → **`nightly-2026-12-02`** without running a compile gate; local `rustfmt 1.12.0-nightly (852931e6d0 2026-12-01)` runs on internal disk. `/Volumes/USBNVME16TB` is currently unmounted (`30 GiB` free on `/`). The local RCH daemon (`2.1.37`) reports `11/12` workers healthy (`22/26` slots available), `dsr` reports valid config with **0 runs recorded** and only `local-mac` cached, and hosted GitHub Actions remains `enabled: false` repo-wide per `AGENTS.md` Standing Policy: DSR Only — Never GitHub Actions.

### 24.1 The five brutal reality-check questions

1. **Where are we REALLY on this project (separating Code vs Verification vs Shipped Reality)?**
   - **Code Reality (Extraordinary depth, real progress since §23):** `ee` now spans **~1.48M LOC across 777 Rust files** in `src/`, with `0` `todo!()` / `unimplemented!()` macros, `148/148` documented CLI surfaces witnessed (`vision-coverage.sh`: `0%` gap), clean root + fuzz forbidden-dependency trees (`--strict-fuzz-lock` exit `0`), `4,955/5,028` beads closed (`98.55%`; `82/99` Part III children closed). Since §23, major real capabilities landed in source: **FrankenNetworkX `0.4.1`** re-enabled live production Personalized PageRank (`src/core/context.rs:12552`, `src/graph/ppr.rs:376`, `src/graph/pack_dna.rs:787`) and Louvain native-decline (`src/graph/health.rs:6,179`); schema reached **`V135`** (`V134_MEMORY_SENTINEL_JSON_VALUE_COMPARE`, `V135_RECORDER_LINKS`); **`src/core/backup.rs` eliminated every `not_implemented` table** and added trust-history v2 provenance recovery + redacted-rule trust capping; **ADR 0059 `write_immune`** was wired into both CLI (`src/core/memory.rs:2017`) and daemon (`src/daemon/server.rs:6729`); **`ee outcome calibration`**, **`--cards` (`pack`/`why`)**, **`freshness_sweep`**, **`query_miss_cluster`**, **Unicode similarity/recall**, **legacy Eidetic import via native writer**, and **local-only daemon search/context** landed; `.closure-quality-report.json` suspects fell `84 → 23` (`0` P0, `4` P1), unwired doctor fixers fell `6 → 4`, staged modules fell `6 → 2`, and orphaned E2Es fell `41 → 36`.
   - **Verification Reality (HARD RED `main` + Unverified Nightly + Unlinked Lane Failures):** Despite 98.55% bead closure, **`main` is HARD RED on 5 independent local static gates RIGHT NOW** — `./scripts/verify.sh --static-only` dies on **Stage 1** (`cargo fmt --check`, 31 diff hunks across 7 files), plus 4 failing `scripts/check-*.py` gates (`boundary-inventory`, `degraded-repair-actionability`, `open-coded-success`, `readme-invariants` with 33 failures) and a local `check-pinned-definitions.sh` failure on untracked `pinned-v1/`. Worse, **`nightly-2026-12-02`** (`681db4e36`) and **`curve25519-dalek 5.1.0`** (`e09b0f64e`) plus **648 post-Nov-23 commits** have **ZERO compile, clippy, or test verdicts**. On the last pinned-lane run (`0afeaa806`, 2026-11-29), **4 live test groups failed** (`bd-first-execution-reds-0afeaa806-s90ms`: global handoff drops provenance/validity fields, 4 daemon missing-index contract tests hang 60s+ and return no error, `e2e_journal_capture.sh:280` index health mismatch, 4 `support_bundle_perf_compare` failures), alongside live native failures in `ee similar` (`.83.1`: exit 3 nested read snapshot) and `e2e_consolidation.sh` (`.83.2`: 3 fails) — and **NONE of those live failures blocked `.76` or `.22` in the dependency graph!** Zero populated single-SHA `ee.release_candidate_proof.v1` capsules exist.
   - **Shipped & Local Host Reality (710 Commits Behind + Unverified Release/Perf Claims):** Public `v0.19.0` (GitHub, Homebrew, crates.io; 2026-11-21) is **710 commits behind `HEAD`**, carries 22 assets / 7 `.minisig` and **0** `release-probe-{target}.json`, **0** manifest, **0** Sigstore/SLSA bundles (`--require-provenance` fails by design). Local `dsr` has 0 runs recorded, 3 configured targets vs 6 published archives, and unconfigured `dsr quality`. On this Mac dev host, `~/.local/bin/ee` is still **`0.14.2`** (Aug 22 — 5 minor versions stale), `~/.local/share/ee/models/` still holds **414** orphaned staging directories (`.81`), and `/Volumes/USBNVME16TB` is unmounted (breaking `package-artifact-leak-check.sh` with `Permission denied` on the external path).
2. **What specifically IS working right now?**
   - Shipped native `v0.19.0` passed 14/14 release smoke checks, 308-session / 4,009-span real-CASS import + pack, 7/7 `ee eval run ask_v1`, and authenticated backup/restore on small stores (§23.1).
   - In source at `HEAD`: forbidden-deps strict root+fuzz (`exit 0`), `closure-lint.sh --audit` (`0` violations across 234 audited beads), `verification-drift-guard.sh` (`exit 0`), `vision-coverage.sh` (`148/148`, `0%` gap), `contract-drift-radar.sh --strict` (`0` violations across 256 schemas / 638 degraded codes), `check-migration-registry.sh` (`V135`), `check-toolchain-pins.sh` (`84/84` pinned to `nightly-2026-12-02`), `build_degraded_codes_doc.sh --check` (`638` fixtures) + `--self-test` (`20/20`), `probe.py --self-test` (`80/80`), `emit_proof_capsule.py --self-test`, `rch_run.sh --self-test` (`31/31`), `e2e_invocation_audit.sh` (`36/210` baselined), `beads_export_repair.sh` (`7/7`), and `20/25` `scripts/check-*.py` gates all pass locally today.
3. **What is NOT working, regressed, dead, or unproven?**
   - **5 live red static gates on `main` + 1 untracked-dir leak** (`cargo fmt` 31 hunks, `check-boundary-inventory-coverage`, `check-degraded-repair-actionability`, `check-open-coded-success-baseline`, `check-readme-invariants` 33 fails, `check-pinned-definitions` scanning `pinned-v1/`).
   - **Zero compile/clippy/test verdict on `nightly-2026-12-02` + `curve25519-dalek 5.1.0` + 648 commits.**
   - **Active executed test reds:** `bd-first-execution-reds-0afeaa806-s90ms` (4 test groups), `.83.1` (`ee similar` nested transaction), `.83.2` (`e2e_consolidation.sh`), and `bd-ppr-zero-weight-link-reads-as-one-f11ls` (live PPR treats weight-0 links as 1.0 vs Louvain 0.0).
   - **Unverified flagship performance & release claims:** ADR 0052 10,000-memory `>=2x` warm-daemon speedup (`.79`, GH `#87`), `bd-xayfm` ~2.5–3s tokenizer cold-start, 7-month-stale M3 perf table, full real-CASS scale/restore/write-cost-slope (`.88`), strict DSR admission (`.89`), full single-SHA candidate proof capsule (`.76`, GH `#29`/`#72`), and 6-target DSR staging with `release-probe-{target}.json` (`.7`).
   - **Silent dead configuration & contract lies:** **10 parsed-but-unread config keys + 2 env vars** in `README.md:2059-2193` (plus `[journal].retention_days` on `bd-8ezv3`); **4 post-`.78` doc-governance regressions** (`README.md:327` Chroma/Qdrant vector-only, `docs/testing-strategy.md:995` hosted Actions dispatch, `migration-sequencing.md` V134 vs V135, `AGENTS.md` v0.19.0 asset table / empty `CHANGELOG.md [Unreleased]`); **47 tracked `.beads/issues.jsonl` lines leaking 2 live worker IDs** (`bd-fleet-guard-misses-worker-ids-ntmlj`); 17 unemitted documented degraded codes (`bd-uhq97`); 2 phantom mesh schemas (`bd-kuavc`); 1,151-line uncompiled `src/core/preflight_token.rs` (`bd-brj5x`); 84 workflow-hygiene warnings (`ci_proof_lane_hygiene.sh`, including `macos-ee-artifact.yml` missing surface probe).
4. **If we implemented ALL pre-audit open and in-progress beads, would we close the gap completely? Why or why not?**
   - **NO — for three distinct reasons:**
     1. **Seven genuine `NO_BEAD` gaps had zero tracker coverage:** the 5 live red static gates + `check-pinned-definitions` untracked-dir leak (`.95`), `nightly-2026-12-02` + `curve25519-dalek 5.1.0` + 648-commit compile/clippy/test baseline (`.96`), the 4 post-`.78` doc-governance regressions & gate blind spots (`.97`), the 10 silent parsed-but-unread config keys (`.98`), GH `#89` `blink-multilingual-64M` qualification (`.99`), stale-bead reconciliation + workflow hygiene (`.100`), and companion mutation/E2E tests for `.95`–`.98`/`.100` (`.101`).
     2. **Critical live failures were disconnected from the `.76`/`.22` DAG:** `bd-first-execution-reds-0afeaa806-s90ms`, `.83.1`, `.83.2`, and `bd-fleet-guard-misses-worker-ids-ntmlj` had ZERO `blocks` edges into `.76`/`.83`/`.22`, and `.75` sat `status=blocked` with zero graph dependencies (deadlocking `.76`, `.79`, `.85`, `.22` invisibly in `bv`).
     3. **Six stale open beads (`bd-q1e4y`, `bd-p5wa2`, `bd-write-immune-inert-in-production-qnc87`, `bd-edh3n`, `bd-49mts`, `bd-yostf`)** already landed full or partial implementations in the 648-commit wave without reconciliation — causing `bv --robot-triage` to recommend already-passing `bd-q1e4y` as #2 overall while ignoring red `main`!
5. **What goals from the vision had ZERO existing bead coverage (`NO_BEAD`)?**
   - Exactly the 7 gaps now assigned to **`.95`–`.101`** (plus DSR 3→6 target & `release-probe-{target}.json` alignment sharpened in-place on **`.7`**).

---

### 24.2 Empirical verification, static gate, host, & GitHub issue scorecard (`HEAD = acc494851`)

| Surface / Gate | Command / Source | 2026-12-02 Observed Result | Owner |
| --- | --- | --- | --- |
| Local formatting | `cargo fmt --check` | **FAIL (exit 1)** — 31 diff hunks across 7 files (`cli/mod.rs`, `core/context.rs`, `core/learn.rs`, `core/query_miss_cluster.rs`, `core/swarm_brief.rs`, `daemon/server.rs`, `pack/mod.rs`) | `.95` |
| Static gate runner | `./scripts/verify.sh --static-only` | **FAIL (exit 1)** at Stage 1 (`Rustfmt Conformance`, 10s) | `.95` |
| Python static fleet (25 scripts) | `scripts/check-*.py` (all 25 run individually) | **21 PASS / 4 FAIL**: `check-boundary-inventory-coverage.py` (2 missing recorder rows), `check-degraded-repair-actionability.py` (1 fail at `memory_drift.rs:626`), `check-open-coded-success-baseline.py` (1 grown site at `tests/why_conformance.rs:1041`), `check-readme-invariants.py` (**33 failures**: 29 drifted anchors + 4 unaccounted L722/725/733/757) | `.95` |
| Pinned definitions | `./scripts/check-pinned-definitions.sh` | **FAIL (exit 1)** — scans untracked root `pinned-v1/` copy of `src/policy/mod.rs` | `.95` |
| Package leak check | `./scripts/package-artifact-leak-check.sh` | **ENV FAIL (exit 1)** — `/Volumes/USBNVME16TB` unmounted (`Permission denied` creating external target dir) | Host / `wu6ay` |
| Forbidden dependencies | `./scripts/check-forbidden-deps.sh --strict-fuzz-lock --json` | **PASS (exit 0)** — both `root` and `fuzz` `status: "audited"`, 0 hits | Clean (`.81` for Mac staging dirs) |
| Core governance & fixture suites (19 suites) | `closure-lint` (234 beads, 0 viol), `verification-drift-guard` + `--self-test` (8/8), `vision-coverage` (148/148, 0%), `contract-drift-radar --strict` (256 schemas / 638 codes), `bridge-staleness`, `plan-drift`, `check-toolchain-pins` (84/84 `nightly-2026-12-02`), `check-migration-registry` (`V135`), `build_degraded_codes_doc` (638 + 20/20), `e2e_invocation_audit` (36/210), `e2e_repo_hygiene`, `check-include-fmt` (7 files), `probe.py --self-test` (80/80), `emit_proof_capsule --self-test`, `rch_run --self-test` (31/31), `beads_export_repair` (7/7), `test_fake_tailscale`, `e2e_event_contract_radar_golden`, `panic_helper_radar_golden` | **19/19 PASS** (with documented doc-governance blind spots on `testing-strategy.md` & `migration-sequencing.md`, and 84 `ci_proof_lane_hygiene` warnings) | `.97`, `.100` |
| Nightly toolchain compile/clippy/test | `rust-toolchain.toml` (`nightly-2026-12-02`), `e09b0f64e` (`curve25519-dalek 5.1.0`) | **UNRUN (0 verdicts)** — bumped today with zero remote compile, clippy, or test run | `.96` |
| Public distribution | `v0.19.0` (GitHub, Homebrew, crates.io; 2026-11-21) | **710 commits stale** — 22 assets, 7 `.minisig`, 0 `release-probe-*.json`, 0 manifest/Sigstore/SLSA; `dsr status` 0 runs | `.7`, `.89`, `.20`, `.27`, `.21` |
| Local Mac dev host | `~/.local/bin/ee`, `~/.local/share/ee/models/` | `~/.local/bin/ee` is **`0.14.2`**; **414** orphaned `.potion-multilingual-128M-download-*` staging dirs; `/Volumes/USBNVME16TB` unmounted | `wu6ay`, `.81` |
| Open GH `#89` (`blink-multilingual-64M`) | `src/core/model.rs:6439`, GH `#89` (2026-11-26) | Refused as `"unknown model"`; **had ZERO tracking bead** | `.99` (non-blocking) |
| Open GH `#87` (10k warm-daemon `>=2x`) | `README.md:2814`, `benches/daemon_round_trip.rs` | Explicitly **UNVERIFIED** | `.79` |
| Open GH `#75` (`fuzz/Cargo.lock` + staging) | `scripts/check-forbidden-deps.sh`, `~/.local/share/ee/models/` | Strict fuzz lock wired & passing; 27 fuzz harnesses & 414 Mac staging dirs remain open | `.81` |
| Open GH `#73` (`fnx 0.3.1+` Louvain) | `Cargo.toml` (`fnx-* = "=0.4.1"`), `src/graph/health.rs:6,179` | **Implemented in source (`4fdfc37b9`)**, unreleased & GH issue still open | `.96`, `.97` |
| Open GH `#72` (contracts 420s) & `#29` (`--lib` SIGSEGV) | Full `--lib` (~15.3k tests) & `contracts` | No current-SHA (`nightly-2026-12-02`) green candidate capsule | `.76` |
| Open GH `#40` (`lru 0.16.4` `RUSTSEC-2026-0253`) | `Cargo.lock:3565`, `fuzz/Cargo.lock:3461` | Still resolved transitively via `tantivy` (alongside `lru 0.18.5`) | `.82` (non-blocking) |

---

### 24.3 Bridge plan — Closing every remaining gap (`.95`–`.101` + DAG repairs)

Ordered by vision impact (critical path first):

1. **`.95` (P0, bug — Green `main` Static Gates + Structural Anti-Drift):** Fix all 31 `cargo fmt` hunks across 7 files, add `recorder link add` and `recorder links list` rows to `docs/mechanical-boundary-command-inventory.md`, give `src/core/memory_drift.rs:626` a complete runnable repair command, fix `tests/why_conformance.rs:1041` to emit `[code+stdout+stderr]` on failure, reconcile all 33 `tests/readme_invariants/manifest.toml` failures AND add deterministic `--resync-anchors` to `scripts/check-readme-invariants.py`, and scope `scripts/check-pinned-definitions.sh` to tracked/source trees (`git ls-files '*.rs'` + untracked under `src/`/`tests/`/`benches/`/`examples/`/`crates/`) with positive+negative `--self-test` arms so untracked `pinned-v1/` cannot false-fail while real duplicates still fail.
2. **`.96` (P0, task — `nightly-2026-12-02` + `curve25519-dalek 5.1.0` + 648-Commit Compile/Clippy/Test Baseline):** Run pinned RCH `cargo check --locked --all-targets -j 2`, `cargo clippy --locked --all-targets -j 2 -- -D warnings`, `cargo test --locked --no-run --tests -j 2`, and targeted regression suites across every subsystem touched in the 648 post-Nov-23 commits (`query_miss_cluster`, `memory_drift`/`freshness_sweep`, `recorder_links`, `legacy_import`, `daemon` local-only/profile/scope, `pack` Unicode/submodular, `backup` provenance v2/rule redaction, `write_immune`, `outcome calibration`, `--cards`, `fnx 0.4.1` PPR/Louvain) using exact Cargo `[[test]]` shard targets, fixing any new nightly warnings/errors.
3. **DAG Wiring of Live Executed Failures & Security Leaks (existing owners, zero duplication):**
   - Wire `bd-first-execution-reds-0afeaa806-s90ms` (4 live lane test reds) to **block `.76` and `.22`**.
   - Wire `.83.1` (`ee similar` nested transaction exit 3) and `.83.2` (`e2e_consolidation.sh` 3 fails) to **block `.83` and `.76`**.
   - Wire `bd-fleet-guard-misses-worker-ids-ntmlj` (3 missed worker IDs / 47 leaked tracker lines) to **block `.76` and `.22`**.
   - Wire `bd-q1e4y` as an explicit blocking dependency of `.75` so `.75`'s prose block is mechanically visible in `bv`.
   - Sharpen `.7` in-place to explicitly require 6-target DSR registry alignment (currently 3 vs 6 published archives), configured `dsr quality` checks, and mandatory per-target `release-probe-{target}.json` gating via `scripts/release_binary_probe.sh --verify-release-dir` before `.20`.
4. **`.97` (P1, docs — Post-`.78` Doc/Governance Truth & Gate Hardening):** Correct `README.md:327` (Chroma/Qdrant hybrid search), mark `docs/testing-strategy.md:987-995` hosted Actions scratch-run instructions historical under DSR-Only policy, update `docs/agent-ux/dueling-wizards/migration-sequencing.md` compiled tail `V134 → V135` (`V135_RECORDER_LINKS`), update `AGENTS.md` release-asset table with `v0.19.0`, populate `CHANGELOG.md` `## [Unreleased]` with post-`v0.19.0` highlights (`fnx 0.4.1` live PPR/Louvain, V134/V135, `write_immune`, `outcome calibration`, `--cards`, `freshness_sweep`, `recorder link`, `query_miss_cluster`, Unicode retrieval), close/update GH `#73` after `.96` proof, AND add mechanical `testing-strategy.md` Actions-imperative, `migration-sequencing.md` compiled-tail, and `AGENTS.md` release-table checks to `scripts/check-doc-governance-invariants.py`.
5. **`.98` (P1, task — Eliminate 10 Silent Parsed-But-Unread Config Keys):** Audit all 10 parsed-but-unread config keys + 2 env vars documented in `README.md:2059-2193` (excluding `[journal].retention_days` owned by `bd-8ezv3`), wire genuinely useful keys (`[pack].default_format`, `[runtime].job_budget_ms`, `[runtime].import_batch_size`, `[curation].harmful_weight`, `[storage].database_path`/`EE_DATABASE_PATH`, `[storage].index_dir`/`EE_INDEX_DIR`) with outcome-inverting runtime tests, explicitly reject/retire obsolete or ADR-0009-contradictory keys (`[curation].decay_half_life_days`, `[runtime].daemon`, `[storage].jsonl_export`, `[trust].default_class`), and add a mechanical config-consumption contract test in `src/core/config_advertised_defaults_tests.rs` ensuring zero silent no-op config keys can ever reappear.
6. **`.100` (P1, task — Stale-Bead Execution Reconciliation & Workflow Hygiene):** Execute-verify on `nightly-2026-12-02` and honestly close or re-scope the 6 stale open beads whose source landed (`bd-q1e4y`, `bd-p5wa2`, `bd-write-immune-inert-in-production-qnc87`, `bd-edh3n`, `bd-49mts`, `bd-yostf`), add the missing `ee diag environment-attestation --help` surface probe in `.github/workflows/macos-ee-artifact.yml`, and classify/dispose the 84 `ci_proof_lane_hygiene` findings under RULE 1 + DSR-Only policy.
7. **`.101` (P1, test — Companion No-Mock E2E & Mutation Twin Suite):** Dedicated companion verification suite proving `.95`, `.96`, `.97`, `.98`, and `.100` end to end with positive + negative mutation controls (seeding each failure class and proving the gate flips red), real compiled `nightly-2026-12-02` CLI E2E over the new surfaces, structured `ee.test_event.v1` JSONL logs, and namespaced `EE_RC20261202_101_RC=` control markers (`bd-2phcw`). Gates `.76` and `.22`.
8. **`.99` (P2, feature, `external-upstream` — Non-Blocking GH `#89` `blink-multilingual-64M` Qualification):** Track upstream Frankensearch pinning of `minishlab/blink-multilingual-64M`, opt-in `ee model fetch blink-multilingual-64M`, paired bootstrap-CI retrieval/cold-start/RSS benchmark against `potion-multilingual-128M` and `potion-base-8M` (testing whether 250k WordPiece mitigates `bd-xayfm`'s 500k Unigram cold-start), and explicit default-switch + re-embed migration criteria. Non-blocking on `.7`/`.22`.

---

### 24.4 Three Ambition Rounds (Phase 4 — revised in place)

- **Ambition Round 1 (Eliminate Structural Fragility That Caused 5 Static Gates to Re-Break in 12 Days — `.95` & `.97`):**
  - *Initial safe plan:* Hand-fix 31 fmt hunks, 2 inventory rows, 1 repair string, 1 test assertion, 33 manifest lines, and 4 stale prose passages.
  - *Escalated design:* Eliminate the *recurrence mechanisms* structurally: add `--resync-anchors` to `check-readme-invariants.py` (deterministic line-anchor relocation strictly on unique exact `blake3` match, never silently mutating hashes or unaccounted sentences); rewrite `check-pinned-definitions.sh` to enumerate tracked/source `.rs` files via `git ls-files` instead of playing exclusion whack-a-mole with scratch directories; expand `check-doc-governance-invariants.py` to fail closed on hosted-Actions dispatch imperatives in `docs/testing-strategy.md` and `migration-sequencing.md` compiled-tail drift against `src/db/mod.rs`; and document/expose a `<6s` local static pre-commit check chain so `main` never stacks 5 red gates unobserved again.
- **Ambition Round 2 (Zero Silent Configuration & Compositional Nightly/DSR Hermeticity — `.96`, `.98`, `.7`):**
  - *Initial safe plan:* Run `cargo check` on `nightly-2026-12-02` and keep the 10 `# parsed, not read yet` comments in `README.md`.
  - *Escalated design:* Enforce a **zero-dead-config invariant** via a mechanical Rust contract test enumerating every `ConfigFile` (`src/config/file.rs:53`) / `MergedConfig` (`src/config/merge.rs`) field in `src/core/config_advertised_defaults_tests.rs` and requiring either an outcome-inverting runtime consumption test or explicit rejection with an actionable error — eliminating silent no-op configuration across the entire CLI. Pair that with full `--all-targets` `check`, `clippy -D warnings`, `--no-run --tests` (catching test-only target breaks), and targeted regression runs across all 648 post-Nov-23 commits on `nightly-2026-12-02`, plus full 6-target DSR registry + `dsr quality` + mandatory `release-probe-{target}.json` gating in `.7`.
- **Ambition Round 3 (Epistemic & Statistical Rigor Across DAG Closure, Privacy, & Next-Gen Retrieval — `.99`, `.100`, `.101` + DAG Wiring):**
  - *Initial safe plan:* Leave existing P1/P2 failures unlinked from `.76`/`.22`, leave 6 implemented beads stale in `bv`, and treat GH `#89` as an unowned external link.
  - *Escalated design:* Close every DAG escape hatch by formally blocking `.76`/`.83`/`.22` on every live executed failure (`bd-first-execution-reds-0afeaa806-s90ms`, `.83.1`, `.83.2`) and active disclosure leak (`bd-fleet-guard-misses-worker-ids-ntmlj`), and wiring `bd-q1e4y` onto `.75`; reconcile all 6 stale open beads with executed `nightly-2026-12-02` proofs (never compile-only) so `bv --robot-triage` reflects ground truth; design a **paired held-out bootstrap-CI retrieval + cold-start latency + RSS qualification harness** for `blink-multilingual-64M` (`.99`, testing both retrieval lift and whether 250k WordPiece relieves `bd-xayfm`'s 500k Unigram bottleneck); and gate `.76` on `.101`'s outcome-inverting mutation + black-box CLI twin suite (`ee.test_event.v1` + `EE_RC20261202_101_RC=`).

---

### 24.5 Five Plan-Space Refinement Passes (Phase 5)

Executed five consecutive plan-space refinement passes over `.95`–`.101` and all modified DAG edges using `br`, `bv`, and direct source verification (zero implementation edits; zero oversimplification; zero dropped functionality):

1. **Pass 1 — Exact File Paths, Cargo `[[test]]` Shards (`autotests = false`), & Existing Harness Reuse:**
   - Caught phantom paths/types in `.98`: replaced non-existent `src/core/import.rs` with real `src/core/jsonl_import.rs` and `ResolvedConfig` with `ConfigFile` (`src/config/file.rs:53`) + `MergedConfig` (`src/config/merge.rs`); directed tests into existing `src/core/config_advertised_defaults_tests.rs` (`layered(...)`) and `tests/e2e_config_unknown_key.rs` (`--test integration_e_f`) rather than proliferating new files; confirmed `src/curate/regret.rs:43` already accepts `pub harmful_weight: f64`.
   - Caught Cargo shard-target traps across `.95`, `.96`, `.98`, `.100`, `.101`: `Cargo.toml` sets `autotests = false`, so `why_conformance.rs` and `write_immune_quarantine.rs` compile under `--test integration_s_z`, `readme_invariant_harness.rs` and `recorder_tail_follow.rs` under `--test integration_n_r`, `memory_drift_no_mock_e2e.rs` under `--test integration_g_m`, and `e2e_config_unknown_key.rs` / `fleet_identifier_guard.rs` under `--test integration_e_f`, while `e2e_backup_restore_roundtrip`, `e2e_core_workflow`, `e2e_multi_agent_writers`, `lexical_relevance_contract`, and `verification_drift_guard` are direct `--test` targets.
   - Verified exact CLI syntax (`ee recorder link add <run-id> --type context_pack --artifact-id <pack-id> --json`, `ee recorder links list --run-id <run-id> --limit 100 --json`, `ee job run freshness_sweep --workspace . --item-limit 500`, `ee outcome calibration`, `ee learn gaps`, `ee index reembed`, `ee eval run ask_v1 --json`, `ee.response.v2`/`ee.error.v2`).
   - Replaced vague "etc." enumerations in `.97` and `.100`: added missed `migration-sequencing.md` lines `L9` and `L49`, pinned `AGENTS.md` table header `L1086`, wired `.97` directly into `check-doc-governance-invariants.py`'s existing `build_synthetic_clean_tree` + `run_self_test()` `assert_arm` harness, enumerated all 4 `bd-yostf` schemas (`ee.db.inspect.v1`, `ee.diag.contention.v1`, `ee.diag.plan_cache.v1`, `ee.workspace_hygiene.v1`), all 4 `bd-49mts` items + 2 stale `log_drop`s (`e2e_anchors_freshness.sh`, `e2e_anchors.sh`), and `scripts/e2e_evidence_harvester.sh`'s `log_drop` for `bd-p5wa2`.
2. **Pass 2 — DAG Tightening & Live-Bug Cross-References:**
   - Added three direct blocking edges onto `.76` (`ee.release_candidate_proof.v1` capsule) so `.76` explicitly blocks on **`.98`** (zero dead config), **`.100`** (stale-bead reconciliation & `macos-ee-artifact.yml` hygiene), and **`bd-fleet-guard-misses-worker-ids-ntmlj`** (3 missed worker IDs / 47 tracked `.beads/issues.jsonl` lines), rather than relying solely on transitive closure.
   - Cross-referenced `bd-first-execution-reds-0afeaa806-s90ms` (4 pre-existing lane reds) and `bd-ppr-zero-weight-link-reads-as-one-f11ls` (now affecting live production `fnx 0.4.1` PPR) inside `.96` so the executing agent separates `nightly-2026-12-02` regressions from pre-existing tracked failures; noted inside `.97` that `fnx 0.4.1` completed two of `.82`'s three items leaving only `lru 0.16.4`.
3. **Pass 3 — Unit + E2E + Mutation Twins, `verify-budget.toml` Live Math, & `bd-2phcw` Markers:**
   - Computed live `scripts/verify-budget.toml` headroom (`595 / 608s` = **`13s` remaining measured headroom**; **`23 / 23` unmeasured stages** = ZERO slots left under `UNMEASURED_STAGE_ALLOWANCE = 23`; `UNVERIFIED_CARGO_P50_ALLOWANCE = 4`) and embedded exact wiring constraints into `.101` so the new E2E stage cannot fail `verification_drift_guard` or `e2e_invocation_audit.sh`.
   - Verified every bead `.95`–`.101` specifies positive + negative/mutation twin tests, structured `ee.test_event.v1` JSONL logging, and namespaced control markers (`EE_RC20261202_{95..101}_RC=`), and added explicit `--self-test` verification for every static gate in `.95` and `ci_proof_lane_snapshot_fixture_test.sh` mutation proof in `.100`.
4. **Pass 4 — Cross-Surface Twin Sweep (`bd-p1b4e`), DSR-Only, RULE 1, & Fleet-Privacy Audit:**
   - Audited sibling `repair:` emitters in `src/core/memory_drift.rs` (`L609`, `L644`, `L1800` beside `L626`) and wired them into `.95`'s twin sweep; verified `.95` preserves `--self-test` and `--quiet` compatibility in `scripts/check-readme-invariants.py`.
   - Reconciled `CLOSE_THE_GAP_PLAN.md` §24.3/§24.4 prose with `.98` (`[curation].decay_half_life_days` explicitly retired/rejected rather than wired, `ConfigFile`/`MergedConfig` naming) and verified zero hosted GitHub Actions invocations, zero RULE-1 file deletions, zero forbidden all-targets test commands, and zero private fleet identifiers across all 7 beads and `CLOSE_THE_GAP_PLAN.md`.
5. **Pass 5 — Convergence Pass (Zero New Defects):**
   - Flushed `.beads/issues.jsonl` via `br sync --flush-only` and programmatically verified DB-to-JSONL exact parity, description/acceptance completeness (`4,749–9,825` byte descriptions, `910–1,211` byte acceptance criteria), zero phantom symbols, and `active_count: 0` cycles (`scripts/br_retry.sh dep cycles --json`).
   - Re-ran `bv --robot-triage`: **`bd-reality-core-convergence-1azkt.95` surfaces as the `#1` overall recommendation (`score = 0.221`) AND the `#1` actionable blocker to clear** (`unblocks 8 downstream dependents`, `3 immediately unblocked: .96, .97, .98`). Zero further changes required — plan space converged.

---

### 24.6 Updated critical path & DAG to Part III closeout (`.22`)

```text
Wave 1 (Immediate Local & Unblocked Leaves):
  .95 (P0: Fix 5 red static gates on main + check-pinned-definitions tracked scoping) [#1 bv pick]
  .81 (P1: Native Mac 414 model staging dir reclamation + GH #75 completion)
  .83.1 (P1: Fix ee similar nested read-snapshot exit 3)
  .83.2 (P1: Fix e2e_consolidation.sh index-publication & pack-redundancy failures)
  bd-first-execution-reds-0afeaa806-s90ms (P2: Fix 4 pinned-lane red test groups)
  bd-fleet-guard-misses-worker-ids-ntmlj (P2: Add 3 missed worker IDs + operator-approved tracker scrub)
  bd-q1e4y (P1: Verify 8-green delta pair on nightly-2026-12-02 -> unblocks .75)
  .88 (P0, in_progress: Real-CASS evolved recovery, write-cost slope, retention, named stage)

Wave 2 (Post-.95 Nightly Baseline & Doc/Config Closure):
  .96 (P0: nightly-2026-12-02 + curve25519-dalek 5.1.0 + 648-commit check/clippy/test baseline) [depends on .95]
  .97 (P1: Post-.78 doc/governance fixes + check-doc-governance-invariants hardening)             [depends on .95]
  .98 (P1: Eliminate 10 silent parsed-but-unread config keys + consumption contract test)         [depends on .95]
  .75 (P0: Close remaining blocked Nov-20 verification gate)                                      [depends on bd-q1e4y]

Wave 3 (Post-.96 Performance, Reconciliation, & Companion Verification):
  .79 (P1: ADR 0052 10,000-memory >=2x warm-daemon paired proof/fix, GH #87)                      [depends on .75, .95, .96]
  .83 (P1: Clear remaining 23 closure suspects + 4 fixers + 2 modules + 36 orphan E2Es)           [depends on .83.1, .83.2]
  .85 (P1: Companion E2E & twin suite for .75/.77/.78/.80/.81)                                    [depends on .75, .81, .95, .96]
  .89 (P0: Strict DSR release-proof acceptance & refusal controls)                                [depends on .87, .88]
  .100 (P1: Reconcile 6 stale implemented beads + workflow hygiene/macos probe)                   [depends on .96]
  .101 (P1: Companion no-mock E2E & mutation twin suite for .95-.98 & .100)                       [depends on .95, .96, .97, .98, .100]

Wave 4 (Single-SHA Cryptographic Proof Capsule):
  .76 (P0: Full single-SHA populated ee.release_candidate_proof.v1 capsule on nightly-2026-12-02)
      [depends on .75, .79, .83.1, .83.2, .85, .88, .89, .95, .96, .97, .98, .100, .101,
       bd-first-execution-reds-0afeaa806-s90ms, bd-fleet-guard-misses-worker-ids-ntmlj]

Wave 5 (Hermetic 6-Target DSR Release & Human Publish Boundary):
  .7  (P1: Hermetic 6-target DSR release draft, dsr quality, & release-probe-{target}.json gate)  [depends on .76, .81]
  .20 (P0: Explicit human publication authorization)                                              [depends on .7]
  .27 (P1: Signed & attested release publication + Homebrew/crates.io refresh)                    [depends on .20]
  .21 (P1: Post-public asset/channel/link/probe reconciliation)                                   [depends on .27]

Final Part III Archive Rollup:
  .22 (P0: Final Part III evidence-ledger closeout)
      [depends on .20, .21, .7, .75, .76, .79, .81, .83, .85, .95, .96, .97, .98, .100, .101,
       bd-first-execution-reds-0afeaa806-s90ms, bd-fleet-guard-misses-worker-ids-ntmlj, bd-xayfm, wu6ay]

Non-Blocking Upstream Modernization (Parented to 1azkt, do NOT block .7 or .22):
  .82 (P2, in_progress: Retire transitive lru 0.16.4 / RUSTSEC-2026-0253, GH #40 — fnx 0.4.1 landed)
  .99 (P2, feature: Upstream blink-multilingual-64M pinning & paired qualification, GH #89)
```

Part III remains active under §15.

## 25. Comprehensive reality check — 2026-12-11

**Decision — keep Part III open.** The shipped local loop is useful. The
audited source fails to compile, short search results routinely miss the
second necessary fact, and the evidence checks can reject valid inputs
while accepting invalid measurements. For the measured outcomes start
with §§25.1–25.3 and 25.6. For the implementation order and outstanding
owners see §§25.8, 25.10–25.11 and 25.15. §§25.12–25.14 give the
experiments that changed the plan.

### 25.1 What an agent can rely on

**The checkout cannot currently build the default library.** The pinned
remote command below exited 101 after 1,404,525 ms on the audited commit.
The compiler reported four E0599 errors. No test ran and no timeout occurred.

```bash
scripts/rch_verify.sh --pinned-franken-stack \
  --treeish ad0972d7a039c73f8582320cdd84494812b7426a --summary --no-write -- \
  cargo test --locked -j 2 --test e2e_core_workflow
```

All four sites came from `b48342003`. The upsert input in
`src/db/mod.rs:21240` accepts an optional timestamp. The stored row at
line 21258 owns a `String`, read as required text at line 26920.
`src/mesh/cache.rs:1153,1166` and `src/mesh/team.rs:3608,3633` call
`row.cached_at.as_deref()` on that stored string. Supply the real timestamp
as `Some(row.cached_at.as_str())` to the optional borrowed input. Preserve
the independently optional local body hash. Recheck all targets, Clippy,
the workflow and the actual cache integrity behavior. No evidence here
establishes whether other build failures remain behind these errors.

**The basic memory loop works on the shipped binary. The largest product
risk is an incomplete answer that looks well supported.** A search for an
already published package version filled all five slots with examples of
the lesson. The original failure was quarantined. The eligible diagnosis
first appeared at rank 29
after rebuilding the index. The larger pack recovered the diagnosis.
An evaluator grading only by incident would credit all five hits. An agent
choosing the next command needs the distinction.

Use the shipped CLI for explicit, scoped lessons and inspect the citations
before acting. Keep command risks advisory, review proposals before applying
them and distinguish private recovery from sharing a redacted export. Keep
the release gate open. A current candidate still has to demonstrate the
complete journey, including the negative cases, on one immutable build.

**Evidence boundary.** All numbers below refer to the pre-edit checkout or
the specified executable. Suffixes such as `.88` belong to
`bd-reality-core-convergence-1azkt`. §15 and the recorded mesh amendment
remain authoritative. The controlling outcomes come from
`COMPREHENSIVE_PLAN.md` §§3–5 and 27–31, the README, ADRs 0052, 0066, 0085
and 0086, and the team plan's accepted decisions. Earlier design examples,
archived plans, external suggestions and historical checklists cannot change
those decisions.

| Evidence | Population and limits |
| --- | --- |
| Source | Clean `main` at `ad0972d7a039c73f8582320cdd84494812b7426a`, 158 commits after §24, 49 after the release. V136 registry. Source observations below apply to this tree. |
| Executed product | Native macOS arm64 `ee 0.20.0`, clean release commit `c20ba90ddd718429d4ada3c36a6f7969c008877f`, SHA-256 `65651f8557cf9583c087a5373f09565213d824cf732a3f21f25c4bf684ba81e6`. Fresh temporary workspaces, isolated home and XDG roots, no model downloads. Cached neural model only on named paths. No migration of the checkout's V120 store. |
| Prior evidence | The 10k benchmark, earlier mesh runs, historical closures and retained coverage reports have their own populations. The HEAD documentation commit does not turn them into measurements of this executable. |
| Tracker before review | 4,980 closed of 5,035, 15 open, eight in progress, 32 deferred. Seven actionable leaves. Completing the 23 active records as written would still miss the specific compiler failure, replay handoff, pack evaluator failures, measurement of concept diversity, and several release and trust checks below. |

### 25.2 Current decision for every §8 promise

“Worked” requires the stated observation. “Partial” names the remaining test
or defect. “Open” indicates missing end-to-end proof or a failed check.
These are separate judgments about different promises, with no aggregate
completion percentage.

| §8 | Promise | Observation and next acceptance decision |
| ---: | --- | --- |
| 1 | Local operation | **Worked.** Fresh init and explicit writes, cold reads and feedback succeeded without a daemon. A stopped daemon fell back explicitly. Preserve this path in `.76`. |
| 2 | Required foundations | **Partial.** SQLModel/FrankenSQLite, Frankensearch, Asupersync and FNX are wired. Both lock name scans were clear. Audit the resolved graphs in `.76`, follow upstream pins in `.82`, and resolve the direct CLI SQL exception below. |
| 3 | Remember → retrieve → pack → why | **Worked.** Retrying the same key returned the original ID. An unrelated note lost to the right lesson. Search, explanation and the selected pack item agreed. A fresh second workspace and a nonsense query returned zero hits. |
| 4 | Real session ingestion | **Partial.** Real connector indexed and imported all authored sessions. Deferred recall, private recovery, source drift and privacy exclusions need separate assertions in `.88`. |
| 5 | Default hybrid | **Partial.** Cached strict hybrid yielded `neural_local`, `rrf_fused` and the expected ID. A missing model fell back explicitly. The global lane reported `global_index_unavailable` on the hybrid run. Prove both scopes and complete answers. |
| 6 | Repeatability | **Worked within one snapshot.** Two read-only packs at a fixed instant agreed (`blake3:a3792c76…`). Compare item identity, rank, revision and reasons separately across rebuilds. |
| 7 | Quality and scoring | **Partial.** Answer checks passed 7/7. Pack comparisons failed 13/13. The real connector cleared the existing thresholds while returning duplicates. Resolve both measurement and selection. |
| 8 | Explanation and provenance | **Partial.** Typed rule and span items, scores, sources and selection reasons were visible. Replay needed a separate lookup for a durable ID. Missing-source warnings affected the fixture suite. |
| 9 | Evidence → applied procedure | **Partial.** Five proposals, precision 1.0 and recall 0.8333 on authored incidents. Prove review, reject, apply, repeat discovery and later use by a second agent in `.76` and `.88`. |
| 10 | Maintain | **Partial.** Linked memories, computed PageRank, rebuilt the index and verified audit state. Four declared doctor fixers have only test references. Exercise job safety, interruption and repeated convergence under `.83` and `.76`. |
| 11 | Recovery | **Partial.** Small-store replay survived. Both large restores recovered all rows. Their permitted recall differs. `.88` owns evolved state, policy transitions, migration, authentication and continued writes. |
| 12 | Offline use | **Worked within the probe.** A deferred write appeared in a read-only instant pack through live lexical search with a stale-index warning. The queue stayed stale. Keep freshness visible until repair. |
| 13 | Machine contracts and repair | **Partial.** Typed envelopes worked on the core loop. Invalid-option exits, help, doc examples, mesh schemas (`bd-kuavc`) and inactive degraded codes (`bd-uhq97`) still diverge. |
| 14 | All eight North Stars | **Open on this tree.** Seven named methods in one suite cannot establish eight outcomes. Bind the distributed distillation and coordinated writer cases, with negative controls, to `.76`. |
| 15 | End-to-end trust | **Partial.** A synthetic database credential was refused. Global opt-out worked. Isolate imported configuration, global data, untrusted workspaces and proof logs. A public concern alone establishes no exploit. |
| 16 | Graph and adapters | **Partial.** PageRank computed and the MCP manifest responded. Keep FNX routes and affinity diagnostics separate from live ranking. Require feature-on parity and feature-off degradation in `.76`. |
| 17 | Coordinated writers | **Partial.** Two simultaneous remembers both returned successfully, both IDs searchable, DB and index generation 11. Stress interruption, conflict, replay and recovery. Track the calibration DDL flake (`9zzf9`) and external SQLite readability issue (`3afo6`) separately. |
| 18 | Team and mesh | **Partial, bounded scope.** Disabled by default in the probe. The accepted two-independent-host amendment (`.8`) stands. Keep signed relay, removal cutoff, private credentials, Windows limits and identity-provider claims tied to exercised environments. Two independent human operators remain unmeasured. |
| 19 | Canonical verification | **Failed.** The default library did not compile. `.123` and `.124` precede any candidate claim. Current proof admission can omit named targets. `.89` must reject incomplete evidence before `.76` assembles a candidate. |
| 20 | Performance | **Partial.** Recorded warm pack and search wins are material. Cold search still misses its own ceiling. `.79`, `bd-xayfm`, `bd-l2271` and `.88` have distinct denominators. |
| 21 | Distribution | **Partial.** Public v0.20.0 exists. Native probes for a new candidate, provenance, channel agreement and explicit approval remain on `.7 → .20 → .27 → .21`. |
| 22 | Walking skeleton | **Worked on the tag.** The same ID survived init through explanation, backup, side restore and search. Require the unfiltered target on the candidate. |
| 23 | First useful turn | **Partial.** Empty resume was honest. A local checkout recall returned migration-required, exit 8, with 16 pending versions. Preserve read-only discovery and a safe explicit migration path. |
| 24 | Learning lifecycle | **Partial.** Helpful outcome recorded, trace matched 1/1. Prove harmful feedback, expiration, inversion, read-only non-mutation and recovery of the subsequent decision. |

### 25.3 What the checks actually measured

**Search versus useful evidence.** Ran `scripts/real_shape_corpus/probe.py`
with the native tag, `--target-records 4000 --enforce --enforce-latency`,
cached embeddings and a real local CASS 0.8.0 binary, SHA-256
`037afc9ef89cb1a5b8840bb885edec842eff0792de3cdae011e82d2cdd145997`.
This identifies the tested copy. Authenticate the approved binary separately
for release. The version gate refused installed 0.11.0 with exit 4. No
version override or emulator contributed to the following result. The
connector was real and the conversations were authored, with seeded
equivalents. No personal session archive was needed.

| Measured in one run | Result | What can still go wrong |
| --- | --- | --- |
| Index/import | 308 sessions, 4,009 spans, 988 admitted and 3,021 quarantined, `completed_with_deferred_recall` | Counting rows does not establish live searchability. |
| Top five on 40 queries | 38 scenario hits, 26 exact or seeded-equivalent hits, 12 with all authored concepts, zero judged distractors | All 12 fully covered queries were single-concept. Of 20 two-concept queries, 11 found one. Of five three-concept queries, three found one. The other 14 queries across all groups found none. See the eligibility check in §25.6. |
| Mean recall@5 | Original records 0.1333, equivalent concepts 0.4625 | Exact-original scoring penalizes seeded copies. Scenario credit hides repeated copies. Keep all three views. |
| Context | 88/242 items exactly relevant, 36/40 queries covered, scenario precision 0.8099, UTR 0.9997, FAR 0 | FAR counts judged distractors. The other 154 items are not automatically useful or harmful. Grade evidence per token and omission reasons. |
| Answers | 33/40 answered, 30/40 with a relevant citation, 3/3 negative probes abstained | Inspect the three answered questions lacking a relevant citation and the seven unanswered questions separately. |
| Latency | Cold pack p50 881 ms, max 1,194 ms. Search p50 780 ms. Three writes had median 925 ms. | Seven enforced checks passed. The eighth, write-cost slope, was report-only with no value. No inference about scaling, 200-write retention or hook latency. |

**Controlled recovery.** On that same store, compared default export and
private `--redaction none` in isolated side paths. Both retained 308 sessions,
4,009 spans, three memories and five candidates. The default verification and
restore returned exit 0 with status `degraded`. Inspect `data.issues` on
verify. The warning `backup_evidence_admission_reduced` accounts for 3,072
denials including 51 previously admitted spans. Index rebuild cannot restore
their eligibility. The private export verified and retained 988/3,021/0
admitted/quarantined/denied. Protect it as source data.

For the first release query, both restores returned the same five search
IDs as the original. Rebuilt all three indexes and ran two read-only 1,600
token packs per store at one UTC instant. Each pair repeated its own hash.
Source and private selected 24 each, sharing 23 IDs. Rank 24 selected the
same diagnosis with different version evidence. Default selected their
25-item union. Workspace, revision and scoring inputs can legitimately
change across restores. Compare the input components and source spans
before calling this a loss or accepting it as equivalent.

**Pack quality has two separate problems.** Run the tag with
`ee eval run --fixture-dir <checkout>/tests/fixtures/eval --pack-quality --json`
in a fresh initialized root. The five families returned exit 9, all 13 cases
classified as regressions. Repeated on another isolated root. The compared
fixture and `src/eval` trees match the audited checkout. CLI and retrieval
code can differ. Rerun on a candidate built from that tree.

| Overlapping failure category | Cases | Control |
| --- | ---: | --- |
| Unexpected degradation | 13 | Release failure and memory poisoning selected the expected IDs but reported missing freshness sources. A single synthetic global write added `global_lane_disabled` to the release case without changing selected IDs. |
| Missing expected IDs | 3 | Medium and large missed two each, query-file one. Trace admission, source validity, profile caps, rank and truncation before approving any change in the expected set. |
| Extra IDs | 6 | Separate permitted alternatives from unrelated and contradicted evidence. Extra recall can be harmful even with budget remaining. |
| Forbidden marker | 3 | `src/cli/mod.rs::pack_quality_leak_present` matches substrings. One selected source explicitly discusses “token budget” (`data_size_tiers/source_memory.json`). A match on “token” alone establishes no disclosure. Retain a positive synthetic leak control. |
| Budget or provenance-density failure | 0 | Both passed in 13/13. Presence of provenance still permits a missing or stale source. |

`tests/pack_quality_contracts.rs:127` expects the release case to succeed.
`src/eval/runner.rs` compares the actual sets. Replaying only the answer
suite (`ask_v1`, seven answer checks and a separate eight-query retrieval
denominator) would miss every problem above.

**An agent cannot reliably hand off a just-created pack.** The tag emitted
`data.pack.hash`. Passing that value to `pack replay` returned `not_found`
(exit 1). Outcome dry-run accepted the hash. Looking up
`data.selection.latestPackSelection.packId` via `why` then replaying that
ID worked, including after small-store restore. A later selection can race
the lookup. A rule-only or span-only pack need not have a memory to ask
about. Return the committed identifier outside canonical content. Exercise
this entirely through public commands, without the DB lookup used in
`tests/no_mocks_e2e.rs`.

### 25.4 Work order

Restore the default build first. In parallel, investigate fixture isolation,
top-five coverage, pack identity, workspace trust, machine examples and
proof completeness.
Freeze the failing inputs before changing retrieval. Reconcile each failure
with the underlying user outcome. Then run one continuous two-agent task
through learning, use, adverse feedback, maintenance and recovery. Feed the
receipts into the existing candidate gate. Keep the separate performance,
fleet sanitization, storage and release owners. Changes in this review are
planning work only.

### 25.5 What would actually change the next agent's decision

**A better test than “found something”.** Use two isolated agents and one
synthetic project. Seed a prior failed release, its diagnosis, a superseding
fix, copies, an unrelated but plausible note, a sensitive span and an
unrelated workspace. Review the evidence and propose one scoped rule.
Reject once without mutating memory, then explicitly apply an admissible
proposal. Make the next reader prove which version failed, why, what to do
and whose evidence supports it. A query for a nonexistent incident should
abstain. Keep the hazard reminder advisory even when audit storage is absent.
No actual publish, destructive action or automated shell decision is needed.

Change the evidence after packing. A historical replay should still explain
the recorded choice subject to current privacy rules. A fresh read must
recognize invalidated evidence. Submit helpful feedback, then a justified
harmful outcome. Run maintenance twice around a controlled interruption.
Pin time, recover privately, rebuild, and require the second agent to reach
the right decision again. A disconnected chain of independent successes
cannot prove that the first agent taught the second anything.

**Measure the first place where a useful fact disappears.** For each query
and concept, record authored → admissible → indexed or live → candidate →
selected → cited. Keep exact source locations private. Count policy-denied
concepts separately. Do not credit an irrelevant answer because a related
source exists somewhere in the pack. Before tuning, independently freeze a
held-out set, acceptable alternatives, budgets and decision thresholds.
The current 40 queries are diagnostic once inspected. Never optimize by
joining fixture labels into the product, adding a custom fusion algorithm,
or re-admitting a denied source.

| Observed failure | Action and stopping rule |
| --- | --- |
| No admissible source | Explain the policy or absence and permit abstention. A cohort with unknown eligibility cannot pass the quality gate. |
| Source admissible but missing before rank | Compare live and rebuilt lookups, model/config fingerprints and lexical normalization. Fix the index or scope error before increasing search depth. |
| Copies consume the candidate window | Compare the bounded Frankensearch window with source-aware deduplication. Preserve conflicting versions and diagnosis separately. Require a gain on independently held-out multi-concept cases within the existing latency budget. |
| Evidence reaches the pack but the answer skips it | Grade each required claim against the cited span. Track unsupported answers separately from abstention. Show the incorrect-citation control fails. |
| Restored choice changes | Compare the first differing item, admission decision, source revision and per-component digests. The observed private pair differed in request, store scopes, items and rendered text. Reference time, effective config, quality scoring, omissions, degradation and coordination digests agreed. Investigate the first ranking difference before accepting the change. |

**Regression policy.** Measure lexical, strict neural/hybrid, stale fallback,
optional daemon and explicit global opt-out separately. Report paired deltas
and uncertainty by incident, avoiding double counting seeded copies as
independent evidence. Preserve single-fact hit rate, contradiction handling,
redaction, negative abstention, determinism and the cold budget. If increasing
candidate depth harms one of these, keep the baseline and the failing case.
Never use a warm service success to erase a cold failure.

### 25.6 Check the conclusions at three scales

Repeated the real connector probe with targets 500 and 2,000, same seed
43, binary, model settings, 3,000-token budget, 40 query texts and relevant
label sets. All 21 enforced rows passed. UTR and scenario hits alone would
have hidden the largest differences.

| Actual spans | Scenario hits | ≥2 relevant concepts in top five on 25 multi-concept questions | Mean equivalent recall@5 | Exact pack precision | Relevant citations | Median pack | Median write |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 502 | 38/40 | 8/25 | 60.83% | 7.67% | 20/40 | 815 ms | 810 ms |
| 2,002 | 38/40 | 0/25 | 38.75% | 25.61% | 28/40 | 819 ms | 842 ms |
| 4,009 | 38/40 | 0/25 | 46.25% | 36.36% | 30/40 | 881 ms | 925 ms |

This is a **trade-off to investigate**. The larger packs cite relevant
evidence more often even as short lists lose breadth. The same 40 questions
do not supply 120 independent observations. Corpus composition changes with
size. Neither the metric nor this experiment establishes causation. Preserve
the improved answer behavior when fixing top-five coverage.

**Correct the denominator before changing retrieval.** Inspected all rows
with `ee db inspect evidence_spans` in each scratch store. Joined the typed
session and inclusive line span to the connector's session map and exact
equivalent-label index. Count each distinct required concept once per query.
Search and pack admission agreed for every row. At **each** scale, 53 of
70 requested query/concept pairs had an admitted source. Of 40 questions,
14 had two eligible concepts, 25 had one, one had none. The other 17 pairs
only had quarantined sources. The release example had 28 admitted lesson
spans, 28 admitted diagnoses and 28 quarantined failure spans.

| Actual spans | Top five covered both eligible concepts | Pack covered both | Top five covered every eligible concept | Pack covered every eligible concept |
| ---: | ---: | ---: | ---: | ---: |
| 502 | 8/14 | 13/14 | 27/39 | 38/39 |
| 2,002 | 0/14 | 13/14 | 14/39 | 37/39 |
| 4,009 | 0/14 | 11/14 | 17/39 | 34/39 |

**Check whether the missing evidence is retrievable at all.** After rebuild
on the largest store, ran the same 40 queries twice with search limits 10
and 50. Used `probe.py`'s typed locator and label matcher. The first five
and first ten both covered 26/53 eligible pairs and zero complete pairs of
concepts. At depth 20 this rose to 31/53 and 4/14 complete two-concept
answers. At depth 50 it reached 44/53 and 9/14, with no judged distractors.
The original 3,000-token packs covered 47/53. Longer lists and packs have
different budgets. The experiment establishes that at least nine missing
second concepts can be selected from deeper results. Try bounded duplicate
suppression and measure the counterfactual using exactly the same candidates
before spending more retrieval time. Keep the quarantine boundary intact.

An independent least-squares fit of log median write seconds on log actual
records gives **0.0588**, below the 0.15 limit. The largest adjacent interval
alone gives 0.1354. Each median has three observations, taken in separate
runs without randomized order. This is encouraging and thin evidence.
`probe.py:819–822,1168` only enforces the slope if supplied and describes
the calculation without populating it in these runs. `.88` needs the actual
sample-bound aggregation, uncertainty, missing-scale refusal and generation
counts after 200 writes. Separately grade SessionStart and pre-edit hooks on
5k spans at ≤1 s cold or ≤0.3 s warm, including any explicit lexical fallback.

The tree now records the ADR 0052 10k improvement (README line 2855).
Pack medians were 2,108/760 ms cold/warm, 2.77× (95% interval 2.73–2.80),
21/21 matching hashes. Search was 1,977.2/319.4 ms, 6.19×. Cold search
still exceeds the 1,500 ms ceiling by 477.2 ms. Reconcile raw measurements,
model fingerprint, actual daemon route, fallback twin and exact binary in
`.79`. Separate tokenizer and one-write work remains with `bd-xayfm` and
`bd-l2271`. Keep the alternative embedding experiment (`.99`) optional.

### 25.7 Where source, documentation and verification disagree

**Architecture.** The code census found 777 Rust files under `src` and
1,496,673 lines. Structural searches found zero `todo!` or `unimplemented!`
calls and matched 20,654 `format!` calls as a positive control. Follow the
actual path from `src/cli/mod.rs` into `src/core/memory.rs`, search,
context, `src/pack`, the evidence adapter, repository and backup layers.
`src/graph/ppr.rs` and the FNX routing check support the graph claim.
Keep the derived graph snapshots and lexical RAM tier rebuildable, respect
their budgets and keep affinity diagnostic. The inspection handler at
`src/cli/mod.rs:46897–46924` constructs a PRAGMA and SELECT despite README
line 2305. The breach concerns layering in a read path. Move the projection
behind the repository, preserve redaction and test it without changing DBs.

**Fresh local checks.** Format, all 27 `scripts/check-*.py` executions,
the migration registry, pinned definitions and strict contract radar passed.
The radar covered 43 documents, 256 schemas and 638 documented codes with
matching fixture codes. Scanning 497 root and 472 fuzz lock records found
none of the 13 forbidden package names. The candidate still needs resolved feature checks
and advisory disposition, including the retained `lru 0.16.4` dependency.
The retained 148/148 vision result refers to `b48342003`. Its text witnesses
and the file-existence checks in `docs/plan-sweep-report.md` do not measure
runtime utility.

| A green or stale indicator | What to verify instead |
| --- | --- |
| `.83` describes 84 suspects | Retained report shows 139 candidates, 136 cleared and three pending. Regrade from current executions. Resolve 15 unused fixture files via `bd-3jr20`. Preserve the approval boundary for `bd-brj5x`. |
| Production reachability is green | Only 29 declared surfaces in two files. Four test-only doctor fixers cover tracker drift, config rewrite, coordination lease and snapshot backup. Two staged mesh modules are remote evidence and Tailscale transport. Require real detection, guidance versus repair, undo, and failure controls or explicit disposition. |
| E2E file exists | Of 214 scripts, 130 have shell/automation roots and 18 Rust roots. Another 20 are only named and 46 unreferenced. Trace reachable execution on an allowed runner. |
| Shell isolation reports zero violations | In `scripts/check-shell-ee-spawn-isolation.py:77–78`, the string `XDG_DATA_HOME=` itself contains `HOME=`. See `scripts/e2e_resume.sh:69`. Verify child state, helper order and isolation of configuration as well as data. |
| README invariants match 46 pins | Test semantic behavior and moved-line resync in both `scripts/check-readme-invariants.py` and `tests/readme_invariant_manifest_schema.rs`. Distinguish a changed line from changed meaning. |
| A zero fleet census | The separate active identifier-coverage defect (`ntmlj`) remains. Keep disclosures bounded and preserve the existing operator decision boundary. |

**Agent-facing differences to resolve.** The README posture vocabulary
(line 900) differs from `src/core/doctor.rs` (`ok`, `degraded_recoverable`,
`blocked`). Invalid instant source combinations described as usage errors
(line 965) returned search-index exit 4 on the tag. Repeated `remember
--source` returned usage 1. The retention example (line 2120) needs
`--job` in this checkout. The credential example (line 2920) was refused
with policy exit 7. Keep that protection. The trust table (line 2939) says
0.85 where the manual CLI default is 0.8. Exercise each supported version
before choosing whether the remedy belongs in the parser, schema or example.

**The gap in proof.** With `autotests=false`, the manifest declares 46
named test targets. `scripts/verify-budget.toml:1737` lists eight, plus MCP
parity. The verifier (`scripts/lib/emit_proof_capsule.py:1398–1424`) checks
the listed subset. That leaves 37 without a direct row, including all seven
`e2e_*`, `pack_quality_contracts` and `session_arc_learning_cli`. Some
cases may execute through other suites. Map them by actual executed test
and features before counting a gap. A separate lib receipt, compilation or
a text mention cannot establish each outcome. The corpus validator also
accepts emulator or real identity. Bind the required connector and outcomes
by stage. The upstream bundle exclusion (`9wg57`, GH #94) prevents four
tracker-dependent Rust tests from seeing the export. Respect the recorded
transport decision. A local static mirror leaves the Rust verdict open.

### 25.8 Dependency order and practical ownership

The new work lives under the existing Part III epic. In this table an arrow
means that the item on the right waits for the item on the left. The paired
execution tasks test the outcomes through real public entry points. Retain
the existing blocker edges even when only one join is shown.

| Priority | Work and dependencies | Evidence required to advance |
| --- | --- | --- |
| P0 | `.123 → .124 → .76` and `.124 → bd-uhq97` | Restore compilation. Match legitimate cached bytes, detect altered bytes and prove read-only status and doctor leave state alone. Reconcile twice and verify quarantine. |
| P0 | `.109 → .110 → .120` | Resolve the first-use trust question raised in [#97](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/97) with inert, isolated controls. Verify trusted operation, absent authority and revocation across core commands and fail-open memory hooks. |
| P0 | `.115 → .116 → .89 → .76` | Reconcile manifest, platform, feature, input and actual test inventories. Deliberately omit, replace or alter one receipt at a time. Require an independent reason for every refusal. |
| P1 | `.102 → .103` and `.104` converge at `.105 → .106 → .120` | Isolate the evaluator, freeze evidence supply and correct the first divergence. Keep all required IDs or explain each independently reviewed judgment change. Execute positive, negative and incomplete-data cases. |
| P1 | `.107 → .108 → .120` | Bind the original pack to its committed ledger ID. Interleave writers, test read-only and failed persistence, then replay after restore. |
| P1 | `.111 → .112 → .76` and `.113 → .114 → .76` | Run curated README commands and negative anchor tests ([#92](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/92)). Prove child isolation ([#93](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/93)) with a second synthetic home. |
| P1 | `.119 → .120 → .76` alongside `.88 → .89` | Compare private and redacted recovery. Use one lesson to prove the multi-agent journey in §25.5. The harness can be built independently of the final candidate run. |
| P1 | `.117 → .118 → .20` alongside `.76 → .7 → .20` | Rehearse accurate staging instructions and approved package metadata without publishing. Keep private evidence, explicit authorization and public reconciliation separate. |
| P2 | `.121 → .122 → .22` | Move the read-only projection and guard the boundary. This is a final architecture obligation. The earlier publication decision does not wait on this refactor. |

The first independent tasks can proceed in parallel. The build failure takes
precedence over the planner's popularity ranking. Preserve the existing
commit-specific RCH receipts. Use a new clean revision for the actual fix.
Run `cargo fmt --check` locally and all compilation, Clippy and Rust tests
through the pinned, locked remote wrapper. Test the named failure first,
then run the complete required inventory on one revision. Preserve typed
exit, counts, feature flags, input digests, stage duration, actual test
names, redacted output and the failed twin for each success. Reject an
echoed marker, zero-test run, transport failure or incomplete log.

**Release sequence.** [v0.20.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.20.0)
had 36 public assets, 14 minisign signatures, a manifest, six provenance
files and no public `release-probe-*.json` at inspection. Homebrew and the
non-yanked crates.io package reported 0.20.0. The listing cannot establish
signature validity or what ran privately. Check the pinned key, archive,
executable, target and probe independently. Five targets need native
execution. Windows remains compile-only under the committed policy.

`PUBLISH_CHECKLIST.md` uses the emulator by default in its example, puts
public tag and crate actions before six-target staging and still describes
the earlier provenance posture. Reconcile with current signed assets.
`Cargo.toml` names MIT while `LICENSE` contains additional terms. Obtain
the owner's disposition for [#95](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/95)
and verify the actual package. No legal interpretation is assumed here.
Use local DSR for staging. The remaining order is `.20` exact written
authorization, `.27` publication, `.21` public channel reconciliation,
then `.22` review against every §15 condition. This assessment authorizes
no release, upload, tag or migration.

**Scope decisions.** The seven areas suggested in
[#91](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/91)
overlap storage/recovery, retrieval, graph and policy, runtime and mesh,
agent output, verification and architecture above. Preserve those measured
overlaps. Its proposed rulings, a web-first redesign, additional identity
providers and new operating environments require separate decisions.
Keep deferred infrastructure incidents separate from product readiness
except where an actual required run is blocked. Optional upstream work
(`.82`, `.99`) stays outside the mandatory graph. A full tracker or
clean static census cannot replace the end-to-end evidence in §15.

### 25.9 Reproduction and handoff

Run the real connector against authored inputs only. Choose a fresh private
output directory per size. Supply a version-checked, authenticated CASS
binary, its expected digest and a local model cache. Record the actual
executable digest and source commit. This is the shape of the diagnostic
run, with `target_records` set to 500, 2000 and 4000 in separate invocations.

```bash
EE_PROBE_EMBED_DOWNLOAD=off EE_PROBE_MODEL_DIR="$model_cache" \
python3 -I scripts/real_shape_corpus/probe.py \
  --ee "$ee_binary" --real-cass "$cass_binary" --cass-sha256 "$cass_digest" \
  --seed 43 --queries all --pack-tokens 3000 --target-records "$target_records" \
  --enforce --enforce-latency --keep --out "$private_output"
```

1. Check the real connector mode, session join, actual counts, query IDs and
   every check's enforcement state in `summary.json`. Never interpret a
   report-only row as a pass.
2. Reuse the retained scratch root's isolated home, XDG directories, cache
   and workspace. Read `evidence_spans` with a limit greater than the
   reported total. Require all rows. Resolve session IDs with
   `grading.session_sources`. Intersect the manifest's `label_instances`
   with the inclusive line interval. For each query keep only required
   labels with at least one admitted span. Compute eligible sets separately
   for search and pack. Report zero-supply cases.
3. Compare these sets to the union of `search_top_labels` and separately
   to `pack_relevant_labels` for that query. To test depth, rebuild the
   scratch index, rerun the same queries with both limits and use
   `locate` and `labels_hit` from the probe on actual result nodes.
   Preserve raw reports and unredacted recovery copies privately.

The first inventory added **23 open children** (`.102–.124`, including 12
verification tasks). Blocking edges from `.22` reach all 23, with 19
required through `.76` and another two before authorization. The two
architecture tasks join at final review. The export holds 5,058 issues,
38 open, eight in progress, 32 deferred and 4,980 closed. The active
dependency cycle count is zero. The actionable query returned 18 leaves,
11 new. BV's broader count includes work that cannot be claimed directly.
Always refresh eligibility and the claim gate. **Prioritize coordination
on `.123`.** On the clean checkout the installed work packet returned
`coordinate_first`, `safeToClaim=false`, no claim command and
`candidate_edit_scope.no_matching_bounded_surface`. The title heuristic
in `src/core/swarm_next_action.rs:9910–9995` cannot establish ownership
from paths in the description. Review both mesh files and conflicting
reservations, then require a fresh affirmative gate for the exact candidate
before claiming it. Do not rewrite a title to manufacture authorization.

### 25.10 Would completing the active queue deliver the vision?

**No, even after the first 23 additions.** The original queue lacked
specific work on several user outcomes. The expanded queue still allowed
contradictory release tests, ambiguous completion of a team join and a
prune operation that covers only one snapshot family. Counting a parent
that says “all tests” as coverage would hide those gaps.

Use the same numbers and observed outcomes as §25.2. The second column
references `COMPREHENSIVE_PLAN.md` unless otherwise marked. Coverage
means sufficient instructions in the **pre-review** open or in-progress
queue, including existing acceptance criteria and dependencies. “Yes”
still needs execution. “Some” identifies a missing outcome, detailed in
§§25.5–25.8 or below. NO_BEAD marks an unowned requirement, including
specific omissions within a broadly covered goal. Sizes estimate remaining
work, ranging from a focused assertion (S) through a component (M) and
multiple components (L) to a coordinated system qualification (XL).
Source paths below start at `src/`, test witnesses at `tests/`, with
`.rs` implicit. A test name identifies where to verify the result. No
Rust target passed on the failed build in §25.1. WORKING applies only to
the bounded shipped experiment.

| Goal | Promise | State | Coverage | Implementation → test witness | Remaining decision and owner |
| --- | --- | --- | --- | --- | --- |
| 1 | §§0–3, 5, 29 | WORKING | Yes | cli/mod, core/memory → e2e_core_workflow | S · repeat cold with no listener or network in .76 |
| 2 | §§6–11, A | PARTIAL | Some | core/mod:641, core/budget:39, core/effect, db/mod → contracts/dependency_contract_matrix, contracts/asupersync_budget, db_inspection_integration | L · run resolved features, cancellation and quiescence in .76, isolate direct SQL in .121–122 |
| 3 | §§4, 12–13, 19 | WORKING | Yes | core/memory, core/search, core/context → e2e_core_workflow | S · retain same ID, negative workspace and empty-query controls in .76 |
| 4 | §15 | PARTIAL | Some | cass/mod, core/cass_review → contracts/cass_robot, cass_import_concurrency, e2e_cass_import_redaction | L · authenticate CASS, vary source revision, preserve admission and interrupted-import atomicity in .88/.119–120 |
| 5 | §13 | PARTIAL | Some | core/search → conformance/query_v1_matrix, e2e_core_workflow:555 | L · distinguish model-backed local and global from fallback and show tier parity in .104–106 |
| 6 | §19, ADR 0036 | WORKING | Some | core/context:2424 → pack_hash_property, graph_determinism:1043 | M · compare full decisions after rebuild, opt-in DNA and alias in .112/.120 |
| 7 | §§27–28 | PARTIAL | Some | eval, core/search → eval_report_e2e, pack_quality_contracts, bench_contracts | XL · separate grader, supply, order and judgment errors in .102–106 |
| 8 | §§19–21 | PARTIAL | NO_BEAD for direct replay | core/context, output/mod → contracts/pack_stream_conformance_v1 | M · bind returned ledger ID, revision and selection atomically in .107–108 |
| 9 | §§4, 16–18 | PARTIAL | Some | core/curate, core/rule → e2e_curate_review_actions, export_playbook_e2e | L · demonstrate a reviewed lesson changing another agent's next turn in .120 |
| 10 | §§14, 21B | PARTIAL | Some | steward/mod, core/doctor → contracts/doctor_undo_replay_e2e, graph_scale_degradation | L · prove actual detection, bounded maintenance and retry in .83 and the graph and doctor tasks below |
| 11 | §§10–11, A | PARTIAL | Some | db/mod, core/backup → contracts/schema_drift, e2e_migration_boundary | XL · re-init is insufficient. Upgrade populated predecessor data, restore alternate path, verify continuing writes and replay in .88/.119 |
| 12 | §§13, 23 | WORKING | Yes | core/search, core/context → e2e_core_workflow | M · pin deferred-write freshness through queue drain and losing-daemon retry in .76 |
| 13 | §§20–21B, B | PARTIAL | Some | cli/mod, output/mod, core/doctor → degraded_honesty | L · exercise flags, errors and every public schema via .111–112, bd-kuavc and bd-uhq97 |
| 14 | §§4, 29–31, C | UNPROVEN | Some | core/context, core/curate → north_star_context_e2e:716, e2e_north_star_distillation:1148, e2e_appendix_c_agent_flow:545 | L · enumerate eight outcomes separately, including distillation and coordinated writes, in .115–116/.76 |
| 15 | §§22–23, 25–26 | PARTIAL | NO_BEAD for first use | policy, config, hooks, core/config_explain → contracts/workspace_secret_risk_no_leak, harness_hook_install_audit, workspace_resolution_cli_e2e | L · prove inert untrusted, explicitly trusted and revoked states plus isolated children in .109–110/.113–114 |
| 16 | §§14, 24 | PARTIAL | Some | graph/ppr, mcp, serve → graph_run_with_budget_cancellation, mcp_parity, contracts/mcp_parity_required_coverage | L · prove bounded graph cancellation, optional adapter parity and default-off operation in .76 |
| 17 | §§8, 10, 30 | PARTIAL | Some | core/index, db/mod → e2e_multi_agent_writers:44,157,399 | L · compare committed set, publication fence, leased generation and crash recovery in .76/.88 |
| 18 | ADR 0086, team plan | PARTIAL | Some | cli/team, mesh/team → inline join, relay and reconcile tests | XL · prove the five distinct missing outcomes in §25.11 alongside .123–124 |
| 19 | §31, testing strategy | REGRESSED | NO_BEAD for E0599 | mesh/cache:1153,1166 and mesh/team:3608,3633 → .124 then e2e_core_workflow | XL · .123 first, then .115–116, .89 and .76 on the corrected revision |
| 20 | §28, Part III §16 | PARTIAL | Some | core/index, core/search → bench_contracts, index_retention_e2e | XL · isolate tokenizer startup, daemon and hook timing, write slope and read amplification in .79/.88 and §25.11 |
| 21 | §31, Part III §15 | PARTIAL | Some | scripts/release_binary_probe.sh → install_workflows | XL · reconcile platform-specific proof, check private stage and verify channels under .7/.117–118/.20/.27/.21 |
| 22 | §§4, 29 | WORKING | Yes | cli/mod, core/context → e2e_core_workflow | S · re-run the full executable journey under .76, including provisioned neural arm |
| 23 | §§23, 25–26, C | PARTIAL | Some | config, hooks → e2e_appendix_c_agent_flow, workspace_resolution_cli_e2e | L · distinguish first use, older store and resumed work, include fail-open limits in .88/.110/.120 |
| 24 | §§12, 16–18 | PARTIAL | Some | core/memory_lifecycle, core/preflight → contracts/lifecycle_automata, g5_curate_decay_e2e, e2e_trauma_guard | L · demonstrate harmful feedback, inversion, expiry and retained advisory-only semantics in .119–120 |

### 25.11 Specific omissions and order of work

These rows cover the remaining omissions after `.102–124`. Each NO_BEAD
decision concerns a specific outcome missing from the then-active queue.
Closed implementation records supply history. They cannot assign unfinished
work. An implementation and a separate verification task share each row.
Numbers indicate the Part III child suffixes. Keep the accepted two-host
amendment (.8) and the approval/publication split (.20/.27) wherever older
text says otherwise.

| Goals · size | Missing outcome | Changes and decisive test | Join |
| --- | --- | --- | --- |
| 13, 19 · M | NO_BEAD · bounded claim scope | .125–126 · resolve reviewed candidate paths, preserve unknown and conflict refusals, retest the mesh example without claiming | .22 |
| 19, 21 · M | NO_BEAD · native check agreement | .127–128 · reconcile shell and verifier inventories, then submit one genuine stage to both. Mutate near-tie independently | .89 and .160 |
| 14, 19 · M | Partial · runnable inventory | .129–130 · bind exact executed identities across normal, ignored, platform and diagnostic jobs. Prove disjointness and completeness | .89 |
| 7, 19, 20 · L | Partial · trust in numeric results | .131–132 · recompute metric decisions from actual observations. Reject a green flag attached to a missing or failing measurement | .89 |
| 11, 17 · L | NO_BEAD · shard authority | .133–134 · make the advertised mode and the actual reader/writer agree or refuse unsafe transitions. Verify unchanged legacy data and side restore | .76 |
| 18 · M | NO_BEAD · committed grant with failed sync | .135–136 · return precise incomplete phase and resume, prove a single redemption after interruption | .76 |
| 15, 18 · L | NO_BEAD · invite and preview | .137–138 · route by default, bound input, preview without redeeming, exercise broker and foreground modes | .76 |
| 15, 18 · L | NO_BEAD · removal confirmation | .139–140 · bind target, audience and cutoff to the preview, enforce freshness at commit | .76 |
| 15, 18 · L | NO_BEAD · withdrawn body | .141–142 · withdraw all local visibility immediately, separate pending purge from completed eviction, retest after restart | .76 |
| 13, 18 · M | NO_BEAD · every team result | .143–144 · identify and validate every executable leaf independently, keep the inverse registry test | .76 |
| 10, 13 · L | NO_BEAD · high-priority doctor incidents | .145–146 · build observable failures, distinguish guidance and repairs, verify bounded undo and healthy controls | .76 |
| 10, 16 · M | NO_BEAD · operational graph families | .147–148 · extend the prune selector, lock and measure real producers at 5k, preserve graph-independent retrieval | .22 |
| 17, 20, 23 · XL | Partial · scale denominators | .149–150 · retain paired cold/warm hooks, read and write slopes and real generation histories, fail a planted slow path | .88 and .132 |
| 5, 19, 21 · L | NO_BEAD · reranker comparison | .151–152 · separate model parity from archive policy and run platform-specific scoring controls | .89 |
| 5, 20 · M | NO_BEAD · cache benefit | .153–154 · measure reuse within the owning process and keep short-lived CLI claims honest | measurement follow-up |
| 10, 13 · M | Partial · remaining doctor cases | .155–156 after .145 · separate detector coverage, guidance, refusal, unresolved states and explicit non-goals for P1 and P2 | .22 |
| 11, 17 · XL | UNPROVEN · proposed shard routing | .157–158 after .134 · require an adoption decision and actual open, write, attach, audit, backup, contention and side-restore evidence before claiming fan-out | optional |
| 19, 21 · M | Partial · aggregate target admission | .159–160 with .128 · check one strict six-target directory and reject role substitutions independently of model tests | .89 |
| 5, 7 · L | Partial · selection experiment | .104 → .163 → .161 → .162 · independently test eligible supply, then measure five-slot selection on held-out incidents | .105 |

### 25.12 Revision 1 — Prove what the next caller can rely on

**Repeatability.** The shipped CLI produced one decision per cohort across
300 fresh processes. Each invocation used read-only pack, a pinned clock
and explanation. Within each cohort the pack hash, ordered IDs, ranks,
scores, provenance, reasons and DNA matched 100 times. The instant cohort
selected two items and reported `future_validity_filtered`. Its cutoff
preceded the last note. The default and DNA-enabled cohorts each selected
three items with `embed_model_unavailable`. These are within-cohort checks.
They establish neither neural repeatability nor parity across time or
publication. Repeat on the candidate across minute rollover, fixed
`--as-of`, live feedback, expiry, reader leases, writer crash and rebuild.

README:883,1018,1044 needs the actual opt-in condition from
`src/core/context.rs:2424`. With default settings `packDna` was null.
After setting `graph.feature.pack_dna.enabled=true` the object was present.
`--no-pack-dna` omitted the field. The context alias returned the same
hash with a deprecation warning. Align ADR 0036, the stale alias comment
in `tests/graph_determinism.rs:1043` and the opt-in example in
`scripts/e2e_overhaul/g2_pack_dna.sh` through .111–112.

**Doctor.** Six isolated CLI invocations covered concise and full
diagnosis in three roots. No store and an empty marker directory both
returned `EE-E200` and `degraded_recoverable`. A synthetic 4,096-byte
malformed store returned `EE-E202` and `blocked`. All six reported
`healthy=false` with exit zero. Both missing stores stayed absent and
the malformed file retained its digest. Test the nested check and posture
separately from the success of running the diagnostic. This narrows the
P0 gap to retained coverage and correct response to real failures.

Of 25 manifest cases, six say REPAIR, six GUIDANCE-ONLY, seven
NOT-DETECTED, three UNCLASSIFIED, one UNRESOLVED and two OUT-OF-SCOPE.
The independent score file has nine P0 incidents with four missing
fixture mappings, 31 P1 with 14 missing and six P2 with none mapped.
Join by ID before counting.
Do not count a text marker as an induced failure. Follow .145–146 with
.155–156 for lower-priority detectors and dispositions. Keep unsupported
automatic repairs guidance-only.

**Data authority.** On synthetic data the shard flag and an absent
catalog produced `migration_required` and `shard_fanout_catalog_missing`
in full status. Search returned the legacy ID. Concise doctor reported
`healthy=true`. Help described planning only, although
`src/cli/mod.rs:48724–48730` reaches apply without the flag.
Dry-run stopped on a nonempty WAL (exit 3). Neither migration nor
truncation ran. No data loss is established. Require one explicit decision
about layout authority before writes, plus a distinct qualification of
the proposed full fan-out in .157–158. A refusal proves safety only.

**Lifecycle.** Refresh reported five graph families. After a real link,
memory links and revision DAG refreshed, three stayed empty. Dry-run
pruning selected only memory links, seven days, no lock. Exercise live
nonempty builders for all five. Separately, two searches in different
processes cannot establish cache hits. A fresh `diag plan-cache` reported
capacity 1,024 and zero hits and misses. Capacity zero reported
`plan_cache_disabled`. Keep the in-process benchmark optional.

**Consent.** Use the current plural `team members remove` command.
ADR 0086:974–984,998–1082,1197–1218,1544–1556 and the team plan require
five independently observable outcomes. A plain invite needs a listener
or an acknowledged broker route. The handler at `src/cli/team.rs:980`
uses seven days where the decision says 72 hours. Preview can send an
ordinary secret-free hello. The grant in `src/mesh/team.rs:7073–7128`
survives a failed sync, yet the error is swallowed. Removal lacks the
preview binding. Pending purge advances to evicted in metadata without
demonstrated withdrawal from every hydrated path. Finally a dispatched
command needs a matching result schema. Test the public effect of each
transition, including a real second reader after restart. These source
observations establish neither disclosure nor successful live federation.

**Beyond recall.** Extend .120 with a synthetic episode through recorder,
situation, advisory risk, procedure, economy, learning experiment, causal
proposal and counterfactual replay. The installed situation classifier
gave 0.95 for the release case and 0.35 for a weak one-word input.
Recommendation reported `semantic_search_unavailable`. Preserve uncertainty.
Use ADRs 0020–0022 and 0028 and the mounted tests in
`tests/contracts.rs:215–297`. Require a stale claim to fail verification,
a reviewed candidate to remain unapplied until consent, a single frozen
counterfactual swap and no hidden live retrieval. Replace only the
episode, then revoke its evidence. Explain exactly which downstream
decisions must change. The archive's historical CLI spellings and
superseded policy examples introduce no additional release requirements.

### 25.13 Revision 2 — Can a valid candidate pass and an invalid one fail?

**Two independent failure directions exist.** A truthful producer cannot
currently satisfy some checks. Other checks trust what the producer says
about its measurements. Fix both before interpreting any green summary.

| Boundary | Reproduction on the audited source | Required control |
| --- | --- | --- |
| Native evidence | Extract the 15 literal `row` IDs and kinds from `scripts/release_binary_probe.sh`. The 14-key `RELEASE_PROBE_CHECKS` in `scripts/lib/emit_proof_capsule.py:67–82` omits exactly `pack_near_tie_determinism`. In-memory input with all 15 failed as unknown, 14 advanced to the next identity check. Strict shell validation at 1294–1306 requires exactly one passing near-tie. | .127–128 must accept one complete native run in both consumers. Missing, duplicate, failed, unknown, stale or wrong-kind observations must fail independently. Retain the neural precondition. |
| Test counts | `scripts/verify-budget.toml:1737` requires `integration_n_r`. Its mount at `tests/suites/integration_n_r.rs:156–157` contains deliberate ignores at `tests/retrieval_index_regression_oracle.rs:2323,3375`. The command and log checks at `emit_proof_capsule.py:1415–1424,1442,1497,1501` forbid ignored and filtered outcomes. | .129–130 must reconcile full names, features and platform with separate exact jobs or a narrow reviewed diagnostic disposition. Union must match the inventory once. No blanket skip permission. |
| Targets | The strict shell loop at 1282–1306 and 1465 demands native proof for every included archive. `verify_dsr_artifacts` at 1543–1618 requires all six, independently hashes Windows and expects native probes for five. | .159–160 must join exactly six artifacts, five native probes and the explicit Windows compile-only row from committed policy. Do not remove an archive, invent a native probe or weaken the global rule for arbitrary inputs. |
| Model | `docs/testing-strategy.md:686–724` requires both macOS and both GNU Linux architectures plus native Windows. The archive five substitute musl for Windows. | .151–152 must verify exact model and dependency identity and five distinct native vectors with identical ordering and score deltas ≤0.01 versus GNU Linux x86_64. Neither compile-only Windows nor musl fills that role. |

**Test with the actual retained corpus.** Call `verify_corpus_receipt`
directly on a fresh in-memory copy of the real 4,009-span report from
§25.3. Bind its actual tag commit and executable digest as the identity
inputs and use the checkout's `release_aux` policy. This isolates one
function. It does not validate the release, the signature or the full
capsule. The original report was accepted. Each row below starts over.

| Independent change | Observed decision |
| --- | --- |
| Remove just UTR, PAP and TTFUC together | accepted |
| UTR value 0, PAP precision 0 or pack p50 99 seconds, one change per run | each accepted |
| Change the enforced usefulness observation to 0 with its pass flag intact | accepted |
| Switch the connector mode to emulator | accepted by existing policy |
| FAR 1 or packed-item count 2 | each rejected against retained judgments |
| Failed latency flag, zero spans or wrong source commit | each rejected |

Keep the successful checks. Extend independent recomputation to useful
tokens, reviewed proposals, observed timings, actual stage identity,
policy thresholds and sample completeness. A character ratio of 0.9997
in this run cannot prove a token ratio. A green 4,009-span run cannot
establish 5k cold and warm limits. Test a deliberately slow hook and a
planted full scan alongside the fast path. Count 1,100 library publishes,
60 process writes, 999 seeded generations and the independent 200-write
qualification separately. Eight publishes in `index_retention_e2e:90`
are useful narrower evidence.

**Avoid a circular release gate.** Build private inputs once for a clean
candidate and retain immutable hashes. .89 exercises the verifier with a
known complete input and one change at a time. .76 independently assembles
and verifies the real candidate. .7 binds the already verified bytes,
provenance and installer behavior to the private staging decision. Any
subsequent rebuild invalidates dependent results. A test fixture cannot
authorize publication. Neither an unavailable host nor a missing tracker
export qualifies as a pass. Report the precise DSR or RCH blocker.

The observed inventory is 532 top-level Rust test files, seven
`integration_*` suite files plus their inventory helper and 46 manifest
targets. Update `docs/testing-strategy.md:54–63` with recomputable counts.
Use the actual compiled tests and executed names for eligibility.
The earlier sweep report and literal checks at
`tests/plan_doc_completeness.rs:145–195` measure document text.

### 25.14 Revision 3 — Measure the benefit available from selection alone

**The first five miss recoverable evidence. An exact-content-hash filter
alone made no difference.** Replayed the 40 retained depth-50 result lists
from §25.6 in memory. All 2,000 locations matched one admitted source by
session and inclusive line range, content hash and provenance revision.
The 4,009 source locators were unique. The calculation changed no index,
ranking implementation, evidence, policy or user-visible output.

For each query let E be the set of requested concepts with an admitted
source. At depth d, count the union of matched labels intersected with E.
This is an upper bound on the number of concepts any selection from that
prefix can recover. In this fixture each question has at most two eligible
concepts, so five positions suffice to attain that bound if an oracle knows
the labels. The deployable selector must never see those labels.

In the experiment, keep the first representative of each distinct group in
rank order, then refill from skipped rows in original order until there are
five results. Group by the full returned `metadata.content`, source role,
span and producer kinds, security policy epoch, screening version and
instruction risk. Join source fields before grouping. Grade only after
selection. All 40 lists kept five entries. The comparison with the raw
prefix shows where selection alone cannot recover the missing evidence.

| Candidate depth | Eligible pairs present / 53 | Pairs selected / 53 | Both selected / 14 | Every eligible concept selected / 39 |
| ---: | ---: | ---: | ---: | ---: |
| 5, 10 or 15 | 26 | 26 | 0 | 17 |
| 20 | 31 | 31 | 4 | 21 |
| 25 | 38 | 38 | 7 | 27 |
| 30 | 39 | 38 | 7 | 27 |
| 40 or 50 | 44 | 43 | 8 | 30 |

At depth 50, 17 queries gained a concept, 23 tied, none lost a previously
matched label, and no judged distractor appeared. Grouping by stored
content hash, canonical excerpt hash or session alone left coverage at
26/53. Pure suppression without refill left fewer than five entries in 35
lists when using displayed text. Of the 2,000 hits, 144 were truncated.
Never use a matching preview, a shared session or number stripping as proof
of identity. Retain independent provenance and contradictory versions.

The nine pairs absent at depth 50 need work on candidate generation or
source availability. One more pair is lost during selection. The release
example still needs its diagnosis at rank 29. The original packs supplied
both concepts in all eight improved cases and three other queries, under
a different budget. The 17 quarantined pairs stay outside the denominator.
This single authored seed is exploratory. Repeated incidents and copies
do not supply independent confidence. No production gain is claimed.

Use .161–162 before .105 to test this hypothesis against independent
incidents. Freeze membership and thresholds before scoring. Compare
paired differences by incident, with an interval obtained by resampling
whole incidents. Compare utility, p95 and bytes at depths 5, 20, 25, 40
and 50. Do not pick a depth on the evaluation set. Reject any variant that
weakens policy, loses a required correction, silently merges sources or
exceeds the agreed budget. If none qualifies, retain the baseline, report
which stage failed and test the next hypothesis in .105. Keep fusion,
lexical scoring and vector search in Frankensearch.

### 25.15 Final queue and verification of the plan

The review covers the two root plans, team plan, architecture documents,
doctor repair specifications, search cache, swarm and triad plans, testing
strategy, sweep report, corresponding design decisions and both archived
plans. Superseded examples remain historical. In particular, the triad
spike cannot replace today's CLI parity check. The lexical RAM tier promises
heap warmload and stable lexical output. A new process per sample cannot
establish a persistent cache speedup or OS-level pinning.

The first 23 children were followed by 39 more. **62 open tasks**
(`.102–.163`) contain 227 acceptance items. Thirty cover changes or
investigations. Each has a direct verification successor. Of the 32
verification tasks, .119 independently tests evolved recovery and feeds
both .88 and .120. The changes added 74 blocking links and 62 parent
links. The review preserved every earlier issue, comment and dependency.
No operational task was claimed, implemented or closed by this review.

| Review | Change made before moving on |
| --- | --- |
| 1 · user outcomes | Required exact decision fields, Pack DNA behavior, the later agent's action, revoked sources, recovery and explicit coordination on .123. |
| 2 · dependencies | Joined .112 to shard and invitation behavior, .88 to relevance and recovery, and .132 to real scale measurements. Separated private preparation, verification, distribution approval and public actions. |
| 3 · execution | Named companion unit cases and existing E2E scripts. Added positive controls, one-change failure cases, typed verdicts, actual process status, source identity, elapsed time and redacted per-arm evidence. |
| 4 · scope | Distinguished optional work and platform roles. Required a paired incident split, preserved triad aliases and kept diagnostic, warmload and claim-planning effects bounded. |
| 5 · test independence | Found that .104's first independent check came after selection. Added .163 ahead of .161, with a separately enumerated oracle, interval boundaries and denied-only controls. |
| 6 · final review | Checked the exported records, named files, companion edges, missing or duplicated criteria, preserved history and closure paths. No further material change. |

The export has 5,097 records, 4,980 closed, 77 open, eight in progress
and 32 deferred. Following **blocking edges only**, .76 reaches 48 of
the additions, .20 reaches 50 and .22 reaches all 58 required additions.
The optional pairs .153–154 and .157–158 stay outside those gates.
Neither the cache benchmark nor an unaccepted storage expansion should
delay core recovery work. Closure lint examined 234 labeled records and
reported zero outstanding violations after applying its baseline. This
is a narrower check than .83's evidence review.

`br` and BV found zero active cycles. Robot triage ranked .123, .115
and .145 first. Robot planning returned six tracks and selected .115 as
the highest-impact unblocker. BV counted 38 actionable records, while
the repository's actionable view returned 32 leaves, 25 from this audit.
Use the narrower list and a fresh work packet for each claim. Begin with
the mesh compile failure as soon as coordination permits. Evidence
inventory, grader isolation and doctor fixtures can proceed independently.
Use the same corrected source revision for final qualification. Closing
all required work would supply tests for every identified outcome. Only
their actual results can establish that the product delivers them.
