# EE_* environment variables

This file documents every `EE_*` environment variable honored by `ee`.
The source of truth for runtime variables is `src/config/env_registry.rs`;
update both the registry and the runtime table when adding a new runtime
variable.

`ee capabilities --json` exposes the same registry through
`data.envOverrides[]`. Sensitive variables may report that they are set, but
must not expose their current value.

## Detected-but-ignored embedding variables

These variables are not `EE_*` runtime controls. `ee doctor` detects only their
presence so it can explain that they do not affect the bundled local embedder;
values are never displayed, never passed to Frankensearch, and never used for
retrieval.

| Name | Category | Value read? | Effect |
|---|---|---|---|
| `EMBEDDING_MODEL` | embeddings | no | Presence adds an `ee doctor` info note that the active retrieval mode still comes from ee's bundled `potion-multilingual-128M` local embedder. |
| `OPENAI_API_KEY` | embeddings | no | Presence adds an `ee doctor` info note; local semantic retrieval never consumes API keys or remote embedding APIs. |

Embedding model resolution is deterministic: `EE_EMBED_MODEL_DIR` has highest
precedence, followed by an available workspace model-registry row whose local
`source_uri`, pinned model identity, manifest, dimension, distance metric, and
content hash all verify. The manifest-verified machine registry layout at
`models/model2vec/potion-multilingual-128M/`, the legacy/default
`models/potion-multilingual-128M/` cache, and an optional first-use download
follow in that order only when no workspace registration is present. A present
but invalid registration fails closed: the typed resolver records
`source=registry_rejected`, selects the `hash_fallback` backend, and never falls
through to another cache or download.
`EE_EMBED_DOWNLOAD=off` disables only the network step; it does not disable a
verified local neural model. Search, pack, and full orient expose the actually
executed `embed_backend` token as either `neural_local` or `hash_fallback`;
an invalid present registration also emits `embed_model_unavailable` on those
full retrieval surfaces. Fast orient is explicitly lexical-only and therefore
reports `hash_fallback` without claiming neural execution, even when a valid
registered model is available for a later full retrieval.

## Runtime variables

| Name | Category | Type | Default | Controls | Notes |
|---|---|---|---|---|---|
| `EE_AGENT_NAME` | output | string | none | Identify the current agent for scoped memory retrieval. | Used by agent-aware memory and context surfaces. |
| `EE_AGENT_MODE` | output | boolean flag | none | Use agent-oriented output defaults. | Optimizes renderer auto-detection for agent consumption. |
| `EE_ALLOW_TRACKED_STORE` | paths | boolean flag | none | Allow ambient workspace commands to open or write a git-tracked SQLite store. | Set to `1`, `true`, `yes`, or `on` to opt into opening a git-tracked `.ee/ee.db` or `.ee-campaign/ee.db` without `--database`. |
| `EE_AMBIENT_CONTEXT` | hooks | boolean flag | `true` | Enable or disable proactive ambient context hook injection. | Set to `false`, `0`, `off`, `no`, `disable`, or `disabled` to make generated harness hooks suppress all ambient injections. |
| `EE_AMBIENT_CONTEXT_STATE_DIR` | hooks | path | none | Override the ambient hook de-duplication state directory. | Defaults to `<workspace>/.ee/hook-state` in the generated hook scripts; the directory stores only per-session injection fingerprints. |
| `EE_AMBIENT_CONTEXT_VERBOSITY` | hooks | enum (`quiet`, `standard`, `verbose`) | `standard` | Select quiet, standard, or verbose ambient hook budgets. | `quiet` suppresses SessionStart orient and lowers pre-edit recall budget; `verbose` raises the bounded orient/recall ceilings. |
| `EE_ADAPTIVE_BACKOFF_MS` | tuning | integer milliseconds | `25` | Override the SRR5 noisy-neighbor soft backoff delay in milliseconds. | Applied only when swarm adaptive scheduling is enabled; backoff is advisory and must not alter retrieval results. |
| `EE_ADAPTIVE_NOISY_P99_MS` | tuning | integer milliseconds | `200` | Override the SRR5 per-agent p99 latency threshold for noisy-neighbor backoff. | Used by the adaptive scheduler to decide when a single agent should receive advisory delay. |
| `EE_AUDIT_LANE_BATCH_MAX` | tuning | integer count | `64` | Override the audit-lane writer batch size before flushing. | Not read in production yet: no audit lane is spawned, so audit rows are inserted directly and setting this has no effect. |
| `EE_AUDIT_LANE_CAPACITY` | tuning | integer count | `1024` | Override the audit-lane producer queue capacity. | Not read in production yet: no audit lane is spawned, so setting this has no effect. Once one is, a full queue reports `audit_backpressure` instead of dropping events. |
| `EE_AUDIT_LANE_FLUSH_MS` | tuning | integer milliseconds | `5` | Override the audit-lane time-based flush interval in milliseconds. | Not read in production yet: no audit lane is spawned, so setting this has no effect. |
| `EE_CASS_BINARY` | integration | absolute path | none | Override the trusted cass import binary path. | Used before config and trusted PATH lookup for CASS import discovery. |
| `EE_CASS_TIMEOUT_SECS` | integration | integer seconds | `30` | Override the CASS subprocess timeout in seconds for import and discovery calls. | Applied to every `ee import cass` subprocess call (`cass sessions` discovery, `cass view` span capture); layered above the `[cass] subprocess_timeout_secs` config key, below the hidden `--subprocess-timeout-ms` diagnostic flag. Large corpora may need several minutes for session discovery. |
| `EE_CURATION_AUTO_PROMOTE_CONFIDENCE_FLOOR` | curation | float `0.0..=1.0` | `0.80` | Override the minimum confidence required by curation auto-promotion. | Reserved contract for threshold-promotion dry runs and apply paths; explicit CLI flags remain higher precedence. |
| `EE_CURATION_AUTO_PROMOTE_MAX_PER_RUN` | curation | integer count | `10` | Override the maximum curation candidates auto-promotion may accept per run. | Keeps automated promotion bounded; `0` should behave as disabled when the promotion surface is wired. |
| `EE_CURATION_DERIVED_PREVIEW_LIMIT` | curation | integer count | `20` | Override the derived-candidate preview/reject listing limit. | Reserved for derived-candidate preview and reject ergonomics; JSON should report the effective non-secret value. |
| `EE_DAEMON_ENABLE_ECHO` | diagnostics | boolean flag | `false` | Enable the diagnostic `ee.daemon.echo` round-trip method. | Disabled by default so production daemon sockets never reflect caller-supplied params; enabled echo still routes params through the canonical redaction pipeline. |
| `EE_DAEMON_MAX_INFLIGHT` | tuning | integer count | `32` | Override the cap on in-flight `ee daemon` worker threads; saturated accepts emit `daemon_overloaded`. | Bounds peak per-daemon RSS at `inflight × per-worker-footprint` (bd-jnyui). Zero or unparseable values fall back to the registered default. |
| `EE_DAEMON_SEARCH_SINGLEFLIGHT` | performance | boolean flag | `false` | Set to `on` to let `ee daemon` run one search for identical concurrent search requests. | Read by the daemon process. Covers `ee.daemon.search` and `ee.daemon.pack_search`. Requests coalesce only when the query, every search option, the workspace and global store generations, the published index generation and the merged config all match, so a write or config change always starts a fresh search; each search request still records its own retrieval audit. The daemon reports its counts as the `search` and `context` surfaces of the single-flight posture in `ee.daemon.telemetry`. See `docs/read_coalescing.md` (bd-d67os.9). |
| `EE_DAEMON_SEARCH_TIMEOUT_MS` | performance | integer milliseconds | `5000` | Override the bounded deadline `ee search --use-daemon` gives the daemon before falling back to in-process search. | The default includes headroom above measured warm RPC latency. Missing sockets and warming daemons fall back immediately; stalled peers remain bounded (GH #37). |
| `EE_DAEMON_WARM` | performance | boolean flag | `on` | Set to `off` to stop a workspace-bound `ee daemon` from warming its search stack at startup. | Warm-up loads the tokenizer and embedding matrix once so `--use-daemon` amortises them instead of every CLI invocation rebuilding them (GH #37). |
| `EE_DATABASE_PATH` | paths | path | none | Override the default workspace SQLite database path when --database is omitted. | Precedence: `--database` > `EE_DATABASE_PATH` > user config `[storage].database_path` > `<workspace>/.ee/ee.db`. Project `.ee/config.toml` is ignored for security. Enforced against `EE_FS_BOUNDARY`. |
| `EE_DEMO_EVIDENCE_ROOT` | paths | path | none | Override the demo evidence storage root. | Used by demo evidence capture surfaces. |
| `EE_DIAG_FORCE_CAPABILITY_GAP` | diagnostics | comma-separated tokens | none | Force selected capability probes to report build-gap diagnostics. | Diagnostics-only fixture control; accepts `runtime`, `storage`, `search`, `graph`, `science`, or `all`. |
| `EE_DISABLE_ADAPTIVE` | tuning | boolean flag | `false` | Disable SRR5 swarm adaptive prefetch and scheduling without editing config. | Set to `true` or `1` to opt out of `[swarm.adaptive].enabled`; disabled adaptive mode is a config/capability state, not a per-response degradation. |
| `EE_DISABLE_TOON` | output | boolean flag | none | Disable TOON output capability reporting and auto-selection. | Forces TOON capability diagnostics to report unavailable and makes renderer auto-detection fall back to JSON. |
| `EE_DISABLE_REMEMBER_SEARCH_NEIGHBORS` | tuning | boolean flag | none | Disable Frankensearch neighbors during remember-time proposal. | Forces remember-time curation proposal to use deterministic tag-overlap neighbors only. |
| `EE_DOCTOR_BLAST_RADIUS` | paths | colon-separated absolute paths | none | Override the doctor fix blast-radius roots with colon-separated absolute paths. | Restricts or redirects where `ee doctor --fix` may write; every entry must be an absolute path, and an invalid value makes doctor refuse with `doctor_blast_radius_env_invalid` instead of silently widening the default roots. |
| `EE_EXPLANATION_BUDGET_MS` | performance | non-negative integer milliseconds | none | Bound optional why and pack explanation work in milliseconds; 0 disables the budget. | Overrides `runtime.explanation_budget_ms`; absent configuration leaves the cap disabled. `0` disables a workspace cap. A malformed override is advisory and cannot prevent primary search configuration from loading. Useful work stops being admitted at 60% of the cap and deferrable work at 30%; required findings and selected pack items remain available. An operation already running may finish past the cap. Omitted detail emits an `explanation_*` notice with an uncapped replay or an instruction to repeat the original structured request. Omitting Pack DNA changes the shipped text and its existing content hash. |
| `EE_E2E_RETENTION_MANIFEST` | paths | path | none | Override the retained-artifact manifest path used by diagnostics. | Used by disk-pressure artifact-retention diagnostics when `EPIC_RETENTION_MANIFEST` is unset. |
| `EE_EMBED_BACKEND` | embeddings | enum (`local`, `remote`) | `local` | Select the embedding backend: local for the bundled model, or remote for an OpenAI-compatible endpoint. | `remote` requires `EE_EMBED_REMOTE_URL` and `EE_EMBED_REMOTE_MODEL`. An unrecognised value falls back to `local` and is reported by `ee doctor`. Switching backends changes the embedding space, so an existing index must be rebuilt. |
| `EE_EMBED_DEDUP_COSINE_FLOOR` | embeddings | float `0.0..=1.0` | `0.97` | Set the cosine-similarity floor for insert-time embedding dedup confirmation. | Parsed before write-path use; invalid or non-finite values must return structured repair text instead of silently enabling reuse. |
| `EE_EMBED_DEDUP_ENABLED` | embeddings | boolean flag | `false` | Enable insert-time embedding deduplication after storage and write-path gates are wired. | Disabled by default so `ee remember` remains byte-compatible until the storage, dedup-link, and e2e beads land. |
| `EE_EMBED_DEDUP_HAMMING_K` | embeddings | integer `0..=128` | `12` | Set the maximum SimHash Hamming distance admitted to dedup cosine confirmation. | Affects only the cheap SimHash candidate gate; cosine confirmation is still mandatory before embedding reuse. |
| `EE_EMBED_DOWNLOAD` | embeddings | enum (`auto`, `off`) | `auto` | Control bundled embedding model download behavior with auto or off. | `auto` permits ee to fetch `potion-multilingual-128M` on the first embedding operation. `off` forbids network access but still loads a manifest-verified local model; it falls back to deterministic hashing only when no verified local model exists. Progress and notices go to stderr only. |
| `EE_EMBED_MODEL_DIR` | embeddings | path | none | Override the bundled embedding model cache directory used by ee. | Resolution order is the explicit override, a verified local `source_uri` from the workspace model registry, the manifest-verified machine registry layout at `models/model2vec/potion-multilingual-128M/`, the legacy/default `models/potion-multilingual-128M/` cache, then an optional first-use download. Pre-populate either supported layout or register another verified local path for an air-gapped machine. |
| `EE_EMBED_MODEL_FIXTURE_DIR` | diagnostics | path | none | Select the real Potion model fixture for explicitly invoked model tests; does not configure normal retrieval. | Test-only selector. It does not participate in ordinary embedding-model resolution; use `EE_EMBED_MODEL_DIR` for that. |
| `EE_EMBED_MODEL_PATH` | embeddings | path | none | Fault-injection path used to simulate an unavailable search embedder; this does not load alternate models. | Not a user-facing model loader or model-selection knob. Missing paths force `embed_model_unavailable` when lexical fallback remains available; use `EE_EMBED_MODEL_DIR` with `EE_EMBED_DOWNLOAD=auto` or a pre-populated `potion-multilingual-128M/` cache for real bundled-model control. |
| `EE_EMBED_REMOTE_API_KEY` | embeddings | secret string | none | Optional bearer token sent to the remote embedding endpoint; the value is never printed. | Sent as `Authorization: Bearer <token>`. `ee capabilities` reports only whether it is set, never the value. A local Ollama needs no token. |
| `EE_EMBED_REMOTE_DIMENSION` | embeddings | integer `1..=65536` | none | Pin the remote embedding dimension instead of discovering it from the first response. | Set this to skip the one-off discovery round trip at startup. If the endpoint later returns a different width, embedding fails loudly rather than writing mixed-width vectors. |
| `EE_EMBED_REMOTE_MODEL` | embeddings | string | none | Model tag requested from the remote embedding endpoint, for example all-minilm. | Recorded in the index as `remote-api:<model>`, so changing it is a visible identity change that requires `ee index rebuild`. |
| `EE_EMBED_REMOTE_URL` | embeddings | url | none | Base URL or full endpoint of an OpenAI-compatible /v1/embeddings server. | Both `http://127.0.0.1:11434/v1` and `http://127.0.0.1:11434/v1/embeddings` are accepted. Only `http` and `https` are supported. |
| `EE_EXPERIMENTAL_TRIAD` | output | boolean flag | none | Compatibility no-op for the promoted ee pack/note/why aliases. | Retained so spike-era scripts continue to run; it no longer gates behavior. |
| `EE_EXTERNAL_BUILD_ROOT` | paths | path | none | Override the external build and scratch root enforced by disk-pressure and build-admission diagnostics. | When unset, macOS build admission discovers an active `/Volumes/<mount>/temp_agent_space` or mounted external `CARGO_TARGET_DIR` root; setting this pins the external root and makes an unmounted root fail closed. |
| `EE_FLIGHT_RECORDER` | diagnostics | boolean flag | `false` | Enable the redacted command flight recorder for ee subcommands. | Disabled by default; when enabled, every parsed invocation appends one shape-only trace row to `<workspace>/obs/flight_recorder/agent-workload-trace.jsonl`. |
| `EE_FLIGHT_RECORDER_DIR` | paths | path | none | Override the directory where flight recorder traces are written. | Machine-local override for command trace storage; do not commit absolute local paths. |
| `EE_FLIGHT_RECORDER_RETENTION_DAYS` | diagnostics | integer days | `7` | Override the flight recorder trace retention window in days. | Reported by `ee status` and `ee doctor`; nothing prunes trace files yet. |
| `EE_FORMAT` | output | output format | none | Select the default output renderer. | Lower-priority compatibility alias for output format selection. |
| `EE_FS_BOUNDARY` | paths | absolute existing directory | none | Root filesystem safety walks at an explicitly trusted sandbox directory. | Opt-in for workspace-only OS sandboxes: trust ancestors above this directory without opening, syncing, or inspecting them. The directory itself and descendants retain no-follow checks. Empty/relative values, `..` in the boundary or caller paths, paths outside it, and symlink targets that leave it fail closed. Internal symlink resolution is allowed only where the existing operation permits it. Unset preserves ordinary filesystem walks. |
| `EE_GRAPH_MEMORY_DEGRADED_BELOW_PCT` | tuning | integer percent | `80` | Override the graph snapshot advisory threshold as a percent of the snapshot cap. | Maps to `[graph.memory].degraded_below_pct`; values above `100` clamp to `100` for deterministic admission checks. |
| `EE_GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS` | tuning | integer basis points | `15000` | Override the graph snapshot in-build growth tripwire ratio in basis points. | Maps to `[graph.memory].growth_multiplier_basis_points`; `15000` means `1.5x`. |
| `EE_GRAPH_MEMORY_PER_ALGORITHM_CAP_MB` | tuning | integer MiB | `100` | Override the per-algorithm graph working-set cap in MiB. | Maps to `[graph.memory].per_algorithm_cap_mb`; lower this on memory-constrained hosts. |
| `EE_GRAPH_MEMORY_SNAPSHOT_CAP_MB` | tuning | integer MiB | `250` | Override the graph snapshot admission cap in MiB. | Maps to `[graph.memory].snapshot_cap_mb`; F1 builders refuse oversized snapshots before allocation. |
| `EE_GRAPH_NUMA_PIN_DISABLE` | tuning | boolean flag | `false` | Disable graph snapshot NUMA pinning without editing config. | Read only by the advisory `ee doctor` `graph_numa_pin` check, which `true` reports as disabled (`numa_pin_disabled`). There is no `[graph.numa_pin]` config table; the loader rejects one. |
| `EE_GRAPH_NUMA_PIN_NODE` | tuning | enum or non-negative integer | `auto` | Select auto NUMA placement or an explicit non-negative NUMA node for graph snapshot pinning. | Read only by `ee doctor`. Nothing pins snapshots yet, so it has no effect. An invalid value keeps the default without any report. |
| `EE_GRAPH_NUMA_PIN_POPULATE` | tuning | boolean flag | `true` | Control whether graph snapshot loading pre-faults pages during NUMA pinning. | Read only by `ee doctor`. Nothing pre-faults snapshot pages yet, so it has no effect. |
| `EE_GRAPH_WITNESSES_RETENTION_DAYS` | tuning | integer days | `30` | Override the default graph algorithm witness retention window in days. | Maps to `[graph.witnesses].retention_days`; per-algorithm config overrides still come from config files or CLI flags. |
| `EE_HARMFUL_BURST_WINDOW_SECONDS` | tuning | integer seconds | none | Override the harmful feedback burst window in seconds. | Overrides feedback policy timing from config. |
| `EE_HARMFUL_PER_SOURCE_PER_HOUR` | tuning | integer count | none | Override the harmful feedback rate limit per source. | Overrides feedback rate limits from config. |
| `EE_HOOK_MODE` | output | boolean flag | none | Use hook-oriented machine output defaults. | Optimizes renderer auto-detection for hook protocols. |
| `EE_INDEX_DIR` | paths | path | none | Override the default workspace search index directory when --index-dir is omitted. | Precedence: `--index-dir` > `EE_INDEX_DIR` > user config `[storage].index_dir` > `<store>/.ee/index`. Project `.ee/config.toml` is ignored for security. Enforced against `EE_FS_BOUNDARY`. |
| `EE_INDEX_PUBLISH_LOCK_RETRY_ATTEMPTS` | tuning | integer count | `200` | Override index publish advisory-lock retry attempts. | Used by Frankensearch writers. |
| `EE_INDEX_REBUILD_TIMEOUT_SECONDS` | tuning | positive integer seconds | `3600` | Override the wall-clock budget for full index rebuilds, re-embeds, and synchronous index publication. | Applies to `ee index rebuild` and `ee index reembed`, including `--dry-run`, and to automatic index publication after `ee import cass`. Other users of the shared synchronous publisher, including memory, rule, JSONL and mesh writes, use the same budget. Values above 604800 (7 days) clamp to 604800; zero or invalid values fall back to 3600. The publication lease covers the actual request deadline plus five minutes for cleanup, so a large import or rebuild does not lose ownership at the former ten-minute lease limit. Caller-owned interactive repair budgets remain unchanged. A rebuild cancelled by this budget names it in its repair hint (GH #78). |
| `EE_JSON` | output | boolean flag | none | Request JSON output from renderer auto-detection. | Prefer explicit `--json` for scripts when possible. |
| `EE_JOURNAL_ENABLED` | memory | boolean flag | `true` | Enable or disable append-only agent journal capture. | Mirrors `[journal].enabled`; false makes journal append, list, show, and distill report `journal_disabled` instead of mutating capture state. |
| `EE_JOURNAL_RETENTION_DAYS` | tuning | integer days | `14` | Override the append-only journal retention window in days. | Mirrors `[journal].retention_days`; pruning is performed only by the explicit `journal-retention` steward job and is audited. |
| `EE_L2_PACK_CACHE_BYTES` | tuning | integer bytes | none | Override the L2 pack cache byte cap per workspace. | Maps to `[cache.pack_l2].max_bytes`; default is 1 GiB. |
| `EE_L2_PACK_CACHE_DIR` | paths | path | none | Override the L2 pack cache root directory. | Maps to `[cache.pack_l2].directory`; entries are stored below a workspace-specific subdirectory. |
| `EE_L2_PACK_CACHE_DISABLE` | tuning | boolean flag | none | Disable L2 pack cache lookup and writes. | Inverts `[cache.pack_l2].enabled` for `ee pack` and the `ee context` alias once L2 runtime wiring lands. |
| `EE_LEGACY_SELECTION_CERTIFICATE` | output | boolean flag | none | Include the legacy selectionCertificate field in context JSON. | Transitional compatibility switch for consumers migrating from the old field name. |
| `EE_LEXICAL_INDEX_HUGEPAGES` | tuning | boolean flag | `false` | Request transparent hugepage hints for opt-in lexical index RAM-tier pinning. | Accepts `true`/`false`, `1`/`0`, `yes`/`no`, or `on`/`off`; only meaningful when `EE_LEXICAL_INDEX_PIN_RAM` enables the tier, and unsupported platforms degrade without changing search results. |
| `EE_LEXICAL_INDEX_PIN_RAM` | tuning | boolean flag | `false` | Opt in to lexical index RAM-tier page-cache population. | Accepts `true`/`false`, `1`/`0`, `yes`/`no`, or `on`/`off`; disabled by default so large indexes do not pressure RAM unexpectedly, and status/search/doctor read it through the central env registry. |
| `EE_LOG_FORMAT` | diagnostics | enum | none | Select structured log format. | `json` selects structured command-start logs on stderr. |
| `EE_LOG_JSON` | diagnostics | boolean flag | none | Enable JSON command-start logs on stderr. | Shortcut for JSON command logging. |
| `EE_MAX_OUTPUT_TOKENS` | output | integer tokens | none | Cap estimated response tokens for machine output (output governor ceiling). | Env mirror of the global `--max-output-tokens` flag (ADR 0063); the flag wins when both are set. Unset or unparseable values leave output ungoverned. |
| `EE_MAX_TOKENS` | tuning | integer tokens | none | Override the default context pack token budget. | Applies when a command does not pass an explicit token budget. |
| `EE_MCP_MAX_REQUEST_BYTES` | tuning | integer bytes | `16777216` | Override the MCP stdio JSON-RPC request and response byte cap. | Defaults to 16 MiB. Values below 1024 bytes are clamped upward so the adapter can still emit a structured `size_limit_exceeded` JSON-RPC error. |
| `EE_MESH_DISCOVERY_CACHE_TTL_SECONDS` | mesh | integer seconds | `30` | Override the mesh autodiscovery cache TTL in seconds. | Used by SRR6.46 discovery-cache decisions; cache rows are derived state and may be refreshed early on workspace, tailnet, explicit-refresh, or auto-enroll invalidation. |
| `EE_MESH_DRIFT_SOFT_STALE_AFTER` | mesh | integer count | `1` | Override missed mesh hello probes before soft-stale drift grace. | Applies to the peer-state model and a future production probe-history adapter; current `ee.mesh.auto_status.v2` does not infer soft-stale state. |
| `EE_MESH_DRIFT_SOFT_STALE_AFTER_SECONDS` | mesh | integer seconds | `300` | Override seconds since last successful mesh probe before soft-stale drift grace. | Model threshold defaults to five minutes; it does not become an observed status value until production probe history is wired. |
| `EE_MESH_DRIFT_HARD_STALE_AFTER` | mesh | integer count | `3` | Override missed mesh hello probes before hard-stale drift. | Applies to the peer-state model and a future production probe-history adapter; current `ee.mesh.auto_status.v2` reports liveness as `not_probed_in_this_mode`. |
| `EE_MESH_DRIFT_HARD_STALE_AFTER_SECONDS` | mesh | integer seconds | `3600` | Override seconds since last successful mesh probe before hard-stale drift. | Model threshold defaults to one hour; it does not become an observed status value until production probe history is wired. |
| `EE_MESH_ENABLED` | mesh | boolean flag | `false` | Enable optional mesh-memory surfaces. | Disabled by default; ordinary local-first commands must not open network listeners or require peer configuration when unset. |
| `EE_MESH_HELLO_PORT` | mesh | integer port | `41888` | Override the mesh hello responder bind port on the local Tailscale address. | The responder lifecycle job binds only when mesh is enabled and `EE_MESH_HELLO_RESPONDER_DISABLED` is false. |
| `EE_MESH_HELLO_RESPONDER_DISABLED` | mesh | boolean flag | `false` | Disable the mesh hello responder lifecycle job while leaving other mesh surfaces enabled. | Use this off-switch when discovery should remain caller-only or the daemon lane is being repaired. |
| `EE_MESH_MODE` | mesh | enum | `off` | Select the default mesh command mode. | Accepted values are `off`, `cache`, `revisable`, and `blocking`; explicit `--mesh` command flags take precedence. |
| `EE_MESH_TRANSPORT_DISABLED` | mesh | boolean flag | `false` | Disable authenticated mesh TCP connect and accepted-session handling before network or authentication work. | Emergency off-switch for the real frame-v2 session channel; it does not change the foreground Noop transport or claim peer sync capability. |
| `EE_NEARBY_STORE_SCAN_BUDGET_MS` | performance | positive integer (milliseconds) | `200` | Override the wall-clock budget for one nearby-store discovery scan, in milliseconds. | Raise this when `storeDiscovery.outcome` reports `truncated` on a loaded host, a cold network mount, or a deep tree: an empty `nearbyStores` list under `truncated` is not evidence that no populated store exists nearby. Zero and unparseable values fall back to the default. |
| `EE_NO_COLOR` | output | boolean flag | none | Disable colored diagnostics. | Mirrors the behavior of `NO_COLOR` for ee-specific control. |
| `EE_OUTPUT_FORMAT` | output | output format | none | Select the default output renderer. | Highest-priority environment output format selector. |
| `EE_PROFILE` | tuning | profile name | none | Override the default context pack profile. | Applies when pack/context profile is not specified explicitly. |
| `EE_PPR_CACHE_ENTRIES` | tuning | integer count | `4096` | Override the in-process PPR prefetch cache entry cap. | Set to `0` to disable prefetch entries while keeping the algorithm result cache intact. |
| `EE_QUERY_PLAN_CACHE_ENTRIES` | tuning | integer count | `1024` | Override the in-process EQL query plan cache entry cap. | Set to `0` to disable plan caching. Plan-cache hits skip parse + bind + index-selection cost; see [`docs/search/plan-cache.md`](search/plan-cache.md). Tracks bead `bd-2mey5`. |
| `EE_QUERY_MISS_RETENTION_DAYS` | tuning | integer days | `30` | Override the query-miss ledger retention window used by ee learn gaps. | Mirrors `[search].query_miss_retention_days`; longer windows preserve hash-only miss demand signals for weekly or slower review cadences. |
| `EE_READ_POOL_DISABLE_PIN` | tuning | boolean flag | none | Disable read-side snapshot pinning. | Inverts `[storage.read_pool].pin_snapshot` for read-heavy status/context paths. |
| `EE_READ_POOL_ACQUIRE_TIMEOUT_MS` | tuning | integer milliseconds | `5000` | Override the read-side connection pool acquire timeout in milliseconds. | Maps to `[storage.read_pool].acquire_timeout_ms`; when all pooled reads are active, context waits this long before opening a one-shot ad-hoc read connection. |
| `EE_READ_POOL_IDLE_TIMEOUT_S` | tuning | integer seconds | none | Override the read-side connection pool idle timeout in seconds. | Maps to `[storage.read_pool].idle_timeout_seconds`; idle pooled handles are closed after the configured age. |
| `EE_READ_POOL_MAX_PIN_SECONDS` | tuning | integer seconds | `30` | Override the read-side snapshot pin maximum lifetime in seconds. | Maps to `[storage.read_pool].max_pin_duration_seconds`; expired pins are reported through the snapshot-pin degraded-code family. |
| `EE_READ_POOL_SIZE` | tuning | integer count | none | Override the read-side connection pool size. | Maps to `[storage.read_pool].size`; pool construction normalizes zero to one connection. |
| `EE_REFLECTION_CONSUMED_RETENTION_DAYS` | reflection | integer days | `30` | Override retention for consumed reflection requests in days. | Reserved for reflection request retention planning; support bundles and status output must not include request bodies. |
| `EE_REFLECTION_EXPIRED_RETENTION_DAYS` | reflection | integer days | `7` | Override retention for expired reflection requests in days. | Distinguishes expired request cleanup from consumed request retention. |
| `EE_REFLECTION_HMAC_KEY_ID` | reflection | string | none | Select the reflection request HMAC key identifier. | Key identifiers may be reported; key material must never be logged or emitted. |
| `EE_REFLECTION_HMAC_KEY_PATH` | paths | path | none | Select the reflection request HMAC key file path without exposing key material. | Capabilities report presence only and must not expose the current value. |
| `EE_REFLECTION_HMAC_ROTATION_GRACE_SECONDS` | reflection | integer seconds | `86400` | Override reflection HMAC key rotation grace in seconds. | Lets old request signatures validate during bounded rotation windows. |
| `EE_REFLECTION_REQUEST_LIST_LIMIT` | reflection | integer count | `50` | Override the default reflection request list limit. | Used by request list-style surfaces once wired; explicit command limits take precedence. |
| `EE_REFLECTION_REQUEST_SHOW_SOURCE_LIMIT` | reflection | integer count | `20` | Override how many source-package entries reflection request show may include. | Bounds metadata-only source listings; raw source text remains governed by redaction policy. |
| `EE_REFLECTION_REQUEST_TTL_SECONDS` | reflection | integer seconds | `86400` | Override the default reflection request TTL in seconds. | Missing, expired, and malformed-key cases should surface distinct repair actions. |
| `EE_REFLECTION_SOURCE_BUDGET_BYTES` | reflection | integer bytes | `65536` | Override the reflection source-package byte budget. | Downstream propose/ingest paths should report the effective budget hash or value without source text. |
| `EE_REMEMBER_CURATION_SYNC_BUDGET_MS` | curation | integer milliseconds | `50` | Override remember-time curation sync budget in milliseconds. | Registry-defined default is used when unset. |
| `EE_RERANK_MODEL_FIXTURE_DIR` | diagnostics | path | none | Select the real reranker fixture for explicitly invoked model tests; does not configure normal retrieval. | Test-only selector. It does not configure the production reranker; see the `search.rerank` config surface for that. |
| `EE_SECURITY_PROFILE` | policy | profile name | none | Select security profile. | Controls policy posture for security-sensitive operations. |
| `EE_SERVE_TOKEN` | policy | secret string | none | Configure the bearer token required by the localhost serve adapter. | Must contain at least 32 random bytes before `ee serve --foreground` can accept HTTP requests; capabilities report only presence, never token material. |
| `EE_SCIENCE_BACKEND_PATH` | integration | path | none | Configure an optional science analytics backend path; missing paths report backend-unavailable. | Used by science-status and analytics commands to surface configured backend outages. |
| `EE_SHARD_FANOUT_ENABLED` | storage | boolean flag | `false` | Enable read-only shard fan-out planning and, after migration, per-workspace shard routing. | Disabled keeps the legacy `<workspace>/.ee/ee.db` path authoritative. When enabled before migration, status/doctor report migration-required rather than creating files. |
| `EE_SHARDS_DIR` | paths | path | none | Override the per-workspace shard directory used by shard fan-out planning. | Must be an absolute, non-symlinked directory. The catalog is planned as the sibling `catalog.db` next to this shard directory. |
| `EE_TEST_LOG_LEVEL` | diagnostics | enum | none | Control structured test-log verbosity. | Used by the J1 structured E2E logging harness. |
| `EE_TEST_LOG_PATH` | diagnostics | path | none | Enable structured test logging at this JSONL path. | Used by Rust and shell E2E logging helpers. |
| `EE_TEST_LOG_TEST_ID` | diagnostics | string | none | Name the active structured test-log scenario. | Identifies events emitted by the test logging harness. |
| `EE_TAILSCALE_BINARY_OVERRIDE` | mesh | absolute path | none | Test-only override for the tailscale binary used by fake-tailnet harnesses. | Reserved for deterministic fake Tailscale tests; production mesh code must default to normal discovery when unset. |
| `EE_TAILSCALE_PROBE_TIMEOUT_MS` | mesh | integer milliseconds | `1500` | Override the local Tailscale probe timeout budget. | Applies to optional mesh-local Tailscale CLI/socket probes; ignored when mesh is disabled. |
| `EE_TAILSCALE_PROBE_SOCKET_OVERRIDE` | mesh | path | none | Test-only override for fake mesh hello responder socket discovery. | Reserved for deterministic fake Tailscale tests; production mesh code must default to normal Tailscale peer probing when unset. |
| `EE_TAILSCALE_DISCOVERY_MODE` | mesh | enum (`service_tag`, `auto_admit`, `allowlist`) | `service_tag` | Select the caller-side mesh peer discovery policy (service_tag, auto_admit, allowlist). | SRR6.46.7 — controls who `ee mesh` probes on the tailnet; `service_tag` (default) restricts probes to peers advertising `tag:ee-mesh`. Precedence: CLI flag > env var > workspace config > built-in default. |
| `EE_TAILSCALE_PEER_PROBE_TIMEOUT_MS` | mesh | integer milliseconds | `750` | Override the per-peer Tailscale hello probe timeout budget. | SRR6.46.2 — each autodiscovery candidate gets this much time to answer the ee hello handshake before it is recorded as `probe_timeout`. |
| `EE_TAILSCALE_DISCOVERY_BUDGET_MS` | mesh | integer milliseconds | `5000` | Override the total Tailscale peer autodiscovery wall-clock budget. | SRR6.46.2 — discovery stops once the aggregate budget is exhausted and emits `peer_discovery_budget_exhausted`. |
| `EE_TAILSCALE_RESPOND_MODE` | mesh | enum (`service_tag`, `auto_admit`, `allowlist`) | `service_tag` | Select the responder-side mesh discovery consent policy (service_tag, auto_admit, allowlist). | SRR6.46.7 — controls whether this host admits inbound `ee.mesh.hello.v1` probes; symmetric to `EE_TAILSCALE_DISCOVERY_MODE`. Misconfiguration (e.g. `service_tag` without advertising `tag:ee-mesh`) surfaces as a degraded code rather than silent decline. |
| `EE_WORKSPACE_HYGIENE_ALWAYS_REVIEW_PATTERNS` | policy | comma-separated path matchers | none | Add local workspace-hygiene patterns that force matching paths into human review. | Matcher syntax is `exact:<path>`, `prefix:<path>`, `suffix:<path>`, or `contains:<text>`; secret-risk evidence still wins. |
| `EE_WORKSPACE_HYGIENE_GENERATED_PATTERNS` | policy | comma-separated path matchers | none | Add local workspace-hygiene generated-artifact path patterns. | Matching paths classify as `generated` / `do_not_commit` unless secret-risk evidence overrides first. |
| `EE_WORKSPACE_HYGIENE_LOCAL_MACHINE_PATTERNS` | policy | comma-separated path matchers | none | Add local workspace-hygiene machine-local artifact path patterns. | Matching paths classify as `local_machine` / `do_not_commit`; use for host-specific files only. |
| `EE_WORKSPACE_HYGIENE_SCRATCH_PATTERNS` | policy | comma-separated path matchers | none | Add local workspace-hygiene scratch-artifact path patterns. | Matching paths classify as `scratch` / `do_not_commit`; keep patterns narrow and repo-relative. |
| `EE_WAL_CHECKPOINT_BYTES_THRESHOLD` | tuning | integer bytes | `67108864` | Override the WAL checkpoint warning threshold in bytes. | `ee status --json` reports `wal_growth_exceeds_threshold` once `data.wal.bytes` is above this value. |
| `EE_WRITE_GROUP_COMMIT_ENABLED` | tuning | boolean flag | `false` | Enable bounded group-commit coalescing for durable writes. | Maps to `[write].group_commit_enabled`; the shipped config default remains false until the RCH soak/perf proof flips it. Daemon-routed writes use the daemon actor's bounded internal coalescing path without changing this global default. |
| `EE_WRITE_GROUP_COMMIT_BATCH_WINDOW_MS` | tuning | integer milliseconds | `2` | Override the maximum group-commit batch dwell time in milliseconds. | Maps to `[write].batch_window_ms`; zero or invalid merged bounds fail safe to the per-write path when group commit is requested. |
| `EE_WRITE_GROUP_COMMIT_MAX_BATCH_SIZE` | tuning | integer count | `64` | Override the maximum durable writes coalesced into one group commit. | Maps to `[write].max_batch_size`; each coalesced write still receives its own result and audit row. |
| `EE_WRITE_GROUP_COMMIT_MAX_INFLIGHT_BYTES` | tuning | integer bytes | `4194304` | Override the pending payload byte ceiling for group-commit intake. | Maps to `[write].max_inflight_bytes`; oversized or degraded intake falls back to a single per-write commit. |
| `EE_WORKSPACE` | paths | path | none | Override workspace root discovery. | Used after explicit `--workspace` and before cwd walk-up. |
| `EE_WORKSPACE_CLOSE_DRAIN_TIMEOUT_S` | tuning | integer seconds | `5` | Override workspace-close wait time for read snapshot pins in seconds. | Not read in production yet: the workspace-close drain runs only in tests, so setting this has no effect. |
| `EE_WORKSPACE_REGISTRY` | paths | path | none | Override the workspace alias registry database path. | Controls where workspace aliases are stored. |

### Workspace-only filesystem boundary

When an OS sandbox grants access to an existing workspace but forbids opening
its ancestors, set the boundary to that workspace before invoking `ee`:

```bash
export EE_FS_BOUNDARY=/absolute/path/to/workspace
ee init --workspace "$EE_FS_BOUNDARY" --json --skip-boilerplate
printf '%s\n' '{"body":"A durable observation from this session"}' |
  ee journal append --workspace "$EE_FS_BOUNDARY" --source hook --stdin --json
```

The operator vouches for directories above the boundary. `ee` starts its path
checks and key-store descriptor descent at the boundary itself, which must
already exist and must not be a symlink. Descendants keep the existing
no-follow protections. Boundary mode rejects `..` in caller-supplied paths,
including paths that would leave and re-enter the boundary. Canonicalization
may follow an internal symlink only while every target component stays inside;
operations that prohibit symlinks continue to prohibit them.

Unset `EE_FS_BOUNDARY` preserves ordinary filesystem behavior. An empty,
relative, missing, or otherwise invalid boundary fails closed. This setting is
an integration aid for an OS sandbox, not a process-wide I/O sandbox: configure
other required paths and sandbox grants separately. The pinned FrankenSQLite
VFS still canonicalizes database paths, so denying all ancestor metadata can
remain an upstream limitation even though `ee` no longer opens or syncs those
ancestor directories.

## Build-time variables

These names are read by compile-time Rust macros such as `option_env!` or
`env!`. They are not runtime registry entries and do not appear in
`data.envOverrides[]`.

| Name | Consumer | Controls | Notes |
|---|---|---|---|
| `EE_BUILD_TARGET` | `src/core/mod.rs` | Target triple reported in build/version provenance. | Missing or invalid values emit the `target_triple_unavailable` build-provenance degradation. |
| `EE_FRANKEN_STACK` | `src/core/mod.rs` | Franken-stack sibling pins reported in build/version provenance, so a build names which engine it was built against and not only which commit. | Stamped by `build.rs` from `Cargo.lock`; do not set it by hand. An absent or empty stamp fails the test that requires it to name every sibling the crate links. |
| `EE_RELEASE_CHANNEL` | `src/core/mod.rs` | Release channel label. | Accepted values are `stable`, `beta`, `nightly`, and `dev`; invalid values fall back to `dev` for debug builds and `stable` for release builds. |
| `EE_TRACE_BEAD_ID` | tracing checkpoints | Compile-time bead id embedded in selected tracing events. | Set this before compilation for debug or verification builds that need a different static trace bead id. |
