<div align="center">

<img src="./ee_illustration.webp" alt="Eidetic Engine illustration" width="720">

# Eidetic Engine (`ee`)

**Durable, local-first, explainable memory for coding agents.**

[![Latest release](https://img.shields.io/github/v/release/Dicklesworthstone/eidetic_engine_cli?label=release)](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/latest)
[![License: MIT+Rider](https://img.shields.io/badge/License-MIT%2BOpenAI%2FAnthropic%20Rider-yellow.svg)](./LICENSE)
[![Rust 2024](https://img.shields.io/badge/rust-2024-orange.svg)](rust-toolchain.toml)
[![No Tokio](https://img.shields.io/badge/runtime-Asupersync-blueviolet.svg)](#hard-requirements)

**Install**

```bash
f="$(mktemp)"
curl -fsSL https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/download/v0.20.0/install.sh -o "$f"
export EE_VERSION=v0.20.0
if [ -s "$f" ]; then bash "$f" --easy-mode --verify; else echo "Installer download failed - retry in a few minutes" >&2; fi
```

The pinned v0.20.0 installer above checks SHA-256 and pinned epoch2 minisign
signature verification by default with `minisign` installed (see
[Release installer](#release-installer)). It refuses missing or invalid
authentication by default; `--allow-unverified` only permits a missing verifier
and retains checksums. `--require-provenance` additionally requires signed build
provenance (published on v0.20.0). See the
[signing policy](docs/security/release-signing.md) for history and key custody.

</div>

---

## TL;DR

### Why This Exists

Coding agents forget.

A fresh session re-discovers project conventions, re-reads the same files, and
walks into traps another agent already hit. Bad assumptions become "facts"
because the harness has no durable place to look for decisions, failures,
rules, and evidence from prior runs.

The agent harness owns the loop. `ee` handles the memory layer.

### What `ee` Does

`ee` is a Rust CLI that gives agents a durable, searchable memory layer. It
stores facts, decisions, procedural rules, anti-patterns, session evidence, and
outcomes; indexes them with lexical and semantic search; connects them with
graph features; and emits compact context packs with provenance.

```bash
ee pack "prepare release for this project" --workspace . --max-tokens 4000 --format markdown
```

The command returns a Markdown pack of matching durable memories, such as
project release rules, verification commands, branch traps, and high-severity
warnings. Each item carries an evidence pointer and a score breakdown. Imported
`cass` excerpts become searchable after the import report's indexing action
and can enter a pack directly as typed `evidence_span` items when they pass
live admission; curation is the optional step that promotes an excerpt into a
durable learned memory (see [CASS Integration](#cass-integration)).

### What You Get

| Capability | What you get |
|---|---|
| **Hybrid retrieval** | BM25 + neural-local vector search via Frankensearch's `TwoTierSearcher`; default builds use the pinned `potion-multilingual-128M` Model2Vec embedder, with deterministic hash fallback only when the local model path is unavailable |
| **Cancellation-safe index intake** | Single-memory and coalesced jobs build a complete validated generation in staging, publish it through a masked rollback-guarded in-process tail, and preserve exact cooperative-cancellation reasons with no partial active index; filesystem/DB hard-crash reconciliation is a separate protocol |
| **Explainable scores** | Every returned memory shows component scores, freshness, confidence, and which sources support it |
| **Typed memory fields** | Registry-backed sidecars for failures, decisions, commands, rules, conventions, risks, and anti-patterns; search filters use stable field names instead of prose parsing |
| **Procedural rules with decay** | Confidence ages out, harmful feedback demotes faster than helpful feedback promotes |
| **Anti-patterns first-class** | Explicit advisory queries surface matching risk, anti-pattern, and failure memories with provenance |
| **Memory hygiene** | `ee curate doctor` ranks content debt, `ee learn gaps` turns missed demand into capture templates, and steward snapshots show whether hygiene is improving |
| **Graph-aware** | PageRank, personalized PageRank, HITS, Gomory-Hu proximity, dominance, causal paths, structural health, Pack DNA, and skyline views |
| **CASS session import** | Mines your existing `cass` corpus (Claude Code, Codex, Cursor, Gemini, ChatGPT) for evidence |
| **Context profiles** | `compact`, `balanced`, `grounding`, `orientation`, `thorough`, and `submodular` quota/objective mixes |
| **Local-first** | No cloud service or paid LLM API is required. Embeddings run locally through Frankensearch, with one-time pinned model download and offline hash fallback |
| **Stable JSON contract** | Every machine-facing command emits versioned JSON with `schema` field for parsing and validation |
| **Deterministic** | Same decision inputs → identical pack hash and stable tie ordering |
| **Cancellation-aware core** | Runtime-facing async APIs use Asupersync `&Cx` and `Outcome` |
| **CLI first, daemon optional** | Every essential workflow runs as a one-shot. No background process required |
| **Auditable curation** | Promotions, consolidations, and tombstones produce audit entries; no silent rewrites |
| **Crowded-agent posture** | Swarm brief, workspace hygiene, verification broker, QoS lanes, and flight recorder help agents coordinate without taking over the loop |

### Agent Operating Loop

For agent use, the core rhythm is small and repetitive:

```bash
ee resume --workspace . --json
ee orient "<task>" --workspace . --include-primer --fast --json
ee swarm brief --workspace . --json
ee pack "<task>" --workspace . --read-only --max-tokens 4000 --format markdown
ee recall --path <path> --workspace . --budget-tokens 400 --format markdown
ee search "<specific question>" --workspace . --limit 20 --explain --json
ee ask "<direct question>" --workspace . --json
ee why <memory-id> --workspace . --json
ee preflight check --cmd "<risky shell command>" --workspace . --json  # advisory memory lookup; never blocks
ee journal append "<observation>" --workspace . --source manual --json
ee journal distill --workspace . --dry-run --json
ee remember "<durable lesson>" --workspace . --level procedural --kind rule --json
ee remember "<blocked lesson>" --workspace . --revive-when path_exists:path/to/marker --json
ee tripwire check --revivals --workspace . --json
ee remember --batch --stdin --workspace . --json
ee remember "<existing lesson>" --workspace . --reinforce --json
ee outcome <memory-id> --workspace . --signal helpful --reason "<what it changed>"
ee outcome --pack <pack-id> --item <n> --workspace . --signal helpful --reason "<why>"
ee outcome trace <memory-id> --workspace . --json
```

| Situation | First `ee` command |
|---|---|
| Resuming work — "where was I?" | `ee resume --workspace . --json` |
| Starting from a cold agent session | `ee resume --workspace . --json` (read `data.report`, then follow `nextCommands`) |
| You want the standing workspace charter | `ee primer --workspace . --format markdown` |
| AGENTS.md might be lying about the rules | `ee diag agentsmd-drift --workspace . --json` |
| Starting substantive work | `ee pack "<task>" --workspace . --read-only --max-tokens 4000 --format markdown` (for repeated packs, add `--use-daemon` once a warm daemon is ready; see the daemon note under Claude Code) |
| About to edit known files or a diff | `ee recall --path <path> --workspace . --budget-tokens 400 --format markdown` |
| Joining a crowded checkout | `ee swarm brief --workspace . --json` |
| Capturing raw session observations | `ee journal append "<text>" --workspace . --source manual --json` |
| Ending a session with reviewable candidates | `ee journal distill --workspace . --dry-run --json` |
| Learning a durable rule | `ee remember "<text>" --workspace . --level procedural --kind rule --json` |
| Recording a retired memory that becomes relevant when a condition clears | `ee remember "<text>" --workspace . --revive-when path_exists:path/to/marker --json` |
| Listing revival conditions that pass now | `ee tripwire check --revivals --workspace . --json` (read-only; no trust or tombstone mutation) |
| Importing several curated facts | `ee remember --batch --stdin --workspace . --json` |
| Corroborating an existing lesson | `ee remember "<text>" --workspace . --reinforce --json` |
| A memory helped or misled you | `ee outcome <id> --signal helpful\|harmful --reason "<one sentence>"` |
| A specific pack item helped | `ee outcome --pack <pack-id> --item <n> --signal helpful --reason "<one sentence>"` |
| You need feedback provenance | `ee outcome trace <memory-id> --workspace . --json` |
| Need a direct cited answer | `ee ask "<question>" --workspace . --json` |
| A high-ranked memory looks suspicious | `ee why <id> --workspace . --json` |
| A context pack looks odd | `ee pack "<task>" --workspace . --explain --json` |
| Want risk history before a destructive command | `ee preflight check --cmd "<exact command>" --workspace . --json` (advisory only) |
| You need a safe handoff | `ee handoff create --workspace . --out <capsule.json> --json` |
| You need a support artifact | `ee support bundle --out <dir> --workspace . --json` |

### Companion skill

The [eidetic-engine-cli skill](https://jeffreys-skills.md/skills/eidetic-engine-cli?utm_source=github&utm_campaign=eidetic_engine_cli) on Jeffrey's Skills.md teaches Claude Code, Codex and other coding
agents to get context before a task, save rules and search earlier memory with ee.
It needs a paid subscription; ee works without it.

---

## Quick Example

A typical session:

```bash
# 1. Initialize a workspace
$ ee init --workspace .
Initialized ee workspace

  Workspace: /path/to/project
  ee directory: /path/to/project/.ee
  Database: /path/to/project/.ee/ee.db
  Index: /path/to/project/.ee/index
  Semantic retrieval: ready

# 2. Capture a durable rule you just learned
$ ee remember --workspace . --level procedural --kind rule \
    --tags rust,ci \
    "This project treats clippy warnings as errors with pedantic and nursery enabled."
Stored procedural memory (rule): This project treats clippy warnings as errors with pedantic and nursery enabled.
  ID: mem_01HQ3K5Z8YJ2R4N6P7W9X0ABCD
  …

# 3. Pull session evidence from your cass history and inspect the v2 payload
$ ee import cass --workspace . --limit 50 --json | jq '.data | {schema, status, sessionsDiscovered, sessionsImported, sessionsSkipped, spansImported, indexJobsQueued, indexRequiredAction, evidenceAdmission}'
{
  "schema": "ee.import.cass.v1",
  "status": "completed",
  "sessionsDiscovered": 50,
  "sessionsImported": 47,
  "sessionsSkipped": 3,
  "spansImported": 312,
  "indexJobsQueued": 47,
  "indexRequiredAction": "ee index rebuild --workspace /path/to/project --database /path/to/project/.ee/ee.db",
  "evidenceAdmission": {
    "admitted": 141,
    "quarantined": 171,
    "quarantineReasons": {"record_kind:tool_call": 88, "record_kind:tool_result": 80, "instruction:destructive_rm_rf": 3}
  }
}

# 4. Apply the reported indexing action (default workspace form shown)
$ ee index rebuild --workspace .

# 5. Search the indexed CASS excerpts directly
$ ee search "release workflow failure" --workspace . --limit 20 --explain --json

# 6. Pack durable memories and live-admitted CASS excerpts for the task
$ ee pack "enforce clippy warnings as errors in CI" --workspace . --profile thorough --json

# 7. Inspect that manually remembered rule
$ ee why mem_01HQ3K5Z8YJ2R4N6P7W9X0ABCD --workspace . --json

# 8. Record that the rule helped
$ ee outcome mem_01HQ3K5Z8YJ2R4N6P7W9X0ABCD --workspace . --signal helpful \
    --reason "Caught a clippy regression"
Recorded outcome feedback

  Target: memory mem_01HQ3K5Z8YJ2R4N6P7W9X0ABCD
  Signal: helpful
  …
  Confidence: 0.5000 → 0.7500 (↑)
```

`evidenceAdmission` says how many imported spans are searchable and why the
rest are not: tool calls, tool results and metadata records are kept as
provenance but never indexed, and instruction-risk screening holds back
genuinely risky text such as `rm -rf ~` (routine `rm -rf target` stays
searchable). See [trust model](docs/trust-model.md).

The manual rule and imported CASS evidence are separate records in this
example. Step 6 can select either one: durable memories appear as
`entityKind: "memory"`, while a live-admitted unlinked excerpt appears as
`entityKind: "evidence_span"` with `evidenceSpanId`, session and line-range
provenance, and no fabricated `memoryId`. The import does not retroactively
give the manual rule CASS provenance. `context_evidence_hit_unhydrated` is
reported only when a matching evidence hit fails current live admission (for
example, because its source row is stale or no longer pack-eligible).

The flow runs locally with no daemon and no cloud. On a typical project, the
interactive steps are fast enough to use before ordinary agent work.

---

## Design Philosophy

> `ee` is the durable memory layer your agent harness calls. The harness still
> owns tools, approvals, and the prompt loop.

The code and tests back these contracts where they can.

### 1. Local First

All primary data lives on your machine. No cloud dependency is required. Remote APIs stay explicit opt-in; the default local embedding model is a pinned, verified Frankensearch download cached under ee's data directory, with deterministic hash fallback for offline runs.

### 2. Harness Agnostic

`ee` is callable from any shell: Claude Code hooks, Codex shell-outs, custom
scripts, plain humans, and MCP adapters. Agents push evidence in and pull
context out.

### 3. CLI First, Daemon Later

Core workflows run as one-shot CLI commands. The daemon (`ee daemon`) is opt-in
for supervised foreground maintenance and write-owner work; bounded `job` and
`maintenance` commands handle explicit steward work from the shell.

### 4. Deterministic By Default

Given the same source and index snapshots, config, profile, budget, seed, query,
and effective decision inputs, ranking ties resolve deterministically and pack
hashes reproduce. Recency ranks memories by UTC creation minute and uses the
selection minute reported as `data.request.recencyReferenceUnixMinute`. Live
validity and feedback use the full decision instant and can change within that
minute. Pass `--as-of` to pin the historical clock at millisecond precision.
Serving metadata and elapsed timings can vary between otherwise equivalent runs.

Mechanized proof artifacts now live alongside the test suite: [`proofs/lean4/pack_determinism.lean`](proofs/lean4/pack_determinism.lean) models the pack-hash determinism invariant, and [`proofs/tla/agent_mail_coordination.tla`](proofs/tla/agent_mail_coordination.tla) models exclusive Agent Mail reservation safety. The proof-check report schema is registered as `ee.proof_check.v1` and is checkable via `ee verify proofs`.

### 5. Explainable Retrieval

Every returned memory answers six questions:

- **Why selected?** Score components per stage.
- **What supports it?** Provenance URI(s).
- **How fresh?** Recency decay term.
- **How reliable?** Confidence, evidence count, harmful-feedback weight.
- **What scores mattered?** Final ranking `score`, `scoreKind`, normalized `relevanceScore`, and raw component breakdown.
- **What would change the decision?** Counterfactual hint when available.

`relevanceScore` is the only cross-source comparison surface. Lexical-only
search min-max normalizes the returned BM25 pool through Frankensearch while
retaining raw BM25 as `lexicalScore`; semantic results identify their raw
`score` as `cosine_similarity`; results from an executed hybrid fusion identify
it as `rrf_fused` even when only one arm contributed; deliberate hybrid
short-circuits retain the native lexical or semantic scale; and reranked results
use `reranked`. Relevance floors, score summaries, calibration intervals, and
context packing all consume the normalized relevance projection rather than
comparing those native scales.

If every slot in an `ee search` page repeats the same user prompt from
different CASS sessions, the last slot can show a reply instead. At least two
of those sessions must contain the same complete reply sharing a query term
with the prompt. A later user turn in the retrieved pool ends the window
for that session, even if the user turn ranks below the reply. The search
can only check the turns it retrieved. Conflicting matches leave the page
unchanged. The reply keeps its score and provenance. Its `metadata.selectionReason` is
`repeated_prompt_reply`, and `why` explains the choice.

On a page of assistant replies, two exact copies from different sessions
can also hide an explanation. If both sessions contain the same earlier
message and it covers an additional query term, search can show it in
the last slot. It marks the message `earlier_session_evidence`. Distinct
versions keep their order.

Request the limit you intend to display. The first five hits of a
longer page can differ from `--limit 5`. A one-hit request keeps the top hit.

Optional reranking has a 20-second inference budget. If it cannot complete,
search preserves the fusion results and reports `rerank_model_unavailable`
with the runtime reason. Reduce `search.rerank_top_k` for expensive documents,
or set `search.rerank = "off"` to skip inference. Cancellation or expiration of
the overall search request still cancels the request.

These projections rank results; they are not probabilities that a result answers
the task. Retrieval metrics report `qualityAssessment: "unknown"` when results
exist and `"empty"` when none survive. `honestQualityScore` is `null`: score size,
result count, and interval coverage do not establish task-level correctness.
Use the returned content, provenance, and evidence to assess usefulness.

### 6. Search Indexes Are Derived Assets

FrankenSQLite + SQLModel hold the source of truth. Frankensearch indexes,
embeddings, graph snapshots, and caches are rebuildable from scratch. If the
index directory is lost, run `ee index rebuild`.

### 7. Graceful Degradation

| If this is missing | These still work |
|---|---|
| Semantic model | Lexical BM25 + FTS5 fallback |
| Graph snapshot | Retrieval without graph boosts |
| `cass` binary | Explicit `ee remember` records |
| Network | Everything (we are local-first) |

Each degradation surfaces in the JSON `degraded` array with a repair command.

### 8. Evidence Before Promotion

A procedural rule with no source session, no feedback events, and no validation stays low-confidence. Promotion to high-confidence requires evidence. Harmful feedback demotes faster than helpful feedback promotes.

### 9. No Silent Memory Mutation

Every promotion, consolidation, replacement, and tombstone produces an audit entry. The steward proposes; it does not silently rewrite procedural memory.

---

## Comparison

| Feature | `ee` | Vector DB (Chroma, Qdrant) | MCP memory server | Plain notes / CLAUDE.md |
|---|:---:|:---:|:---:|:---:|
| Local-first by default | ✅ | varies | varies | ✅ |
| Hybrid lexical + semantic | ✅ | hybrid available (configured/cloud) | partial | ❌ |
| Provenance per fact | ✅ | ❌ | partial | manual |
| Procedural rules with decay | ✅ | ❌ | ❌ | ❌ |
| Anti-patterns + harmful feedback | ✅ | ❌ | ❌ | manual |
| Explainable scores | ✅ | ❌ | partial | n/a |
| Graph analytics (HITS, PageRank, personalized PageRank, proximity, causal paths) | ✅ | ❌ | ❌ | ❌ |
| Deterministic JSON output | ✅ | varies | varies | n/a |
| CASS session corpus import | ✅ | manual ETL | ❌ | manual |
| Works without daemon | ✅ | ❌ | ❌ | ✅ |
| Single-binary install | ✅ | ❌ | ❌ | n/a |
| No Tokio in dependency tree | ✅ | rarely | rarely | n/a |
| Audit log of curation events | ✅ | ❌ | ❌ | git only |
| Backup + side-path restore | ✅ | ❌ | ❌ | git only |

---

## Hard Requirements

Hard constraints. CI fails if any of them break.

- Binary is named `ee`. Single CLI binary.
- Implementation is **Rust 2024**, nightly toolchain.
- Runtime is `/dp/asupersync`. **No Tokio.** Anywhere. Ever.
- Database is `/dp/frankensqlite` through `/dp/sqlmodel_rust`. **No `rusqlite`, no SQLx, no Diesel, no SeaORM.**
- Search is `/dp/frankensearch`. No custom RRF/BM25/vector code.
- Graph is `/dp/franken_networkx`. **No `petgraph`.**
- Procedural-memory concepts come from `/dp/cass_memory_system` (concepts only).
- Every machine-facing command supports stable JSON output.
- Every generated context includes provenance and score explanation.

---

## Installation

### Installation status

| Path | Status | Provenance | Tracking |
|---|---|---|---|
| GitHub release installer | available; latest published tag is v0.20.0 with epoch2-enforcing installers | v0.20.0 publishes epoch2 `.minisig` archive signatures, signed manifest, and signed SLSA provenance JSON (`--require-provenance` supported); historical v0.17.0–v0.19.0 releases carry archive/checksum `.minisig` only | [latest release](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/latest), [signing policy](docs/security/release-signing.md) |
| Homebrew tap | available; formula version 0.20.0 | release-asset sha256 in the tap formula | [`Dicklesworthstone/homebrew-tap`](https://github.com/Dicklesworthstone/homebrew-tap/blob/main/Formula/ee.rb) |
| crates.io | available; package `eidetic-engine` 0.20.0; binary remains `ee` | crates.io checksum | [published versions](https://crates.io/crates/eidetic-engine/versions) |
| Source build | available now | local build only | this README |

When upgrading from a version earlier than 0.15.0, rebuild each workspace's semantic index with
`ee index rebuild --workspace .` and reinstall managed hooks (`ee hook claude-code --install`,
or `ee hook codex --install` for Codex) so legacy unmanaged EE hooks are deduplicated into
`eeManaged` entries while custom user hooks stay intact
([#41](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/41)).

### Release installer

Starting with v0.14.5, the GNU/Linux release builds target glibc 2.28 or
newer on x86-64 and ARM64. Build hosts verify the finished binary's glibc
symbol requirements before packaging. The x86-64 musl archive is available
for systems without glibc.

```bash
f="$(mktemp)"
curl -fsSL https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/download/v0.20.0/install.sh -o "$f"
export EE_VERSION=v0.20.0
if [ -s "$f" ]; then bash "$f" --easy-mode --verify; else echo "Installer download failed - retry in a few minutes" >&2; fi
```

This fetches the pinned `v0.20.0` installer and matching `v0.20.0` binary from
GitHub release assets. With `minisign` on PATH, it checks SHA-256 and pinned
epoch2 signature verification before extraction.

You can also run `EE_VERSION=v0.20.0 bash ./install.sh --easy-mode --verify`
from a reviewed current checkout (add `--require-provenance` to verify signed
SLSA build provenance). The mutable downloads below are an installer-development fallback:

```bash
f="$(mktemp)"
curl -fsSL "https://cdn.jsdelivr.net/gh/Dicklesworthstone/eidetic_engine_cli@main/install.sh" -o "$f" \
  || curl -fsSL "https://raw.githubusercontent.com/Dicklesworthstone/eidetic_engine_cli/main/install.sh" -o "$f"
if [ -s "$f" ]; then bash "$f" --easy-mode --verify; else echo "Installer download failed - retry in a few minutes" >&2; fi
```

Fetched from the jsDelivr CDN mirror first, falling back to `raw.githubusercontent.com`.
Both serve identical bytes; jsDelivr is a separate host with its own limits, so a
GitHub rate-limit or incident does not block the install.

**Do not add a cache-busting query string** (e.g. `?$(date +%s)`). A unique URL
per request defeats the CDN and forces an origin fetch every time, which is the
pattern GitHub's anti-scraping limiter penalises: a real client install failed
with `429: Too Many Requests` on `raw.githubusercontent.com` for exactly this
reason. The plain URL is CDN-cacheable and re-reads pick up a new `main` within
the cache TTL anyway. To force an exact revision instead, pin a commit SHA in
the path (`.../eidetic_engine_cli@<sha>/install.sh`), which is both immutable
and cacheable.

The `[ -s "$f" ]` guard matters: without it a failed download is followed by a
confusing shell error from running a file that was never written (or is empty),
which reads like two unrelated faults instead of one.

The current installer checks the release archive's SHA-256 and its pinned
minisign signature before extraction. It refuses missing verification by
default, drops `ee` into `~/.local/bin`, installs shell
completions, repairs writable zsh/bash startup files (creating the active
shell's file for a fresh home), and runs `ee --version` plus `ee doctor --json`.
The informational agent scan prints setup guidance without changing agent settings. Open a new shell (or source its rc file) afterward.
Re-running the command repairs `PATH` and completions and re-verifies a matching version without downloading or rebuilding it.
Pass `--require-provenance` to also require authenticated SLSA build provenance.
`--allow-unverified` permits only a missing verifier, with a visible warning and
checksum checks. An available verifier still rejects missing or invalid proof.

[Release binaries](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/latest)
cover macOS (`aarch64`, `x86_64`), Linux (`aarch64` and `x86_64` GNU,
with musl where published), and Windows (`x86_64`). On x86_64 Linux the
installer prefers the portable musl build, then automatically retries the
compatible GNU build when that release does not include musl.

#### Windows (PowerShell)

```powershell
$f = Join-Path $env:TEMP 'install-ee.ps1'
Invoke-WebRequest -UseBasicParsing "https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/download/v0.20.0/install.ps1" -OutFile $f
if (Test-Path $f) { & $f -Version "0.20.0" -Verify } else { Write-Error "Installer download failed - retry in a few minutes" }
```

This pins the `v0.20.0` installer and matching binary, enforcing SHA-256 and
epoch2 signature verification with `minisign` on PATH (add `-RequireProvenance`
for signed SLSA provenance, or run `.\install.ps1 -Version "0.20.0" -Verify` from a checkout). Mutable fallback:

```powershell
$f = Join-Path $env:TEMP 'install-ee.ps1'
try {
  Invoke-WebRequest -UseBasicParsing "https://cdn.jsdelivr.net/gh/Dicklesworthstone/eidetic_engine_cli@main/install.ps1" -OutFile $f
} catch {
  Invoke-WebRequest -UseBasicParsing "https://raw.githubusercontent.com/Dicklesworthstone/eidetic_engine_cli/main/install.ps1" -OutFile $f
}
if (Test-Path $f) { & $f -Verify } else { Write-Error "Installer download failed - retry in a few minutes" }
```

Fetched from the jsDelivr CDN mirror first, falling back to `raw.githubusercontent.com`.
Both serve identical bytes; jsDelivr is a separate host with its own limits, so a
GitHub rate-limit or incident does not block the install.

**Do not add a cache-busting query string** (e.g. `?cache=<guid>`). A unique URL
per request defeats the CDN and forces an origin fetch every time, which is the
pattern GitHub's anti-scraping limiter penalises: a real client install failed
with `429: Too Many Requests` on `raw.githubusercontent.com` for exactly this
reason. The plain URL is CDN-cacheable and re-reads pick up a new `main` within
the cache TTL anyway. To force an exact revision instead, pin a commit SHA in
the path (`.../eidetic_engine_cli@<sha>/install.ps1`), which is both immutable
and cacheable.

The `Test-Path` guard matters: without it a failed download is followed by a
second, confusing `is not recognized as the name of a cmdlet` error from running
a file that was never written, which reads like two unrelated faults.

The current checkout script verifies SHA-256 and epoch2 minisign signatures
before extraction and installs `ee.exe` into `%LOCALAPPDATA%\ee\bin`, repairs
your user `PATH`, installs PowerShell completions, and runs the version/doctor self-test.
`-AllowUnverified` permits only a missing verifier, with a visible warning;
checksums remain required and an available verifier still rejects invalid proof.
`-RequireProvenance` or `EE_REQUIRE_PROVENANCE=1` additionally requires signed build provenance.
The Windows installer conformance contract is tracked in
[`tests/CONFORMANCE.md`](tests/CONFORMANCE.md#windows-installer-conformance-installps1).

### Homebrew (macOS / Linux)

```bash
brew install Dicklesworthstone/tap/ee
```

### Cargo

Use nightly Rust and the published lockfile. Version 0.15.1 has a read-only
storage regression affecting native reranking and concurrent writes; install
0.20.0, or any version after 0.15.1, from the registry:

```bash
cargo +nightly install eidetic-engine --version 0.20.0 --locked
```

A `cargo install` build does not run `build.rs` (crates.io excludes it from the
published package), so `ee version` reports a null `gitCommit` for this install
path. The GitHub release binaries carry their commit.

The links above identify published versions; `UPGRADE_LOG.md` records the
dependency changes and qualification results.

### From source

Requires a nightly Rust toolchain. Dependencies resolve from crates.io using
the committed `Cargo.lock`; sibling repositories are no longer required.

```bash
mkdir ee-source
cd ee-source
git clone https://github.com/Dicklesworthstone/eidetic_engine_cli
cd eidetic_engine_cli
cargo build --release --locked
cargo run --release --locked -- --version
```

`install.sh --from-source` and `install.ps1 -FromSource` use the same locked
Cargo build. Their dependency checkout helpers return immediately for this
registry-only manifest. [`franken-stack.lock`](franken-stack.lock) retains the
source revisions used to qualify the upstream package releases.

### Verify

```bash
ee --version
ee doctor --json
ee capabilities --json
```

`ee doctor` reports database health, schema version, index posture, embedding
model posture, `cass` binary detection, workspace identity, mesh posture,
capabilities, and repair actions. Useful focused modes:

```bash
ee doctor --quick --json
ee doctor --robot-triage --json
ee doctor --capabilities --json
ee doctor --gc-plan 30 --json
```

---

## Quick Start

Start read-only: `ee resume` reports the recent session end-state, open
decisions, queued work, provenance/redaction posture, and safe next commands.
If the addressed workspace has no store, it does not initialize one; it can
instead point at a nearby populated store with an executable retarget command.

```bash
# 0. Resume an existing campaign without mutating or initializing the store
ee resume --workspace . --json

# 1. Open a workspace when this is genuinely a new campaign (idempotent)
ee init --workspace .

# 2. Optionally import cass history, then build the derived evidence index
ee import cass --workspace . --limit 50 --json
ee index rebuild --workspace .

# 3. Get context from durable memories for a task
ee pack "what should I know before refactoring the storage layer?" \
  --workspace . --profile thorough --max-tokens 4000 --format markdown

# 4. When you learn something durable, capture it
ee remember --workspace . --level procedural --kind rule \
  --tags rust,testing \
  "Integration tests must hit a real Postgres instance, never a mock. See incident 2025-Q3."

# 5. Preview CASS-backed candidates, then persist and apply a reviewed candidate
ee review session <cass-session-id> --workspace . --propose --dry-run --json
ee review session <cass-session-id> --workspace . --propose --json
ee curate candidates --workspace . --json
ee curate validate <candidate-id> --workspace . --json
ee curate apply <candidate-id> --workspace . --json
ee index rebuild --workspace .

# 6. Search at any time
ee search "release failure clippy" --workspace . --limit 20 --explain --json
```

That is the core loop.

---

## Development & Verification

To run the full verification suite before committing or pushing:

```bash
./scripts/verify.sh
```

This runs all readiness gates in order, stopping at the first failure:

| Stage | Gate |
|---:|---|
| 1 | Forbidden dependency audit |
| 2 | Closure linter |
| 3 | Snapshot proposal guard |
| 4 | Untracked work audit |
| 4.5 | Bridge staleness advisory |
| 4.6 | Plan drift advisory |
| 4.7 | Fuzz target audit |
| 5 | Vision coverage |
| 5.5 | Proof verification |
| 6 | Unit, contract, golden, binary, test, and example targets |
| 6 | Basic E2E |
| 6.06 | Replay lab smoke E2E |
| 6.5 | Overhaul integration (runs by default; `VERIFY_OVERHAUL` is never set — bd-e4ymh) |
| 6.6 | Fake Tailscale harness |
| 6.7 | Fake OIDC happy-path, defect, and deterministic capability/privacy/time matrix harnesses |
| 7 | Advanced E2E |
| 8 | Boundary migration |
| 8.5 | `ee doctor` safety harness |
| 9 | Benchmarks when `--include-bench` is passed |

The runner reports exit code, elapsed time, and artifact directories. In agent
sessions, route heavy Cargo stages through RCH rather than using local fallback.

**There is no hosted CI, by policy and in fact.** GitHub Actions is disabled
repo-wide for this project and is never used for any purpose, including tests,
builds and releases; releases are cut with `dsr` and the local cross-compile
flow instead. This README therefore carries no CI badge: a badge querying the
Actions API would report on a mechanism the project does not run.

`./scripts/verify.sh` is the broadest check available, and an ordinary
`cargo test` works normally — you do not need the RCH lane described above,
which is how heavy Cargo stages are offloaded on the maintainer's machine
rather than a prerequisite for building or testing this crate. What a green
`verify.sh` does *not* mean is that everything the repository defines as a gate
has run: the workflow files hold checks that `verify.sh` does not reproduce,
and with Actions disabled nothing runs them. Treat a green local run as
necessary, not sufficient.

---

## Command Reference

`ee` has core commands and command groups. Run `ee <command> --help` or
`ee <group> --help` for full details.

Current top-level groups:

| Group | Commands |
|---|---|
| Core memory loop | `init`, `remember`, `decide`, `search`, `ask`, `pack`, `why`, `status`, `doctor`, `capabilities`, `check`, `health` |
| Memory lifecycle | `memory`, `rule`, `journal`, `curate`, `review`, `playbook`, `procedure`, `workflow`, `outcome`, `outcome-quarantine` |
| Packing and retrieval | `recall`, `timeline`, `similar`, `lens`, `context-show`, `show`, `link`, `tag`, `history`, `proximity`, `insights`, `subscribe` |
| Graph and structure | `graph`, `causal`, `economy`, `focus`, `learn`, `lab`, `rehearse`, `rationale`, `situation`, `task-frame` |
| Storage and derived assets | `db`, `migrate`, `index`, `model`, `schema`, `backup`, `export`, `artifact`, `config`, `workspace` |
| Diagnostics and release gates | `diag`, `eval`, `perf`, `preflight`, `tripwire`, `verify`, `verification`, `audit`, `claim`, `certificate`, `demo` |
| Agent integration | `agent`, `agent-docs`, `hook`, `mcp`, `support`, `swarm`, `handoff`, `recorder`, `completion` |
| Optional adapters and operations | `daemon`, `job`, `maintenance`, `mesh`, `team`, `share`, `serve`, `install`, `update`, `version`, `introspect`, `plan` |

### Core workflow

| Command | Purpose |
|---|---|
| `ee help [command path]` | Show top-level help or help for nested commands such as `ee help memory show` |
| `ee init [--workspace .]` | Create or open a workspace, run migrations, prepare indexes |
| `ee status [--json]` | DB generation, index generation, degraded capabilities, recent jobs |
| `ee doctor [--json]` | Health checks with repair commands for every failure |
| `ee capabilities [--json]` | Feature, schema, renderer, env-var, and capability posture |
| `ee resume [--sessions N] [--json]` | The read-only "where was I" bundle: last N episodic sessions newest-first (`N` is 1–64; stable `session-*` identity survives interleaved/backfilled rows), public-redacted items and decisions with provenance/redaction posture, bounded revisit/queue lanes with exact totals and `truncated` flags, staleness from a strictly newer same-kind memory sharing a non-control subject tag (`session-*` and open-loop tags never establish identity; `staleCount` deduplicates memory IDs across projections), and nearby populated stores when the addressed store is empty (`ee.resume.v1`) |
| `ee orient "<task>" --fast --json` | Fast read-only session-start bundle: bounded swarm brief, install/path posture, workspace hygiene, and explicit follow-up commands for full doctor/pack surfaces |
| `ee primer [--tokens N] [--refresh] [--json]` | Deterministic, cached workspace charter (~600 tokens): top rules, unresolved warnings, key decisions, load-bearing memories, every line provenance-backed (`ee orient --include-primer` folds it into orientation) |
| `ee export agentsmd [--file AGENTS.md] [--create] [--dry-run]` | Render the primer rules+warnings into a marker-delimited managed block; never edits outside its markers, backs up before mutating, refuses hand-edited blocks without `--force-managed-block` |
| `ee import agentsmd [--apply] [--json]` | Parse rule-like sentences outside the ee markers (soft-wrapped lines rejoined) into curation candidates (trust capped at agent_assertion, `file://<path>#L<n>` or `#L<n>-L<m>` provenance); dry-run by default |
| `ee diag agentsmd-drift [--json]` | Read-only audit of AGENTS.md vs memory: stale export, file-vs-memory contradictions, missing rules (an exported rule's exact line counts as present), suggested commands |
| `ee pack "<task>" [--profile <p>] [--max-tokens N] [--format <fmt>]` | Assemble a task-specific context pack (the canonical headline command; `ee context "<task>"` remains a soft-deprecated compatibility alias) |
| `ee lens list --json` / `ee lens explain <id> --json` | Inspect named task lenses such as `bugfix`, `code-review`, and `release-readiness` before applying them |
| `ee search "<query>" [--limit N] [--explain] [--json]` | Hybrid retrieval over memories, sessions, rules, evidence |
| `ee search --family <family-id> [--memory-scope <scope>] [--strict-scope] [--json]` | Queryless, workspace-scoped retrieval of every recorded attempt-family member, including rejected attempts |
| `ee search "<query>" --all-workspaces [--json]` | Inspection-only fan-out over registered workspaces plus the user-global lane (bounded, per-row `workspaceId` and lane labels); never mutates any store |
| `ee similar <memory-id> [--limit N] [--min-score T] [--explain] [--json]` | Find embedding-native nearest-neighbor memories for a seed memory; degrades to lexical similarity with an explicit degraded note when semantic vectors are unavailable |
| `ee ask "<question>" [--require-confidence T] [--json]` | Direct extractive answer from stored memories, with citations, conflict sides, thresholded abstention, and exit 6 fail-closed mode |
| `ee recall --path <glob>` / `--symbol <name>` / `--diff <ref>` | Fetch memories anchored to a code surface before editing; returns `ee.recall.v1` under the standard response envelope |
| `ee timeline "<topic>" --as-of <RFC3339> --json` | Reconstruct read-only memory state for a topic at a historical timestamp; returns `ee.timeline.v1` under the standard response envelope |
| `ee remember "<text>" --level <l> [--kind <k>] [--tags a,b] [--sentinel <kind>:<target>] [--revive-when <kind>:<target>]` | Capture a durable memory with optional Gate and Revive sentinel predicates; both forms are fully validated before any memory, idempotency, or dry-run write |
| `ee journal append "<text>" [--source hook\|manual] --json` | Append a working-tier observation that can later be distilled; JSONL batches use `ee journal append --stdin --json` |
| `ee journal distill [--dry-run\|--apply] --json` | Turn repeated or surprising journal entries into reviewable curation candidates; dry-run is the safe default |
| `ee journal list` / `ee journal show <entry-id>` | Inspect append-only journal entries, truncation/redaction state, and distillation bookkeeping |
| `ee remember --batch --stdin --json` | Record a JSONL batch of curated memories with independent per-line results and quarantine reporting |
| `ee remember "<text>" --use-daemon --idempotency-key <key> [--field name=value] --json` | Capture through the warm workspace daemon with durable retry identity and optional typed fields |
| `ee remember "<text>" --defer-index --json` | Store a workspace memory and leave its index job queued for a daemon or explicit rebuild; also works with git capture and explicit database paths |
| `ee remember "<text>" --reinforce --json` | Corroborate an existing near-duplicate memory through bounded reinforcement instead of creating a redundant row |
| `ee decide record "<topic>" --chosen <x> --alternative <y> --rationale "<why>" [--revisit-by <RFC3339\|+ND>]` | Record a decision-kind memory with typed fields and fork protection |
| `ee decide list [--about <text>] [--include-superseded] --json` | Review current decision heads or full supersede history before proposing architecture changes |
| `ee decide revisit [--warning-days N] --json` | Find decisions whose revisit horizon is due or near due |
| `ee outcome <id> --signal helpful\|harmful [--reason "<reason>"]` | Record feedback, updating utility/confidence |
| `ee outcome --batch --stdin --json` | Record a JSONL batch of outcome events with independent quarantine and rate-limit handling per line |
| `ee outcome --pack <pack-id> --item <n> --signal helpful\|harmful --json` | Grade a specific persisted pack item without manually copying its memory id |
| `ee outcome trace <memory-id> --json` | Read the feedback events, posterior updates, and trust transitions that affected a memory |
| `ee audit timeline --target <id> --json` | Inspect the audit rows for a memory, pack, candidate, or other target id in one bounded call |
| `ee why <memory-id\|rule-id> [--json]` | Explain a memory or native rule using its own identity, scores, lifecycle, provenance, and recorded selection |
| `ee why-not <entity-id> --task "<task>" [--as-of <RFC3339>] [--relevance-floor <N>] [--json]` | [Explain a pack decision](docs/agent-ux/dueling-wizards/why-not.md) for a memory, rule or evidence span. Match the pack's time, budget and cutoff to replay the selection. |
| `ee pack build --query-file task.eeq.json --max-tokens N --format toon` | Build a pack from an explicit EQL query document |
| `ee pack replay <pack-id> --json` | Inspect the persisted, redaction-safe selection ledger for a historical pack |
| `ee pack diff <old-pack-id> <new-pack-id> --json` | Compare two persisted pack ledgers and explain selection, freshness, redaction, or derived-asset changes |
| `ee support bundle --out <dir> --json` | Create a redacted diagnostic bundle, including pack replay and swarm-brief summaries without raw query, mail body, memory, or full file-listing content |
| `ee preflight check --cmd "<shell command>" --json` | Retrieve advisory risk, failure, and anti-pattern memory for a command; never block execution |
| `ee verify proofs --json` | Check committed Lean4 and TLA+ proof artifacts |

### Persisted recorder associations

Connect a recorded run to an existing context pack, preflight run, accepted
outcome (`fb_` ID), tripwire, or task episode in the selected workspace:

```bash
ee recorder link add <run-id> --type context_pack --artifact-id <pack-id> --json
ee recorder links list --run-id <run-id> --limit 100 --json
ee recorder links list --type context_pack --artifact-id <pack-id> --json
```

Each new association and its audit commit together. Repeating the same request
returns the original receipt with `replayed: true`; conflicting metadata is
rejected. Optional `--metadata` accepts JSON and is redacted before storage.
`--dry-run` produces a deterministic preview without opening or migrating a
store, so it does not confirm that the target exists. Persisted writes validate
both identities and workspace ownership. Associations preserve recorder event
chains and survive authenticated backup, restore, and workspace shard migration.

### Explicit code-anchor freshness maintenance

Preview a bounded page, then apply the same inspection to persist conservative
anchor downgrades and their audit records:

```bash
ee job run freshness_sweep --workspace . --item-limit 500 --dry-run --json
ee job run freshness_sweep --workspace . --item-limit 500 --json
ee job run freshness_sweep --workspace . --item-limit 500 --after-memory <nextAfter> --json
```

The `ee.steward.freshness_sweep.v1` job details include transitions, skipped
memories, `nextAfter`, and `complete`. Continue with `nextAfter` until it is null;
skipped rows still require inspection even when no further page remains.
`ee maintenance run --job freshness_sweep` exposes the same operation. The page
limit is 1–10,000 memories, with a default of 500 and a cooperative 30-second
budget. Git subprocesses and source reads have independent time and byte caps.

The sweep checks canonical path anchors, including attachments absent from the
memory body, without relying on a rebuilt reverse index. Only an anchor's own
recorded Git capture can establish a content change; missing baselines,
unresolved moves, oversized sources, and failed inspections remain `suspect`.
Confirmed changes or deletions become `stale`. A page commits atomically or
rolls back on cancellation or failure. Applied changes advance the workspace's
source generation and queue one index update per changed memory in that same
transaction. The report exposes `queuedIndexJobCount`; publish pending updates
with `ee job run index_coalesce --workspace . --json`. It preserves capture timestamps and
never promotes an anchor back to current. Symbol resolution and human
revalidation remain separate, and the sweep is explicitly invoked rather than
automatically scheduled.

### Deferred index publication for individual memories

Use `--defer-index` when a capture should commit its source memory and durable
index job without publishing the search index during that write:

```bash
ee remember "Release verification needs the retained evidence bundle." \
  --workspace . --tags release --defer-index --json
ee remember --from-commit HEAD --apply --workspace . --defer-index --json
ee index rebuild --workspace .
```

The response's `data.index_status` reflects the durable index state. `queued`
means the memory is stored and its index work is still pending; a concurrent
worker may finish it before the response is rendered. A running daemon can
drain the queue, or `ee index rebuild` can publish it explicitly. Include the
same `--database <path>` on the rebuild when capturing into a selected database.
Search visibility can lag until publication: automatic read repair only handles
small bounded backlogs and does not guarantee that the next query publishes
all queued work.

Remember-time curation remains enabled and uses deterministic tag-overlap
neighbors while publication is deferred. It skips the search-neighbor probe
because that probe can otherwise publish the index as a side effect. Without
`--defer-index`, individual captures keep their existing publication behavior.
Dry runs still write nothing, and git capture still requires `--apply` to persist.
The flag conflicts with `--global`, `--reinforce`, `--batch`, and `--stdin`;
JSONL batches already defer individual jobs and publish once at the end.

Retry a capture with the same `--idempotency-key` and unchanged payload after
an interruption. The retry returns the original memory ID and can finish the
original index job without repeating the memory write or creation audit. Its
`data.indexStatus` reports `indexed` only when the durable jobs are complete
and the published generation matches the source; an active publisher leaves
it `queued`, and failed publication reports `failed`. `--dry-run` leaves the
job untouched and reports `not_applicable`; `--defer-index` continues to defer
publication. A conflicting payload under the same key is rejected.

### Optional explanation budgets

Set `runtime.explanation_budget_ms` to bound optional detail in `ee why` and
Pack DNA (`ee pack --explain` / `ee context --explain`). The default is disabled;
`0` also disables the cap. For example:

```bash
ee config set runtime.explanation_budget_ms 20 --workspace .
EE_EXPLANATION_BUDGET_MS=20 ee pack "investigate the retry policy" --explain --json
EE_EXPLANATION_BUDGET_MS=0 ee why <memory-id> --json
```

The gate runs before optional queries and graph work. Primary pack selection
and required `why` findings remain available. Omitted components appear in
`degraded[]`, with an uncapped replay command retaining the request's store and
scope, or an instruction to repeat the original request when its full options
cannot be represented by a simple CLI replay. Invalid environment overrides
produce an advisory on explanation surfaces instead of blocking normal search.

This is a cooperative admission budget: an operation already running can finish
after the limit. Enabled caps can omit different optional details as timing
changes. If Pack DNA is omitted, the delivered pack text and its content hash
change together. Leave the cap disabled when identical optional detail matters.

### Agent integration

| Command | Purpose |
|---|---|
| `ee hook claude-code --print\|--install\|--undo --json` | Preview, install, or undo managed Claude Code recall hooks; report schema `ee.hook.harness_install.v2` |
| `ee hook codex --print\|--install\|--undo --json` | Preview, install, or undo managed Codex recall hooks; unsupported targets report capability gaps instead of mutating settings |

`ee hook status --json` reports per-event managed, legacy unmanaged, total,
and extra EE command counts in `data.installAudit.findings[].hookCounts`.
`duplicateEventCount` counts affected events; `duplicateHookCount` counts
extra commands. Counts are `null` when settings cannot be inspected.

If `--install` reports a malformed event, check every group under that
event, including older managed entries. Each group needs a `hooks` array
and each command hook needs a string `command`. Claude Code upgrades also
check the old `PostToolUse` event before moving failure logging to
`PostToolUseFailure`. A shape error leaves settings, backup and undo receipt
unchanged. Use `--print --json` to inspect the plan before retrying.

### JSON output and exit codes

Machine readers should inspect the JSON contract before trusting a result:

```jsonc
{
  "schema": "ee.response.v2",
  "success": true,
  "data": {},
  "degraded": []
}
{
  "schema": "ee.error.v2",
  "error": {
    "code": "migration_required",
    "message": "Database schema migration is required.",
    "severity": "high",
    "repair": "ee migrate run --workspace .",
    "details": {
      "recovery": [
        {
          "priority": 0,
          "kind": "migration",
          "rationale": "Apply pending local schema migrations.",
          "riskClass": "mutating_local_repair",
          "requiresHumanApproval": false,
          "mutatesExternalState": false,
          "mutatesTrackerState": false,
          "privacyClass": "bounded_command_no_raw_state",
          "command": "ee migrate run --workspace ."
        }
      ]
    }
  }
}
```

| Check | What to read |
|---|---|
| Envelope | `schema` and `success` |
| Exit status | `0` clean, `6` degraded-required, `7` policy denied, `8` migration required |
| Degradations | `degraded[]` for issues that affected this response |
| Recoveries | `error.details.recovery[]`, which is structured for agents |
| Posture | `ee status --json` uses `data.posture.overall`; `ee doctor --json` returns a doctor-specific posture view |
| Provenance | `provenance[]`, `evidence_spans[]`, and `trustClass` on memory and pack items |
| Typed fields | `data.memory.typedFields` on memory show, `typedFields`/`metadata.typed_field.*` on search-derived memory results when present |
| Pack identity | `data.pack.hash` for batch packs; `packHash` on stream trailer frames |
| Graph explanation | `data.pack.packDna` when `ee pack --explain --json` is used |
| Feature gaps | `ee capabilities --json` at `data.unimplemented[]`, not command `degraded[]` |
| Output budget | `meta.tokensEstimated` is stamped whenever `--max-output-tokens` / `EE_MAX_OUTPUT_TOKENS` governs the response; never above the ceiling unless the response failed closed with `output_budget_unsatisfiable` |
| Truncation + resume | `output_truncated_budget` in `degraded[]` carries `details.droppedCount` and `details.continuationCursor`; resume with `--cursor <token>` — a rejected cursor (`cursor_invalid` / `cursor_stale`) is an EMPTY page, never a restart. See [`docs/agent-ux/output-budgets.md`](docs/agent-ux/output-budgets.md) |
| Streams | `ee.pack.stream.v1` NDJSON frames: `header`, `item`, terminal `trailer`, `error`, or `cancelled` |

Severity vocabulary:

| Order | Values |
|---|---|
| Low to high | `info` < `low` < `warning` < `medium` < `high` < `critical` |

Status and doctor posture are separate contracts:

| Command | Field | Values |
|---|---|---|
| `ee status --json` | `data.posture.overall` | `ok`, `degraded_recoverable`, `degraded_required`, `blocked`, `unimplemented`, `initializing` |
| `ee doctor --json` | `data.posture` | `ready`, `degraded`, `needs_attention` |

Exit code vocabulary:

| Code | Meaning |
|---:|---|
| `0` | success |
| `1` | usage error |
| `2` | configuration error |
| `3` | storage error |
| `4` | search/index error |
| `5` | import error |
| `6` | degraded-required |
| `7` | policy denied |
| `8` | migration required |
| `9` | evaluation completed and found regressions |
| `10` | workspace store missing (the addressed workspace has no initialized store) |
| `130` | operation was cancelled by the caller, deadline, or runtime budget (the 128 + SIGINT convention) |

Common red flags:

| Signal | First response |
|---|---|
| `data.posture.overall = "blocked"` | Run `ee doctor --json` and follow the failing check repair |
| `data.posture.overall = "degraded_required"` | Read `degraded[]` and `error.details.recovery[]` |
| `search_index_stale` | `ee index rebuild --workspace .` |
| `embed_model_unavailable` | Continue lexical fallback, inspect bundled-model cache/download posture, or run `ee index reembed --workspace .` |
| `graph_snapshot_stale` | Continue retrieval, then refresh graph snapshots when graph scores matter |
| `pack_budget_too_small` | Raise `--max-tokens` or switch to `--profile compact` |
| `output_budget_unsatisfiable` | Raise `--max-output-tokens` or narrow the `--fields` preset; the page failed closed rather than lie |
| `cursor_stale` | A write advanced the DB generation mid-pagination; re-run without `--cursor` for a fresh sequence |
| `data.workspace.diagnostics[].severity = "warning"` | Workspace selection conflict; use `ee workspace list`, then pass an explicit workspace or alias |
| exit `7` | An `ee` operation refused its own requested mutation; inspect that command's error details. Advisory `ee preflight check` never emits this status and never has an approval or allowlist path. |
| exit `8` | Run `ee migrate run --workspace . --json` |

### Context pack controls

`ee pack` and `ee pack build` expose three layers of control:

| Layer | Flags | Use |
|---|---|---|
| Retrieval profile | `--profile compact\|balanced\|grounding\|orientation\|thorough\|submodular` | Choose the memory mix and graph bias |
| Task lens | `--lens <id>`, `--no-lens`; inspect with `ee lens list --json` and `ee lens explain <id> --json` | Apply a named, hash-stable policy overlay for common tasks such as bugfix, code-review, release-readiness, dependency-update, schema-contract, performance-investigation, or coordination-handoff |
| Output profile | `--pack-profile lean\|standard\|verbose` | Trim or expand JSON metadata |
| Resource profile | `--resource-profile lean\|standard\|swarm_heavy` | Pick pack assembly SLO posture |
| Retrieval source | `--source-mode lexical_only\|semantic_only\|hybrid`, `--strict-source-mode` | Force lexical-only, semantic-only, or hybrid retrieval before packing; strict mode fails instead of falling back |
| Retrieval speed | `--speed instant\|default\|quality` | Instant uses lexical retrieval without loading embedding or reranking models; default and quality allow semantic retrieval |
| Warm retrieval | `--use-daemon`, `--daemon-socket <path>` | Reuse the workspace daemon's loaded search model, with local pack assembly and persistence; `--no-global` also works on the daemon and excludes the user-global store. Fall back to in-process retrieval when the daemon is unavailable or cannot serve the request, including older daemons that do not support this exclusion |
| Size | `--max-tokens N`, `--candidate-pool N` | Bound prompt budget and candidate pool |
| Output format | `--format markdown\|json\|toon`, `--stream --json` | Token-tight prompt text (markdown), parser output (json), stable-field structured output (toon — not smaller than json for packs), or NDJSON frames |
| JSON diet | `--no-rendered-text`, `--no-skipped`, `--no-meta`, `--no-pack-dna` | Suppress bulky sections for structured consumers |
| Persistence | `--read-only`, `--no-persist` | Assemble prompt context without writing pack records, audit rows, or L2 cache entries |
| Coordination | `--coordination-snapshot <path>`, `--coordination-stale-after-ms N` | Embed a redacted coordination snapshot |
| Code-change hints | `--changed-symbol <selector>`, `--changed-symbols-from-git` | Bias toward memories linked to changed symbols; `ee pack "<task>"` only, not `--query-file` or `ee pack build` |
| Time windows | `--as-of <RFC3339>`, `--include-expired`, `--include-future`, `--include-stale`, `--include-tombstoned` | Inspect validity-window behavior |
| Trust lane | `--memory-scope self\|team\|global\|workspace\|verified\|swarm`, `--strict-scope` | Bound which trust lane can contribute. On `ee pack`/`pack build` an explicit value overrides any task-lens scope overlay; omitted keeps lens-then-`swarm` behavior. `self`/`swarm` are agent scopes; `team` covers explicit local-origin ownership plus receiver-derived member projections (no `trust.team_members` nickname compatibility) |
| Privacy | `--redaction none\|minimal\|standard\|strict\|paranoid` | Tune output redaction where the command allows it |

`--speed instant` also applies to `ee search` and `ee diag search`. It skips
interactive index repair, leaving queued indexing work for an indexing task.
Search can still retrieve fresh content through its bounded, complete source
snapshot when the published index is behind. Instant with the default hybrid
source reports the original requested source and `sourceModeApplied` as
`lexical_only`; this intentional speed choice is not a source-mode fallback.
Instant combined with `semantic_only`, or with strict hybrid retrieval, is a
usage error. Choose `default` or `quality` for those source contracts.

Examples:

```bash
ee pack "debug release failure" \
  --workspace . \
  --lens bugfix \
  --profile thorough \
  --pack-profile verbose \
  --resource-profile swarm_heavy \
  --max-tokens 8000 \
  --explain \
  --json

ee pack "small hook context" \
  --workspace . \
  --profile compact \
  --pack-profile lean \
  --max-tokens 1200 \
  --format toon

ee pack "large agent handoff" \
  --workspace . \
  --stream \
  --format jsonl
```

Task-lens runs persist the lens id, version, and stable lens hash in the pack
replay ledger. Use `ee pack replay <pack-id> --json` to audit which lens shaped
a historical pack, and rerun with `--no-lens` when you need an un-lensed
comparison.

When `[pack] adaptive_budget = true`, omitted `--max-tokens` lets `ee` compute
a budget from retrieval entropy, graph fanout, and task keywords. Passing
`--max-tokens N` pins the budget for prompt caches, eval fixtures, CI gates, or
multi-pack composition.

When `[pack] memory_tier_admission = true`, `ee pack` treats hot/warm/cold
memory tiers as advisory candidate signals. Hot and warm candidates can receive
small deterministic ranking boosts, but cold items are not filtered; explicit
query matches and safety/failure evidence remain eligible for the pack.

### Graph-derived insights

Graph views show relationships between memories for navigation, packing,
curation, and triage; they do not replace provenance from the memory records
themselves.

| Command | Purpose |
|---|---|
| `ee insights --json` | Bundle graph-derived findings such as top memories, bridges, contradiction clusters, proximity hotspots, load-bearing memories, HITS hubs/authorities, and skyline posture |
| `ee insights --section <name> --json` | Return one deterministic section when a full bundle is too broad |
| `ee pack "<task>" --explain --json` | Include a Pack DNA block that explains pack composition with dominators, communities, ego subgraphs, and PPR neighbors when available |
| `ee why <memory-id> --causal-explain --json` | Add a causalExplanation block with causal ancestry and min-cost path evidence |
| `ee insights --section causalBottlenecks --json` | Inspect causal bottleneck findings across failure-oriented causal evidence |
| `ee health --robot-insights --json` | Surface structural health through k-truss and contradiction-cluster summaries |
| `ee health scorecard --json` | Summarize memory-store health across coverage, freshness, trust, redundancy, and graph structure with trend and top actions |
| `ee insights --section knowledgeSkyline --json` | Summarize portfolio-level memory posture across onion layers, communities, trust, age, and graph support |

Worked example: inspect bridge memories before curation.

```bash
ee insights --section bridges --workspace . --json \
  | jq '.data.sections[] | select(.name == "bridges") | .items[0]'
```

```json
{
  "memoryId": "mem_release_policy",
  "articulationPoint": true,
  "nextCommands": ["ee why mem_release_policy --workspace . --json"]
}
```

Worked example: debug a surprising context pack.

```bash
ee pack "prepare release" --workspace . --explain --json \
  | jq '.data.pack.packDna'
```

```json
{
  "schema": "ee.context.pack_dna.v1",
  "voronoiDominator": {"memoryId": "mem_release_policy"},
  "pprNeighbors": [{"memoryId": "mem_rch_remote_required", "rank": 1}]
}
```

Worked example: inspect tightly connected memory pairs before editing related
records. Use `proximityHotspots` to find ranked pairs worth reviewing, then use
`ee proximity` for the pairwise min-cut explanation.

```bash
ee insights --section proximityHotspots --workspace . --json \
  | jq '.data.sections[] | select(.name == "proximityHotspots") | .items[0]'
```

```json
{
  "schema": "ee.proximity.v1",
  "interpretation": "strong",
  "treePath": ["mem_release_policy", "mem_rch_remote_required"]
}
```

```bash
ee proximity mem_release_policy mem_rch_remote_required --workspace . --json
```

Start with [`docs/agent-ux/insights-onboarding.md`](docs/agent-ux/insights-onboarding.md)
for the agent workflow, [`docs/configuration/graph.md`](docs/configuration/graph.md)
for graph feature flags and thresholds, and
[`docs/architecture/graph-snapshots.md`](docs/architecture/graph-snapshots.md)
for snapshot lifecycle rules.

### Pack replay evidence

Save `data.ledgerPackId` from `ee pack --json` or its context alias. Calls with
the same `data.pack.hash` can commit different records. JSONL includes the ID
in its header and streams in the successful trailer (`packId` identifies the
stream). Read-only calls, cache-only hits, failed writes and minimal output omit it.

Run `ee pack replay <pack-id> --json` in the same workspace. Replay checks ledger
hash, shape, invariants and record bindings, then applies current redaction policy.
Missing or untrusted ledgers yield empty selections without a fallback to item rows.
Run `ee pack` again for live retrieval against current data, indexes, graphs and trust.

Use `ee pack diff <old-pack-id> <new-pack-id> --json` when a later pack changed
and you need to separate selection, freshness, redaction, trust, or derived-asset
causes. Freshness states and degradation codes identify evidence that was
changed, missing, stale, or unavailable at replay time; treat those as repair or
revalidation signals instead of silently dropping the memory from the story.

For bug reports and handoffs, attach
`ee support bundle --out <dir> --json`. The bundle includes
`pack_replay_summary.json`, which keeps pack IDs, pack hashes, ledger hashes,
freshness counts, degradation codes, redaction classes, and derived-asset
metadata, plus a compact attestation status and bundle hash for every summarized
pack. It hashes query and actor text, nulls record metadata that was not
integrity-verified, reports truncation explicitly, and omits raw memory content,
`why` text, provenance text, and full ledger payloads.

Bundles also include `swarm_brief_summary.json`, a compact coordination posture
snapshot for support and handoff triage. It keeps source statuses, ready/blocked
work counts, active-conflict counts, resource-pressure posture, degraded codes,
top recommendation IDs, and hashes/provenance for the underlying brief. It
omits raw Agent Mail bodies, raw query text, raw provenance text, and full file
listings. Treat it as diagnostic context. Before claiming work or coordinating
edits, run a fresh `ee swarm brief`.

Bundles and handoff capsules also carry
`environment_attestation_summary.json`, a redaction-safe source-authority
projection. It separates RCH proof admission from source-test verdicts, keeps
verdicts, degraded codes, recovery-action posture, first-failure diagnosis, and
hashed evidence references, and omits raw mail bodies, source snippets, command
argv, and host-private absolute paths. Treat embedded attestation summaries as
handoff context only; rerun
`ee diag environment-attestation --workspace . --include-rch --json` before
claiming, closing, or relying on proof posture.

### Swarm brief workflow

`ee swarm brief` is the read-only coordination preflight for crowded repos. Run
it before claiming a bead, after large dirty-state or reservation changes, and
before using handoff or support-bundle evidence as the basis for new work.

Start with a summary view when a routine agent preflight needs compact,
budget-friendly output. The `--fields` flag may appear before the command or
after `swarm brief`:

```bash
ee swarm brief --fields summary --workspace . --json
```

To fold a captured Agent Mail snapshot into the brief instead of probing the
live mailbox, pass its path. This is the form to use when reproducing another
agent's coordination view, or when the mailbox is unavailable and you still
need a deterministic brief:

```bash
ee swarm brief --workspace . --agent-mail-snapshot <snapshot.json> --json
```

When the flag is omitted, `<workspace>/.ee/agent-mail-snapshot.json` is read if
it exists; `ee handoff` uses the same default.

If either summary form (`ee swarm brief --fields summary ...` or
`ee --fields summary swarm brief ...`) returns an `ee.error.v2` usage failure
such as `usage_unknown_field`, and `error.details.presetsAvailable` still lists
`summary`, treat the installed binary as stale relative to the current
source/docs contract. For read-only inspection, fall back to
`ee swarm brief --workspace . --json`. That fallback does not authorize Beads
mutation: claim work only after the work-packet claim gate succeeds, and
coordinate for an approved RCH/release-path rebuild if compact field projection
is required.

Use the complete output when a harness needs every source array, including
file-surface risks and resource-pressure hints. This output is intentionally
larger; keep it behind an explicit `--fields full` in agent loops:

```bash
ee swarm brief --fields full --workspace . --include-rch --json
```

Require selected live coordination sources when degraded output is unacceptable:

```bash
ee swarm brief --workspace . --sources git,beads,bv,agent-mail --require-sources --json
```

If live Agent Mail is unavailable, provide a redacted snapshot instead of raw
mail bodies. When no snapshot is configured, `ee swarm brief` also does a tiny
bounded probe of `127.0.0.1:8765/health`; a reachable probe means Agent Mail
looks live, but `ee` still needs an explicit redacted snapshot for deterministic
briefs.

```bash
SNAPSHOT_PATH=/private/tmp/ee-agent-mail-snapshot.json
scripts/agent_mail_snapshot.sh \
  --project "$PWD" \
  --agent "$AGENT_NAME" \
  --output "$SNAPSHOT_PATH"

ee swarm brief --workspace . --agent-mail-snapshot "$SNAPSHOT_PATH" --json
```

Use a canonical, non-symlink snapshot path. On macOS, `/tmp` is normally a
symlink to `/private/tmp`, and `ee swarm brief --agent-mail-snapshot /tmp/...`
refuses the file before reading it. `scripts/swarm_coordination_health.sh`
emits health evidence only; it is not a full reservation, roster, inbox, or
thread snapshot.

When the claim gate stops on missing Agent Mail evidence, bridge it with a
snapshot before mutating Beads:

```bash
CANDIDATE=bd-example.1
ee swarm work-packet --workspace . --include-rch \
  --claim-gate --candidate "$CANDIDATE" --json \
  | jq '.data | {schema, verdict, safeToClaim, agentMailStatus: .sourceAuthority.agentMailStatus, unsafeReasons, degradedCodes}'

scripts/agent_mail_snapshot.sh \
  --project "$PWD" \
  --agent "$AGENT_NAME" \
  --output "$SNAPSHOT_PATH"

ee swarm work-packet --workspace . --include-rch \
  --agent-mail-snapshot "$SNAPSHOT_PATH" \
  --claim-gate --candidate "$CANDIDATE" --json \
  | jq '.data | {schema, verdict, safeToClaim, agentMailStatus: .sourceAuthority.agentMailStatus, unsafeReasons, degradedCodes}'
```

The first response is `ee.swarm.work_packet.claim_gate.v1`; if it reports
`agent_mail_unavailable`, `safeToClaim=false`, or
`sourceAuthority.agentMailStatus` as `unavailable`, `skipped`, or
`degraded_read_only`, do not claim. The retry is still read-only: a fresh
snapshot may change `agentMailStatus` to `fresh` and make reservation and inbox
evidence authoritative, but it does not authorize Beads mutation by itself.
Keep coordinating through Agent Mail when `unsafeReasons` still name an active
reservation, tracker stale state, a BV/Beads disagreement, or an RCH blocker.

Useful JSON checks:

```bash
ee --fields summary swarm brief --workspace . --json \
  | jq '.data.topRecommendations[] | select(.kind == "safe_surface_candidate") | {id,severity,confidence,reasonCodes,suggestedCommands}'

ee --fields full swarm brief --workspace . --json \
  | jq '.data.beads.blocked[] | {id,title,priority,sourceBucket}'

ee --fields full swarm brief --workspace . --json \
  | jq '.data.fileSurfaceRisks[] | select((.riskFactors // []) | any(. == "active_exclusive_reservation" or contains("reservation_overlap"))) | {pathPattern,severity,score,riskFactors}'

ee swarm brief --workspace . --json \
  | jq '.data.degraded[] | {source,code,severity,repair}'

ee --fields full swarm brief --workspace . --include-rch --json \
  | jq '.data.recommendations[] | select(.id == "rec.resource_pressure.use_rch_for_cargo") | .suggestedCommands[]'

ee --fields full swarm brief --workspace . --json \
  | jq '.data.recommendations[] | select(.id == "rec.work_selection.no_ready_beads") | {reasonCodes,suggestedCommands}'
```

Operator workflow for crowded repos:

1. Run `ee swarm brief --workspace . --json`.
2. Inspect recommendations, blocked beads, degraded sources, and file-surface risks.
3. Choose a candidate from the fail-closed Beads queue first:
   ```bash
   scripts/br_retry.sh actionable --json
   ```
   The wrapper reports open, unassigned, non-epic rows after retrying
   transient Beads JSONL read races. Treat `[]` as no safe claimable leaf.
   The full broad inspection command
   `br ready --limit 0 --json --no-auto-import --no-auto-flush --allow-stale`
   is still useful, and
   `bv --robot-triage` is still useful for ranking, but BV claim commands are
   advisory until the candidate also appears in the actionable queue and
   passes the read-only claim gate.
4. Run the read-only claim gate before any mutation:
   ```bash
   ee swarm work-packet --workspace . --include-rch --claim-gate --candidate <id> --json
   ```
   If the installed `ee` rejects `--claim-gate` or `--candidate` as an
   unexpected argument, treat that binary as stale relative to the current
   source/docs contract. Stop at inspection, coordinate for an approved
   RCH/release-path rebuild, run no BV claim command, and do not use local
   Cargo install as a workaround.
   When the gate, support-bundle summary, or handoff evidence disagrees about
   source authority, run the read-only environment attestation for the
   per-source explanation:
   ```bash
   ee diag environment-attestation --workspace . --include-rch --json
   ```
   See [`docs/environment_attestation.md`](docs/environment_attestation.md) for
   `sourceAuthority`, verdict, severity, and recovery-action interpretation.
5. Reserve edit surfaces through Agent Mail and mark the bead with
   `br update <id> --status in_progress --json` only when the gate reports
   `safeToClaim=true`, `verdict=safe_to_claim`,
   `selectedCandidate.ownership=unassigned`,
   `selectedCandidate.editScope.state=known` with nonempty paths, and a
   structured `claimCommandAction` for that candidate. Self-owned work reports
   `continue_owned_work` and deliberately emits no second claim.
   If the only blocker is missing Agent Mail evidence, generate a redacted
   `ee.agent_mail.snapshot.v1` file and retry the same claim-gate command with
   `--agent-mail-snapshot` before deciding. A snapshot is read-only evidence,
   not authorization; remaining `unsafeReasons` still require coordination.
   The RCH authority fields are intentionally separate:
   `sourceAuthority.rchRemoteOnlyRequired=true` requires
   `sourceAuthority.rchSafeToLaunchCargoVerification=true`. Harnesses fail
   closed when remote-only verification is required and the positive RCH proof
   is missing or false; a green local compile posture is not enough to claim
   Rust work.
   The reference consumer output schema is
   `docs/schemas/ee.agent.work_packet_gate_decision.v1.json`.
6. Use RCH for Cargo verification, especially when the brief reports `rec.resource_pressure.use_rch_for_cargo`.
7. Rerun the brief after large edits, after reservation changes, and before handoff.

The brief sits beside the existing tools. The `scripts/br_retry.sh actionable --json`
command is the safe claim queue for open, unassigned, non-epic leaves. Raw
`br ready --limit 0 --json --no-auto-import --no-auto-flush --allow-stale`
remains the complete broad source of ready-work records and can include parent
epics or rows that should not be claimed without cross-checking.
`bv --robot-triage` remains the graph-aware ranking engine. The
`ee swarm work-packet --claim-gate --json` command is the claim-safety gate
that must agree before an agent uses a BV copy-paste claim command or mutates
Beads in a shared checkout. Agent Mail remains the authority for reservations
and coordination messages. Handoff capsules and support bundles carry
diagnostic snapshots such as `swarm_brief_summary.json` and
`environment_attestation_summary.json`, but a live brief, live attestation when
source authority is disputed, and claim gate are still the preflight before new
claims. Profile reports and performance forensics diagnose host behavior in
detail; the brief only carries enough posture to steer choices such as routing
Cargo through RCH.

Raw `bv --robot-*` probes are liveness-sensitive. Run them only with an
explicit external timeout, or route work selection through `ee swarm brief` /
`ee swarm work-packet`, which converts timeout or no-output cases into
`bv_command_timeout` / `bv_no_output` degradations. Those degradations make
BV ranking advisory only: continue from bounded stale-safe Beads evidence such
as `br ready --limit 0 --json --no-auto-import --no-auto-flush --allow-stale`,
cross-check with
`scripts/br_retry.sh actionable --json`, and do not use a BV claim command
unless the same candidate is present in the actionable queue and the claim gate
later reports `safeToClaim=true` with a structured `claimCommandAction`.

The command never claims work, never reserves files, never releases files,
never sends mail, never runs builds, never edits files, never mutates Beads,
never mutates the EE store, never mutates git, and never schedules agents.

Privacy is intentionally conservative. The redaction status
`paths_counts_subjects_only_no_content` means the brief and support-bundle
summary keep paths, counts, source statuses, subject-like metadata, hashes, and
recommendation identifiers while omitting raw mail bodies, raw query text, raw
memory content, raw provenance text, environment dumps, and full file listings.
Attach `swarm_brief_summary.json` in support bundles and handoffs when you need
coordination posture without leaking content; attach fresh live output only when
the recipient is allowed to see the underlying repo and coordination metadata.

### Workspace hygiene and commit readiness

`ee workspace hygiene` is a read-only dirty-checkout classifier for agents and
pre-commit hooks.

| Bucket | Meaning |
|---|---|
| `stage_candidate` | Regular source, tests, and docs after content review |
| `do_not_commit` | Generated files, scratch files, local-machine state, or secret risk |
| `needs_human_review` | Large diffs, dependency changes, infrastructure changes, or schema migrations |
| `ignore_for_now` | Known transient state, such as logs or peer-owned churn |

| Kind | Examples |
|---|---|
| `source`, `test`, `docs` | Normal tracked code surfaces |
| `beads_metadata` | Beads state and workflow files |
| `generated`, `scratch`, `local_machine` | Build output, temp logs, editor config, local env |
| `secret_risk` | API keys, private keys, `.env` files, cloud credentials, tokens |
| `binary`, `unknown` | Large binaries or paths without a known class |

Useful checks:

```bash
ee workspace hygiene --workspace . --json \
  | jq '.data.pathClassifications | group_by(.bucket) | map({bucket: .[0].bucket, count: length})'

ee workspace hygiene --workspace . --mode precommit --strict-advisory --json

scripts/commit-hygiene-classifier.sh --strict --json
```

The report can include Agent Mail reservations and Beads links, so an agent can
see whether a path is risky because of content, ownership, or current work
coordination.

Use the commit-hygiene classifier after staging and before source commits in
crowded checkouts. A `mixed_full_tracker_export_churn` verdict means split the
source/docs/test commit from the tracker-only `.beads/issues.jsonl` sync; an
intentional mixed commit needs the classifier JSON pasted into the Beads or
Agent Mail handoff.

### Handoff and resume

Use a handoff capsule when another agent or another machine should resume a
mid-task state.

| Command | Purpose |
|---|---|
| `ee handoff preview --workspace . --json` | Show what `create` would capture, without writing a capsule |
| `ee handoff create --workspace . --out <capsule.json> --json` | Write a signed capsule |
| `ee handoff inspect <capsule.json> --workspace . --json` | Validate a capsule and show its contents |
| `ee handoff resume <capsule.json> --workspace . --json` | Verify a capsule and render the context the next agent resumes from |
| `ee handoff rotate-key --capsule <capsule.json> --workspace . --json` | Re-sign after suspected exposure |

Capsules carry bead context, recent commits, Agent Mail reservation evidence,
last pack ID, posture, next steps, redaction summary, and content hashes. They
are HMAC-signed files, so treat the capsule path as a credential. Use `ee
support bundle` for bug reports and `ee export` for memory transfer; handoff is
for resuming work.

Reservations come from a redacted Agent Mail snapshot, not from a live mailbox
query. `preview`, `create` and `resume` read
`<workspace>/.ee/agent-mail-snapshot.json`, or the file passed with
`--agent-mail-snapshot <path>`; run `scripts/agent_mail_snapshot.sh` just before
capturing or resuming. The snapshot must belong to this checkout's canonical
path. When one mail project serves a checkout at a different path, pass that
project's key (the `project_key` the snapshot producer reports) with
`--agent-mail-project-key sha256:<hex>`. A missing, stale or mismatched snapshot
is recorded as unverified with no count, never as zero reservations. See
[Handoff reservation evidence](docs/swarm/coordination_runbook.md#handoff-reservation-evidence).

### Swarm schema contracts

Swarm-scale JSON contracts live in [`docs/schemas/swarm/`](docs/schemas/swarm/)
with companion agent-facing notes in [`docs/swarm/`](docs/swarm/). The catalog
covers producer metadata, trust lanes, verification evidence, coordination
snapshots, resource profiles, pack SLOs, recommendations, consensus, conflicts,
fixture manifests, and planned handoff memory-set fingerprints.

The replay-lab workflow is documented in
[`docs/agent-ux/workload-replay.md`](docs/agent-ux/workload-replay.md) and
[`docs/agent-ux/swarm-replay-contracts.md`](docs/agent-ux/swarm-replay-contracts.md).
Use `ee lab swarm replay --trace <workload.json> --dry-run --json` for the
side-effect-free smoke path. `./scripts/verify.sh` runs the no-Cargo smoke
script, while standard and large-host replay proofs stay behind RCH-only
`scripts/rch_verify.sh` commands.

Every schema carries an `x-ee-status` marker. Agents should treat
`"shipped": false` as documentation for a future surface, not runtime
availability. The schema catalog does not turn `ee` into a scheduler, web
service, mail sender, Beads mutator, or agent loop.

### Mesh and Tailscale

Mesh is optional. Local-first operation is the default. Use mesh when a trusted
tailnet or local file-exchange path is part of the agent workflow.

On Unix, live EE-to-EE team sync is shipped. `ee team create` / `invite` /
`join` run a signed TCP ceremony and enroll both sides. `ee mesh hello-responder run`
and `ee daemon --foreground` bind inbound (Tailscale LocalAPI when present;
loopback `TeamJoinLocalApi` when every enrolled endpoint is loopback or
tailscaled is absent). Production `ee mesh sync --once` and
`ee team steward once` use `TcpMeshForegroundSyncTransport` for EventFetch
plus grant-gated BodyFetch. Authorized bodies hydrate into local memories so
`ee search` / `ee pack --memory-scope team` recall teammate text with
`teamProvenance`. Policy-governed file export/import remains available.

The v1 evidence and dispositions are recorded in
[`docs/mesh/verification_matrix.md`](docs/mesh/verification_matrix.md): a live
two-host Tailscale tailnet soak (`bd-tc-epic-qzk7o.3.8`, closed 2026-08-17;
accepted as the v1 boundary by the 2026-09-17 amendment, decided on delegated
authority in `bd-reality-core-convergence-1azkt.8`), a Windows-host inbound crash/restart soak
(`bd-tc-epic-qzk7o.12`), and an explicit fail-closed decision that fake-IdP
RS256 + live `identity_attest` is the v1 identity ceiling (`bd-tc-epic-qzk7o.8.8`;
vendor tenant is a post-v1 epic). The opt-in
`scripts/e2e_overhaul/mesh_tailscale_smoke.sh` still proves local Tailscale
observation, enrollment, policy, and file export/import; it is not the
two-human live-sync proof. Independent-operator usability remains unproven;
no two-human soak is promised or assigned by this amendment.

| Command | Purpose |
|---|---|
| `ee mesh init --json` | Inspect foreground mesh readiness without starting a daemon |
| `ee mesh status --json` | Report local mesh posture, cache counts, and repair commands |
| `ee mesh peers --json` | List configured peers, including the opaque `peerId` used by lane-consent commands, and anti-entropy cursors |
| `ee mesh peer add` / `list` / `show` / `rotate` / `revoke` / `unknown-attempt` | Manage app-level mesh peer records after explicit consent |
| `ee mesh auto-enroll --json` | Materialize Tailscale-discovered peers from fresh autodiscovery |
| `ee mesh discovery-policy [set\|allow\|deny] --json` | Inspect or update caller/responder discovery policy |
| `ee mesh hello-responder status --json` | Inspect the local hello responder lifecycle job |
| `ee mesh preview-grant <peer-id> --lane <lane> --json` | Emit the deterministic, token-free `ee.mesh.lane_grant_preview.v2` snapshot without mutating policy |
| `ee mesh preview-grant <peer-id> --lane <lane> --issue-approval-token --json` | Explicitly issue a sensitive, short-lived approval bearer bound to the canonical preview |
| `ee mesh grant <peer-id> --lane <lane> --preview-token-stdin --json` | Verify a bearer from bounded stdin, advance the target generation, grant the lane, and audit atomically |
| `ee mesh revoke-lane <peer-id> --lane <lane> --json` | Deny one lane, always advance its generation, invalidate prior previews, and audit atomically |
| `ee mesh export --peer <peer-id> --out <file> --json` | Write a redaction-safe artifact for an enrolled, enabled peer; use `ee export` or `ee backup` for local backups |
| `ee mesh import --file <file> --json` | Import a foreground artifact; peer rows require exact prior local consent, and cursors advance only through locally durable contiguous accepted replay |
| `ee mesh sync --once --json` | Run one foreground supervisor cycle through `TcpMeshForegroundSyncTransport` (hello, EventFetch, grant-gated BodyFetch). No eligible peer degrades honestly; it does not fake contact |

Mesh command mode can be selected per command or through `EE_MESH_MODE`:

```bash
ee search "release proof" --workspace . --mesh off --json
ee pack "handoff this bead" --workspace . --mesh cache --json
ee status --workspace . --mesh revisable --json
ee mesh discovery-policy --explain --json
```

Lane consent targets the opaque enrolled `peerId`, not a raw Tailscale node
key. Inspect an ordinary preview first. For a non-interactive JSON grant, issue
the approval bearer explicitly and pipe only that field into the bounded stdin
surface so it is not stored in a shell variable:

```bash
PEER_ID=peer_example123
ee mesh preview-grant "$PEER_ID" --lane body --workspace . --json
ee mesh preview-grant "$PEER_ID" --lane body --workspace . \
  --issue-approval-token --json \
  | jq -r '.data.preview.approvalToken.value' \
  | ee mesh grant "$PEER_ID" --lane body --workspace . \
      --preview-token-stdin --json
ee mesh revoke-lane "$PEER_ID" --lane body --workspace . --json
```

Ordinary previews remain deterministic and contain no bearer. Explicitly
issued approval tokens are secrets: do not log, persist, echo, or place them in
arguments. They expire after 15 minutes and become stale when the target,
policy, generic memory/mesh-ledger candidate revisions, source-derived
redaction-scanner generation, redacted sample, or grant generation changes.
Opted-in issuance necessarily writes the bearer to stdout. ee-controlled sinks
scrub it, but external or third-party stdout/session recorders outside ee's
control may retain it until the 15-minute expiry.
Revocation stops future serving but cannot erase bytes a peer already cached or
copied.

Related docs:

| Doc | Purpose |
|---|---|
| [`docs/adr/0037-optional-mesh-memory.md`](docs/adr/0037-optional-mesh-memory.md) | Optional mesh design |
| [`docs/adr/0041-mesh-anti-entropy-model.md`](docs/adr/0041-mesh-anti-entropy-model.md) | Anti-entropy model |
| [`docs/mesh/operator_onboarding.md`](docs/mesh/operator_onboarding.md) | Operator workflow |
| [`docs/mesh/command_modes.md`](docs/mesh/command_modes.md) | `off`, `cache`, `revisable`, and `blocking` modes |
| [`docs/agent-ux/auto_enrollment_onboarding.md`](docs/agent-ux/auto_enrollment_onboarding.md) | Agent auto-enrollment checklist |

### Team confederation

Trusted 2–20 person teams share origin-owned memory over the mesh. Local
`ee pack` / `ee search` stay the default. After a granted BodyFetch or
`ee team steward once`, teammate text is a local memory: search, pack, ask,
and why carry `teamProvenance`. See [`docs/team/quickstart.md`](docs/team/quickstart.md)
and [`docs/agent-ux/team.md`](docs/agent-ux/team.md).

| Command | Purpose |
|---|---|
| `ee team create --name <name> --json` | Create the origin team and turn mesh on unless explicitly disabled |
| `ee team invite --json` | Print a private one-use code and serve it until redemption or expiry unless a broker confirms the route |
| `ee team join --dry-run --invite-stdin --json` | Check the checksum, embedded expiry and local prerequisites without contacting the inviter or consuming the code |
| `ee team join --invite-stdin --json` | Read the invite from stdin, redeem it over TCP and verify the first metadata sync |
| `ee team status --json` | Members, pending invites, budgets, last-sync, and reachability |
| `ee team members list --json` | Receiver-derived membership; not a config nickname list |
| `ee team members remove --member-id <id> --preview --json` | Review a peer removal, then pass the returned `data.previewHash` as `--preview-hash`. Already-synced copies remain on the peer. |
| `ee team doctor --json` | Team health: broker port, admission, invites, projects, rematerialize |
| `ee team steward once --json` | Apply pending EventFetch/BodyFetch, hydrate stubs, enqueue index jobs |
| `ee team share history --json` | Preview or share signed origin history (metadata) |
| `ee team share bodies --json` | Token-free preview; `--confirm --token-stdin` publishes bodies |
| `ee team fetch body --key <cache-key> --json` | Retry a grant-gated BodyFetch into local cache |
| `ee team activity --as-of <rfc3339> --json` | Explicit-as-of teammate activity with member/project attribution |
| `ee team projects reconcile --json` | Rematerialize origin `teamProjectShared` rows |
| `ee search "<q>" --memory-scope team --json` | Recall hydrated teammate text with `teamProvenance` |
| `ee pack "<task>" --memory-scope team --json` | Pack the same teammate memories with provenance |

Keep the invite output private. The default lifetime is 72 hours.
Use `--ttl 30m` to shorten it. Any admitted holder can redeem it, even
when you give it a display label with `--for`. After an interruption use
`ee team invite --wait --resume <invite-id>` to serve the same pending
invite without printing the code again. On a Unix terminal, run
`ee team join` and paste at the hidden prompt. For automation, pipe a
single line to `--invite-stdin`. Keep codes out of arguments and environment
variables. Older codes without checksums need to be reissued.

Exit zero from a live `ee team join` means membership and the first metadata sync
are saved. If the grant is saved but sync is incomplete, the CLI exits 6
with `team_join_incomplete` and `error.details.phase` set to `granted`.
Make sure the inviter's responder is running, then repeat
`ee team join --invite-stdin --json` in the same workspace with the same
options and the original invite on stdin. It resumes the saved grant.
After completion, a retry can report zero new events without contacting the inviter.

### Import & ingestion

| Command | Purpose |
|---|---|
| `ee import cass --workspace . [--limit N] [--dry-run]` | Pull session evidence from `coding_agent_session_search`. Failed builds and tests that a later run in the same session fixed are recorded as error fingerprints with links to the repair turn, plus an extractive incident card (symptom, fix, verifying command; at most 120 tokens) that search and packs use in place of the raw turns (ADR 0091) |
| `ee diagnose-error --tool rustc "error[E0277]: ..." --json` | Recall an error class seen before; `data.repairEvidence` shows how an imported session fixed it. `ee pack "<task>" --error-log "<text>"` folds the recalled fix into retrieval |
| `ee diagnose-error --tool ee --error-log error.json --json` | Recall an imported `ee.error.v2` failure by its structured code; use `--tool rch` for failed `ee.rch.verify.v1` reports. `pack --error-log` recognizes both automatically |
| `ee diagnose-error --tool shell --error-log go-test.log --json` | Recall native `go test` terminal failures using the same fingerprints as Go JSON. Imported repairs need a complete verbose retry of the same command and execution context, retaining failed tests and passing controls; quiet failures provide recall without repair credit |
| `ee import jsonl --source <file>` | Restore from a JSONL records file, including backup record exports |
| `ee import eidetic-legacy --source <path> --dry-run` | One-time migration of legacy Eidetic Engine artifacts (read-only) |

### Curation & rules

| Command | Purpose |
|---|---|
| `ee journal append "<text>" [--source hook\|manual] [--json]` | Append one working-tier observation for later review; `--stdin` accepts JSONL batches |
| `ee journal distill [--dry-run\|--apply] [--json]` | Distill journal observations into pending curation candidates without applying them as memories |
| `ee journal list` / `show <entry-id>` | Inspect journal entries, redaction/truncation state, and whether an entry has been distilled |
| `ee review session <id> --propose [--dry-run]` | Distill imported CASS session evidence into proposed memories/rules |
| `ee curate candidates [--workspace .]` | List pending curation candidates |
| `ee curate doctor [--limit N] [--trend] [--json]` | Read-only memory-debt report with ranked suggested repairs for stale anchors, unresolved contradictions, never-retrieved or orphan memories, low-trust high-rank items, and decay-imminent high-utility rows |
| `ee curate validate <id>` | Run validation (specificity, duplication, scope, evidence) |
| `ee curate apply <id>` / `accept <id>` / `reject <id>` / `snooze <id>` / `merge <a> <b>` | Lifecycle transitions |
| `ee curate disposition` | Evaluate TTL disposition policy without silent mutation (`--apply` is required to write) |
| `ee learn gaps [--since <RFC3339>] [--limit N] [--json]` | Cluster retained search/ask miss demand into redacted representatives, nearest existing evidence, and remember templates; clusters flip to `likely_covered` (with `coveredBy`) once a newer memory satisfies the demand |
| `ee playbook extract [--since <RFC3339>] [--dry-run]` | Propose procedural-rule candidates from repeated semantic memories |
| `ee playbook list [--limit N]` | List procedural rules in portable playbook form |
| `ee playbook export --out <file> [--dry-run]` | Write a no-overwrite portable playbook artifact |
| `ee playbook import --source <file> [--apply]` | Dry-run or apply a portable playbook import through audited rule writes |
| `ee rule add` / `list` / `show <id>` / `mark <id>` / `protect <id>` / `update <id>` | Direct rule management. A candidate or validated rule enters `ee pack` even with no source memory: it is packed as advisory guidance under its own rule id (`entityKind: "rule"`, section `procedural_rules`, provenance `ee://rule/<id>`), and `ee outcome --pack <id> --item <n>` on that item records feedback against the rule |

Applying a curation candidate commits its memory changes and durable indexing
work in the same transaction. Content replacements, confidence and trust changes,
tombstones, consolidation, and memory-level promotions all enter the existing
index publication path. Apply attempts publication before returning. If that
attempt cannot finish, `curate_apply_index_publish_failed` reports the committed
change and pending repair; the reviewed change is not discarded. Repeating
`ee curate apply <id>` retries the same durable job without applying the memory
change again or creating duplicate rules, procedures, or apply audit entries.

Outcome signal vocabulary:

| Signal | Use |
|---|---|
| `helpful` | Memory directly changed the result for the better |
| `harmful` | Memory misled the operator or agent |
| `confirmation` | Independent evidence supported the memory |
| `contradiction` | New evidence conflicts with the memory |
| `stale` | Convention or fact was superseded |
| `inaccurate` | Body contains a factual error |
| `outdated` | Version-specific fact no longer applies |
| `positive` | Useful but weaker than `helpful` |
| `negative` | Unhelpful but weaker than `harmful` |

Targets can be memories, native rules, procedures, evidence spans, sessions, packs, or curation candidates:

```bash
ee outcome <memory-id> --signal helpful --reason "Caught a release gate omission" --workspace .
ee outcome <rule-id> --target-type rule --signal helpful --reason "Prevented an unsafe release" --workspace .
ee outcome <pack-id> --target-type pack --signal helpful --reason "Included the missing RCH rule" --workspace .
ee outcome --pack <pack-id> --item 2 --signal harmful --reason "Selected stale advice" --workspace .
ee outcome <candidate-id> --target-type candidate --signal negative --reason "Too vague after review" --workspace .
```

Feedback verifies that every native target exists in the addressed workspace,
including single-event and JSONL batch commands with explicit database overrides.
The workspace is resolved from `--workspace`; ordinary pack, session, and candidate
feedback does not require manually supplying `--workspace-id`. A foreign or missing
target is rejected before its feedback or learning state changes. Batch failures
remain independent, so valid lines can still be recorded. External `source` targets
retain their explicit workspace and unverified-source semantics.

Pack-level feedback assesses the stored pack as a whole. Use `--pack <pack-id> --item <n>`
to attach feedback to a particular selected memory, rule, or evidence span instead.

Native rule feedback also verifies the rule's active lifecycle. Each
nonzero helpful observation (`helpful`, `positive`, or `confirmation`) adjusts
confidence by +0.04 and utility by +0.08; a harmful observation (`harmful`,
`negative`, `contradiction`, or `inaccurate`) adjusts them by -0.10 and -0.12.
Scores stay within 0–1. The native counter, feedback event, audit record, and
rule index job commit together. `--event-id` retries do not apply learning twice,
and `--dry-run` leaves the rule unchanged. Feedback does not alter the rule's
source memories, protection, trust, or maturity; lifecycle changes still use
explicit rule curation. Weights remain in the event ledger, while each nonzero
event supplies one observation. Zero-weight, neutral, `stale`, and `outdated`
events are recorded without changing native scores or counters. Quarantined
feedback changes the rule only after an explicit successful release.

Native rules can be inspected with `ee why <rule-id> --workspace . --json` or
`ee why result:<rule-id> --workspace . --json`. The explanation includes the
rule's canonical revision, scope, maturity, protection, native feedback counters,
and admitted source references. Sourceless rules are explainable. Source memories
remain provenance: their scores, posterior, and pack selections are not inherited
by the rule. In JSON, native rule identity appears in `data.entity`, while
`data.memoryId` is null. Human, Markdown, and Mermaid output identify the native
entity too; stored secrets and private paths are redacted on output.

### Episodic summaries

Discover extractive summaries of related episodic memories with
`ee curate candidates --type summary`. Discovery requires at least three
distinct source bodies with compatible scope and workflow metadata. It uses
bounded deterministic clustering and quotes source passages without calling
an external model. Closed seals, review holds, expired or superseded sources,
and detected conflicts prevent a cluster from becoming a summary.

```bash
# Preview proposed summaries without writing.
ee curate candidates --type summary --workspace . --json

# Persist pending proposals, then inspect and explicitly approve one.
ee curate candidates --type summary --propose --workspace . --json
ee curate show <candidate-id> --workspace . --json
ee curate validate <candidate-id> --workspace . --json
ee curate apply <candidate-id> --workspace . --json
```

`--target-memory <memory-id>` restricts discovery to summaries citing that
source. A summary becomes a semantic memory through the existing
`create_derived_memory` workflow, with `DERIVED_FROM` links and the ordinary
index work reported by apply. Original memories remain intact. The proposal
records source identities, content hashes and exact excerpt boundaries;
validation and apply recheck source content, scope and admission. Changed
sources require a fresh proposal. Confidence is capped at the lowest source
confidence and 0.6; topical similarity is not treated as independent evidence.

### External reflection

`ee reflect` packages cited memories or evidence for an external producer and
ingests its structured result through curation. Configure a local signing key
with `EE_REFLECTION_HMAC_KEY_ID` and `EE_REFLECTION_HMAC_KEY_PATH` before proposing
a durable request. The key stays local; the request carries its signed challenge.

```bash
ee reflect propose --kind procedural_extract \
  --source-memory <memory-id-1> --source-memory <memory-id-2> \
  --workspace . --json > reflection-request.json

# Give the returned request and its prompt to your external producer.
# Save its ee.reflect.result.v1 response as reflection-result.json.
ee reflect ingest --file reflection-result.json --dry-run --workspace . --json
ee reflect ingest --file reflection-result.json --workspace . --json

# Inspect the pending candidate, then explicitly validate and apply it.
ee curate candidates --workspace .
ee curate validate <candidate-id> --workspace .
ee curate apply <candidate-id> --workspace .
```

`procedural_extract` requires a concrete procedure, scope, preconditions,
negative examples, confidence limits, and cited source IDs. A single distinct
source body also requires an explicit single-source limitation. Use
`--kind contradiction_resolve` with at least two distinct conflicting source
bodies to propose a preference, synthesis, or an unresolved interpretation;
its result must include confidence limits, open questions, and a condition for
revisiting the draft. Each generated prompt explains the required fields.

Both kinds create pending `create_derived_memory` candidates. After explicit
curation they become semantic `procedure-draft` or `conflict-resolution-draft`
memories with `agent_assertion` trust, the `reflection` subclass, and confidence
capped at 0.5. Scope and limitations remain in the searchable body, and source
links preserve the supporting evidence. Rule promotion and changes to the
conflicting source memories require separate curation. Ingest verifies the
signed request, expiry, current source identity, and replay state; retries of
an accepted result reuse its candidate.

See the [result schema](docs/schemas/ee.reflect.result.v1.json) for exact field
shapes and [reflection routing ADR](docs/adr/0045-high-risk-reflection-routing.md)
for the evidence and curation contract.

### Memory inspection

| Command | Purpose |
|---|---|
| `ee memory show <id> [--json]` | Full record with provenance, links, audit trail |
| `ee memory list [--workspace .] [--level <l>] [--tag <t>]` | Filtered listing |
| `ee memory history <id>` | Audit trail for a memory |
| `ee memory level <id> --to <level> --reason <why> [--dry-run]` | Manual adjacent level transition with `memory.level_transition` audit |
| `ee memory expire <id> [--dry-run]` | Audited soft expiration without deleting memory rows |
| `ee memory link <id> [target-id] --relation <type> [--dry-run]` | Deterministic memory link listing and audited explicit link creation |
| `ee memory tags <id> [--add <tags>] [--remove <tags>] [--set <tags>] [--clear]` | Deterministic audited tag listing and mutation |
| `ee memory promote-global <id> [--dry-run]` | Evidence-gated promotion into the user-global lane: reuse an exact twin, queue a near-duplicate merge for review, or insert new knowledge; refusals are typed exit-7 plans (`ee.global_promotion.plan.v2`) |
| `ee memory demote-global <global-id>` | Audited tombstone of a promoted global row (`ee.global_demotion.report.v1`); tombstoned rows never re-enter candidate pools |
| `ee memory outcome-global <global-id> --signal helpful\|harmful [--dry-run]` | Feedback on a global row with clamped confidence backflow to the origin workspace row (`ee.global_promotion.backflow.v1`) |

### Graph

| Command | Purpose |
|---|---|
| `ee graph pagerank [--limit N]` | Compute PageRank scores over memory links |
| `ee graph betweenness [--limit N]` | Compute betweenness centrality over memory links |
| `ee graph hits [--limit N]` | Compute HITS hub and authority scores |
| `ee graph louvain [--resolution R]` | Compute Louvain communities |
| `ee graph communities [--limit N]` | Compute label-propagation communities |
| `ee graph k-core [--k K]` | Extract a k-core, defaulting to the main core |
| `ee graph articulation [--limit N]` | List articulation points for structural-decay and bridge analysis |
| `ee graph path <src> <dst>` | Find the shortest memory-link path between two memories |
| `ee graph explain-link <src> <dst>` | Explain direct and path-based graph evidence between memories |
| `ee graph export [--workspace .]` | Export a deterministic graph snapshot artifact |
| `ee graph snapshot refresh --graph <type>` | Refresh typed snapshots: `memory_links`, `causal`, `revision`, `rules`, `contradictions`, or `all` |
| `ee graph neighborhood <id> [--direction both] [--limit N]` | Expand around a memory/session/rule |
| `ee graph centrality [--algorithm <name>]` | Read persisted centrality scores, including `pagerank`, `betweenness`, `authority`, `hits-hubs`, and `hits-authorities` |
| `ee graph centrality-refresh [--dry-run]` | Refresh PageRank / betweenness metrics |
| `ee graph feature-enrichment [--dry-run]` | Compute bounded graph-derived retrieval features |
| `ee graph suggest-links [--limit N] [--min-score S] [--propose]` | Typed link prediction (related/supports/contradicts) with blended, explained scoring; `--propose` writes curation candidates, never links directly (`ee.graph.suggest_links.v1`) |
| `ee graph diff [--graph <family>] [--from ID] [--to ID] [--since RFC3339]` | Temporal structural diff between two persisted snapshots: content-hash-keyed add/remove sets, fingerprint-matched community deltas, persisted-centrality movers with full counts and explicit detail limits (`ee.graph.diff.v2`) |
| `ee insights [--section <name>] [--explain <id>] --json` | Inspect graph-derived findings and memory-centric topology |
| `ee proximity <memory-a> <memory-b> --json` | Explain Gomory-Hu min-cut proximity between two memory nodes |
| `ee economy report [--artifact-type TYPE] [--min-utility SCORE] [--include-debt] [--include-reserves] --json` | Report memory utility, cost, maintenance debt, tail-risk reserves, and attention-budget posture without mutating ranking state |
| `ee economy score <artifact-id> [--artifact-type TYPE] [--breakdown] --json` | Explain the economic-value score for one memory, procedure, tripwire, or situation |
| `ee economy simulate --budget TOKENS [--budget TOKENS ...] [--baseline-budget TOKENS] --json` | Compare alternate attention budgets and pack profiles without changing durable state |
| `ee economy prune-plan --dry-run [--max-recommendations N] --json` | Produce a bounded report-only plan to retire, compact, merge, demote, or revalidate low-value artifacts; omission of `--dry-run` is refused |

### Conflicts

| Command | Purpose |
|---|---|
| `ee conflict list` / `explain <id>` / `cluster` | Read-only ranked contradiction surface: conflicting pairs with both bodies + the preferred side, and k-truss/Louvain clusters (`ee.conflict.v1`) |
| `ee conflict resolve <a> <b> --verb supersede\|reject-one\|scope-split\|both-valid [--keep ID] [--reason "..."] [--propose\|--apply]` | Preview a resolution, save it in the curation queue with `--propose`, or apply it directly with `--apply`. Resolutions use the existing atomic decision writer and preserve an audited rationale (`ee.conflict.resolve.v1`; queued proposal: `ee.conflict.proposal.v1`) |
| `ee conflict resolve <a> <b> --verb merge --merge-content "..." [--reason "..."] [--propose]` | Preview or propose a new summary from two conflicting facts/summaries. Curation review is required before both source lifetimes are closed; source bodies and provenance remain available. |

Resolution is terminal: a tombstoned side (superseded or rejected) drops the
pair from the actionable surface, and re-running against a moved surface
refuses with `conflict_resolve_stale_surface` plus the focused live state.
See [`docs/agent-ux/graph-intelligence.md`](docs/agent-ux/graph-intelligence.md)
for the full densification and resolution loop.

Use `--propose` when a resolution needs review before it changes memory.
The response includes the durable `candidateId` and commands for inspecting
and reviewing it. `ee curate show <candidate-id>` previews the resolution;
`ee curate validate <candidate-id> --dry-run` checks it without approving it;
`ee curate accept <candidate-id>` approves it; and `ee curate apply
<candidate-id>` performs the approved resolution. `--propose` and `--apply`
are mutually exclusive. Repeating an unchanged proposal reuses its queue
entry. Apply checks the live conflict and the captured source state again,
so approval cannot overwrite a later resolution or silently act on changed
memories. A scope split keeps both bodies and applies the corresponding scope
tags; it does not tombstone either side.

To combine two conflicting facts into new text, supply the exact summary with
`--verb merge --merge-content`. A merge first previews or creates a review
candidate; direct `--apply` is refused. For example:

```bash
ee conflict resolve <memory-a> <memory-b> --verb merge \
  --merge-content "The service uses the new endpoint after the migration." \
  --reason "The two records describe the same transition." --propose --json
ee curate show <candidate-id> --json
ee curate accept <candidate-id> --json
ee curate apply <candidate-id> --json
```

Merge currently accepts non-procedural `fact` and `summary` memories with
matching workflow and tag scope. The reviewed text is bounded to 16 KiB and
screened before it enters the queue. Applying it creates a new semantic summary
with fresh `agent_assertion` provenance, confidence no greater than 0.5 or either
source, and the earliest source expiry. Both original bodies remain in history;
the new summary has `derived_from` and `supersedes` links to each source. The
summary, rationale, source retirement, audits, candidate completion and indexing
jobs commit together. The apply response identifies the new summary through
`application.createdMemoryId`, and retrying an applied candidate returns that
same ID without duplicating the merge. Rules, decisions, risks, and other
specialized memories retain their existing resolution choices so their typed
behavior is preserved.

### Index

| Command | Purpose |
|---|---|
| `ee index status` / `rebuild` / `reembed` | Manage derived search indexes (Frankensearch owns model selection) |
| `ee index vacuum` | Preview reclaimable derived search-index artifacts (including the retention plan: every publication keeps at most the 2 newest valid retained generations); `--apply` reclaims retained generations beyond that bound under the publication lease and records an audit row |

Index intake never mutates active Frankensearch tiers in place. The previous
generation remains readable while a complete replacement is built and
validated; a failed commit restores it and preserves the unpublished generation
in a non-recoverable rejected quarantine. See [`docs/indexing.md`](docs/indexing.md) for the cancellation,
equivalence, fallback, and RCH-only E2E contracts.

### Workspace, models, schemas

Operational commands resolve an existing workspace root to its physical path,
so a symlinked `--workspace` or `EE_WORKSPACE` selects the same store as its target.
Path expressions are expanded once, before resolving symlinks. `ee init` still
requires `--allow-symlink` to initialize through a symlinked root. Symlinks inside
the store path, including `.ee` and `ee.db`, remain refused.

| Command | Purpose |
|---|---|
| `ee workspace resolve` / `list` / `alias <name>` | Identity, monorepo subscopes, and aliases |
| `ee workspace rebind --expected-workspace-id <id> --expected-source-path <path> --source-keys-dir <path>` | Preview authenticated recovery of a moved local store; apply the returned commitment with `--apply-plan <token>` |
| `ee workspace hygiene [--mode report\|precommit] --json` | Dirty-path hygiene, secret-risk, generated/scratch/local-machine classification, and commit-readiness guidance |
| `ee migrate status` / `run` / `shard-fanout` | Inspect or apply migrations. `shard-fanout` **writes copies by default**. Preview with `--dry-run`. The [legacy database stays authoritative](docs/architecture/shard-fanout.md#migration). |
| `ee db status` / `inspect <table>` / `check-integrity` / `reindex --dry-run` | Inspect FrankenSQLite schema, table rows, integrity, and derived-index rebuild plans without bypassing `ee` |
| `ee model status` / `list` | Inspect embedding model registry posture |
| `ee schema list` / `export <schema-id>` | Inspect stable machine-output schemas |

### Focus and memory bias

Focus state is a small workspace-local bias for the next task family. It changes
ranking, not trust class or stored content.

| Command | Purpose |
|---|---|
| `ee focus set <mem...> --workspace . --json` | Replace the active focus set |
| `ee focus show --workspace . --json` | Inspect active focus |
| `ee focus add <mem> --workspace . --json` | Add one memory |
| `ee focus remove <mem> --workspace . --json` | Remove one memory |
| `ee focus clear --workspace . --json` | Clear the focus state |
| `ee focus explain --workspace . --json` | Explain focus and per-agent bias effects |

`EE_AGENT_NAME` lets `ee` attribute outcomes to an agent identity. After enough
outcome events, per-agent bias can nudge familiar memories while keeping the
base retrieval signal dominant.

### Backup & restore

| Command | Purpose |
|---|---|
| `ee export [--output-dir <dir>] [--redaction standard]` | Export redacted JSONL records as a portable side-path artifact |
| `ee backup create [--label <name>] [--include-graph-cache[=bool]]` | Create a hashed portable backup and report recovery coverage for each migrated table. Graph caches are included by default when memory IDs are preserved. |
| `ee backup list` / `verify <id>` / `inspect <id>` | Audit artifact integrity and the manifest `recoveryInventory` |
| `ee backup restore <backup-id> --side-path <path>` | Restore into an isolated side path |
| `ee backup keys export --output-dir <new-dir> --passphrase-stdin` | Encrypt current and retired store-authentication keys into a separate recovery artifact |
| `ee backup keys import --input <file> --passphrase-stdin` | Recover authentication keys into a workspace that has no existing keys |

Backups include saved pack selections, direct evidence selections, omissions,
impressions, and agent baselines even when optional caches are excluded. Restore
preserves their historical scores and provenance, rebinds replay data to the
destination workspace, and applies the backup's requested redaction. Packs that
predate replay ledgers remain explicitly without one. Restoring pack history
requires the source workspace's authentication keys, available directly or
recovered with `ee backup keys import`; the
manifest's `recoveryInventory` still identifies other durable tables that are
not yet covered.

Import checkpoints are also included by default. Restore preserves their IDs,
progress counters, diagnostics, and historical timestamps, and rebinds canonical
CASS query keys to the destination workspace. Interrupted imports become pending
with their active-attempt start/completion timestamps cleared.
The next import of the same query reuses that checkpoint. Redacted noncanonical
source keys remain distinct opaque history entries; they do not become live
queries. Import-checkpoint recovery requires the source authentication keys.

Curation proposals, review decisions, snoozes, merge references, and TTL policies
are included in the same authenticated snapshot. Proposals remain reviewable
after restore and apply through the normal curation checks. Rebinding memory IDs
alone does not revoke approval; operations whose identity is derived from the old
workspace and source IDs can still require re-proposal. If redaction changes a
live proposal or its evidence, restore records an audit entry and returns it to
`needs_evidence`
with its automatic TTL policy cleared. Terminal decisions stay historical.
Derived-source hashes retain their original values so normal curation validation
can detect changed evidence. Curation recovery also requires the source keys.

Reusable procedures and their lifecycle events are included by default, with
their evidence URIs, feedback counters, retirement state, and timestamps.
Restored procedures work with the normal `ee procedure show` and retirement
commands. If redaction changes a procedure's instructions or evidence, restore
audits the change and clears its validation and promotion timestamps; active
procedures return to `provisional`, while retired procedures stay retired.
This history requires the source authentication keys. External verification
files referenced by evidence URIs must still be available for revalidation.

Learning observations, quarantined feedback, and outcome evidence are also
included in authenticated backups. Restore preserves observation timestamps,
review decisions, evidence weights, and distinct evidence references. Pending
feedback remains reviewable through `ee outcome quarantine`; released or rejected
entries stay reviewed. Valid payload hashes are rebound to the restored workspace
and redacted data with an audit linking the original hash. Invalid quarantine
payloads remain untrusted. Recovery does not reapply feedback or rerun scoring.

Recorder runs, recorder events, and verification history are included by default
in authenticated backups. Restore preserves event-chain hashes (including broken
chains), counts, timestamps, verification results, and blocker history. Recorder
listing and verification queries work against the recovered database. Active
recordings become abandoned with an audit entry because their processes are not
restored. Verification hashes continue to identify the original evidence; any
redaction of display text is audited. Machine labels retain secret scanning so
bead filters and blocker classification still work under full redaction.

Error fingerprints and their repair links are included in authenticated backups.
Restored error diagnosis recalls helpful and harmful repairs and their proof
links, with memory references remapped to the recovered store. Link identities,
outcomes, and timestamps are preserved; free text follows the backup's redaction
level. Ordinary error codes remain searchable under full redaction. Recovery
does not execute repairs or claim that historical proofs were rerun.

Artifact registry metadata, snippets, and evidence links are also recovered before
the search index is rebuilt. Artifact inspection, listing, and lexical search work
against the restored store. Original file hashes and timestamps are retained;
valid snippet hashes follow redaction with an audit trail. Invalid hashes are
retained in that audit and cleared from changed snippets, so redaction cannot
turn a bad hash into apparent proof. Registry recovery preserves references to external files and does
not copy or verify their raw bytes. Backup metadata redaction scans both JSON
keys and values, including short or numeric credentials identified by their field
names, preserving distinct fields or rejecting a collision.

Authenticated learning-history backups also retain per-agent context profiles:
helpful, harmful, and ignored counts, cached weights, and last-seen timestamps.
Restored packs use these learned counts immediately; recovery does not replay
feedback. Agent keys use the same redaction mapping as pack baselines, with
distinct opaque names when redacted. Full redaction changes those names, so a
harness must use the restored identity to retrieve its profile. Conflicting
identities or profile links outside the recovered workspace reject recovery.
This uses learning-history format v2; recreate backups containing v1 learning
history before relying on the new recovery path.

Default backups also retain authenticated rationale traces, their extra evidence
links, and causal contribution records. Restored `ee why` and `ee causal trace`
commands use this history immediately, with original confidence, scores, and
timestamps. Summaries, authors, and external references follow the selected
redaction level. Recovery preserves recorded claims; it does not validate them
or replay decisions. Missing memory references, conflicting records, and unsafe
rationale summaries reject recovery. These records require the source signing
keys, just like the other authenticated history above.

### Diagnostics, eval, ops

| Command | Purpose |
|---|---|
| `ee doctor --quick\|--robot-triage\|--capabilities\|--gc-plan <days>` | Focused repair and operator triage surfaces |
| `ee health scorecard [--record-snapshot] --json` | Trend-aware memory-health scorecard with coverage, freshness, trust, redundancy, graph, and top-action signals |
| `ee curate doctor --trend --json` / `ee learn gaps --json` | Content-health diagnostics: memory-debt queue, steward trend snapshots, and demand-driven gap templates |
| `ee preflight run "<task>"` / `show` / `close` | Task risk assessment, tripwire context, and post-run feedback |
| `ee preflight check --cmd "<command>" --json` | Advisory command-risk memory lookup; use `--stdin` or `--cmd-base64` to keep command text off argv when needed. `ee` never denies execution |
| `ee tripwire list` / `check` | Inspect and check preflight tripwires |
| `ee tripwire check --revivals [--limit 1..=100] --json` | Evaluate a bounded, deterministic prefix of current workspace-local Revive specs and return those whose predicate passes; the default limit is 25 and capped responses include a higher-limit repair. This explicit revival-sentinel evaluator may run allowlisted `ee --help` introspection under strict wall-time and redacted output caps. The implicit revival-sentinel evaluator used inside `ee orient` uses only local read-only predicates and does not execute command-help processes; this is not a claim that every other orient component is process-free. Both evaluator modes exclude Gate specs, replace raw targets with domain-separated digests, and perform no automatic result, trust, or tombstone mutation…
| `ee diag plan-cache` | EQL query plan-cache counters and integration posture |
| `ee diag contention [--use-daemon] [--json]` | Read-only swarm hot-path contention posture: write-lock, read-pool, single-flight (plus group-commit / incremental-index / L2 when present), with a severity-ranked `topContention` list (see [`docs/agent-ux/contention-observability.md`](docs/agent-ux/contention-observability.md)) |
| `ee diag environment-attestation --workspace . --include-rch --json` / `disk-pressure` / `build-admission` / `artifacts` | Read-only environment source-authority, storage, artifact, and build-admission diagnostics |
| `ee diag graph` / `graph-snapshot` / `search` | Graph, snapshot, and retrieval diagnostics |
| `ee diag integrity` / `dependencies` / `streams` | Integrity, dependency, and stdout/stderr stream checks |
| `ee verify ingest` / `ee verify rch ingest` / `ee verify rch blockers` / `ee verify rch runs` / `proofs` / `broker lookup` / `closure-guidance` | Verification evidence, durable RCH proof ledger queries, proof checks, reusable RCH evidence, and closeout guidance |
| `ee maintenance run` / `status` / `wal-checkpoint` / `graph-snapshot-prune` / `graph-witnesses-prune` | Explicit maintenance jobs and retention helpers |
| `ee job run` / `list` / `show` | Durable steward job history and explicit job execution |
| `ee install check` / `plan` and `ee update` | Agent-safe install/update checks and dry-run plans |
| `ee eval run` / `list` | Run or list retrieval-quality evaluation fixtures |
| `ee eval report [fixture]` | Summarize fixture IDs, data hashes, aggregate retrieval metrics, and the first failing query |
| `ee eval run <fixture> --pack-quality --json` | Check whether deterministic fixtures still select required context-pack evidence |
| `ee ask "<question>" --workspace . --json` | Answer a narrow question extractively from stored memories, with citations, conflict sides, and thresholded abstention |
| `ee perf compare --baseline <baseline.json> --candidate <candidate.json> --json` | Compare normalized performance artifact summaries without mutating state |
| `ee perf budget check --profile <name> --report <artifact.json> --json` | Check one normalized performance artifact against a profile budget |
| `ee perf explain-latency --surface search\|context --report <artifact.json> [--log <j1.jsonl>] --json` | Explain deterministic latency stages and cache posture from normalized search/context artifacts and optional J1 timing evidence |
| `ee analyze science-status --json` | Report optional science analytics feature posture and degradations |
| `ee capabilities` / `check` / `health` | Inspect feature availability and readiness |
| `ee daemon --foreground` | Optional supervised maintenance daemon |
| `ee daemon start` | Start the optional workspace search daemon in the background and load its models once |
| `ee daemon status [--socket <path>] --json` | Probe the workspace search daemon and report `data.running`, `data.warm.posture`, socket details, and separate durable steward job state |

The background daemon inspects the addressed workspace's index queue on its
60-second maintenance cadence. It coalesces pending work and retries interrupted
jobs while respecting live publisher ownership; completed history does not
trigger another build. An explicit rebuild request takes precedence. This
provides eventual indexing for deferred ingestion and learning writes. Job
selection is bounded by the steward's item budget, although a coalesced
publication may rebuild the full corpus.

Use pack-quality evaluation when a canonical task should keep selecting specific
memories across retrieval or packing changes. The report is a deterministic
`ee.eval.pack_quality_report.v1` result with selected and omitted memory IDs,
degradation posture, redaction status, artifact paths, and stable failure
reasons for fixture triage. See
[`docs/pack-replay.md`](docs/pack-replay.md) for operator and fixture-authoring
guidance.

Use ask-quality evaluation for direct answers that must stay extractive and
citation-backed. `ee eval run ask_v1 --json` gates citation precision, answer
exactness, thresholded abstention, and conflict recall against the committed
Project Zephyr fixture corpus; `scripts/e2e_ask.sh` exercises the same public
CLI path end to end.

---

## Configuration

`ee` reads config in this precedence order (highest wins):

1. CLI flags
2. Environment variables (`EE_*`)
3. Project config: `<workspace>/.ee/config.toml`
4. User config: `$XDG_CONFIG_HOME/ee/config.toml` when that root is absolute,
   otherwise `~/.config/ee/config.toml`
5. Built-in defaults

Built-in database and index settings use an absolute `$XDG_DATA_HOME/ee` when
available, otherwise `~/.local/share/ee`. Empty or relative XDG roots are
ignored. Without a home directory or an absolute XDG data root, those two
storage defaults remain unspecified; search and other settings still resolve
for callers using an existing workspace store or explicit database/index paths.
An unavailable user-config directory means there is no user layer to load.

Existing configuration files and explicitly supplied values are still validated
in every layer, even when a higher-precedence value would override them. An
explicit `~/...` path still requires a home directory, and malformed TOML or an
unknown variable in a configured path remains an error.

Unknown TOML keys are rejected rather than silently ignored. The error names the
full key path and, when there is one unambiguous close match among sibling keys,
includes that key as a conservative suggestion.

Full annotated example:

```toml
# ~/.config/ee/config.toml

[storage]
# --database/--index-dir > EE_DATABASE_PATH/EE_INDEX_DIR > user config > <workspace>/.ee/{ee.db,index}
# Project-layer .ee/config.toml cannot redirect storage paths (#97). Use flags, environment or user config within EE_FS_BOUNDARY.
database_path = "~/.local/share/ee/ee.db"
index_dir     = "~/.local/share/ee/indexes"

[runtime]
# job_budget_ms   = 5000             # optional override; omit to keep per-job budgets
import_batch_size = 200              # 1..=10000; CASS pages and JSONL prepared write batches
explanation_budget_ms = 0            # optional why / Pack DNA work; 0 disables

[cass]
enabled = true
binary  = "/opt/homebrew/bin/cass"  # ABSOLUTE path; see the note below
since   = "90d"                     # CASS lookback for import planning and policies
subprocess_timeout_secs = 30        # wall-clock budget per cass subprocess call
                                    # (raise for large corpora; env override: EE_CASS_TIMEOUT_SECS)

# `binary` is the opt-in for a `cass` that auto-discovery will not take on its
# own. Import discovery trusts only `/usr/local/bin`, `/usr/bin` and
# `/opt/homebrew/bin`; HOME-relative locations such as `~/.local/bin/cass` and
# `~/.cargo/bin/cass` are excluded deliberately, so that a writable HOME cannot
# make `ee` execute a planted binary. Point `binary` at an absolute path you
# have consciously trusted (a bare `cass` is ignored — it names no location),
# or set `EE_CASS_BINARY` for a single process. Only this user config, the
# environment and the CLI may set it; a workspace's `.ee/config.toml` cannot.
# Either way the path is still
# checked: absolute, named `cass`, no symlinked component, and executable.
# Without one of them, `ee import cass` reports `cass_unavailable` and names
# the untrusted path it found.

[search]
default_speed   = "balanced"         # fast | balanced | thorough
lexical_weight  = 0.45
semantic_weight = 0.45
# Wired for default hybrid retrieval. `semantic_weight` applies to the
# neural-local Model2Vec arm when the bundled model is available; it
# deterministically renormalizes to lexical scoring when hash fallback is active.
graph_weight    = 0.10
# Query-plan cache sizing is environment-only: EE_QUERY_PLAN_CACHE_ENTRIES=1024
query_miss_retention_days = 30        # retained hash-only miss demand for `ee learn gaps`

[pack]
default_profile  = "balanced"
default_format   = "markdown"         # CLI output flags and query-file renderers take precedence
default_max_tokens = 4000
adaptive_budget  = false
mmr_lambda       = 0.75
# MMR profiles: higher favors relevance, lower favors diversity (0.0..=1.0).
# Resolved from user/workspace config on each request, including daemon packs.
# The submodular profile keeps its independent facility-location objective.
# Set with: ee config set pack.mmr_lambda 0.5 --workspace .
candidate_pool   = 100
memory_tier_admission = false

[curation]
duplicate_similarity = 0.92
harmful_weight       = 2.5            # new harmful memory observations; greater than 1, at most 10

[journal]
enabled = true
retention_days = 14                   # enforced only by explicit `ee maintenance run journal_retention` (tombstones with audit rows; never background)

[learn]
cluster_coherence_threshold = 0.55     # average-linkage merge floor for `ee learn cluster`

[learn.decay]
demote_threshold = 0.05
forget_threshold = 0.01
working_half_life_days = 1
episodic_event_half_life_days = 30
episodic_failure_half_life_days = 90
semantic_fact_half_life_days = 180
procedural_rule_half_life_days = 365
default_half_life_days = 30

[feedback]
harmful_per_source_per_hour = 5        # excess harmful events are quarantined
harmful_burst_window_seconds = 3600
write_immune_writes_per_hour = 500     # one agent's `ee remember` writes per hour before a hold
write_immune_near_duplicate_ratio = 0.5  # share of an agent's hour that may repeat its writes
write_immune_source_whitelist = []     # agent names exempt from holds, e.g. ["orchestrator"]

[privacy]
redact_secrets   = true
redaction_classes = ["api_key", "jwt", "password", "private_key", "ssh_key"]
primer_keyword_gate = "keyword"       # keyword | value_only — which matches withhold a
                                      # memory from `ee primer` and `ee export agentsmd`.
                                      # "keyword" (default) withholds any body mentioning a
                                      # detector keyword (secret, credential, token, …).
                                      # "value_only" withholds only when the value-shaped
                                      # detector finds something, so rules *about* handling
                                      # secrets can reach a committed AGENTS.md; admitted
                                      # matches are listed in `keywordGateAdmitted`.

[trust]
prompt_injection_guard = true

[graph.memory]
snapshot_cap_mb = 250
per_algorithm_cap_mb = 100

[graph.witnesses]
retention_days = 30

[cache.pack_l2]
enabled = true
max_bytes = 1073741824

[mesh]
enabled = false
command_mode = "off"                  # off | cache | revisable | blocking

# Discovery/responder policy is NOT config.toml: it lives in workspace-local
# TOML files (<workspace>/.ee/discovery_policy.toml plus the
# discovery_allowlist / discovery_denylist / respond_allowlist files),
# managed by `ee mesh discovery-policy set|allow|deny`, with
# EE_TAILSCALE_DISCOVERY_MODE / EE_TAILSCALE_RESPOND_MODE as env overrides.
```

`pack.default_format` accepts `human`, `json`, `markdown`, `toon`, `jsonl`,
`compact`, and `hook`. It applies to both `ee pack` and the `ee context` alias.
Explicit CLI output controls take precedence, followed by the query document's
renderer, then the configured default. This includes an explicit `--format human`.

`runtime.job_budget_ms` supplies a shared time budget for workspace maintenance
jobs when `--time-limit-ms` is absent. Leaving it unset preserves the existing
budget for each job type. These are cooperative limits checked at work boundaries;
an individual operation can finish after the deadline.

`runtime.import_batch_size` controls the number of transcript lines requested
per CASS page, subject to the existing CASS safety caps, and the number of prepared
JSONL writes held in a batch. JSONL still validates the complete input and commits
all batches together, so changing the batch size cannot leave a partial import.

These settings and `curation.harmful_weight` are available through
`ee config set`, `ee config get`, and `ee config explain`. Invalid values are
rejected before the config file is changed.

`curation.harmful_weight` controls the Bayesian learning increment for newly
accepted harmful memory feedback, including feedback released from quarantine.
Helpful observations still contribute 1, and neutral or zero-weight observations
do not change the posterior. The feedback ledger's source-trust weights remain
independent of this increment. Exact retries do not learn twice, and feedback
backfill preserves each recorded learning increment when the setting changes.
Older events without an applied-weight audit retain the legacy replay policy.

Four former settings are now rejected with migration guidance because they never
controlled their advertised behavior:

| Retired key | Replacement |
|---|---|
| `storage.jsonl_export` | Export explicitly with `ee export --output-dir <dir>` or `ee backup create`. |
| `runtime.daemon` | Start with `ee daemon start` and opt into daemon requests with `--use-daemon`. |
| `curation.decay_half_life_days` | Use `learn.decay.default_half_life_days` or the per-level keys under `[learn.decay]`. |
| `trust.default_class` | Trust derives from provenance under ADR 0009; manual remember is `human_explicit`. |

Environment variable overrides:

| Variable | Equivalent |
|---|---|
| `EE_DATABASE_PATH` | `[storage].database_path` (when `--database` is omitted; enforces `EE_FS_BOUNDARY`) |
| `EE_INDEX_DIR`     | `[storage].index_dir` (when `--index-dir` is omitted; enforces `EE_FS_BOUNDARY`) |
| `EE_PROFILE`       | `[pack].default_profile` |
| `EE_MAX_TOKENS`    | `[pack].default_max_tokens` |
| `EE_AGENT_NAME` | agent identity for outcome attribution and per-agent bias |
| `EE_SECURITY_PROFILE` | workspace/import security posture; it does not govern shell commands |
| `EE_JOURNAL_ENABLED` | `[journal].enabled` capture gate; false makes journal surfaces report `journal_disabled` |
| `EE_JOURNAL_RETENTION_DAYS` | `[journal].retention_days`; enforced only by the explicit opt-in `journal_retention` steward job (tombstones with audit rows) |
| `EE_HARMFUL_PER_SOURCE_PER_HOUR` | `[feedback].harmful_per_source_per_hour` |
| `EE_HARMFUL_BURST_WINDOW_SECONDS` | `[feedback].harmful_burst_window_seconds` |
| `EE_QUERY_PLAN_CACHE_ENTRIES` | query-plan cache size (environment-only; no TOML key) |
| `EE_QUERY_MISS_RETENTION_DAYS` | `[search].query_miss_retention_days` for hash-only search/ask miss demand retained by `ee learn gaps` |
| `EE_PPR_CACHE_ENTRIES` | PPR prefetch cache size |
| `EE_L2_PACK_CACHE_BYTES` / `EE_L2_PACK_CACHE_DIR` / `EE_L2_PACK_CACHE_DISABLE` | pack L2 cache controls |
| `EE_READ_POOL_SIZE` / `EE_READ_POOL_ACQUIRE_TIMEOUT_MS` / `EE_READ_POOL_MAX_PIN_SECONDS` | read-pool controls |
| `EE_GRAPH_MEMORY_SNAPSHOT_CAP_MB` / `EE_GRAPH_MEMORY_PER_ALGORITHM_CAP_MB` | graph working-set admission controls |
| `EE_MESH_ENABLED` / `EE_MESH_MODE` | `[mesh].enabled` / `[mesh].command_mode` |
| `EE_TAILSCALE_DISCOVERY_MODE` / `EE_TAILSCALE_RESPOND_MODE` | Tailscale discovery and responder policy |
| `EE_TAILSCALE_PEER_PROBE_TIMEOUT_MS` / `EE_TAILSCALE_DISCOVERY_BUDGET_MS` | Tailscale peer-discovery budgets |
| `EE_FLIGHT_RECORDER` / `EE_FLIGHT_RECORDER_DIR` / `EE_FLIGHT_RECORDER_RETENTION_DAYS` | flight-recorder controls; see [`docs/agent-ux/flight-recorder.md`](docs/agent-ux/flight-recorder.md) |
| `EE_WORKSPACE_HYGIENE_ALWAYS_REVIEW_PATTERNS` / `EE_WORKSPACE_HYGIENE_GENERATED_PATTERNS` / `EE_WORKSPACE_HYGIENE_LOCAL_MACHINE_PATTERNS` / `EE_WORKSPACE_HYGIENE_SCRATCH_PATTERNS` | workspace hygiene classifier overlays |
| `EE_SCIENCE_BACKEND_PATH` | optional science analytics backend health path |
| `EE_DISABLE_REMEMBER_SEARCH_NEIGHBORS` | disables Frankensearch neighbors for remember-time curation proposal |
| `EE_DISABLE_TOON` | disables TOON capability reporting and auto-selection |
| `EE_FS_BOUNDARY` | opt-in workspace-only filesystem sandbox root directory (ancestors trusted without opening; descendants keep no-follow checks) |
| `EE_NO_COLOR`      | disables ANSI styling on stderr |
| `EE_TRACE`         | enables structured tracing to stderr |

The full registry is [`docs/env_vars.md`](docs/env_vars.md) and the code source
is `src/config/env_registry.rs`.

Feature flags:

| Flag | Status | Notes |
|---|---|---|
| `default` | active | `fts5`, `json`, `embed-fast`, `lexical-bm25`, `graph` |
| `fts5` | active | Frankensearch FTS5 lexical fallback |
| `json` | reserved | JSON output is unconditional today; flag is reserved for a minimal profile |
| `embed-fast` | active | Frankensearch `model2vec` semantic embedder plus the asupersync-backed model download path |
| `lexical-bm25` | active | Frankensearch BM25 scorer |
| `graph` | active | Default-on graph analytics surface |
| `differential-networkx` | active test gate | Heavy Python NetworkX differential suite |
| `mcp` | active optional adapter | Stdio adapter module; default builds keep manifest discovery |
| `serve` | reserved | The loopback-only `ee serve` adapter is compiled unconditionally; the flag only flips its `features[]` `enabled` boolean in `ee capabilities` / `ee version` |
| `science-analytics` | reserved | Future heavier analytics backends (EE-171); default builds include lightweight metrics (`ee analyze science-status`) and the flag only flips its `features[]` `enabled` boolean |

See [`docs/feature_flag_registry.md`](docs/feature_flag_registry.md) for the
tracked owner and status of each flag.

---

## Architecture

```
                ┌─────────────────────────────────────────────────┐
                │  Coding Agent (Claude Code · Codex · Cursor …)  │
                └──────────────────────┬──────────────────────────┘
                                       │
                   ee pack · search · remember · import · curate
                                       ▼
                ┌─────────────────────────────────────────────────┐
                │                     ee-cli                      │
                │  Clap commands · process I/O · output rendering │
                └──────────────────────┬──────────────────────────┘
                                       ▼
                ┌─────────────────────────────────────────────────┐
                │                     ee-core                     │
                │ use-cases · services · runtime wiring · policy  │
                └──┬──────┬──────┬──────┬──────┬──────┬──────┬───┘
                   ▼      ▼      ▼      ▼      ▼      ▼      ▼
                ┌────┐ ┌────┐ ┌────┐ ┌────┐ ┌────┐ ┌────┐ ┌─────┐
                │ db │ │srch│ │cass│ │grph│ │pack│ │cura│ │stwd │
                └─┬──┘ └─┬──┘ └─┬──┘ └─┬──┘ └─┬──┘ └─┬──┘ └──┬──┘
                  │      │      │      │      │      │       │
                  ▼      ▼      ▼      ▼      ▼      ▼       ▼
               FrankenSQ  Franken-  CASS    Franken-  Pack   Steward
               + SQLModel  search   robot/  NetworkX  records jobs
               (truth)    (lex+sem) JSON    (graph)   + audit (opt
                                                              daemon)

                Source of truth ──► Derived assets (rebuildable)
```

**One source of truth.** FrankenSQLite + SQLModel hold every durable fact. Indexes, embeddings, graph snapshots, and caches are derived and reproducible from the DB plus config.

**Strict dependency direction.** `cli → core → { db, search, cass, graph, pack, curate, policy, output } → models`. No upward edges. Repositories never render output. Command handlers never write SQL.

**Native Asupersync.** Runtime-facing async APIs take `&Cx`, return `Outcome<T>`, and preserve budget/cancellation semantics where wired.

Additional runtime-adjacent modules:

| Module | Role |
|---|---|
| `mesh` | Optional peer exchange, Tailscale autodiscovery, hello responder, anti-entropy, policy, authenticated lane consent, and revocation |
| `obs` | Flight recorder, structured tracing, posture helpers, and diagnostic evidence |
| `hooks` | Memory-oriented agent harness helpers for recall, orientation, journaling, and capture |
| `steward` | Bounded maintenance jobs, spec packs, and optional daemon work |
| `shadow` | Read-only shadow/diagnostic support paths |

---

## Storage Layout

```
<workspace>/.ee/            # the workspace store, created by `ee init`
├── ee.db                   # FrankenSQLite source of truth (WAL mode)
├── index/                  # derived Frankensearch index; `ee index rebuild` recreates it
├── config.toml             # checked-in project overrides
├── backups/                # default `ee backup create` root
├── discovery_policy.toml   # optional mesh discovery/responder policy
├── discovery_allowlist.toml / discovery_denylist.toml / respond_allowlist.toml
├── auto_enroll_overrides.toml  # reviewed mesh auto-enrollment overrides
├── playbook.yaml           # human-editable rules promoted into the project
├── memory.jsonl            # optional auto-export
└── README.txt

~/.local/share/ee/          # $XDG_DATA_HOME/ee when that is set
├── global/                 # the user-global lane (ADR 0069)
│   ├── ee.db
│   └── indexes/
└── models/                 # downloaded embedding models
```

Each workspace has its own store. Commands that take `--workspace` read and write `<workspace>/.ee/ee.db` unless `--database` names another file. The user-global lane is a separate store beside them: packs consult it whenever it exists, and label what they take from it.

---

## Memory Model

`ee` distinguishes four memory levels, each with its own scoring tilt and packing quota:

| Level | Examples | Decay | Packing priority |
|---|---|---|---|
| `working` | Active task notes, scratch, in-progress facts | fastest (1-day half-life) | low (suppressed across sessions) |
| `episodic` | "On 2026-03-12 the release failed because…" | medium (30 days for events, 90 for failures) | medium |
| `semantic` | Project conventions, architectural facts | slow (180 days) | high |
| `procedural` | Rules, anti-patterns, playbooks | slowest (365 days) | highest |

The half-lives are the `[learn.decay]` defaults shown under Configuration. Decay
maintenance applies the same rule at every level: a memory whose freshness ×
confidence × utility falls below `demote_threshold` is demoted, which halves its
importance and moves it down one level (`procedural` -> `semantic` ->
`episodic`; `episodic` and `working` keep their level), and below
`forget_threshold` it is tombstoned. Contradiction has no decay path of its
own: a `contradiction` outcome is harmful feedback, which lowers the memory's
confidence, one factor of that product.

Level changes are explicit lifecycle transitions, not silent rewrites. Automatic
paths include workflow close (`working` -> `episodic`), curate apply for repeated
observations (`episodic` -> `semantic`), curate apply for validated rules
(`semantic` -> `procedural`), `memory expire` for time-bound facts
(`semantic` -> `episodic`), and decay/tombstone maintenance. Manual transitions
use `ee memory level <id> --to <level> --reason <why>` and are restricted to the
same adjacent edges: `working` -> `episodic`, `episodic` -> `semantic`,
`semantic` -> `procedural`, and `procedural` -> `semantic`. Every successful
transition writes a `memory.level_transition` audit row with previous level, new
level, event, reason, evidence references, and a stable details hash.

Workflow closure promotes current working memories with importance at least
0.5 to episodic and logically expires lower-importance scratch, retaining its
body and provenance in history. Sealed, pending-review, expired, superseded,
and future-dated sources remain unchanged. Each promotion or expiry is audited
and queues index refresh in the same transaction.

Memory `kind` is orthogonal: `rule`, `fact`, `decision`, `failure`, `command`, `convention`, `anti-pattern`, `risk`, `playbook-step`, …

Every memory carries: `id`, `level`, `kind`, `content`, `content_hash`, `tags[]`, `confidence`, `utility`, `importance`, `created_at`, `last_seen_at`, `access_count`, `source_type`, `source_uri`, `evidence_spans[]`, `links[]`, `trust_class`.

Registry-backed kinds can also carry a typed sidecar with schema
`ee.memory.typed_fields.v2`. Use repeatable `--field NAME=VALUE` on
`ee remember` or `ee note`, or let `ee` extract explicit labels such as
`Family:`, `Chosen:`, `Command:`, `Condition:`, or `Scope:` from the body.
Explicit assignments override same-name extracted values. Bare prose stays
bare; `ee` does not fabricate machine fields.

Typed assignments also work with `ee remember --use-daemon --idempotency-key
<key>`. Start the workspace daemon with `ee daemon start --workspace . --json`,
then add those flags to a typed capture. The CLI checks daemon support before
sending the write. Retry an interrupted request with the same key and fields;
changing fields under a committed key produces an idempotency conflict.

| Kind | Typed fields |
|---|---|
| `failure` | `cause`, `regression_surface`, `reverted_at_sha`, `family` |
| `decision` | `options`, `chosen`, `rationale`, `supersedes`, `revisit_by` |
| `command` | `command`, `when_to_use`, `exit_meaning` |
| `rule` | `condition`, `action`, `exceptions` |
| `convention` | `scope`, `pattern` |
| `risk` / `anti-pattern` | `trigger`, `blast_radius`, `safer_alternative` |

`ee search` filters typed fields with `--kind <kind>` plus repeatable `--field`
operators: `name=value` for exact, `name~value` for contains, and `name^value`
for prefix. Indexed searches progressively widen retrieval when those filters
exclude the initial candidates, so matching memories deeper in either the local
or published global index can still reach ranking. Retrieval stops when the
scoring pool is filled, the backend is exhausted, or the per-index budget reaches
4,096 candidates. If that budget prevents filling the matching pool, the response
includes `search_filter_candidate_budget_exhausted` to mark potentially incomplete
filtered coverage. The full registry, bounds, indexed-field status, and v1-to-v2
compatibility notes live in
[`docs/memory-typed-fields.md`](docs/memory-typed-fields.md).

Attempt-family multiplicity is a separate source-of-truth ledger, not the
free-form typed `family` field. Record each sibling with the same `--family`
and declared denominator plus a unique slot/outcome, then retrieve the whole
family without a dummy query or an index rebuild:

```bash
ee remember "selected approach" --family release-v4 --of-n 3 \
  --attempt 1 --attempt-outcome selected --json
ee remember "timeout failure" --family release-v4 --of-n 3 \
  --attempt 2 --attempt-outcome rejected --json
ee remember "permission failure" --family release-v4 --of-n 3 \
  --attempt 3 --attempt-outcome rejected --json
ee search --family release-v4 --json
```

```bash
ee remember "Remote verification won the storage decision." \
  --kind decision \
  --field "chosen=RCH remote" \
  --field "options=local Cargo" \
  --field "options=RCH remote" \
  --json
```

Decision memories have a dedicated micro-ADR workflow through `ee decide`.
`record` creates or supersedes a decision chain head, `list` reviews current
heads, and `revisit` surfaces due or near-due decisions. See
[`docs/agent-ux/decide.md`](docs/agent-ux/decide.md).

### Memory lanes: workspace and user-global

Memories live in one of two lanes. The **workspace lane** is the default:
every row belongs to the workspace whose `.ee` store holds it. The
**user-global lane** is a separate store under the user data root
(`$XDG_DATA_HOME/ee/global`, falling back under `$HOME`) that shares
procedural knowledge across all of one user's workspaces — house rules,
hard-won anti-patterns, cross-project playbooks. It never crosses the mesh.

Rows enter the global lane two ways: authored directly
(`ee remember --global`), or promoted from a workspace
(`ee memory promote-global <id>`). Promotion is **copy-with-link** — the
origin workspace keeps its row and audit history; the global copy carries
`derived_from` provenance and its own feedback life — and it is
**evidence-gated**: only `human_explicit` or `agent_validated` memories
qualify, everything else gets a typed exit-7 refusal plan
(`--dry-run` previews the verdict without writing).

Promotion reuses an eligible exact-content twin. A sufficiently similar but
different lesson produces a pending merge candidate instead of another global
row. The proposal retains both texts and their origin provenance for review;
it changes neither the workspace memory nor the existing global memory.
The promotion report names the `mergeCandidateId` and provides a
`reviewCommand` selecting the global store. Inspect and approve the proposal
there before applying it. Apply rechecks the destination snapshot and refuses
stale proposals, so intervening edits cannot be overwritten by an older
approval. Dry-run reports the proposed action without creating a queue entry.

Precedence at retrieval is fixed: global rows compete in the same
pack/recall/primer/search sections as workspace rows, always labeled
(`storeLane=global`, provenance `source_type=global_store`); an
exact-content twin resolves workspace-wins; a genuine contradiction defers
to the operator via `global_lane_conflict_deferred` with both sides kept
visible. Two `[memory]` config keys control participation:
`include_global = false` stops reading the lane in a workspace, and
`participate = false` isolates a workspace in both directions. When the
lane is off or empty, retrieval says so with `global_lane_disabled`
instead of silently narrowing. See the
[trust model](docs/trust-model.md#global-knowledge-lane) for how the lane
sits in the trust taxonomy.

Current search and context packs can retrieve admitted global memories before
their global index is published, or while a healthy index lags behind its source
rows. This bounded lexical fallback reports `global_live_snapshot_lexical` and
preserves the lane's trust, privacy, and query filters. Read-only retrieval
leaves the source store, queued jobs, and persisted index unchanged. Explicit
historical requests and corrupt or incompatible indexes retain the
`global_index_unavailable` refusal instead of substituting current source rows.

Hybrid and semantic-only searches score global vectors when the request's
semantic model matches the global index producer and the index matches the
pinned global source generation. Best-effort hybrid search can still return
verified lexical matches for a different producer or a recoverable inference
failure. The hits carry lexical scores and the response identifies the fallback.
If the workspace is empty, the reported source mode reflects the engine that
actually searched the global store, including on a query with zero matches.

Strict hybrid and semantic-only searches with an active semantic execution
withhold the global lane when its index is missing, behind, or incompatible.
The response reports `global_index_unavailable` and keeps available workspace
matches. A model-free strict search of an empty workspace can also report
this condition. Reading the global lane never loads a second model.

---

## Context Profiles

Different tasks need different memory mixes. `--profile` currently selects one of the shipped context-packing profiles without bypassing trust or privacy:

| Profile | Bias |
|---|---|
| `compact` | Prioritizes procedural rules and known failure modes in a tight budget |
| `balanced` | Default mix across rules, decisions, failures, evidence, and artifacts |
| `grounding` | Uses balanced quotas and boosts HITS authority evidence when graph scores are available |
| `orientation` | Uses balanced quotas and boosts HITS hub memories when graph scores are available |
| `thorough` | Expands evidence and artifact coverage for higher-recall work |
| `submodular` | Uses the facility-location objective with thorough section quotas for deterministic diversity |

Output formats:

| Format | Use |
|---|---|
| `markdown` | **The token-tight prompt format for packs** — prepend text for agents and humans (smallest output) |
| `json` | Full structured contract for parsers |
| `toon` | Structured output with stable field order for parsers; **not** smaller than JSON for packs |
| `jsonl` with `--stream` | Incremental `ee.pack.stream.v1` frames |

For a context pack, prefer `markdown` when you want the most token-efficient
prompt material: a pack is a deeply nested structure, and TOON only compresses
uniform tabular arrays, so `--format toon` is typically *larger* than `--format
json` for packs and several times larger than `--format markdown`. TOON's token
savings apply to flat/tabular command outputs (e.g. `ee status`, `ee health`),
not to packs.

Stream consumers should read until a terminal frame. `kind: "cancelled"` can
still carry emitted items; `kind: "error"` is the hard failure path.

---

## CASS Integration

`ee` consumes `coding_agent_session_search` (`cass`) as the raw session source;
it does **not** duplicate the underlying store. An imported evidence span keeps
the source session and exact line range as provenance.

```bash
# Discover what cass has
ee import cass --workspace . --limit 50 --dry-run --json

# Real import (idempotent, resumable, ledger-tracked); read fields under .data
ee import cass --workspace . --limit 50 --json \
  | jq '.data | {status, sessionsDiscovered, sessionsImported, sessionsSkipped, spansImported, indexJobsQueued, indexRequiredAction}'

# Apply data.indexRequiredAction (the default workspace form is shown here)
ee index rebuild --workspace .

# Imported excerpts are now directly retrievable as evidence
ee search "<phrase from a prior session>" --workspace . --limit 20 --explain --json

# The same live-admitted excerpt can enter a pack without a synthetic memory
ee pack "<phrase from a prior session>" --workspace . --json

# Preview curation candidates without writing
ee review session <cass-session-id> --workspace . --propose --dry-run --json

# Persist proposals only after review, then validate and apply one
ee review session <cass-session-id> --workspace . --propose --json
ee curate candidates --workspace . --json
ee curate validate <candidate-id> --workspace . --json
ee curate apply <candidate-id> --workspace . --json
ee index rebuild --workspace .
```

An import has one request budget covering discovery, evidence capture, derivation,
and index publication. Set `--timeout-ms` to a positive number of milliseconds
to choose that total budget, for example
`ee import cass --workspace . --limit 50 --timeout-ms 7200000 --json` for two
hours. The default is `max(CASS subprocess timeout, 5 minutes) × (--limit + 1)`
plus the existing index rebuild allowance (`EE_INDEX_REBUILD_TIMEOUT_SECONDS`).
The per-CASS subprocess timeout remains a separate limit on each individual call.

On Unix, Ctrl-C (`SIGINT`) and `SIGTERM` stop the import cooperatively. Request
cancellation or expiry returns exit code **130** and an `ee.error.v2` envelope
with `error.code: "cancelled"` in JSON mode. The active session transaction rolls
back; earlier committed sessions, their evidence, and queued index work remain
durable. The import ledger records that committed progress. Rerun the same import
to finish remaining sessions and recover pending derivation/publication without
counting the committed evidence twice.

Fresh imported conversational spans (`user` and `assistant` text) have no memory
link, but remain searchable and directly packable when their live source row
passes current admission. Raw `tool_call`, `tool_result`, and non-text blocks
are quarantined from general search and pack indexing by default
(`search_eligibility = "quarantined"`) so noisy command/file outputs and
untrusted tool payloads do not pollute retrieval; verified failure-to-fix
sequences still feed structured incident cards and error-fingerprint repair
recall (`ee diagnose-error`, `ee pack --error-log`) with exact session and
line-range provenance. In JSON packs admitted excerpts are typed as
`entityKind: "evidence_span"`, retain their exact session and line-range
provenance, and never receive a synthetic `memoryId`. Curation is still how an
excerpt becomes a durable memory or procedural rule; rebuilding the derived
index after curation makes that new linkage visible to retrieval.

When a pack selects an ordinary imported user or assistant message, it can use
remaining token and result capacity to include the other half of that exchange.
The companion keeps its own evidence ID, content revision, and exact source
lines; `relevance: 0` and its `why` explanation identify it as unscored
conversation context. This works for adjacent messages and across up to 16
verified command-tool records in a bounded 256 KiB source window, including
completed execution/poll sequences. A completed tool failure can still provide
the context for an assistant's explanation.

Every source row is checked against its live CASS session and current admission
policy. Missing or overlapping lines, unsupported or mixed records, unfinished
tool calls, ambiguous call IDs, and instruction-risk or explicitly denied tool
records prevent completion. Tool bodies remain excluded from the pack. Explicit
pagination and positive relevance floors disable these unscored additions;
query filters, normal selection, and selected incident cards retain priority.
Search continues to return the original evidence spans, while pack assembly
adds an eligible conversational companion.

Required `cass` commands consumed (all with stable contracts):

- `cass health --json`
- `cass search "<q>" --robot`
- `cass view <path> -n <line> --json`
- `cass expand <path> -n <line> -C <ctx> --json`
- `cass capabilities --json`

If `cass` is missing, `ee` runs in degraded mode. Explicit `ee remember` records still work fully, and `ee status` clearly reports the missing capability with the install command.

---

## Beyond Coding

The same memory model works outside software when the work has durable facts,
recurring decisions, and cited sources.

| Domain | Useful memories | Typical source URI |
|---|---|---|
| Investment research | Thesis revisions, valuation methods, failed screens, peer sets | `sec-filing://...`, `earnings-call://...`, `analyst-note://...` |
| Legal work | Case rules, drafting conventions, negotiation outcomes, due-diligence steps | `case://...`, `pacer://...`, `westlaw://...` |
| Marketing analysis | Campaign retrospectives, A/B results, channel rules, segmentation methods | `ga4://...`, `mixpanel://...`, `campaign://...` |
| Product management | User research, launch retrospectives, personas, prioritization rules | `interview://...`, `linear://...`, `notion://...` |
| Security and incident response | IOCs, TTPs, response playbooks, detection-rule outcomes | `cve://...`, `mitre://...`, `incident://...` |
| Medicine or clinical operations | Guideline facts, near misses, differential-diagnosis procedures | `pubmed://...`, `guideline://...`, `emr://...` |
| Sales and account work | Call notes, objection patterns, account maps, qualification playbooks | `crm://...`, `salesforce://...`, `gong://...` |

For privileged domains, isolate by workspace, and take the workspace out of
the user-global lane entirely — a matter-confidential or patient-adjacent
workspace should neither read shared memories nor leak its own into them:

```bash
ee init --workspace ./matters/smith-v-jones --json
ee config set memory.participate false --workspace ./matters/smith-v-jones --json
ee init --workspace ./deals/2026-q3-acme --json
ee init --workspace ./positions/AAPL-long --json
```

With `memory.participate = false`, retrieval in that workspace reports
`global_lane_disabled` honestly instead of silently narrowing, and
`ee memory promote-global` refuses to move anything out.

`cass` is specific to coding sessions. For other domains, use direct `ee remember` calls or
structured imports through `ee import jsonl --source <file>`.

## Negative Evidence Ledger

For long-running optimization work, record failed attempts before they disappear
into a revert. The useful artifact is the attempt, why it lost, and the smallest
measurement or source that proves it lost. Failure memories now use typed
memory fields as the formal machine-readable convention: write `Family:`,
`Cause:`, and `Reverted at SHA ...` in the body so `ee remember --kind failure`
can populate the typed sidecar. Legacy tags remain useful for broad grouping,
but `ee search --kind failure --field family=<name> --json` is the precise
filtering surface. The canonical v2 field table and bounds are documented in
[`docs/memory-typed-fields.md`](docs/memory-typed-fields.md).

| Loop step | `ee` surface |
|---|---|
| Start a campaign | `ee init --workspace ./optimization/<campaign> --json` |
| Capture a failed attempt | `ee remember "...what lost and why... Family: <name>. Cause: <root>. Reverted at SHA <sha>." --level episodic --kind failure --source <artifact-uri> --json` |
| Cluster repeated failures | `ee playbook extract --workspace ./optimization/<campaign> --dry-run --json` |
| Promote a validated anti-pattern | `ee curate validate <candidate-id>` then `ee curate apply <candidate-id>` |
| Prime the next attempt | `ee pack "<next hypothesis>" --workspace ./optimization/<campaign> --profile thorough --format markdown` |

Example capture:

```bash
ee remember "Tried: page-level cache prefetch on btree leaf reads, 64-byte stride. \
Result: -8% on small-N reads from cache pollution, +2% on scan-heavy. \
Reverted at SHA 9af3c21. Family: aggressive prefetch, third failure in this family." \
  --workspace ./optimization/query-engine \
  --level episodic \
  --kind failure \
  --tags perf,prefetch,btree-leaf,cache-pollution,family-aggressive-prefetch,regression-small-n-read \
  --source "bench-run://2026-09-12T14:23/oltp-mixed-small-n" \
  --source "git-sha://9af3c21-pre-revert" \
  --source "flamegraph://artifacts/9af3c21/cpu-prof.svg" \
  --json
```

Useful tag prefixes:

| Prefix | Meaning |
|---|---|
| `family-<name>` | Approach family, such as `family-aggressive-prefetch`; canonical typed field is `family` |
| `regression-<surface>` | Where it lost, such as `regression-tail-latency` |
| `cause-<root>` | Inferred root cause, such as `cause-cache-pollution`; canonical typed field is `cause` |
| `reverted-at-<sha>` | Decision point or revert commit; canonical typed field is `reverted_at_sha` |

---

## Shadow Policy Inventory

Shadow policy surfaces are side-effect-free by default. The public inventory
contract is `ee.shadow_policy_inventory.v1`; it lists stable policy IDs,
domains, maturity, required inputs, supported cohorts, known degraded modes, and
whether the policy can be shadowed without changing user-visible output.

Initial inventoried policies include:

| Domain | Incumbent | Candidate |
|---|---|---|
| Pack selection | `incumbent.pack.mmr_redundancy` | `candidate.pack.facility_location` |
| Cache admission | `incumbent.cache.no_cache` | `candidate.cache.s3_fifo` |
| Verification admission | `incumbent.verification.rch_only` | `candidate.verification.environment_attestation` |
| Retrieval weights | static `[search]` config weights (not a shadowable policy id) | `candidate.retrieval.outcome_tuned_weights` |

Unsupported decision surfaces must abstain instead of promote or reject. The
current inventory records `unsupported.resource_profile_budget_admission` with
`abstentionReason=unsupported_policy_domain` until that decision plane has a
safe shadow implementation.

Use `ee shadow run --policy <policy-id>` to collect comparison evidence; the
global `--shadow` flag is reserved and no command reads it yet. A shadow run does
not promote or mutate live policy; `ee shadow promote` is the explicit apply step.

The retrieval-weights domain is the first with a full runnable loop:
`ee shadow run --policy candidate.retrieval.outcome_tuned_weights --json`
evaluates outcome-labeled evidence offline and persists an
`ee.shadow.retrieval_tuning_report.v1` report (abstaining honestly below the
evidence gate), a private source receipt, and a database evaluation attestation.
Use `--no-persist` to evaluate without saving files or audit rows.
`ee shadow promote [--dry-run]` verifies that evidence, configuration, and
source store still match the evaluator before applying the winner. A durable
audit intent precedes atomic config publication, making interrupted changes
recoverable. `ee shadow demote` restores the three tuning-owned weights while
preserving unrelated later config edits; an untouched config restores its
prior bytes exactly. Older reports without evaluator authority must be rerun.
Determinism is preserved because adaptation is an explicit config change — see
[docs/agent-ux/retrieval-adaptation.md](docs/agent-ux/retrieval-adaptation.md).

---

## Agent Harness Integration

### Claude Code

Add to your `AGENTS.md` or hook setup:

```text
Before starting substantial work, run:
  ee swarm brief --workspace . --json
  ee swarm work-packet --workspace . --include-rch --claim-gate --candidate <id> --json
  ee pack "<task>" --workspace . --read-only --max-tokens 4000 --format markdown

Before editing known files or a diff:
  ee recall --path <path> --workspace . --budget-tokens 400 --format markdown
  ee recall --diff HEAD --workspace . --budget-tokens 400 --json

When you discover a durable project convention:
  ee remember --workspace . --level procedural --kind rule "<rule>"

To retrieve relevant risk memory before a shell command:
  ee preflight check --cmd "<shell-command>" --workspace . --json
  printf '%s' "$cmd" | ee preflight check --stdin --workspace . --json

After a remembered rule helps or harms:
  ee outcome <id> --signal helpful
  ee outcome <id> --signal harmful
```

Managed hooks inject recall, orientation, journal, and capture context only.
They never intercept or deny shell commands. Preview the managed memory hooks
before installation:

```bash
ee hook claude-code --print --workspace . --json
ee hook claude-code --install --workspace . --json
```

The `ee pack`, `ee recall`, and hook-install JSON outputs are stable and parseable.

Managed SessionStart and pre-edit hooks try the workspace daemon first, then
fall back to local retrieval if it is unavailable. Start it explicitly with
`ee daemon start --workspace . --json`; each workspace has its own socket.
These memory reads remain available while the neural model warms. Use
`ee hook status --workspace . --json` to inspect the last invocation and its
degradation messages. Stop an idle daemon with `ee daemon stop --workspace .`;
a daemon retaining a neural model can use more than 1 GB of RAM.

For repeated read-only packs in one session, start the daemon, wait until
`ee daemon status --workspace . --json` reports `data.warm.posture` as `ready`,
then add `--use-daemon` to `ee pack`. On one Linux worker the median pack took
708 ms with a warm daemon and 3155 ms without, with the same pack hash
(`bd-5oa5m`). Instant and explicit lexical-only requests can use the daemon
without waiting for its semantic model. Read-only hybrid packs can also use
the daemon before model readiness when the source fits the bounded complete
lexical snapshot path, including deferred memories with a missing or stale
index. This path reports `search_live_snapshot_lexical`, leaves publication
jobs pending, and does not prepare or download a model. Strict semantic,
historical, incomplete-source, and integrity-rejected requests retain their
existing refusal or local fallback behavior. Other embedding-based requests
fall back while the daemon is warming and name the fallback in `degraded`
(`bd-snkcp`).

Pack and search JSON also report `data.servingPath`, `data.retrievalPath`, and
`data.fallbackReason`, so timing is not the test of whether routing succeeded:

| `servingPath` | Meaning |
| --- | --- |
| `in_process` | The CLI executed the request locally. |
| `daemon` | The daemon executed the request. |
| `hybrid` | The daemon supplied retrieval; the CLI assembled and, when requested, persisted the pack. |
| `in_process_fallback` | Requested daemon execution could not be used; canonical local execution completed the request. |

`retrievalPath` is `daemon` for accepted daemon retrieval, otherwise `in_process`.
`fallbackReason` is `null` on success or direct local execution and a stable
code on fallback, such as `daemon_socket_unavailable`, `daemon_warming`,
`daemon_deadline_exceeded`, or `daemon_method_unauthorized`. The existing
`degraded` entries retain the readable explanation and repair advice. These
delivery fields do not change the pack hash or prompt text.

The CLI's pack daemon route accepts existing neutral and scoring feedback
through the versioned `ee.daemon.pack_search.response.v2` handoff. The client
validates the complete feedback content, the calibration inputs actually used
by retrieval, the scoring reference time, and the source generation against
its pinned snapshot before accepting candidates. Changed or unverifiable
state retains canonical local fallback (`daemon_handoff_rejected`); an older
daemon must be restarted to provide the v2 contract. Pack assembly and
persistence still have one owner in the client. The performance benchmark now
defaults to mixed neutral/helpful/harmful feedback and offers explicit empty
and neutral controls. The benchmark used version `0.20.0` of `ee` on Linux x86_64 (64-vCPU AMD EPYC 7282, 252 GiB RAM, release SHA-256 `5efac084…`/`6baa7860…`, offline `potion-multilingual-128M`, 21 randomized paired trials).
10,000-memory `ee pack --use-daemon` passed ADR 0052 at 2.77x median speedup (2108.0 ms cold vs 760.0 ms warm, 95% CI 2.73x–2.80x; empty 2.77x, neutral 2.74x; 21/21 pack-hash parity, peak RSS 921 MiB) and `ee search --use-daemon` achieved 6.19x (1977.2 ms vs 319.4 ms, 95% CI 6.11x–6.25x, peak RSS 931 MiB; 0 fallbacks, negative fallback twin verified; cold search remains above the separate 1500 ms exclusive cold-start ceiling).

Daemon search advertises `ee.daemon.search.response.v4`, whose strict
`reuseContract` reports generation-scoped index readers with per-request
source admission. Updated clients also accept the unchanged v3 contract from
an older running daemon. Restart the daemon after upgrading the binary to
activate resident-resource changes; both response schemas are available from
`ee schema export`. See the [migration notes](docs/migration_v0_1_to_v0_2.md#daemon-resident-search-response)
for the exact contract and fallback behavior.

### Codex

Codex shells out, so the same calls work. `ee pack "<task>" --json` can be
inserted directly into a system or developer message. Use `ee recall --path`
as the pre-edit surface and preview managed hooks with:

```bash
ee hook codex --print --workspace . --json
ee hook codex --install --workspace . --json
```

### MCP

The MCP manifest is available so agents can discover the CLI contract
from default builds:

```bash
ee mcp manifest --json
ee mcp serve-stdio
ee mcp validate --json
```

When the `mcp` feature is not enabled, the manifest succeeds and reports
`capabilityGap.code=mcp_feature_disabled` for the stdio adapter. Build with
`cargo build --release --features mcp` from source when you need the adapter.
The feature gates the in-tree synchronous JSON-RPC stdio adapter; it does not
link `rust-mcp-sdk` because that SDK currently requires Tokio, which is outside
this crate's allowed runtime stack.
The manifest mirrors the CLI contracts for tools such as `ee_context`, `ee_search`,
`ee_remember`, `ee_outcome`, `ee_curate_candidates`, and `ee_memory_show`.
Default builds keep `ee mcp serve-stdio --json` discoverable and return the
same `mcp_feature_disabled` capability gap instead of starting an adapter.
Feature-enabled builds use `ee mcp serve-stdio` to run the JSON-RPC stdio
server; MCP clients should then speak the protocol over stdin/stdout.
`ee mcp validate --json` checks that manifest contract against the public schema
without starting the stdio adapter. Schemas match CLI JSON exactly; the CLI is
the compatibility contract.

### Plain humans

Use it from a shell.

---

## Privacy & Trust

### Redaction

Secrets are detected before storage. Default redaction classes: `api_key`,
`jwt`, `password`, `private_key`, `ssh_key`, `aws_secret`, `oauth_token`.
Redacted spans are replaced with stable placeholders; the original is not
written to disk.

```bash
ee remember "DATABASE_URL=postgres://user:hunter2@host/db"
# stored as: "DATABASE_URL=postgres://user:***REDACTED:password***@host/db"
```

Redaction levels:

| Level | Typical use |
|---|---|
| `none` | Local inspection only |
| `minimal` | Storage and context JSON default posture |
| `standard` | Export and handoff artifacts |
| `strict` | Shared artifacts with body truncation |
| `paranoid` | Support bundles and public diagnostics |

### Trust classes

Memories carry a trust class that affects packing priority:

| Class | Source | Initial confidence |
|---|---|---|
| `human_explicit` | User-typed `ee remember` | 0.85 |
| `peer_human_attested` | Signed origin from an active team member whose store declared `human_explicit`; this attests the member's declaration, not who typed it | 0.75 |
| `agent_validated` | Agent assertion + outcome confirmation | 0.65 |
| `agent_assertion` | Agent assertion, no validation | 0.50 |
| `cass_evidence` | Imported session span | 0.45 |
| `legacy_import` | Old Eidetic Engine artifact | 0.30 (caps until validated) |

Advisory priority at retrieval time:

| Tier | Packing behavior |
|---|---|
| `blocked` | Excluded because of policy, secret risk, or prompt-injection match |
| `quarantined` | Held for curation review |
| `degraded` | Lower rank because freshness, contradiction, or evidence is weak |
| `advisory` | Low-confidence hint |
| `clear` | Normal ranking |

Lifecycle rules, advisory priority, and prompt-injection handling are specified
in [`docs/trust-model.md`](docs/trust-model.md); ADR 0009 as amended by ADR 0086
TC-D7 remains the canonical trust taxonomy.

### Prompt-injection guard

Before packing, EE screens stored memories for role overrides, hidden-prompt
requests, credential requests, and authority claims. Matching memories are
omitted with policy explanations; their stored contents remain available for
inspection. The check also covers graph, focus, and global memory inputs.

This is a conservative pattern check: quoted or negated override phrases can
also be omitted. Ordinary command-risk notes remain recallable, and EE never
uses these matches to deny shell execution. See the [trust model](docs/trust-model.md)
for the boundary and its limitations.

### Mesh sharing posture

Outbound sharing goes through policy and an authenticated canonical preview
before lane grants. Lane-consent commands use the opaque enrolled `peerId`, not
a raw Tailscale node key.

| Surface | What to use |
|---|---|
| Deterministic preview | `ee mesh preview-grant <peer-id> --lane metadata --json` |
| Explicit JSON grant | Pipe `.data.preview.approvalToken.value` from `preview-grant --issue-approval-token --json` into `ee mesh grant <peer-id> --lane metadata --preview-token-stdin --json` |
| Narrow one lane | `ee mesh revoke-lane <peer-id> --lane metadata --json` |
| Discovery consent | `ee mesh discovery-policy --explain --json` |
| Share preview | `ee share preview --peer <peer> --json` |
| Trusted-team product | `ee team create` / `invite` / `join`, then `ee team steward once` |
| Operator docs | [`docs/team/quickstart.md`](docs/team/quickstart.md), [`docs/mesh/share_preview.md`](docs/mesh/share_preview.md), [`docs/mesh/peer_policy.md`](docs/mesh/peer_policy.md) |

---

## Backup & Restore

```bash
# Create a hashed backup, including graph snapshots, witnesses, and result-cache rows
ee backup create --label pre-refactor --json

# Portable redacted JSONL export
ee export --output-dir ./ee-export --redaction standard --json

# List
ee backup list

# Inspect contents without restoring
ee backup inspect bk_01HQ4… --json

# Restore to an isolated side path, replaying graph cache by default
ee backup restore bk_01HQ4… --side-path ~/ee-restored/
```

Backups preserve identifiers by default. With `--redaction standard` or
`--redaction paranoid`, restore assigns new memory IDs. These backups omit
graph caches because the nodes would still refer to the original IDs.

**Keep archives with raw files private.** In 0.20.1, `--include-derived` could
copy `derived/shards/*.db`, `derived/index/`, and `derived/lab/episode_files/`
even with `--redaction paranoid`. Lab files could come from other workspaces.
In that release, `derived/graph/` could also contain original memory IDs
even **without** `--include-derived`. Restore skips incompatible graphs
but leaves the original archive intact.
For sharing, make a fresh redacted backup without `--include-derived` and review it.
For private lab replay, use [`--include-derived --redaction none`](docs/redaction_levels.md#cli-examples).

The portable record stream currently preserves the workspace, memories, tags,
memory links, attempt-family lineage, and audit rows. It does **not** yet claim
lossless recovery of every durable table. Each create/export response and
`manifest.json` includes `recoveryInventory`, reconciled against the live
migrated schema with an exact row count and disposition for every table. If a
required table has non-empty rows that are not represented in restore
artifacts, creation returns `status: "partial"`, verification posture is
`incomplete_source_coverage`, and `degraded[]` names the affected tables. Do
not treat that artifact as a complete recovery point.

New backups include authenticated audit-history chunks with all audit columns,
including global events and nullable targets. Restore loads them before appending
new import events and preserves the durable workspace ID while binding it to the
side path. Unchanged rows retain their IDs, timestamps, and original chain hashes.
Redaction produces a transformed local chain; the signed chunks retain the source
hashes separately as historical evidence. Learning proposals retain their full
source-memory references so normal validation and recipe promotion can continue
after recovery. The portable JSONL importer alone does not replay audit history.
Backups created before audit-history capture must be recreated; verification
rejects an archive that lacks this required asset.

The signed manifest also carries the selected workspace's stored name, original
timestamps, and repository/subproject scope. Restore preserves that metadata
and binds the workspace ID to the new side path; `ee workspace resolve` reads
the restored identity. Repository metadata describes the source checkout:
restoring memory does not recreate a Git checkout. Metadata follows the backup's
redaction policy. Archives missing this metadata must be recreated. A backup of
one workspace in a database containing additional workspace rows remains partial.

Copying `.ee` to another directory does not rebind its stored workspace identity.
List, search, resume, and workspace resolution report `workspace_identity_mismatch`
when a local store belongs to another path; status and doctor explain the same
recoverable condition. Follow the returned `ee memory list --workspace ...
--database ... --json` command to read the existing identity explicitly. Neither
`ee init` nor `ee workspace alias` relocates old memories. Authenticated backup
restoration into a fresh side path remains available. For an existing moved
single-workspace `.ee` store, explicit in-place recovery is also available:

```bash
ee workspace rebind --workspace /new/project \
  --expected-workspace-id wsp_00000000000000000000000000 \
  --expected-source-path /old/project \
  --source-keys-dir /new/project/.ee/keys --json
```

Use the actual stored ID and former path reported by the mismatch diagnostic.
The first invocation only previews. Supply existing source authentication keys
from the store you intend to recover; they must match the moved store's current
key material. The command never creates missing keys. Review `data.plan`, then
repeat the command with `--apply-plan` set to its exact `planHash` token.

Apply changes the stored workspace address and repository scope together with
an audit record. It preserves the workspace ID, memory and rule IDs, provenance,
sealed history, and current/retired authentication keys. Wrong identities,
foreign keys, changed bindings, stale commitments, symlinked local stores, and
ambiguous multi-workspace stores are refused. This proves possession of the
selected source key; it does not freshly authenticate every historical row.

The result includes an explicit index-rebuild command and a rollback-preview
command for use after returning the store bundle to its previous physical
location. Rebind does not move files or rebuild indexes. Existing copied indexes
remain subject to their normal corpus, generation, model, and security checks;
destination-specific cache identity prevents reuse of the original store's
cached packs.

Authenticated backup assets also preserve memory seals (including reveal
history), source quarantine and release history, certificate records, and the
durable agent registry. Restore retains their original chronology. Sealed
content remains withheld and excluded from search and packs even under full
redaction. Restoring a certificate preserves a historical claim; it does not
verify its payload or signature. Referenced certificate files are not copied.
Source quarantines retain their diagnostic and release state. Redaction that
would merge distinct source identities is rejected rather than dropping history.

Backups also preserve sentinel specifications, tripwires and their check history,
reflection request replay state, adopted situations, debt snapshots, and stored
plan recipes. Restore preserves consumed reflection requests without issuing new
challenges or copying reflection keys. Sentinel results start cold: run fresh
checks against the restored workspace before requesting a pack with
`--require-fresh-sentinels`. A redaction level that would change an operational
sentinel predicate or tripwire condition is refused before backup publication.
Historical report hashes retain their original meaning after text redaction.
Stored plan recipes are available through `ee plan recipe list`, `ee plan recipe
show <id>`, `ee plan explain <id>`, and `ee plan recommend "<task>"`, scoped to
the selected workspace. Recommendations use Frankensearch text and semantic
retrieval with maturity, recorded recency, and evidence components. JSON includes
scores and provenance; `--min-score` filters ranking scores, not calibrated
confidence. Missing semantic models fall back to lexical retrieval with a
degraded entry. Stored instructions have unknown effects and are never executed
by recommendation. Native procedural rules from the selected workspace also
participate, with their recorded maturity, source memories, and scope. Deprecated,
superseded, and tombstoned rules are excluded. Directory and file-pattern rules
retain their scope restriction; a text match does not prove that the task's files
fall within that scope.

To save instructions explicitly, initialize the workspace and create a draft:

```bash
ee plan recipe save "Release verification" --workspace . \
  --when "Preparing a release" \
  --step "cargo fmt --check" --step "cargo test" \
  --evidence-uri "ee://evidence/release-review" --json
ee plan recommend "prepare a release" --workspace . --json
```

`save --dry-run` previews redacted instructions without writing. A saved recipe
starts at draft maturity with no earned confidence; saving commits the recipe
and its audit record together and never runs the supplied instructions.

Learning proposals can use the same store after normal validation:

```bash
ee learn experiment propose --workspace . --json
ee curate validate <candidate-id> --workspace . --json
ee curate apply <candidate-id> --workspace . \
  --as-recipe "Release verification" --when "Preparing a release" --dry-run --json
ee curate apply <candidate-id> --workspace . \
  --as-recipe "Release verification" --when "Preparing a release" --json
ee why plan <recipe-id> --task "prepare a release" --workspace . --json
```

Recipe promotion accepts rule and procedure candidates. The proposal content
becomes one instruction, retaining its source references. The recipe, candidate
transition, and audit commit together; replay returns the existing recipe.
Review does not establish execution success, so the recipe starts as a draft
with zero earned confidence. `ee plan explain <id> --task "..."` uses the same
explanation path: current matching score, rank, provenance, up to five ranked
alternatives, and an explicit no-match result when applicable. Without `--task`,
the explanation describes stored instructions and evidence only.

For backups that preserve memory IDs, `ee backup create` includes graph
snapshots, algorithm witnesses and cached results by default. Restore preserves
each snapshot's status and timestamps. Archived snapshots stay archived and
cached results keep their original expiry. Use `--include-graph-cache=false`
to omit these files or `ee backup restore --skip-graph-cache` to skip replay.
To rebuild snapshots, run `ee graph snapshot refresh --graph all` in the
restored workspace.

Missing index manifests are reported as degraded.
`ee backup verify <backup-path> --workspace <source-workspace>`
authenticates the complete manifest and checks every listed artifact's hash.
The selected workspace supplies the trusted keys; the manifest cannot choose
them. Restore uses the same check and validates copied records before import.
It assembles the restored store in a private staging directory and publishes
`.ee` only after every restore phase succeeds. A failed attempt preserves its
staging artifacts for inspection and does not expose a partially restored DB.
Existing destination stores are never replaced. Restore rebuilds search indexes
from the complete staged corpus before publication, so the restored memories
are searchable immediately.
Failed verification returns exit code 5 and `success: false`, retaining the
individual issues in `data.issues`; warning-only verification stays exit-zero.
Unsigned manifests, including older backups, cannot pass verification or be
restored; recreate them with the source keys available. If authentication is
unavailable, a memory-only emergency export remains visibly partial and
unverified. Recovery requires the original signing keys, either from the source
workspace or from an explicit encrypted key export. `recoveryInventory` separately
states source coverage, so authenticated integrity does not imply completeness.

Export authentication keys while the source workspace is still available. Keep
the encrypted artifact separately from ordinary data backups and retain its
long, unique passphrase in your password manager. Passphrases are accepted only
on stdin (12–1024 characters); a terminal newline is removed, but spaces are
preserved. For example, redirect a protected passphrase file into each command:

```bash
ee backup keys export --workspace /source/workspace \
  --output-dir /safe/new-key-backup --passphrase-stdin --json < /private/passphrase

# After losing the source, recover keys without initializing a new database.
ee backup keys import --workspace /recovery-auth \
  --input /safe/new-key-backup/store-auth.recovery.json \
  --passphrase-stdin --json < /private/passphrase
ee backup verify /safe/data-backup --workspace /recovery-auth --json
ee backup restore /safe/data-backup --workspace /recovery-auth \
  --side-path /recovered-workspace --json
```

Both key commands support `--dry-run` without creating files or directories.
Export refuses an existing output directory; import refuses any existing key
file. The envelope uses PBKDF2-HMAC-SHA256 (600,000 iterations) and
ChaCha20-Poly1305 with random salt and nonce. It contains the current key and up
to four retired keys; export again after rotation before relying on backups
signed by a new key. It cannot recover keys already evicted from that window.
Recovered keys are published with owner-only permissions. Ordinary redacted
data backups contain neither plaintext keys nor the recovery envelope. Mesh
enrollment credentials are a separate recovery concern.

#### Recover a legacy database with misordered catalog rows

Some older stores still open in EE but stock SQLite reports
`malformed database schema (idx_curation_candidates_workspace) - no such table`.
An index or trigger can precede its owning table or view in the on-disk catalog. The following
commands use Python 3 and its stock SQLite library (3.38 or newer) to inspect
the physical row order and recover a separate database file.

```bash
python3 scripts/recover_sqlite_catalog.py /workspace/.ee/ee.db
python3 scripts/recover_sqlite_catalog.py /workspace/.ee/ee.db --output /recovery/ee.db
```

Inspection exits 0 when the catalog has no misplaced indexes or triggers, 1 when it finds
them, and 2 on error. Recovery takes a read-only snapshot including committed
WAL pages. It moves misplaced index entries and affected trigger groups in
the copy, preserving trigger load order within each table or view. It then
reopens that copy with stock SQLite and checks the schema, indexes, data, and
foreign keys. Success publishes an owner-only file at a new path. Use a
destination directory on a filesystem that supports hard links. The source
workspace stays in service. This procedure recovers the database file only;
workspace signing keys and other assets follow the backup procedures above.

JSONL import and backup restore replay memory relationships with their weights,
confidence, evidence counts, origin, metadata, and original timestamps. Redacted
endpoints map to the corresponding restored memories. JSONL reports include
`linkRecords`, `linksImported`, `linksSkippedDuplicate`, and
`linksSkippedConflict`. Repeating an import adds no duplicate links; conflicting
IDs, edges, or endpoint memories preserve existing state and produce an issue.
Invalid memory IDs, levels, kinds, content, secret-bearing bodies, scores,
Bayesian posteriors, and link records reject the import before creating storage,
including in `--dry-run`. The preview validates the archive payload; native-trust
authentication, destination conflicts, and index publication are checked during
the applied import. Rejected JSONL
imports return exit code 5 and `success: false`, with details in `data.issues`.
Native artifact authentication covers the exact emitted memory, tag, and link
records in order; changing, appending, removing, or reordering these records
invalidates the authentication required to preserve local human trust. Other
durable families still follow the coverage limitations above.

Memory imports preserve the original creation and modification timestamps,
including after restoring Bayesian posteriors or tombstones. Missing modification
times use the tombstone time when present, otherwise the creation time; missing
validity starts use the creation time. Temporal fields are checked before storage
is created. Reimport preserves existing rows and reports conflicting timestamps.

Exports also carry each memory's `logical_id`, preserving revision chains and
attempt-family membership across restoration. Redacted roots resolve to the
corresponding restored memory IDs. A revision archive must include its root,
with at most one live head per chain. Missing or inconsistent roots reject the
preview before storage is created; conflicting destination chains reject the
applied import before any memory or link is inserted. Records without a
`logical_id` describe singleton memories.

---

## Performance

Canonical hardware class: `mac-m3-pro` (`benches/baselines/hardware_classes.toml`).
Measured on a 2024 MacBook Pro M3 against a workspace with 25 projects, 14k
memories, 8k imported CASS sessions, and about 120k indexed documents. CI and
release tooling should only update these rows with artifacts from the same
hardware class.

**These rows are historical (last synced 2026-05-13) and are not currently
reproduced by release tooling.** A 2026-09-02 probe of the public `v0.14.4`
binary measured roughly 2 s wall for `ee search`, `ee pack`, and `ee status`
on a 9-memory workspace, because every process re-verifies and fully loads
the Model2Vec model before answering. That probe ran on an Apple M4 host,
which is **not** the `mac-m3-pro` class the table above was measured on, so
it does not refute those numbers on their own hardware; it does show the
per-command fixed cost the table omits. Treat the table as a
historical/advisory reference on the `mac-m3-pro` class; release gating uses the
reproducible RCH benchmark profiles below until fresh attested raw `mac-m3-pro`
samples are collected.

**One row needs more than that blanket caveat, because hardware class cannot
explain it.** `ee import cass --limit 50` is listed below at a 4.1 s p50, and
the Quick Start above tells a first-time user to run that command. A probe of
the public `v0.16.0` binary measured `ee import cass --limit 3` at **53.99 s**
(about 18 s per session, for 3 real Claude Code sessions producing 4,919 spans).
`bd-reality-core-convergence-1azkt.48` (closed 2026-11-15) batched initial CASS
evidence preparation on `main`, measuring **`0.160 s/session`** (`1.60 s / 10 sessions`)
in `cass::import::refresh::batch::preparation_tests` on `worker-01`.

The frozen historical `perf_v0_2.json` row below (`4.1 s` for 50 sessions)
remains as the historical baseline snapshot (~8 s extrapolated at `0.160 s/session`).
Pre-`.48` public release binaries still execute the unbatched path, so if you
are importing a real history with an older release binary, test `--limit 3`
first to measure your own rate.

<!-- perf:begin hardware-class=mac-m3-pro baseline=benches/baselines/perf_v0_2.json -->
| Operation | Hardware class | p50 | p99 |
|---|---|---:|---:|
| `ee remember` (single record) | `mac-m3-pro` | 8 ms | 22 ms |
| `ee search "<q>"` (hybrid) | `mac-m3-pro` | 38 ms | 110 ms |
| `ee pack "<task>"` (markdown, 4k tokens) | `mac-m3-pro` | 95 ms | 240 ms |
| `ee why <id>` | `mac-m3-pro` | 25 ms | 100 ms |
| `ee init --workspace <dir>` (clean) | `mac-m3-pro` | 100 ms | 250 ms |
| `ee audit timeline --limit 1000` | `mac-m3-pro` | 35 ms | 100 ms |
| `ee import cass --limit 50` (cold) | `mac-m3-pro` | 4.1 s | 11 s |
| `ee graph centrality-refresh` (PageRank, 5k links) | `mac-m3-pro` | 350 ms | 2.0 s |
| `ee index rebuild` (full) | `mac-m3-pro` | 18 s | 41 s |
| 4 concurrent audited memory writers | `mac-m3-pro` | 120 ms | 350 ms |
Last synced: 2026-05-13T12:52:12Z from sha256:2f22c02b88f0e6fb743acbaad82230ee7fcfe54d77a3df1aeee50eaca5e2b21c
<!-- perf:end -->

Benchmark profiles are explicit so agents and CI can pick the right cost tier:

```bash
# Small no-mock smoke run, suitable for agent closeout through rch
TMPDIR=/tmp RCH_REQUIRE_REMOTE=1 rch exec -- \
  env TMPDIR=/tmp CARGO_TARGET_DIR=/Volumes/USBNVME16TB/temp_agent_space/cargo-target \
  ./scripts/bench.sh --profile ci-smoke --json

# Broader nightly profile over all benchmark groups
./scripts/bench.sh --profile nightly

# Exploratory large-machine run for 256GB+/64-core hosts
./scripts/bench.sh --profile stress

# J9 broad regression wrapper pinned to benches/baselines/perf_v0_2.json
./scripts/bench_perf_regression.sh --profile nightly --check-regression

# SRR6.46 auto-enroll performance baseline contract
EE_BENCH_BASELINE_FILE=benches/baselines/auto_enroll_perf_v0.json \
  ./scripts/bench.sh --profile auto_enroll --json --check-regression
./scripts/e2e_overhaul/auto_enroll_perf_gate.sh
```

Budgets are currently advisory while deterministic scale fixtures stabilize.
The harness emits `ee.perf.v1` JSON with profile, workload, artifact paths,
latency fields, resource fields when available, and regression status. A J10
coverage test keeps every row in the table above tied to a benchmark/baseline
or an explicit advisory marker. Profiles can become release-blocking once their
fixture variance is low enough for CI.

Performance and resource posture commands:

| Command | Use |
|---|---|
| `ee perf compare --baseline <baseline.json> --candidate <candidate.json>` | Compare normalized perf artifacts |
| `ee perf budget check --profile <name> --report <artifact.json>` | Check one artifact against a host profile |
| `ee perf explain-latency --surface search\|context --report <artifact.json>` | Explain search/context latency stages and cache posture |
| `ee diag host-profile --json` | Redacted host/resource profile inputs |
| `ee diag plan-cache --json` | EQL query plan-cache counters |
| `ee status --skyline --json` | Knowledge skyline posture when graph support is available |

### Codex RCH Workaround

Some Mac Codex sessions may still find an older `rch` on `PATH` or report the
Codex hook as not installed. Until that local installation is upgraded, keep
using the repo wrapper and pass the current RCH client as the wrapper binary:

```bash
RCH_VISIBILITY=summary \
scripts/rch_verify.sh --pinned-franken-stack --treeish HEAD \
  --summary --no-write \
  --rch-bin /Users/jemanuel/.local/bin/rch-manifestfix-20260605-5 -- \
  cargo test --locked --lib \
  search_sync_attaches_rebuilt_lexical_index_for_literal_queries -- --nocapture
```

Do not use `/Users/jemanuel/projects/remote_compilation_helper/target-local/release/rch`
directly from this Mac; that path can contain a Linux worker artifact and fail
with `exec format error`.

RCH rewrites the local USB-NVMe `CARGO_TARGET_DIR` to a worker-local target path
for remote execution, so the external-drive setting is safe for both local
artifact retrieval and remote Linux workers. `TMPDIR=/tmp` is still required:
the Mac USB scratch path is not present on Linux workers, and Rust tests using
`tempfile` inherit `TMPDIR`.

---

## Troubleshooting

### `error: search index is stale`

The DB has advanced past the index generation. Rebuild:

```bash
ee index rebuild --workspace .
```

### `error: cass binary not found` / `cass_unavailable`

Two different conditions share this area, and the error text distinguishes
them. Read it before acting.

**`cass` is genuinely absent.** Install it, or turn CASS import off:

```bash
# Install
cargo install --path /dp/coding_agent_session_search

# Or disable in your config file
# [cass]
# enabled = false
```

**`cass` is installed somewhere `ee` will not execute from.** The error names
the path it found and reports `cass_unavailable`. Import discovery trusts only
`/usr/local/bin`, `/usr/bin` and `/opt/homebrew/bin`; HOME-relative locations
are excluded on purpose, so that a writable HOME cannot make `ee` run a planted
binary. Note that `cargo install` puts `cass` in `~/.cargo/bin`, which is one
of the excluded locations — installing it that way does not make it
discoverable by itself.

Opt in explicitly with the absolute path the error reported. Either route
works for `ee import cass`, `ee status` and `ee doctor` alike:

```bash
# Durable: add it to your user config, ~/.config/ee/config.toml. A workspace's
# own .ee/config.toml cannot set it: `ee import cass` executes this path, so a
# cloned repository must not choose it (#67). There is no `ee config set` key
# for this yet; edit the file.
mkdir -p ~/.config/ee
printf '[cass]\nbinary = "%s/.cargo/bin/cass"\n' "$HOME" >> ~/.config/ee/config.toml

# Or for a single process
EE_CASS_BINARY="$HOME/.cargo/bin/cass" ee import cass --workspace . --json
```

`EE_CASS_BINARY` takes precedence over the config value when both are set.

The path is still validated on every use: absolute, named `cass`, no symlinked
component, and executable. Confirm it took effect with:

```bash
ee doctor --workspace . --json | jq '.data.checks[] | select(.name == "cass")'
```

`ee` continues to work without `cass`; explicit `ee remember` is unaffected.

### `error: migration required`

The schema version on disk is older than the binary expects. Run initialization
again to apply the migration path:

```bash
ee init --workspace . --json
```

Failed migrations leave clear recovery instructions in stderr and stop before a
partial apply.

### `error: workspace ambiguous (3 candidates)`

The current path resolves to multiple registered workspaces. Disambiguate it
explicitly:

```bash
ee workspace list
ee workspace alias --pick <id> --as <name>
ee --workspace <name> pack "..."
```

### `EE_FS_BOUNDARY` sandbox errors

When `ee` runs inside a workspace-only OS sandbox where ancestor directories above
the workspace cannot be opened or synced, set `EE_FS_BOUNDARY` to an existing
absolute directory path (see [`docs/env_vars.md`](docs/env_vars.md)). Empty or
relative values, `..` traversal in the boundary or target path, paths outside
the boundary, and symlink targets that escape the boundary fail closed; leaving
`EE_FS_BOUNDARY` unset preserves ordinary filesystem walks.

### `error: embed model not loaded`

The semantic stack is in degraded lexical-fallback mode because the bundled
local Model2Vec model could not be loaded or an explicit fault-injection path
was set. Default installs use the pinned `potion-multilingual-128M` model from
Frankensearch. Resolution checks `EE_EMBED_MODEL_DIR` first, then the verified
local `source_uri` of a matching available workspace model-registry row, then
the machine registry layout under `models/model2vec/`, then the legacy cache,
and only then permits a one-time download. Registry selection verifies the
pinned model identity, frozen manifest, dimension, cosine metric, and persisted
content hash. `EE_EMBED_DOWNLOAD=off` forbids that network step without
disabling a verified local model. Pre-populate either supported cache layout or
register another verified local path for an air-gapped host, then re-embed:

```bash
ee index reembed --workspace .
```

You can also keep running lexical fallback; `ee status` and `ee doctor --full`
show the degraded capability. `EE_EMBED_MODEL_PATH` is a diagnostics/fault
injection knob, not the model loader.

### Choosing a local embedding model

`ee model fetch` supports three pinned Frankensearch Model2Vec models:

| Fetch name | Dimensions | Download size | Language coverage |
| --- | ---: | ---: | --- |
| `embedding-default` / `potion-multilingual-128M` | 256 | about 531 MB | Multilingual default |
| `potion-base-8M` | 256 | about 31 MB | English |
| `potion-base-32M` | 512 | about 131 MB | English |

The `minishlab/`-prefixed names are also accepted, case-insensitively. The
smaller models reduce the model assets that must be loaded; EE-specific
latency, resident memory, and retrieval-quality comparisons are not yet
qualified. Frankensearch supplies each model's pinned revision, file hashes,
preprocessing contract, and execution certificate.

For an initialized workspace, fetching a model also selects it atomically in
that workspace's registry. Previously selected local embedding rows remain
available for inspection with `disabled` status. Their artifacts and existing
indexes are retained. Model selection and its audit commit together; a failed
fetch or registration leaves the previous selection in place.

```bash
ee model fetch potion-base-8M --workspace . --json
ee index reembed --workspace . --json
EE_EMBED_DOWNLOAD=off ee search "release verification" --workspace . --json
```

Switching models requires `ee index reembed` (or a complete `ee index rebuild`)
before semantic retrieval can use the old corpus. The 8M and default models
both have 256 dimensions but different embedding spaces, so their vectors
remain incompatible. The Frankensearch 0.7.1 upgrade also changes the native
producer revision; rebuild pre-upgrade semantic indexes even when retaining
the default model. Artifact and producer checks remain enforced.

Explicit process configuration still takes precedence over registry selection.
`EE_EMBED_MODEL_DIR` selects the default multilingual model at that location;
clear it for commands that should use a registered smaller model. An explicit
remote backend also remains authoritative. For example, to store the chosen
model in a shared cache and then use it locally:

```bash
EE_EMBED_MODEL_DIR=/shared/models EE_EMBED_BACKEND=local \
  ee model fetch potion-base-8M --workspace . --json
EE_EMBED_MODEL_DIR= EE_EMBED_BACKEND=local EE_EMBED_DOWNLOAD=off \
  ee index reembed --workspace . --json
EE_EMBED_MODEL_DIR= EE_EMBED_BACKEND=local EE_EMBED_DOWNLOAD=off \
  ee search "release verification" --workspace . --json
```

Restart a resident daemon with the same cleared override after switching models
so it can release the previously loaded model and warm the selected one.

### Sharing the embedding model with other tools

The default local embedder remains `minishlab/potion-multilingual-128M`
(Model2Vec static embeddings, 256-d, revision `a28f4eeb…`, about 531 MB).
Each smaller model uses the same verified two-file layout under its own model
directory; the default layout is shown below.

**Registry layout.** `ee model fetch embedding-default` downloads into
`<root>/potion-multilingual-128M/` and writes exactly three entries:

```
<root>/potion-multilingual-128M/
├── model.safetensors   # 512,361,560 bytes, pinned SHA-256
├── tokenizer.json      #  18,616,131 bytes, pinned SHA-256
└── .verified           # receipt: manifest fingerprint + per-file size/mtime/inode
```

`<root>` is `EE_EMBED_MODEL_DIR` when set, otherwise `$XDG_DATA_HOME/ee/models`
(`~/.local/share/ee/models` on Linux/macOS, `%LOCALAPPDATA%\ee\models` on
Windows). The `models/model2vec/potion-multilingual-128M/` layout mentioned
above is *read* (and preferred when it already verifies) but never written by
`ee model fetch`, so a fresh machine always ends up with the layout shown here.

**Machine-level repair.** `ee model fetch embedding-default` works in a directory
without an initialized workspace. It verifies or installs the machine cache and
refreshes a stale verification receipt without creating an `.ee` directory or a
database. When the addressed workspace already has a store, the command also
selects the fetched model in its registry and records the fetch audit. An explicit `--database`
still requires that database to exist; unreadable or corrupt stores are errors.
`EE_EMBED_DOWNLOAD=off` prohibits network access for explicit fetches as well as
automatic loading. It permits verification of an existing local model and
reports a configuration error when no usable local model is available.

The fetch response uses `ee.model_fetch.v2` inside the `ee.response.v2` envelope.
Compared with v1, `databasePath` and `registryEntry` are nullable: both are `null`
for a machine-only embedding fetch, and both are populated after workspace
registration. Consumers must check for registration before reading registry
fields. Reranker artifact imports still require workspace registration.

**Verification.** Frankensearch owns the pinned manifest: each file is checked
against its pinned size and SHA-256, and the `.verified` receipt lets later
loads skip re-hashing the 512 MB weights while sizes, mtimes, and inodes still
match. (The `blake3:` hash printed by `ee model fetch` and stored on the
registry row is a fingerprint of the *loaded* embedder, not a file digest.) The
loader additionally rejects a directory that contains any *unregistered* file
with a semantic role — `config.json`, `tokenizer_config.json`,
`special_tokens_map.json`, `vocab.txt`, `model.onnx`, … — because it will not
consume inputs the manifest did not verify. `ee model status` and embedder
discovery apply that same rule.

**Pointing `ee` at a shared directory.** `EE_EMBED_MODEL_DIR` may name either
the root (`…/models`) or the model directory itself
(`…/potion-multilingual-128M`); when set it takes precedence over the
workspace model registry. The supported recipe is to let `ee` populate the
shared location once, then reuse it everywhere:

```bash
export EE_EMBED_MODEL_DIR=/shared/models       # root; the model lands in /shared/models/potion-multilingual-128M
ee model fetch embedding-default                # one download, receipt minted; no workspace needed
# on every other machine/user with the same EE_EMBED_MODEL_DIR:
EE_EMBED_DOWNLOAD=off ee model status --workspace .   # verified local model, no network
```

What is **not** supported: a raw Hugging Face snapshot of the same repo. It
carries `config.json`, `tokenizer_config.json`, `special_tokens_map.json`,
`vocab.txt`, and `onnx/`, so the loader refuses it even though its
`model.safetensors` and `tokenizer.json` are byte-identical to the pinned
files. If you must hand-provision, copy *only* those two files into
`<root>/potion-multilingual-128M/`; they verify by full SHA-256 on every
process start until a receipt exists, and only `ee model fetch` mints one.
Set `EE_EMBED_DOWNLOAD=off` whenever `EE_EMBED_MODEL_DIR` points at a
hand-managed directory: under the default `auto` policy an unloadable
directory triggers a fresh ~531 MB download, and an existing
`potion-multilingual-128M/` at the destination is moved aside to
`potion-multilingual-128M.backup.<stamp>` rather than overwritten.

**Other tools.** [cass-memory](https://github.com/Dicklesworthstone/cass_memory_system)
(`cm`) embeds with `Xenova/all-MiniLM-L6-v2` (384-d ONNX via transformers.js),
a different model family from `ee`'s pinned Model2Vec artifact. No file is
byte-compatible between the two local caches, and vectors from one are not
comparable with vectors from the other. Sharing a *file* is therefore not
possible — but sharing a *server* is.

**The shared-server recipe.** Point both tools at one OpenAI-compatible
`/v1/embeddings` endpoint. One local Ollama serving `all-minilm` is enough, and
neither tool then downloads a model of its own:

```bash
# once, on the machine that will host the embeddings
ollama serve                 # listens on 127.0.0.1:11434
ollama pull all-minilm       # 384-d, ~45 MB

# ee: switch to the remote backend and re-embed
export EE_EMBED_BACKEND=remote
export EE_EMBED_REMOTE_URL=http://127.0.0.1:11434/v1
export EE_EMBED_REMOTE_MODEL=all-minilm
ee doctor --workspace .            # probes the endpoint and reports the dimension
ee index rebuild --workspace .     # re-embeds into the new 384-d space
ee model status --workspace .      # Backend: remote_api
```

On the `cm` side set `embeddingBackend: "ollama"` (and `embeddingModel:
"all-minilm"`) in its config; `cm` talks to the same daemon. The two tools keep
separate indexes — they are separate products — but there is now one model
artifact, one download, and one process holding it in memory.

Accepted URL forms are the base (`http://127.0.0.1:11434/v1`) and the full
endpoint (`http://127.0.0.1:11434/v1/embeddings`); only `http` and `https` are
supported. `EE_EMBED_REMOTE_API_KEY` adds an `Authorization: Bearer` header for
a hosted endpoint that needs one — a local Ollama does not. The dimension is
discovered from the first response; set `EE_EMBED_REMOTE_DIMENSION` to pin it
and skip that round trip.

**What the remote backend does and does not promise.** These vectors are
trusted because you pointed `ee` at the endpoint, not because the endpoint
proved anything: `ee` records no verified embedding identity for them (a stock
Ollama signs nothing, and Frankensearch's `ApiEmbedder` fail-closes without a
pinned producer key, which is why `ee` implements this backend itself). What
`ee` does guarantee is that the space cannot be silently mixed. The index
stamps the embedder id (`remote-api:all-minilm`) and the dimension into
`meta.json`, and changing the model, the dimension, or the backend makes the
existing index incompatible with a named error rather than blending two
embedding spaces:

```
index metadata '.../meta.json' was built at 384d by embedder
'remote-api:all-minilm', but the active embedder 'potion-multilingual-128M'
produces 256d vectors; embedding dimensions cannot be mixed and a full index
rebuild is required
```

`ee model status` reports the active `Backend:` (`neural_local`, `remote_api`,
or `hash_fallback`), and `ee doctor` carries a `remote_embedding_endpoint`
check that probes the endpoint whenever `EE_EMBED_BACKEND=remote`. If the
endpoint is unreachable, retrieval degrades to the deterministic-hash tier and
both surfaces say so — it never silently pretends to be semantic. Because the
remote model can change underneath you, `ee model status` reports
`deterministic=false` for this backend.

### `ee doctor` reports a repair plan

Start with the agent-oriented triage view, then inspect one finding:

```bash
ee doctor --robot-triage --json
ee doctor --only <failure-mode-code> --json
ee doctor --fix-plan --json
```

Use `--fix` and `--undo <RUN_ID>` only after reviewing the generated plan.

### Mesh or Tailscale is unavailable

Mesh is optional. Local memory commands can stay on `--mesh off`.

```bash
ee status --mesh off --json
ee mesh status --json
ee mesh discovery-policy --explain --json
```

For trusted-team create/invite/join, see
[`docs/team/quickstart.md`](docs/team/quickstart.md). For fake-tailnet and
operator workflows, see
[`docs/mesh/operator_onboarding.md`](docs/mesh/operator_onboarding.md).
The live Unix proof ledger is
[`docs/mesh/verification_matrix.md`](docs/mesh/verification_matrix.md).

### Inspect command-risk memory

Ask `ee` for relevant risk history and provenance without changing whether the
command runs:

```bash
ee preflight check --cmd 'cargo test --all-targets' --json
printf '%s' "$cmd" | ee preflight check --stdin --json
```

The response is advisory. `ee` does not install a command-denial hook, return a
policy-denied process status, or require a workspace allowlist for Cargo/RCH.
For a syntactically valid check, missing or unhealthy optional memory/token
storage is reported in `degraded[]` while both `exitCode` and the process status
remain `0`.

Command checks also retrieve explicit rule memories and live native procedural
rules, even when no built-in destructive-command pattern matches. Stored
memories appear in `matchedMemories` with their `memoryId`; native rules appear
in `matches` with their own `ruleId` and `source.kind: "procedural_rule"`.
Native lexical matches label `pattern` as `text-overlap:<terms>`, not a shell
glob. Retired, expired, future-valid, sealed, or non-public memory bodies do not
become advice. File/directory-scoped rules need explicit task targets and are
not widened to this command-only surface. This read-only lookup does not load
embedding models or turn raw session transcripts into instructions.

`ee preflight check --json` deliberately retains its hook-facing
`ee.preflight.guard.v1` payload rather than wrapping it in `ee.response.v2`.
Its stable top-level `exitCode`, `matches`, `matchedMemories`, and `degraded`
fields are advisory context, not an execution permission or denial protocol.

### A crowded checkout has unknown dirty files

Use the read-only hygiene report before staging anything:

```bash
ee workspace hygiene --workspace . --json
ee swarm brief --workspace . --json
```

The report classifies generated, scratch, local-machine, review-needed, and
secret-risk paths without changing the worktree.

---

## Limitations

Boundaries to know:

| Boundary | Practical meaning |
|---|---|
| Concurrent writes | FrankenSQLite uses single-process MVCC WAL. Many agents can read at once; heavy write swarms should route through job locks or the optional daemon write owner. |
| Mesh | Unix live EE-to-EE is shipped (`TcpMeshForegroundSyncTransport`). Two-host tailnet and Windows-host soak evidence and the fake-IdP v1-ceiling decision are recorded in `docs/mesh/verification_matrix.md`. The 2026-09-17 amendment, decided on delegated authority (`bd-reality-core-convergence-1azkt.8`), accepts two independent tailnet hosts as the v1 boundary. Independent-operator usability remains unproven; no two-human soak is promised or assigned. FrankenSQLite remains the local source of truth. |
| Agent loop | `ee` stores and retrieves memory. Claude Code, Codex, or another harness still owns tools, approvals, and the prompt loop. |
| Retention model | Forgetting and decay are product features. Export JSONL into git when you need sealed long-term records. |
| Model choice | Embeddings are delegated to Frankensearch. Default installs use the pinned local `potion-multilingual-128M` fast tier; semantic quality follows that model and the derived index unless the operator explicitly changes Frankensearch posture. |
| MCP | MCP sits above the CLI. The CLI has the richest contract surface. |
| Release distribution | Release installers require SHA-256 and epoch2 minisign authentication by default; historical release-attached scripts before v0.20.0 retain their historical behavior. Homebrew (`Dicklesworthstone/tap/ee`) and Scoop (`ee.json`) are refreshed by hand after asset verification. Since 0.15.1, Cargo builds resolve the dependency graph from crates.io using `Cargo.lock`. DSR release `v0.20.0` ships six archives with `.sha256` and `.minisig` sidecars, epoch2-enforcing installers, `SHA256SUMS` + `.minisig`, signed `ee-v0.20.0-manifest.json` + `.minisig`, and per-target signed SLSA `ee-{target}.provenance.json` + `.minisig`. Historical DSR releases `v0.17.0`–`v0.19.0` ship archive/checksum `.minisig` only (`v0.16.0` has no `.minisig`). See the [signing policy](docs/security/release-signing.md) and the exact historical `v0.13.0` Sigstore exception. |
| Reserved adapters | Lightweight deterministic science metrics are built in (`ee analyze science-status`), while `science-analytics` is an empty reservation for heavier backends; the loopback-only `serve` adapter is compiled into every build, and both Cargo feature flags only flip their `features[]` `enabled` boolean in `ee capabilities` / `ee version`. |
| Doctor repairs | Start with `ee doctor --fix-plan --json`; use `--fix` only after reviewing the run summary and undo path. |

---

## FAQ

**Does this replace Claude Code, Codex, or my agent harness?**
No. It is the durable memory those harnesses call. The harness owns the loop; `ee` owns memory.

**Does it phone home or call any external API?**
By default, `ee` uses Frankensearch's local Model2Vec backend. It may perform
one pinned, verified download into the local model cache and runs from disk
afterward. An OpenAI-compatible remote embedding backend is available only
when explicitly configured; the normal memory workflow requires no paid API.

**Why no Tokio?**
The runtime is Asupersync, which gives us structured concurrency, capability narrowing, deterministic tests via `LabRuntime`, and an `Outcome` lattice. Tokio is forbidden in the dep tree, audited by CI.

**Why no `rusqlite`?**
The storage layer is FrankenSQLite via SQLModel. `rusqlite` is forbidden in the dep tree, audited by CI.

**Can I use `ee` without `cass`?**
Yes. `cass` is an evidence source, not a hard dependency. Without it, `ee remember`, `ee pack`, `ee search`, curation, graph, and packing all work normally.

**Can two teammates share memory?**
Yes on Unix. `ee team create` → send the invite → `ee team join`, then run
`ee mesh hello-responder run` or `ee daemon --foreground` on the origin and
`ee mesh sync --once` / `ee team steward once` on the joiner. Search and pack
with `--memory-scope team`. The v1 remainder set (two-host tailnet soak,
Windows-host crash/restart soak, fake-IdP-as-v1-ceiling decision) closed
2026-08-17 per `docs/mesh/verification_matrix.md`; under the approved
2026-09-17 scope amendment (`bd-reality-core-convergence-1azkt.8`) the v1
boundary is two independent tailnet hosts. Independent-operator usability
remains unproven; no two-human soak is promised or assigned by this amendment.

**How big does the database get?**
On a typical multi-project developer machine, expect 50-500 MB after a year.
Cold/warm/hot tiering keeps the hot path small. `ee backup create` produces
portable, hashed record archives; inspect `recoveryInventory` before relying on
one as a complete recovery point.

**What happens if my index gets corrupted?**
`ee index rebuild` reproduces it from the DB. Indexes are derived assets, so
losing them is annoying but recoverable.

**Does it work on Windows?**
Yes. It is a single CLI binary, with a PowerShell installer script in the repo.
Paths follow platform conventions (`%APPDATA%`, `%LOCALAPPDATA%`).

**Can multiple agents on the same machine share one database?**
Yes. Reads are concurrent. Writes serialize through a job lock. For heavy
multi-writer swarms, run `ee daemon` and let the daemon own the write side.

**Should I use the curl installer?**
Yes — the `v0.20.0` installer shown above checks SHA-256 and pinned epoch2
minisign verification by default. Install `minisign` first: default installs
stop if the verifier or signature is missing. `--allow-unverified` only permits
a missing verifier, retains checksums, and prints a warning.
`--require-provenance` additionally checks signed SLSA build provenance.
The installer repairs `PATH`, completions, and the installed binary's self-test.
Build from source for a local debug build or to work on `ee` itself.

**Should I enable mesh?**
Usually no. Mesh helps trusted peers exchange redaction-safe posture and memory
metadata, but single-machine local-first usage works with `--mesh off`.

**What should an agent run first in a crowded checkout?**
Start with `ee swarm brief --workspace . --json` and
`ee workspace hygiene --workspace . --json`, use Beads/BV to identify a
candidate, and run
`ee swarm work-packet --workspace . --include-rch --claim-gate --candidate <id> --json`
before any Beads claim mutation. Use Agent Mail for the actual reservation and
coordination workflow once the gate is safe.

**How do I inspect current command contracts?**
Use `ee --help`, `ee help <command path>`, `ee --help-json`, `ee schema list`,
and `ee capabilities --json`.

**How do I integrate with my CI?**
Run `ee pack "<the task this CI run is doing>" --json` and pipe relevant
rules into your agent's system prompt. JSON output is stable across patch
versions.

**Does `ee` ever rewrite my memories silently?**
No. The steward proposes; you approve. Promotions, consolidations,
replacements, and tombstones each produce recorded entries visible via
`ee why <id>` and the curation queue commands.

**Where do I see the architectural decisions?**
[`docs/adr/`](docs/adr/). Every major subsystem has an ADR with rejected alternatives and verification hooks.

---

## Documentation

| Doc | Purpose |
|---|---|
| [`CHANGELOG.md`](CHANGELOG.md) | Reconstructed release history and current release posture |
| [`CHANGELOG_RESEARCH.md`](CHANGELOG_RESEARCH.md) | Evidence ledger behind the changelog reconstruction |
| [`docs/query-schema.md`](docs/query-schema.md) | EQL-inspired request schema for `ee pack` |
| [`docs/trust-model.md`](docs/trust-model.md) | Memory advisory priority, trust classes, prompt-injection defenses |
| [`docs/agent-outcome-scenarios.md`](docs/agent-outcome-scenarios.md) | North-star agent journey matrix and acceptance scenarios |
| [`docs/agent-ux/insights-onboarding.md`](docs/agent-ux/insights-onboarding.md) | Agent workflow for graph-derived insights, Pack DNA, skyline, and proximity surfaces |
| [`docs/agent-ux/auto_enrollment_onboarding.md`](docs/agent-ux/auto_enrollment_onboarding.md) | Agent workflow and use/no-use checklist for optional Tailscale mesh, auto-enrollment, drift handling, and safety previews |
| [`docs/agent-ux/ee-doctor-first-aid-precedence.md`](docs/agent-ux/ee-doctor-first-aid-precedence.md) | Doctor-first repair workflow for agents |
| [`docs/agent-ux/memory-hygiene.md`](docs/agent-ux/memory-hygiene.md) | Weekly content-health workflow for curate doctor, learn gaps, and debt trends |
| [`docs/agent-ux/journal-capture.md`](docs/agent-ux/journal-capture.md) | Append-only journal capture, end-of-session distillation, reinforcement, and pack-item grading workflow |
| [`docs/agent-ux/flight-recorder.md`](docs/agent-ux/flight-recorder.md) | Redacted workload flight-recorder operator and agent reference |
| [`docs/agent-ux/workspace-hygiene.md`](docs/agent-ux/workspace-hygiene.md) | Dirty-checkout and commit-readiness workflow |
| [`docs/mesh/operator_onboarding.md`](docs/mesh/operator_onboarding.md) | Operator guide for optional mesh usage, trust/redaction posture, revision tokens, and troubleshooting |
| [`docs/mesh/command_modes.md`](docs/mesh/command_modes.md) | Optional mesh command modes and degraded behavior |
| [`docs/mesh/anti_entropy.md`](docs/mesh/anti_entropy.md) | Mesh anti-entropy workflow |
| [`docs/mesh/peer_policy.md`](docs/mesh/peer_policy.md) | Mesh peer-policy and lane semantics |
| [`docs/cli-reference/graph-flags.md`](docs/cli-reference/graph-flags.md) | Aggregated graph-related CLI flags by command, including implemented and pending surfaces |
| [`docs/configuration/graph.md`](docs/configuration/graph.md) | Graph feature flags, thresholds, and tuning guidance |
| [`docs/configuration/cache.md`](docs/configuration/cache.md) | Pack and query cache configuration |
| [`docs/configuration/storage.md`](docs/configuration/storage.md) | Read pool, snapshot pin, and storage configuration |
| [`docs/architecture/graph-snapshots.md`](docs/architecture/graph-snapshots.md) | Graph snapshot families, lifecycle, locks, budgets, and degraded behavior |
| [`docs/architecture/shard-fanout.md`](docs/architecture/shard-fanout.md) | Shard-fanout architecture and migration posture |
| [`docs/search/plan-cache.md`](docs/search/plan-cache.md) | EQL plan-cache behavior and diagnostics |
| [`docs/env_vars.md`](docs/env_vars.md) | Complete `EE_*` environment variable registry |
| [`docs/feature_flag_registry.md`](docs/feature_flag_registry.md) | Cargo feature flag status and owner tracking |
| [`docs/degraded_code_taxonomy.md`](docs/degraded_code_taxonomy.md) | Degraded-code classification and severity vocabulary |
| [`docs/dependency-contract-matrix.md`](docs/dependency-contract-matrix.md) | Franken-stack integration contracts and version pins |
| [`docs/testing-strategy.md`](docs/testing-strategy.md) | Test categories, verification gates, golden test structure |
| [`docs/command_classification.md`](docs/command_classification.md) | Command effect taxonomy and read/write classification |
| [`docs/migration-guide.md`](docs/migration-guide.md) | DB schema migrations and upgrade paths |
| [`docs/toon-output.md`](docs/toon-output.md) | TOON (Text-Only Object Notation) output format |
| [`docs/pack-replay.md`](docs/pack-replay.md) | Pack replay, support-bundle safety, pack-quality operator guidance, and fixture authoring |
| [`docs/agent-ux/regression-causality.md`](docs/agent-ux/regression-causality.md) | Regression-causality capsule workflow, redaction rules, and failed-gate operator examples |
| [`docs/adr/0025-replayable-context-pack-selection-ledgers.md`](docs/adr/0025-replayable-context-pack-selection-ledgers.md) | Pack replay/diff ledger contract, freshness states, and support-bundle safety rules |
| [`docs/adr/0038-auto-enrollment-zero-touch.md`](docs/adr/0038-auto-enrollment-zero-touch.md) | Optional zero-touch Tailscale mesh auto-enrollment design, invariants, and rejected alternatives |
| [`docs/adr/`](docs/adr/) | Architectural decision records |

---

## About Contributions

*About Contributions:* Please don't take this the wrong way, but I do not accept outside contributions for any of my projects. I simply don't have the mental bandwidth to review anything, and it's my name on the thing, so I'm responsible for any problems it causes; thus, the risk-reward is highly asymmetric from my perspective. I'd also have to worry about other "stakeholders," which seems unwise for tools I mostly make for myself for free. Feel free to submit issues, and even PRs if you want to illustrate a proposed fix, but know I won't merge them directly. Instead, I'll have Claude or Codex review submissions via `gh` and independently decide whether and how to address them. Bug reports in particular are welcome. Sorry if this offends, but I want to avoid wasted time and hurt feelings. I understand this isn't in sync with the prevailing open-source ethos that seeks community contributions, but it's the only way I can move at this velocity and keep my sanity.

---

## License

MIT License (with OpenAI/Anthropic Rider). See [`LICENSE`](LICENSE).

© 2026 Jeffrey Emanuel
