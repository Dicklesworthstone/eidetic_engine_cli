use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

type TestResult = Result<(), String>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Disposition {
    MustFix,
    Allowed,
}

#[derive(Clone, Copy, Debug)]
struct InventoryRule {
    id: &'static str,
    file: &'static str,
    /// Enclosing function this rule is scoped to, or `None` for file scope.
    ///
    /// bd-apvhh, ruled 2026-09-17: the key is (file, enclosing function,
    /// matched construct) WITH A COUNT, not a per-occurrence identity. Four
    /// identical `return Ok(Vec::new());` in one function are ONE finding with
    /// multiplicity four; separating them would require position, and position
    /// is the thing that drifts — 167 of 177 anchors measured stale for
    /// bd-d8trk, and bd-blj5n is a test red ~4 months over hardcoded
    /// file:line.
    ///
    /// The function narrows the group. It does NOT replace the construct: a
    /// rule still matches on its fragment, so two different kinds of silent
    /// fallback in one function cannot share a slot. Multiplicity within the
    /// group is carried by the match-count ledger, which fails in BOTH
    /// directions.
    function: Option<&'static str>,
    fragment: &'static str,
    disposition: Disposition,
    /// Audit bead that identified this class of silent fallback (may be closed).
    provenance: Option<&'static str>,
    /// Live scheduling bead that owns remediating this site (must be open/in_progress).
    follow_up: Option<&'static str>,
    reason: &'static str,
}

#[derive(Clone, Copy, Debug)]
struct ManualFinding {
    id: &'static str,
    file: &'static str,
    fragment: &'static str,
    follow_up: &'static str,
    reason: &'static str,
}

// `line` and `text` are carried for the Debug rendering that this check prints
// when it reports a finding; derived impls do not count as reads for dead-code
// analysis, so the fields look unused to the compiler.
#[allow(dead_code)]
#[derive(Clone, Debug)]
struct SourceFinding {
    file: String,
    line: usize,
    text: String,
    context: String,
    /// Enclosing function, resolved by brace depth. `None` only at module
    /// scope.
    function: Option<String>,
}

const PROVENANCE_BEADS: &[&str] = &[
    "bd-sos5.2",
    "bd-sos5.3",
    "bd-sos5.4",
    "bd-sos5.7",
    "bd-ogy9",
    "bd-1jpg7",
    "bd-zjcx6",
    "bd-xwzeh",
];

const FOLLOW_UP_BEADS: &[&str] = &[
    // RETIRED (bd-n950f): all 12 bd-sos5.4 export/builder-default rules (29 findings)
    // remediated and retired in lockstep.
    // RETIRED (bd-lnxfe): all 4 bd-sos5.3 / bd-sos5.7 serialization, freshness,
    // and status rules remediated and retired in lockstep.
];

const INVENTORY_RULES: &[InventoryRule] = &[
    // bd-apvhh: the first two function-scoped group rules (ruled 2026-09-17).
    // Both cover findings that landed after the unclassified baseline was
    // recorded at 8662ae0cb and that had main red.
    // ADDED at 9370b3cf4 for the site 055d19548 created. That commit fixed
    // bd-rm8wj by routing BOTH projection paths through one helper, so two
    // findings at two call sites collapsed into one finding inside
    // `redacted_trust_subclass` -- the population went 594 -> 593 and the two
    // projection rules below each lost a site, which is why their ledger counts
    // move in the same commit as this rule appears. A helper that consolidates
    // call sites moves the finding rather than removing it.
    allowed_in(
        "NSF-CLI-CONTEXT-DELTA-TRUST-SUBCLASS-NULL",
        "src/cli/context_delta_evidence.rs",
        "redacted_trust_subclass",
        "None => raw.cloned().unwrap_or_default(),",
        "The non-string arm of a trustSubclass projection. `raw` is an Option<&Value>, so the default is Value::Null and absence is PRESERVED: an absent field stays absent and an explicitly-null field stays null, exactly as the line above it states. A present non-string value is carried through unchanged by the `raw.cloned()` rather than replaced. This is the type-determined case -- Option<Value> -> Null preserves absence where Option<String> -> \"\" would erase it -- and it is the same judgement already recorded for the two projection rules that follow.",
    ),
    allowed_in(
        "NSF-CLI-CONTEXT-DELTA-EVIDENCE-PROJECTION",
        "src/cli/context_delta_evidence.rs",
        "from_ledger",
        ".unwrap_or_default()",
        "Optional projection fields of a verified prior-pack evidence item. The          default of a serde_json::Value is Value::Null, so absence is PRESERVED          rather than replaced by a fabricated value -- the distinction that          separates a benign default from a silent fallback. The REQUIRED field          does not take this path: entityRevision uses ok_or_else and errors out          when missing or non-canonical. Nine occurrences in this one function,          carried as multiplicity in the match-count ledger rather than as nine          positional keys; two of them are the identical line `.unwrap_or_default(),`          and nothing but position could separate those.",
    ),
    allowed_in(
        "NSF-CORE-ASK-CANDIDATES-ZERO-LIMIT",
        "src/core/ask_candidates.rs",
        // bd-amhns: was `select_candidates`. The body moved into a
        // scorer-injecting wrapper; the site itself did not move and the reason
        // below still describes it exactly -- the guard is literally
        // `if limit == 0`, and the AmbiguousSource error return is still above
        // it (ask_candidates.rs:126-131). Key repair, not a judgement change.
        "select_candidates_with_scorer",
        "return Ok(Vec::new());",
        "A caller asking for zero candidates gets zero. This early return sits          AFTER the explicit error returns for InvalidConfidence and          AmbiguousSource, so it cannot mask either: an invalid request errors          before reaching it. An empty result for limit == 0 is the honest answer,          not a swallowed failure.",
    ),
    // bd-apvhh burn-down, tranche 1 (2026-09-17): the sixteen files that had
    // NO rule at all and exactly one unclassified finding each. Sequenced first
    // per the ruling -- a file with no rule is where a group key has the least
    // prior art to lean on, so each of these was read in source rather than
    // matched by shape. Every one is function-scoped; none is file-scoped.
    //
    // All sixteen came out ALLOWED, which is a result worth distrusting on its
    // face, so: the population is biased benign by construction. A file whose
    // whole body contains exactly one high-risk line is usually a contained
    // helper. The files with ten and seven findings are where a real fallback
    // is likelier, and they are not in this tranche.
    allowed_in(
        "NSF-CACHE-PACK-L2-MISSING-CACHE-DIR",
        "src/cache/pack_l2.rs",
        "entry_candidates",
        "Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),",
        "A cache root that was never created holds no entries. The arm matches NotFound ONLY; every other io error falls through to the next arm and becomes PackL2CacheError::Io with the path and the operation, so a permission failure or a corrupt directory is never read as an empty cache.",
    ),
    allowed_in(
        "NSF-CORE-CONTENTION-P99-UNREACHABLE-DEFAULT",
        "src/core/contention.rs",
        "build_contention_report",
        "inputs.lock_wait_ms_p99.unwrap_or_default()",
        "UNREACHABLE, and that is the whole justification. This sits in the write-owner-unavailable branch, where status is WriteOwnerStatus::default() -- queue_depth 0 and max_wait_ms 0. classify_write_lock can only return >= Warm from that status via p99_ms.is_some_and(..), because WRITE_QUEUE_WARM is 1 and the max_wait_ms test is `> 0`. So inside `if posture >= Warm` the Option is necessarily Some and the formatted message cannot print a fabricated `0 ms`. FRAGILE ON PURPOSE: a nonzero field in WriteOwnerStatus::default(), or WRITE_QUEUE_WARM becoming 0, makes the default reachable and turns this into a fabricated measurement.",
    ),
    allowed_in(
        "NSF-CORE-HEALTH-DEBT-COUNTS-DECLARED-DEGRADED",
        "src/core/health.rs",
        "health_scorecard_evidence",
        ".map(|report| &report.summary.class_counts)",
        "An absent memory-debt report yields empty class counts, and those counts ARE scored (stale_anchor_count feeds the weighted score and is rendered as staleAnchors=N), so on its own this would be a missing input flattering the result. It is honest only because the caller declares the absence: the Err arm of run_memory_debt_doctor pushes HealthScorecardDegradation `health_scorecard_debt_unavailable` at severity warning, carrying the error text and a repair command, and None is produced nowhere else. DELETE THAT PUSH AND THIS BECOMES A SILENT FALLBACK.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-DRIFT-ROLLBACK-DETAIL",
        "src/core/memory_drift.rs",
        "build_memory_drift_report_with_connection",
        ".map(|error| format!(\"; rollback error: {error}\"))",
        "The default is the empty SUFFIX appended when the rollback succeeded, not an erased value. `.err()` is Some only when rollback itself failed, so an empty string means there was no second failure to report -- which is what the surrounding message should then say. The commit failure that triggered this path is still returned as DomainError::Storage regardless.",
    ),
    allowed_in(
        "NSF-CORE-ORIENT-UNTAGGED-MEMORY",
        "src/core/orient.rs",
        "orient_fast_relevant_content",
        "tags_by_memory.get(&hit.doc_id).cloned().unwrap_or_default()",
        "A map miss means the memory has no tags, not that tags failed to load. tags_by_memory comes from get_memory_tags_batch over exactly the hit ids, its error is propagated as orient_fast_relevant_unavailable before this line runs, and the underlying SELECT over memory_tags returns rows only for memories that have tags -- so an untagged memory is absent from the map by construction. Empty preserves that absence.",
    ),
    allowed_in(
        "NSF-CORE-RETRIEVAL-AFFINITY-AS-OF-UNREACHABLE",
        "src/core/retrieval_affinity.rs",
        "materialize_retrieval_affinity_snapshot",
        ".map(|(_, _, _, last_event_at)| last_event_at.as_str())",
        "UNREACHABLE: `if edges.is_empty() { return Ok(AffinityMaterialization::Cold); }` sits directly above, so the iterator is non-empty and `.max()` is always Some. The empty-edge case has its own honest outcome (Cold) rather than an empty as_of timestamp.",
    ),
    allowed_in(
        "NSF-CORE-SESSION-BUDGET-MISSING-LEDGER",
        "src/core/session_budget.rs",
        "load_ledger_rows_with_max_bytes",
        "Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),",
        "A ledger file that was never written has no rows. NotFound ONLY; the following arm turns every other io error into SessionBudgetRecordError::io with the path, so an unreadable ledger is not reported as an empty one.",
    ),
    allowed_in(
        "NSF-CORE-TAG-BACKFILL-UNTAGGED-MEMORY",
        "src/core/tag_backfill.rs",
        "collect_candidates",
        "let existing_tags = tags_by_memory.get(&memory.id).cloned().unwrap_or_default();",
        "Same construction as the orient rule: ids are taken from the exact `stored` population being mapped, get_memory_tags_batch's error is already converted to DomainError::Storage with a repair command, and the batch returns keys only for memories that have tags. A miss is a genuinely untagged memory, which is precisely the population a backfill is looking for.",
    ),
    allowed_in(
        "NSF-CORE-UNSAFE-CLAIM-NO-CANDIDATES",
        "src/core/unsafe_claim_planner.rs",
        "recommend_unsafe_claim_alternates",
        ".map(|candidate| candidate.next_command_actions.clone())",
        "No candidates means no next-command actions to offer, and an empty action list is the honest rendering of that. The empty case is not left implicit elsewhere either: recommended_action_for(&candidates) decides the recommended action over the same slice.",
    ),
    allowed_in(
        "NSF-GRAPH-EMPTY-WORKSPACE-FILTER",
        "src/graph/mod.rs",
        "typed_memory_graph_edges",
        "if workspace_filter.is_some_and(BTreeSet::is_empty) {",
        "An explicitly EMPTY workspace filter selects no workspaces, so zero edges is the correct answer rather than a swallowed query failure. is_some_and is load-bearing: None means no filter at all and does NOT take this path, it falls through to the real query whose errors propagate as GraphError.",
    ),
    allowed_in(
        "NSF-MESH-BOOTSTRAP-CAPABILITY-REJECTED",
        "src/mesh/bootstrap_envelope.rs",
        "decode_envelope",
        "let capability_token = probe.capability.as_str().unwrap_or_default();",
        "FAILS CLOSED, which is the property that matters on a trust boundary. A capability field that is not a JSON string becomes \"\", which equals neither BootstrapCapability::Hello.token() nor Join.token(), so the very next branch returns BootstrapEnvelopeError::UnsupportedCapability and reports the observed value. The default cannot admit a malformed envelope; it can only route it to the rejection it already deserved.",
    ),
    allowed_in(
        "NSF-MESH-HELLO-JSON-STRING-LIST",
        "src/mesh/hello.rs",
        "json_string_list",
        ".filter_map(serde_json::Value::as_str)",
        "The function's entire contract is to read a list of strings out of JSON and yield what is there. A field that is absent, null, or not an array yields no strings, and an empty Vec<String> is that answer rather than a substitute for one.",
    ),
    allowed_in(
        "NSF-MESH-IDP-METHODS-MOST-RESTRICTIVE",
        "src/mesh/idp.rs",
        "classify_oidc_provider",
        "if methods.iter().any(|method| *method == \"none\") {",
        "FAILS CLOSED. An absent or non-array token_endpoint_auth_methods yields an empty list, which matches neither the `none` test nor the client_secret tests, so classification falls through to IdpProviderCapability::Unsupported -- the most restrictive of the three outcomes. Absence can never be read as SecretlessPublic, which is the one that would weaken a trust decision.",
    ),
    allowed_in(
        "NSF-MODELS-MEMORY-NO-TYPED-SIDECAR",
        "src/models/memory.rs",
        "typed_memory_field_names",
        ".map(typed_memory_valid_field_names)",
        "Documented contract, stated in the doc comment directly above: kinds without a v2 typed sidecar return an empty list, and that same vocabulary is published as ee.memory.typed_fields.v2. An empty field list is the published answer for such a kind, not a stand-in for a lookup that failed.",
    ),
    allowed_in(
        "NSF-MODELS-RECORDER-SECRET-KEY-SCAN",
        "src/models/recorder.rs",
        "contains_secret_like_marker",
        ".rsplit(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')))",
        "UNREACHABLE: str::rsplit always yields at least one element, so `.next()` is always Some. Were it ever reachable, the direction is still safe -- \"\" matches none of the api_key/password/token/secret names, so the scan would decline to claim a secret it had not identified rather than assert one.",
    ),
    allowed_in(
        "NSF-SEARCH-RULE-SCOPE-FIRST-SEGMENT",
        "src/search/mod.rs",
        "normalize_rule_scope_pattern",
        "let first_segment = portable.split('/').next().unwrap_or_default();",
        "UNREACHABLE: str::split always yields at least one element, so `.next()` is always Some -- an empty pattern yields one empty segment rather than no segments. The genuinely absent case is handled earlier and explicitly by `let Some(pattern) = pattern else { return Ok(None) }`.",
    ),
    // bd-apvhh burn-down, tranche 2 (2026-09-17): the provable part of the 58
    // findings in the 14 remaining no-rule files.
    //
    // THIS POPULATION IS NOT BIASED BENIGN, unlike tranche 1, and the allow
    // rate here should be read differently. These files carry identity fields,
    // plan fields and decision fields where an empty string is a FABRICATED
    // VALUE rather than a preserved absence. What is classified below is only
    // what was proved; the rest stays as declared debt on purpose.
    allowed_in(
        "NSF-CONTRADICTION-KEEP-UNREACHABLE",
        "src/core/contradiction_detect.rs",
        "plan_conflict_resolution",
        "chosen: format!(\"keep {}\", keep.as_deref().unwrap_or_default()),",
        "UNREACHABLE. `needs_keep` is matches!(request.verb, Supersede | RejectOne), and when it holds the branch either returns InvalidRequest (missing --keep, or a --keep naming neither side) or produces (Some(keep), Some(lose)). The (None, None) else is reached only for the OTHER verbs, and this site sits inside the Supersede match arm, so keep is necessarily Some here and the plan can never say `keep ` with no id. FRAGILE IN A SPECIFIC WAY: the guard and the match arms are two separate lists of the same two verbs. Add a third verb to one and not the other and this default becomes reachable.",
    ),
    allowed_in(
        "NSF-CONTRADICTION-LOSE-UNREACHABLE",
        "src/core/contradiction_detect.rs",
        "plan_conflict_resolution",
        "memory_id: lose.clone().unwrap_or_default(),",
        "UNREACHABLE by the same needs_keep argument, and this is the site where reachability would matter most: it is the memory_id of a planned ExpireMemory action, so a default here would plan an expiry against the empty id. RejectOne is in needs_keep, so lose is Some whenever this arm runs.",
    ),
    allowed_in(
        "NSF-CONTRADICTION-KEEP-REJECT-ONE-UNREACHABLE",
        "src/core/contradiction_detect.rs",
        "plan_conflict_resolution",
        "\"keep {}; reject the other side\",",
        "UNREACHABLE, same proof: the RejectOne match arm only runs for a verb that needs_keep already admitted, so keep is Some.",
    ),
    allowed_in(
        "NSF-CORE-DECIDE-NO-TYPED-SIDECAR",
        "src/core/decide.rs",
        "decision_fields_from_memory",
        ".map(|raw| typed_memory_fields_from_json(&kind, raw))",
        "A decision memory with no typed v2 sidecar has no typed fields, and an empty field map is that. The distinction that makes it safe is two lines down: a sidecar that EXISTS but does not parse is mapped to decide_storage_error and returned with `?`, so malformed and absent take different paths. FRAGMENT CHOSEN FOR REACH, not readability: the obvious fragment (the decide_storage_error message) also lands inside the context window of `chosen = string_field(..).unwrap_or_default()` three lines below, and this rule absorbed that site on the first attempt. `chosen` and `rationale` are deliberately NOT classified here.",
    ),
    allowed_in(
        "NSF-CORE-DECIDE-MISSING-LIST-FIELD",
        "src/core/decide.rs",
        "string_list_field",
        ".filter_map(non_empty_trimmed)",
        "A list field that is absent, or present but not an array, yields no strings. The helper already drops empty and whitespace-only entries through non_empty_trimmed, so an empty Vec and a Vec of blanks are the same answer by construction rather than by this default.",
    ),
    allowed_in(
        "NSF-CORE-DECIDE-NO-STORE",
        // bd-amhns key repair. The reader was split into its own module:
        // load_decisions still EXISTS at src/core/decide.rs:481 but is now a
        // one-line wrapper around `read::load(..)`, and the fragment occurs 0
        // times in decide.rs against 2 in decide_read.rs. So the old key still
        // resolved to a real function that no longer owned the site, which is
        // exactly why this row declared 1 against 2 findings. The second site
        // is a genuinely new call path and gets its own rule below.
        "src/core/decide_read.rs",
        "load_with_connection",
        "if !scope.database_path.exists() {",
        "A workspace with no decision store has recorded no decisions. Existence is checked before opening, and once the file exists every open or query failure propagates through open_decide_database_read_only(..)? -- so an unreadable store is never reported as a workspace with no decisions. The module's own error constructor states the same contract: read_error() reads \"Could not read a coherent decision snapshot; no partial result returned\".",
    ),
    allowed_in(
        "NSF-CORE-DECIDE-NO-STORE-RECORD-HEADS",
        "src/core/decide_read.rs",
        "load_record_heads",
        "if !scope.database_path.exists() {",
        "The record-heads half of NSF-CORE-DECIDE-NO-STORE, added by bd-amhns when the module split revealed a second copy of the check on a different call path. Same justification and it holds just as strongly here: existence is checked before opening, and this path then propagates through FIVE `?` points -- open, snapshot begin, scope bind, the head query, and snapshot finish -- so an unreadable store cannot be reported as a workspace with no record heads. Separate rule rather than a multiplicity-2 group because function scoping is what keeps each one's blast radius visible, and the two live in different functions.",
    ),
    allowed_in(
        "NSF-MCP-OPTIONAL-LIST-ABSENT",
        "src/mcp.rs",
        "optional_string_list",
        "fn optional_string_list(arguments: &Value, names: &[&str])",
        "The function is optional_string_list and an omitted argument is its declared input. Malformed input does NOT take this path: a value that is neither a string nor an array returns Err naming the argument. The fragment is the signature line rather than the `else` because the three early returns sit within four lines of each other, so a fragment nearer the body makes this rule absorb the null and empty-string sites too -- which it did on the first attempt, leaving the next rule owning nothing.",
    ),
    allowed_in(
        "NSF-MCP-OPTIONAL-LIST-NULL",
        "src/mcp.rs",
        "optional_string_list",
        "if value.is_null() {",
        "Explicit JSON null is the caller spelling absence out loud, which is the same answer as omitting the argument. The malformed case still errors.",
    ),
    allowed_in(
        "NSF-MCP-OPTIONAL-LIST-EMPTY-STRING",
        "src/mcp.rs",
        "optional_string_list",
        "if single.is_empty() {",
        "An empty string in the single-value spelling carries no list entries, so it yields none rather than a list holding one empty string. That is the choice that keeps the two spellings -- string and array -- agreeing on what emptiness means.",
    ),
    allowed_in(
        "NSF-CORE-GLOBAL-STORE-NO-DATABASE",
        "src/core/global_store.rs",
        // bd-amhns key repair, BOTH halves of the key. The function gained an
        // `_at` as-of parameter and `_with_observer_at` helper, and the existence
        // check moved from `.exists()` to `.try_exists().map_err(global_read_error)?`.
        // f53320496 moved the existence check into GlobalStoreReadSnapshot::open,
        // which returns Ok(None) for exactly that case, so the key follows it.
        "read_global_store_memories_with_observer_at",
        "GlobalStoreReadSnapshot::open(paths)? else",
        "No user-global store file means no user-global memories. GlobalStoreReadSnapshot::open returns Ok(None) only when `try_exists` reports the database absent. An IO error from that check, a failed read-only open and a failed read snapshot all return Err with the reason, and `?` propagates them here. The bd-amhns refactor STRENGTHENED this justification rather than weakening it: `.exists()` returned false on an IO error, collapsing \"cannot tell\" into \"absent\", whereas `try_exists` propagates that error.",
    ),
    allowed_in(
        "NSF-CORE-GLOBAL-STORE-NO-WORKSPACE-ROW",
        "src/core/global_store.rs",
        // bd-amhns key repair. The site moved into the snapshot helper, and the
        // old `error.message()` fragment is gone along with the message it
        // named -- see the reason below.
        "read_global_rows_in_snapshot",
        "let memories = connection",
        "The global workspace row being ABSENT means nothing has been promoted to the global store yet, so there are no memories to list. A resolution ERROR is a different path: `select_existing_workspace_row(..).map_err(global_read_error)?` propagates it one line above, so the `let Some(..) = .. else` shape keeps absence and failure structurally distinct instead of merging them into one empty vector. THE PREVIOUS REASON WAS STALE, not merely mis-keyed: it cited an error message, \"failed to resolve global workspace row\", that no longer exists anywhere in src/ -- that text now survives ONLY inside this inventory -- which is why the argument is restated against global_read_error. The fragment deliberately names the statement one line BELOW the finding: everything above it inside the +/-4 window is `.map_err(global_read_error)?`, which occurs 9 times in this file and would over-own.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-DEBT-PER-MEMORY-MAPS",
        "src/core/memory_debt.rs",
        "build_memory_debt_report",
        "let memory_signals = signals.get(&memory.id).cloned().unwrap_or_default();",
        "Two adjacent per-memory map lookups (signals and anchor_state), carried as one group with multiplicity 2 rather than two positional keys, because they are one decision about the same construct in the same loop. Both maps are built over the same `memories` population with their errors already propagated by `?`, and both hold keys only for memories that HAVE signals or anchors -- so a miss is a memory with none, and the default says exactly that. A memory with no recorded contradictions genuinely has zero, which is why the default is not a fabricated measurement here the way an absent whole-report would be.",
    ),
    // NOT MINE, AND IT HAD MAIN RED. af22f1611 added these two lines to
    // src/core/ask_corpus.rs, a product file with NO row in the unclassified
    // baseline, so the shrink-only ratchet saw 2 against an allowance of 0 and
    // failed. Classified rather than given a baseline row on purpose: adding a
    // row would record the debt as accepted, which is the weakening this
    // ratchet exists to refuse. Flagged to the ask lane in the same breath --
    // if they disagree with the judgement, replace the rule, do not baseline it.
    allowed_in(
        "NSF-CORE-ASK-CORPUS-PER-RULE-MAPS",
        "src/core/ask_corpus.rs",
        "load_rules",
        "let rule_tags = tags.remove(&rule.id).unwrap_or_default();",
        "Two adjacent per-rule map lookups (tags and source memory ids), carried as one group with multiplicity 2 because they are one decision about the same construct on consecutive lines. Both maps come from list_rule_tags_for_workspace / list_rule_source_memory_ids_for_workspace, whose errors are already propagated by `?` before this loop runs, and both are keyed by rule id over the same workspace -- so a miss is a rule with no tags or no source memories recorded, and the empty default says exactly that. `remove` rather than `get` is safe because rule ids are unique within a workspace, so no rule is visited twice.",
    ),
    // bd-apvhh burn-down, tranche 3 (2026-09-18): src/mesh/team.rs and
    // src/core/resume.rs, the two largest no-rule files, taken deliberately
    // because they are where the answer could come back NOT allowed. It did,
    // once: NSF-MESH-TEAM-JOIN-SYNC-OWN-ORIGIN-SWALLOWED was the first must_fix
    // this burn-down produced.
    //
    // IT IS NOW FIXED AND RETIRED, together with its twin
    // NSF-MESH-FOREGROUND-SYNC-OWN-ORIGIN-SWALLOWED further down. Both sites
    // read the node's own origin id with `.ok()`, collapsing a db error and an
    // absent self member into `""`, which compares unequal to every real origin
    // id and silently disabled classify_inbound's no-echo guard. Both now call
    // `team::resolve_own_origin_node_id`, which returns
    // `Result<Option<String>, _>` and so cannot express a failure as an empty
    // string: the db error propagates (team.rs) or refuses the round (
    // foreground_cli.rs), and the not-yet-enrolled case is an explicit `None`
    // (bd-1jpg7).
    //
    // Their ledger rows went in the same commit. Each rule owned exactly one
    // finding, and the repair removed the `.unwrap_or_default()` those findings
    // were detected on, so both would have dropped to owning zero -- which
    // `every_rule_declares_the_number_of_findings_it_owns` fails on, and which
    // is the dead-rule state bd-epvc1 is about. Note the file-level staleness
    // check would NOT have caught this pair on its own: the fragment
    // `.find(|member| member.is_self)` still appears in both files, in the
    // replacement helper and in the already-correct
    // `resolve_self_origin_node_id`. The count ledger is what made the
    // retirement non-optional.
    allowed_in(
        "NSF-MESH-TEAM-IDENTITY-USER-ID-ROUNDTRIP",
        "src/mesh/team.rs",
        "revalidate_team_identities",
        "user_id.unwrap_or_default()",
        "Three sites in one match, carried with multiplicity 3. The empty string never reaches storage or any comparison: the call site immediately re-lifts it with `(!user_id.is_empty()).then_some(user_id.as_str())`, and upsert_team_member_identity takes Option<&str>, so an absent id is written as SQL NULL rather than as \"\". Readers guard on it too -- the owner lookup does `if let Some(user_id) = recorded.user_id.as_deref()` before comparing, so a NULL id can never collide with another member's. THE ROUND TRIP IS THE WHOLE JUSTIFICATION: delete the `then_some` and \"\" lands in the column, where that equality would match every other member with an empty id. Note the sibling `login` on these same lines uses an explicit \"unknown\" sentinel instead, which is the clearer pattern.",
    ),
    allowed_in(
        "NSF-MESH-TEAM-ACTIVITY-UNATTRIBUTED",
        "src/mesh/team.rs",
        "list_team_activity",
        "let origin_node_id = members",
        "Two adjacent sites, multiplicity 2: a memory with no team provenance and no producer agent gets an empty display name, which is then used to look up an origin node id. That lookup CANNOT mis-attribute, and the proof is in the schema rather than in this file: team member display_name is `TEXT NOT NULL CHECK (length(trim(display_name)) > 0)`, so no member can carry an empty name and `find(|m| m.display_name == \"\")` matches nothing. The result is an unattributed activity row, which is the honest rendering of a memory whose producer is unknown.",
    ),
    allowed_in(
        "NSF-MESH-TEAM-INVITE-AUTH-FLOOR-ABSENT",
        "src/mesh/team.rs",
        "invite_auth_floor",
        ".unwrap_or_default())",
        "An absent authorization clock floor becomes \"\", and that is a NO-OP rather than a bypass. All three consumers test `timestamp < floor` to reject events that precede the floor; \"\" is the minimum of the lexicographic order over RFC3339 strings, so `x < \"\"` is false for every non-empty timestamp and nothing is rejected -- which is exactly what \"no floor has been recorded\" should do. It cannot weaken a floor that EXISTS, because a recorded floor is returned intact and db errors propagate through `?`. The diagnostic path at the same file keeps the Option instead, because counting invites below the floor genuinely needs to tell absent from present.",
    ),
    allowed_in(
        "NSF-CORE-RESUME-SESSION-BOUNDS",
        "src/core/resume.rs",
        // bd-amhns key repair, BOTH halves. group_sessions gained a projection
        // parameter, and the two bounds became struct-literal fields, so
        // `let oldest_at = members` no longer appears. The replacement fragment
        // sits at the shared line 525, which falls inside the +/-4 window of
        // BOTH sites, so multiplicity 2 is preserved by one fragment.
        "group_sessions_with_projection",
        "oldest_at: members",
        "Two sites, multiplicity 2: newest_at from members.first() and oldest_at from members.last(). Both are unreachable BY CONSTRUCTION, and that is now proven rather than asserted -- every group is created as `vec![memory]` and the only other mutation is `.push(memory)`, so no path produces an empty group and none removes a member; first()/last() are therefore always Some. THE PREVIOUS REASON'S SECOND LEG IS REMOVED AS MIS-SCOPED rather than restated: it cited `.get(..10).unwrap_or(\"unknown\")` rendering `inferred-unknown`, but that expression derives the session LABEL a few lines above and is not a consumer of these two fields at all. The real consumer formats oldest_at/newest_at directly, where an empty bound would render as an empty string -- so unreachability has to carry this rule alone, and it does.",
    ),
    allowed_in(
        "NSF-CORE-RESUME-STALENESS-UNTAGGED",
        "src/core/resume.rs",
        "apply_staleness",
        "let surfaced_tags = tags",
        "The default feeds directly into the guard on the next line: `if surfaced_tags.is_empty() { continue; }`. A memory with no tags is skipped rather than evaluated against an assumed tag set, so the empty slice is consumed by an emptiness test and never reaches a staleness decision.",
    ),
    // bd-apvhh burn-down, tranche 4 (2026-09-18): the 25 findings in the 7
    // no-rule files that were left after tranche 3.
    //
    // READ THE ALLOW RATE HERE THE WAY YOU READ TRANCHE 1's, NOT TRANCHE 3's.
    // This is the EASY REMAINDER by construction: tranche 3 deliberately took
    // the two largest and least tractable files first, so what survives is
    // pre-selected for being small and self-contained. A high allow rate in a
    // population chosen for being easy is not evidence about the codebase. The
    // two must_fix rules it produced are the exception that proves the sampling
    // was still worth doing, not a refutation of the bias.
    //
    // ONE OF THOSE TWO IS NOW FIXED AND ITS ROW IS RETIRED:
    // NSF-MESH-RESPONDER-DISCOVERY-LISTS-SWALLOWED covered
    // `.and_then(|path| load_workspace_lists(path).ok())` in
    // answer_bootstrap_hello, where an unreadable discovery denylist collapsed
    // into an empty one. That call site now declines the exchange instead
    // (bd-zjcx6), so the fragment is gone from the source and the row would be
    // stale -- `must_fix_entries_still_describe_real_code` says to drop a row
    // whose defect is fixed rather than let the gate overstate what is left.
    // Its match-count ledger line was dropped in the same commit, because
    // `every_rule_declares_the_number_of_findings_it_owns` also fails on a
    // ledger row naming a rule that no longer exists. Removing a must_fix here
    // records a defect CLOSED, not an exemption granted; the argument for the
    // fix lives in bd-zjcx6 and in the comment at the call site.
    // NSF-MESH-FOREGROUND-SYNC-OWN-ORIGIN-SWALLOWED was here: the SECOND site
    // of bd-1jpg7, character for character the same construct as the team.rs
    // one. Both are fixed and both rows are retired; the reasoning is at the
    // tranche-3 comment above, with its twin. The observation this rule was
    // written to make still stands and is worth keeping even though the rule is
    // gone: a must_fix covering one of two identical sites LOOKS like coverage
    // in the ledger -- one rule, one declared count, every arm green -- while
    // half the defect goes unwatched. It was found only because tranche 4 read
    // the whole remaining no-rule population instead of stopping once the class
    // was known.
    allowed_in(
        "NSF-MESH-RESPONDER-ADMISSION-CLOCK",
        "src/mesh/responder_broker.rs",
        "admit_authenticated_capability",
        ".duration_since(std::time::UNIX_EPOCH)",
        "duration_since fails only when the system clock predates 1970, in which case every timestamp in the process is wrong rather than this one. The direction is safe regardless: a frozen now_epoch_ms of 0 makes admission MORE restrictive, because backoff_until is computed as now.saturating_add(delay) and tested as `backoff_until > request.now_epoch_ms`, so any backoff once set stays above zero forever and the peer remains backed off. It denies, it cannot admit. The sibling conversions on the same lines choose `.unwrap_or(u64::MAX)` for the same reason -- saturate toward the restrictive end.",
    ),
    allowed_in(
        "NSF-MESH-RESPONDER-NO-REGISTRATIONS-YET",
        "src/mesh/responder_broker.rs",
        "apply_control_register",
        "let mut next = self.durable_registrations.clone().unwrap_or_default();",
        "durable_registrations is Option<Vec<_>> initialised to None and set to Some only once registrations exist, so None means \"none registered yet\" rather than \"failed to load\". With no existing registrations there is no port to conflict with, which is precisely what the `next.first()` check that follows concludes.",
    ),
    allowed_in(
        "NSF-MESH-RESPONDER-CHUNK-SIZE-TOKEN",
        "src/mesh/responder_broker.rs",
        "decode_local_api_chunked_body",
        "let size_token = size_line.split(';').next().unwrap_or_default().trim();",
        "UNREACHABLE: str::split always yields at least one element. And the direction is safe even if it were not, because the empty token goes straight into from_str_radix, whose failure is mapped to ResponderBrokerError::WhoIsUnverified -- a malformed chunk header is rejected, not read as a zero-length chunk.",
    ),
    allowed_in(
        "NSF-MESH-RESPONDER-BODY-FETCH-KEY",
        "src/mesh/responder_broker.rs",
        "load_body_fetch_response",
        ".map(|parsed| parsed.body_cache_key.as_str())",
        "A payload that does not deserialise yields an empty cache key, and the very next statement is `if key.is_empty() || ..`, which rejects it. The default feeds an emptiness guard rather than a lookup.",
    ),
    allowed_in(
        "NSF-MESH-FOREGROUND-COMMAND-MODE-DEFAULT",
        "src/mesh/foreground_cli.rs",
        "mesh_enabled_and_mode",
        ".or_else(|| configured.and_then(|config| config.mesh.command_mode))",
        "A three-tier configuration read: env var, then workspace config, then the type's Default. Neither earlier tier swallows an error -- a malformed env value fails to parse and falls through to config rather than being coerced -- and the final default is the documented default mode, not a stand-in for a lookup that failed.",
    ),
    allowed_in(
        "NSF-CLI-TEAM-ACTIVITY-SINCE-SUFFIX",
        "src/cli/team.rs",
        "handle_team_activity",
        ".map(|since| format!(\" since {since}\"))",
        "The default is an empty SUFFIX for a report with no `since` filter, not an erased value. An unfiltered report should say nothing about a filter.",
    ),
    allowed_in(
        "NSF-CLI-TEAM-JOIN-MISSING-INVITE",
        "src/cli/team.rs",
        "handle_team_join",
        "args.invite.clone().unwrap_or_default()",
        "Immediately guarded: `if invite_code.is_empty() { return write_domain_error(..) }`. A missing invite becomes an empty string only long enough to be rejected with a structured error on the next line.",
    ),
    // RETIRED (2bad70949): NSF-CORE-GRAPH-DIFF-ABSENT-ARRAYS — parse_snapshot_graph now uses snapshot_array(&metrics, "nodes" | "edges")? instead of .unwrap_or_default().
    allowed_in(
        "NSF-CORE-ASK-MISS-EMPTY-RESULTS",
        "src/core/ask.rs",
        "record_ask_query_miss_best_effort",
        "\"empty_results\"",
        "The default feeds an emptiness test, not a value: `report.nearest_evidence.as_deref().unwrap_or_default().is_empty()` classifies the miss as \"empty_results\". Absent evidence and an empty evidence list are the same miss, and this collapses them deliberately.",
    ),
    allowed_in(
        "NSF-CORE-ASK-ASSIST-EMPTY-EVIDENCE",
        "src/core/ask.rs",
        "ask_query_assist_json",
        "let nearest_evidence = report.nearest_evidence.as_deref().unwrap_or_default();",
        "Same shape and the same next line: the empty slice is consumed by `if nearest_evidence.is_empty()` to choose a reason string. Note the guard above it, which is the part that matters for honesty: a source-integrity failure returns None BEFORE this point, so a withheld answer is never rendered as missing knowledge.",
    ),
    allowed_in(
        "NSF-CORE-WRITE-OWNER-UNRECORDED-COUNTERS",
        "src/core/write_owner.rs",
        "read_write_group_commit_counters",
        "Some(key) => store.get(&Some(key)).copied().unwrap_or_default(),",
        "Process-local telemetry counters. A workspace with no recorded group commits has counted zero of them, so the zero is the measurement rather than a substitute for one -- the same reason an absent memory-debt REPORT is not equivalent (there the zero stood in for an unmeasured population; here the population is the events this process has seen).",
    ),
    allowed_in(
        "NSF-CORE-WRITE-OWNER-TELEMETRY-CONFIG-DEFAULT",
        "src/core/write_owner.rs",
        "write_group_commit_telemetry",
        // fe120811d moved the config read into write_hot_path_config; this
        // site now only defaults the no-workspace case.
        ".map(write_hot_path_config)",
        "No workspace path, or a workspace with no write config, yields the documented default hot-path configuration. The value is only used to decide whether group-commit telemetry is enabled, and the disabled case is itself named downstream rather than silent.",
    ),
    allowed_in(
        "NSF-CORE-WRITE-OWNER-INTAKE-CONFIG-DEFAULT",
        "src/core/write_owner.rs",
        // fe120811d moved the intake's config read here, into the reader that
        // intake and telemetry share, and made it merge every config layer.
        "write_hot_path_config",
        ".map(|merged| WriteHotPathConfig::from_write_config(&merged.values.write))",
        "An unreadable or malformed config yields the default, and the default disables group commit, so every write commits on its own: the slower path, never a lost write. In the intake path `if !config.enabled` then produces WriteGroupCommitFallbackReason::Disabled, a named fallback reason carried in the result, so running without group commit is reported rather than assumed. The config error itself is not reported on this path.",
    ),
    allowed_in(
        "NSF-CORE-MODEL-LAST-SEGMENT",
        "src/core/model.rs",
        "last_segment",
        ".rsplit('/')",
        "UNREACHABLE: str::rsplit always yields at least one element, so a path with no separator returns itself. The helper exists to compare embedder identities and an empty segment could only arise from an empty input, which compares equal to another empty input -- the correct answer for two unnamed embedders.",
    ),
    allowed_in(
        "NSF-CORE-MODEL-INDEX-METADATA-PATHS",
        "src/core/model.rs",
        "read_model_lifecycle_index_metadata",
        ".map(redact_lifecycle_metadata_path)",
        "An absent or non-array metadata field yields no paths. The collection is a list of redacted lifecycle paths for reporting; nothing downstream treats an empty list as a claim that no paths exist on disk.",
    ),
    // RETIRED by bd-epvc1: eight must_fix rules owned ZERO findings while naming
    // a follow-up bead, so the tracker said someone owned the work and the rule
    // said someone was watching for it, and neither was true. All eight demanded
    // fixes that had already landed -- every follow-up bead (bd-sos5.2, .3, .4,
    // .7, bd-ogy9) is CLOSED, and the fragments they watch are still in their
    // files but no longer sit near a finding.
    //
    // Verified in source rather than inferred from bead status, because closed
    // is not shipped. NSF-CASS-PIPE-READ demanded that CASS pipe-read errors
    // become errors; src/cass/process.rs now reads
    //     limited.read_to_end(&mut buf)?;
    //     if buf.len() > max_bytes { return Err(.. InvalidData ..); }
    // The `let _ =` discard the detector looks for is gone, replaced by `?` plus
    // an explicit overflow error. Genuinely satisfied.
    //
    // Retired here, ledger rows retired in the same commit -- a retired rule
    // with a live row fails the match-count arm, and a row removed without the
    // rule fails the other direction.
    //
    // NSF-CASS-PIPE-READ            bd-sos5.2   closed
    // NSF-HOOK-INSTALLER-JSON       bd-sos5.3   closed
    // RETIRED (bd-n950f): NSF-OUTPUT-SHADOW-INCUMBENT bd-sos5.4   remediated
    // RETIRED (bd-epvc1): NSF-CLI-CERTIFICATE-JSON   bd-sos5.3   closed
    // RETIRED (bd-lnxfe): NSF-CLI-CERTIFICATE-ERROR  bd-sos5.3   remediated
    // RETIRED (bd-epvc1): NSF-CLI-DEMO-AUDIT        bd-sos5.4   closed
    allowed(
        "NSF-MODELS-JSONL-BUILDERS",
        "src/models/jsonl.rs",
        "ExportRecordBuildError",
        "JSONL export builders reject missing required IDs, timestamps, content, and schema fields with ExportRecordBuildError.",
    ),
    // ----------------------------------------------------------------------
    // bd-amhns 2026-10-11. The must_fix rule below is FILE-scoped on
    // src/curate/mod.rs with the broadest fragment there is, bare
    // `unwrap_or_default()`, and it had grown from 3 findings to 4. Its reason
    // describes certificate BUILDERS defaulting machine-facing ids and
    // timestamps, which is true of exactly two sites in `build`. The other two
    // are ordinary optional-field reads added later by 5e7d4837b and
    // ad7b0f686, and because this is a MustFix row they were being reported as
    // known defects awaiting bd-sos5.4 -- overstating that bead's scope with
    // code nobody had judged.
    //
    // These two allowed_in entries are placed BEFORE it deliberately:
    // classify_finding is first-match-wins, so they claim their own sites and
    // leave the must_fix owning only the two builder defects it names.
    // must_fix has no function-scoped form, which is why ordering rather than
    // scoping is the lever here.
    // ----------------------------------------------------------------------
    allowed_in(
        "NSF-CURATE-REFLECTION-GAP-TEXT",
        "src/curate/mod.rs",
        "validate_reflection_gap_kind_fields",
        ".or_else(|| object.get(\"question\"))",
        "An optional `topic`, falling back to an optional `question`, read off a JSON gap item. Absence is an expected input shape, not a failure, and the empty string is this function's uniform answer for it -- the sibling `else` branch four lines below produces the same `String::new()` explicitly for an item that is neither a string nor an object. The value then only decides whether a specific gap was seen; nothing downstream treats the empty string as a real topic.",
    ),
    allowed_in(
        "NSF-CURATE-LINK-PAYLOAD-FIELD",
        "src/curate/mod.rs",
        "is_structured_link_payload",
        "let (memory_a, memory_b) = (field(\"memoryA\"), field(\"memoryB\"));",
        "A predicate, and the empty string is TESTED rather than trusted: the very next lines check `!memory_a.is_empty()`, so a missing field makes the payload fail the shape check. The parse failure is handled separately and explicitly above -- `let Ok(serde_json::Value::Object(payload)) = .. else { return false; }` -- so malformed JSON and a well-formed payload missing a field both return false by different routes. This is the shape the contract asks for, not an exception to it.",
    ),
    // RETIRED (bd-n950f): NSF-CURATE-CERTIFICATE-BUILDER bd-sos5.4 remediated
    // RETIRED (bd-n950f): NSF-MODELS-DECISION-BUILDER    bd-sos5.4 remediated
    // RETIRED (bd-lnxfe): NSF-MODELS-MUTATION-JSON       bd-sos5.3 remediated
    // RETIRED (bd-n950f): NSF-MODELS-PROGRESS-BUILDER    bd-sos5.4 remediated
    // RETIRED (bd-n950f): NSF-CORE-BACKUP-IMPORT         bd-sos5.4 remediated
    // RETIRED (bd-n950f): NSF-CORE-CLAIMS-INPUT          bd-sos5.4 remediated
    // RETIRED (bd-epvc1): NSF-CORE-HANDOFF-JSON          bd-sos5.3 closed
    // RETIRED (bd-epvc1): NSF-CORE-LAB-JSON              bd-sos5.3 closed
    allowed(
        "NSF-CORE-LEGACY-SKIP-DIR",
        "src/core/legacy_import.rs",
        "fn should_skip_directory",
        "A path without a UTF-8 file name cannot match a skipped legacy directory name.",
    ),
    // RETIRED (bd-n950f): NSF-CORE-OUTCOME-WORKSPACE     bd-sos5.4 remediated
    // RETIRED (bd-epvc1): NSF-CORE-PREFLIGHT-JSON   bd-sos5.3   closed
    // RETIRED (bd-epvc1): NSF-CORE-PROCEDURE-JSON   bd-sos5.3   closed
    allowed(
        "NSF-CASS-IMPORT-OPTIONAL-FIELDS",
        "src/cass/import.rs",
        "unwrap_or_default()",
        "CASS importer defaults here are parser policy for empty spans, unknown line types, optional counts, or fallback content hashes; malformed required JSON still errors.",
    ),
    // RETIRED (edbfa30bf): NSF-CLI-WORKSPACE-CWD — std::env::current_dir().unwrap_or_default() removed when binding commands to one physical workspace root.
    allowed(
        "NSF-CLI-EVAL-NO-EXPECTATIONS",
        "src/cli/mod.rs",
        "query_expectations.is_empty()",
        "An eval fixture with no expected query matches has no retrieval queries to run; index and search failures still propagate once queries exist.",
    ),
    allowed(
        "NSF-CLI-EVAL-FIRST-FAILURE-NO-QUERY",
        "src/cli/mod.rs",
        "\"expectedIds\": query.map",
        "Eval first-failure output uses empty ID arrays only when no failing per-query metric exists; fixture status and reason codes still report the failure.",
    ),
    allowed(
        "NSF-CLI-RESPONSE-FIELD-COUNT",
        "src/cli/mod.rs",
        "map(count_json_object_fields)",
        "A response without a data object has zero selectable data fields for field-selector telemetry.",
    ),
    allowed(
        "NSF-CLI-PACK-DEFAULT-PROFILES",
        "src/cli/mod.rs",
        "pack_profile: args.pack_profile.unwrap_or_default()",
        "Omitted pack/resource profiles intentionally use the default ContextOutputOptions profile.",
    ),
    allowed(
        "NSF-CLI-CONTEXT-OUTPUT-DEFAULT-PROFILES",
        "src/cli/mod.rs",
        "args.pack_profile.unwrap_or_default()",
        "Omitted context output profile arguments intentionally select default pack/resource output profiles.",
    ),
    allowed(
        "NSF-CLI-PACK-DIFF-OPTIONAL-STRING-ARRAYS",
        "src/cli/mod.rs",
        "strings.sort()",
        "Pack diff redaction-class arrays are optional ledger details; absent arrays mean no classes to compare.",
    ),
    // RETIRED (bd-n950f): NSF-CLI-PACK-DIFF-RANK-DEFAULT bd-sos5.4 remediated
    allowed(
        "NSF-CLI-PACK-REPLAY-SELECTED-ITEMS",
        "src/cli/mod.rs",
        "ledger_core_array(value, \"selectedItems\")",
        "Pack replay with a missing selectedItems ledger array reports an empty replay section while ledger status/degradations remain available.",
    ),
    allowed(
        "NSF-CLI-PACK-REPLAY-OMITTED-ITEMS",
        "src/cli/mod.rs",
        "ledger_core_array(value, \"omittedItems\")",
        "Pack replay with a missing omittedItems ledger array reports no omitted items while ledger status/degradations remain available.",
    ),
    allowed(
        "NSF-CLI-QUERY-PAGINATION-DEFAULT",
        "src/cli/mod.rs",
        "parse_pagination",
        "Missing query-file pagination intentionally means default pagination bounds.",
    ),
    allowed(
        "NSF-CLI-QUERY-GRAPH-SEEDS-DEFAULT",
        "src/cli/mod.rs",
        "let seed_memories = graph",
        "Missing graph seedMemories in ee.query.v1 intentionally means no explicit graph seeds.",
    ),
    allowed(
        "NSF-CLI-QUERY-GRAPH-TRAVERSAL-DEFAULT",
        "src/cli/mod.rs",
        "let traversal = graph",
        "Missing graph traversal intentionally uses the QueryGraphTraversal default after validation handles malformed values.",
    ),
    allowed(
        "NSF-CLI-QUERY-GRAPH-LINK-TYPES-DEFAULT",
        "src/cli/mod.rs",
        "let include_orphans = graph",
        "Missing graph linkTypes intentionally means no relation filter after validation handles malformed values.",
    ),
    allowed(
        "NSF-CLI-REHEARSE-NO-COMMANDS",
        "src/cli/mod.rs",
        "(None, None) => return Ok(Vec::new())",
        "Omitting both rehearsal command sources intentionally plans no commands; unreadable files and malformed JSON still return DomainError.",
    ),
    allowed(
        "NSF-CLI-MAINTENANCE-NO-HISTORY",
        "src/cli/mod.rs",
        "if !path.exists()",
        "A missing maintenance history JSONL file means no recorded jobs yet; read and parse errors on an existing file still fail.",
    ),
    allowed(
        "NSF-CLI-QUERY-FILTERS",
        "src/cli/mod.rs",
        "parse_filters",
        "Missing query filters are an explicit empty-filter case; malformed recognized fields are validated separately.",
    ),
    allowed(
        "NSF-CORE-BUDGET-SATURATION",
        "src/core/budget.rs",
        "unwrap_or_default()",
        "Budget clock math intentionally saturates reversed or expired durations to zero and documents that behavior.",
    ),
    allowed(
        "NSF-CORE-CAUSAL-OPTIONAL-FILTERS",
        "src/core/causal.rs",
        "unwrap_or_default()",
        "Optional memory IDs are query filters and do not represent parsed storage failure.",
    ),
    allowed(
        "NSF-CORE-CONTEXT-TAGS",
        "src/core/context.rs",
        "tags_map.get",
        "A memory with no tag rows has an explicit empty tag set.",
    ),
    allowed(
        "NSF-CORE-CURATE-PROPOSED-CONTENT-TAGS",
        "src/core/curate.rs",
        "stored.proposed_content.as_deref().unwrap_or_default()",
        "A curation candidate without proposed content can still derive tags from its reason and cluster membership.",
    ),
    allowed(
        "NSF-CORE-CLAIMS-NO-EVIDENCE",
        "src/core/claims.rs",
        "let Some(raw_evidence) = raw_evidence else",
        "Claims without an evidence field deliberately have an empty evidence list; malformed evidence entries still return ClaimParseError.",
    ),
    allowed(
        "NSF-CORE-CLAIMS-NULL-EVIDENCE",
        "src/core/claims.rs",
        "YamlValue::Null => Ok(Vec::new())",
        "A YAML null evidence field is treated as explicitly empty evidence, while non-null malformed evidence is rejected.",
    ),
    allowed(
        "NSF-CORE-DOCTOR-OPTIONAL-REPAIR",
        "src/core/doctor.rs",
        "check.repair.unwrap_or_default()",
        "Doctor command text may be absent; the surrounding check still carries severity and message.",
    ),
    allowed(
        "NSF-CORE-ECONOMY-BASELINE",
        "src/core/economy.rs",
        "unwrap_or_default()",
        "No matching baseline scenario means there are no baseline artifact scores to compare.",
    ),
    allowed(
        "NSF-CORE-HANDOFF-EVIDENCE-LINKS",
        "src/core/handoff.rs",
        "get(\"kind\")",
        "Malformed optional task-frame evidence links are skipped rather than emitted as empty links.",
    ),
    allowed(
        "NSF-CORE-HANDOFF-EVIDENCE-LINK-IDS",
        "src/core/handoff.rs",
        "get(\"id\")",
        "Malformed optional task-frame evidence links are skipped rather than emitted as empty links.",
    ),
    // RETIRED (bd-n950f): NSF-CORE-HANDOFF-STALE-ADDED-DEFAULT   bd-sos5.4 remediated
    // RETIRED (bd-n950f): NSF-CORE-HANDOFF-STALE-EXPIRED-DEFAULT bd-sos5.4 remediated
    // RETIRED (bd-n950f): NSF-CORE-HANDOFF-STALE-DRIFT-DEFAULT   bd-sos5.4 remediated
    // RETIRED (bd-n950f): NSF-CORE-HANDOFF-STALE-REVISED-DEFAULT bd-sos5.4 remediated
    allowed(
        "NSF-CORE-INDEX-HUMAN-DIMENSION",
        "src/core/index.rs",
        "quality_dimension.unwrap_or_default()",
        "Quality embedder dimension is optional human display text and is gated by quality model presence.",
    ),
    allowed(
        "NSF-CORE-INDEX-VACUUM-NO-PARENT",
        "src/core/index.rs",
        "return Ok(Vec::new());",
        "If the index parent directory does not exist, there are no stale index directories to vacuum.",
    ),
    allowed(
        "NSF-CORE-INIT-CWD",
        "src/core/init.rs",
        "std::env::current_dir",
        "Relative init paths retain the existing workspace fallback and still render the selected path.",
    ),
    allowed(
        "NSF-CORE-INSTALL-OPTIONALS",
        "src/core/install.rs",
        "unwrap_or_default()",
        "Installer planning treats missing artifacts and PATH as empty collections without reporting a successful install.",
    ),
    allowed(
        "NSF-CORE-JSONL-IMPORT-TAGS",
        "src/core/jsonl_import.rs",
        "tags_by_memory",
        "Imported memories without tag records have an explicit empty tag set.",
    ),
    // SHADOWED-PAIR RE-AIM (bd-epvc1). These two guards sit 3 lines apart, so
    // the +/-4 window of the SECOND finding reaches back over the FIRST rule's
    // anchor line, and first-match-wins handed BOTH sites to ...-DISABLED --
    // which then told a reader that line 5565 returns empty because auto-linking
    // is off, when at 5565 it is on and the workflow id is absent. The shadowed
    // rule was never wrong; it was unreachable.
    //
    // The repair is never to loosen either reason. It is to anchor each rule on
    // a line the OTHER finding's window cannot see: backward for the earlier of
    // an adjacent pair, forward for the later. Six rules in this inventory had
    // this exact shape; the ledger header states the general form and the one
    // case (an evenly spaced triple) where a single-line anchor cannot exist.
    allowed(
        "NSF-CORE-MEMORY-AUTO-LINK-DISABLED",
        "src/core/memory.rs",
        ") -> Result<Vec<RememberAutoLink>, DomainError> {\nif !enabled {",
        "Disabled remember auto-linking intentionally creates no links before any repository query is attempted.",
    ),
    allowed(
        "NSF-CORE-MEMORY-AUTO-LINK-NO-WORKFLOW",
        "src/core/memory.rs",
        "let candidates = connection\n.list_recent_workflow_memories(",
        "Remember auto-linking without a workflow ID has no workflow neighborhood to query; repository errors after a workflow is present still propagate.",
    ),
    allowed(
        "NSF-CORE-MEMORY-SUGGEST-LINKS-NO-TAGS",
        "src/core/memory.rs",
        "if tags.is_empty()",
        "Tag-based link suggestions require at least one tag; missing tags are an explicit no-input case.",
    ),
    allowed(
        "NSF-CORE-MEMORY-SUGGEST-LINKS-NO-MATCHES",
        "src/core/memory.rs",
        "if matches.is_empty()",
        "A successful tag lookup with no candidate memories is an explicit empty suggestion set; lookup failures still return DomainError.",
    ),
    allowed(
        "NSF-CORE-LAB-OPTIONAL-FIELDS",
        "src/core/lab.rs",
        "as_deref().unwrap_or_default()",
        "Lab hash input includes optional intervention fields as empty components while retaining the surrounding structured record.",
    ),
    allowed(
        "NSF-CORE-LEARN-CWD",
        "src/core/learn.rs",
        "current_dir().unwrap_or_default()",
        "Learning path resolution keeps the existing relative path fallback and does not manufacture learned evidence.",
    ),
    allowed(
        "NSF-CORE-LEARN-CLUSTER-NO-TAGS",
        "src/core/learn.rs",
        "snapshot\n.memory_tags",
        "Learn-cluster embedding text represents untagged memories with an empty tags line.",
    ),
    allowed(
        "NSF-CORE-LEGACY-NONUTF8-FILENAME",
        "src/core/legacy_import.rs",
        "name.starts_with(\"._\")",
        "A non-UTF-8 legacy filename cannot match macOS metadata filenames and is still sorted by the path wire string.",
    ),
    // RETIRED (bd-lnxfe): NSF-CORE-MEMORY-LINE-SPAN  bd-sos5.7   remediated
    allowed(
        "NSF-CORE-MEMORY-SECRET-ALLOWLISTS",
        "src/core/memory.rs",
        "allow_phrases: config",
        "Missing secret-detector allowlist arrays intentionally mean no configured bypass phrases or regexes.",
    ),
    // RETIRED by bd-epvc1: NSF-CORE-MEMORY-SECRET-ALLOWREGEX owned zero findings,
    // shadowed by NSF-CORE-MEMORY-SECRET-ALLOWLISTS one line above it. Unlike the
    // other five shadowed rules this one is genuinely REDUNDANT rather than
    // mis-anchored: the absorbing reason is already plural -- "no configured
    // bypass phrases or regexes" -- so it states the correct verdict for
    // `allow_regex: config.allow_regex.unwrap_or_default()` as well as for the
    // phrases line, and both sit in one struct literal whose loader error is
    // raised by `merged_workspace_config(...).map_err(...)?` above them. Splitting
    // them back apart would add a rule that says nothing the resident one does
    // not already say at that site.
    allowed(
        "NSF-CORE-MEMORY-SCOPE-TEAM-MEMBERS",
        "src/core/memory_scope.rs",
        "team_members\n.unwrap_or_default()",
        "Team scope loads durable team_members rows only; missing config cannot mint nicknames.",
    ),
    allowed(
        "NSF-CORE-MEMORY-SCOPE-AGENT-URI",
        "src/core/memory_scope.rs",
        ".split(['/', '#', '?'])",
        "An agent provenance URI with no name segment is normalized away rather than emitted as an empty agent.",
    ),
    allowed(
        "NSF-CORE-PLAN-RAND-ID",
        "src/core/plan.rs",
        "duration_since(SystemTime::UNIX_EPOCH)",
        "Pseudo-random fallback only handles a clock before UNIX_EPOCH and does not feed persisted evidence.",
    ),
    allowed(
        "NSF-CORE-RECORDER-CASS-CLASSIFIER",
        "src/core/recorder.rs",
        "unwrap_or_default()",
        "Recorder CASS line classification maps missing type/role to a conservative message event.",
    ),
    allowed(
        "NSF-CORE-RECORDER-IMPORT-NO-INPUT",
        "src/core/recorder.rs",
        "let Some(input) = options.input_json.as_deref() else",
        "Recorder import with no inline CASS view input is an explicit empty future-connector plan; invalid provided JSON returns recorder_import_invalid_json.",
    ),
    allowed(
        "NSF-CORE-REPRO-MISSING-HASH",
        "src/core/repro.rs",
        "expected_artifacts",
        "A missing expected hash is paired with a failed verification result, not a successful empty hash.",
    ),
    allowed(
        "NSF-CORE-PREFLIGHT-GUARD-NO-RULES",
        "src/core/preflight_guard.rs",
        "let Some(rules_item) = document.get(\"rules\") else",
        "A workspace guard file without a rules table has no rules to enforce; malformed rules tables still return DomainError.",
    ),
    allowed(
        "NSF-CORE-PROCEDURE-NO-STORE",
        "src/core/procedure.rs",
        "let Some(store) = open_procedure_store(workspace)? else",
        "A workspace without a procedure store has no procedures yet; store open errors still propagate through DomainError.",
    ),
    allowed(
        "NSF-CORE-SEARCH-OPTIONAL-DETAIL",
        "src/core/search.rs",
        "last_check_error",
        "Absent index-check detail appends no extra sentence while preserving the high-severity corruption signal.",
    ),
    allowed(
        "NSF-CORE-SEARCH-NO-RELEVANT-TOP-SCORE",
        "src/core/search.rs",
        "let top_note = top_score",
        "A no-relevant-results degradation may omit the optional top-score sentence while keeping the main degradation.",
    ),
    allowed(
        "NSF-CORE-SEARCH-HIT-TAGS",
        "src/core/search.rs",
        "metadata_string(metadata, \"tags\")",
        "Search hits without tag metadata are valid untagged memories.",
    ),
    allowed(
        "NSF-CORE-SEARCH-HIT-TOKEN-CONTENT",
        "src/core/search.rs",
        "estimate_tokens_default",
        "Search hit token estimates fall back to already-required content metadata when the analysis content key is absent.",
    ),
    allowed(
        "NSF-CORE-SEARCH-HIT-SECTION",
        "src/core/search.rs",
        "match (level.unwrap_or_default(), kind.unwrap_or_default())",
        "Missing optional search metadata classifies the pack item into the generic artifacts section.",
    ),
    allowed(
        "NSF-CORE-SEARCH-HIT-PROVENANCE",
        "src/core/search.rs",
        "PackProvenance::new(uri",
        "If derived provenance construction rejects the fallback URI, the hit can still be represented without provenance details.",
    ),
    // RETIRED (bd-lnxfe): NSF-CORE-STATUS-AUDIT-ACCESS bd-sos5.7 remediated
    allowed(
        "NSF-CORE-SUPPORT-BUNDLE-PACK-QUERY",
        "src/core/support_bundle.rs",
        "let query = row_text(row, 1).unwrap_or_default()",
        "Support-bundle pack summaries may represent a missing query column as an empty diagnostic field.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-BV-TOP-PICKS",
        "src/core/swarm_brief.rs",
        "\"topPickIds\"",
        "A swarm brief without BV top picks intentionally reports an empty top-pick list.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-RECOMMENDATIONS",
        "src/core/swarm_brief.rs",
        "Swarm brief summary",
        "A swarm brief summary without recommendation IDs intentionally renders no recommendation examples.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-CYCLE-EXAMPLES",
        "src/core/swarm_brief.rs",
        "examples.sort()",
        "A Beads dependency-cycle payload without example cycles intentionally reports an empty examples list.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-BV-PICKS",
        "src/core/swarm_brief.rs",
        "let picks_value = quick_ref",
        "BV robot JSON may omit top_picks while still reporting aggregate counts.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-MAIL-RESERVATIONS",
        "src/core/swarm_brief.rs",
        "let inbox = value",
        "Agent Mail snapshots may omit reservations; missing arrays mean empty sections after JSON parse succeeds.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-MAIL-INBOX",
        "src/core/swarm_brief.rs",
        "let threads = value",
        "Agent Mail snapshots may omit inbox entries; missing arrays mean empty sections after JSON parse succeeds.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-MAIL-THREADS",
        "src/core/swarm_brief.rs",
        "let mut reservations = reservations",
        "Agent Mail snapshots may omit thread entries; missing arrays mean empty sections after JSON parse succeeds.",
    ),
    allowed(
        "NSF-CORE-SWARM-BRIEF-RCH-OPTIONAL-WORKER",
        "src/core/swarm_brief.rs",
        "summarize_rch_topology_blocked_message",
        "An RCH-E327 degradation may omit the selected worker; the topology-blocked code and redacted root summary remain explicit.",
    ),
    allowed(
        "NSF-CORE-PERF-FORENSICS-SOURCE-SCHEMA",
        "src/core/perf_forensics.rs",
        "source_schema: normalized.source_schema.unwrap_or_default()",
        "Perf artifacts treat source schema as optional metadata; missing values do not hide metric ingestion failure.",
    ),
    allowed(
        "NSF-CORE-PERF-FORENSICS-UNIT",
        "src/core/perf_forensics.rs",
        "unit.unwrap_or_default().to_lowercase()",
        "Perf metric unit is optional metadata; missing units simply skip unit-based volatility inference.",
    ),
    allowed(
        "NSF-MODELS-QUERY-MISSING-ARRAY-FILTER",
        "src/models/query.rs",
        "Result<Vec<String>, EqlQueryError>",
        "Missing optional EQL array filters are deliberate empty filter sets; present non-array or empty-string values still return EqlQueryError.",
    ),
    allowed(
        "NSF-MODELS-QUERY-TAG-FILTERS",
        "src/models/query.rs",
        "let require_any = object",
        "Missing tag filter arrays in ee.query.v1 intentionally mean no tag filter.",
    ),
    allowed(
        "NSF-MODELS-QUERY-TAG-REQUIRE-ANY-FILTERS",
        "src/models/query.rs",
        "let exclude = object",
        "Missing tag requireAny arrays in ee.query.v1 intentionally mean no alternate tag filter.",
    ),
    allowed(
        "NSF-MODELS-QUERY-TAG-EXCLUDE-FILTERS",
        "src/models/query.rs",
        "TagFilters {",
        "Missing tag exclude arrays in ee.query.v1 intentionally mean no tag exclusion filter.",
    ),
    allowed(
        "NSF-MODELS-QUERY-TRUST-FILTERS",
        "src/models/query.rs",
        "let require_posture = object",
        "Missing trust excludeClasses in ee.query.v1 intentionally means no trust-class exclusions.",
    ),
    allowed(
        "NSF-MODELS-QUERY-REDACTION-FILTERS",
        "src/models/query.rs",
        "RedactionFilters {",
        "Missing redaction allowCategories in ee.query.v1 intentionally means the default redaction policy.",
    ),
    allowed(
        "NSF-DB-FEEDBACK-SIGNAL",
        "src/db/mod.rs",
        "optional_text(row, 0)?.unwrap_or_default()",
        "Missing feedback signal maps to no positive/negative bucket and does not create a successful signal.",
    ),
    allowed(
        "NSF-DB-LATEST-SCHEMA-EMPTY",
        "src/db/mod.rs",
        "MIGRATIONS\n.last()",
        "A build with no compiled migrations would report schema version zero rather than hiding a database operation failure.",
    ),
    // ----------------------------------------------------------------------
    // bd-amhns 2026-10-11: this was ONE file-scoped rule whose fragment is
    // `return Ok(Vec::new());` and whose reason speaks only about the pack
    // ledger. In a 36,000-line file that fragment reached SEVEN sites in seven
    // unrelated functions -- corroboration review, two anchor-index lookups,
    // error-repair targets, simhash candidates, and memory links -- so six
    // empty-Ok returns nobody had reviewed were being justified by a sentence
    // about degraded pack JSON, and any FUTURE empty-Ok return anywhere in the
    // DB layer would have inherited that justification automatically.
    //
    // The match-count ledger is what caught it (owned 7, declared 5), which is
    // the ledger working as designed rather than a surprise. Even so, splitting
    // into function-scoped rules is the better shape: each blast radius is now
    // something a reviewer can see, per this file's own guidance on allowed_in.
    //
    // All seven are the SAME class and all are benign for the same structural
    // reason: each is an ARGUMENT PRECONDITION checked before any database
    // access, so there is no query, no error, and nothing to mask. They are
    // kept as seven entries rather than one because the reach is the hazard.
    // ----------------------------------------------------------------------
    allowed_in(
        "NSF-DB-PACK-LEDGER-NO-DEGRADATIONS",
        "src/db/mod.rs",
        "pack_ledger_degradations",
        "return Ok(Vec::new());",
        "A pack ledger with no degraded JSON has an explicit empty degradation list. Scope narrowed from the whole file to this function by bd-amhns; the reason was always about this function alone.",
    ),
    allowed_in(
        "NSF-DB-CORROBORATION-REVIEW-ZERO-LIMITS",
        "src/db/mod.rs",
        "review_corroboration_sessions",
        "return Ok(Vec::new());",
        "Zero is an explicit request for nothing: the guard fires when sessions, spans_per_session, or total_bytes is 0, before any row is screened. Checked on caller-supplied limits, so no read has happened and no failure can hide here.",
    ),
    allowed_in(
        "NSF-DB-ANCHOR-PATH-EMPTY-FILTER",
        "src/db/mod.rs",
        "query_anchor_index_path_candidates",
        "return Ok(Vec::new());",
        "An explicitly supplied EMPTY path filter matches nothing, and that is distinct from supplying no filter at all -- the guard sits inside `if let Some(paths)`, so `None` means \"no path restriction\" and takes the unrestricted branch while `Some([])` means \"restrict to none of them\". Collapsing those two would be the bug; keeping them apart is why this returns empty rather than everything. No query has run at this point.",
    ),
    allowed_in(
        "NSF-DB-ANCHOR-SYMBOL-EMPTY-FILTER",
        "src/db/mod.rs",
        "query_anchor_index_symbol_candidates",
        "return Ok(Vec::new());",
        "An empty symbol list is an empty SQL IN-list, which matches nothing by definition. Guarded before the placeholder list is built, so this also prevents emitting `IN ()`, which is a syntax error rather than a silent fallback.",
    ),
    allowed_in(
        "NSF-DB-ERROR-REPAIR-TARGETS-ZERO-LIMIT",
        "src/db/mod.rs",
        "list_helpful_error_repair_target_ids",
        "return Ok(Vec::new());",
        "limit == 0 is a request for no rows, answered before the query. The function's doc comment above it is about preserving malformed target bytes exactly, a separate concern that this guard does not touch.",
    ),
    allowed_in(
        "NSF-DB-SIMHASH-CANDIDATES-ZERO-LIMIT",
        "src/db/mod.rs",
        "list_memory_simhash_candidates",
        "return Ok(Vec::new());",
        "limit == 0 is a request for no candidates, answered before any Hamming-radius scan. The radius itself is NOT short-circuited here -- a zero radius still runs the query and can legitimately match exact duplicates -- so this guard cannot swallow a real radius search.",
    ),
    allowed_in(
        "NSF-DB-MEMORY-LINKS-EMPTY-IDS",
        "src/db/mod.rs",
        "list_memory_links_for_memories",
        "return Ok(Vec::new());",
        "No memory ids means no incident links, as an empty IN-list. Same structural reason as the anchor-index guards: checked on the argument before the query is built, so it also avoids emitting `IN ()`.",
    ),
    allowed(
        "NSF-DB-PACK-LEDGER-DEGRADATION-ARRAY",
        "src/db/mod.rs",
        "pack_ledger_core_array(ledger, \"degraded\")",
        "A parsed pack ledger without a degraded array has no ledger-local degradations.",
    ),
    allowed(
        "NSF-DB-PACK-LEDGER-DEGRADATION-SORT",
        "src/db/mod.rs",
        "let severity = value",
        "Missing degradation sort-key fields are used only to produce a deterministic order for malformed diagnostic values.",
    ),
    allowed(
        "NSF-DB-PACK-LEDGER-DEGRADATION-MESSAGE-SORT",
        "src/db/mod.rs",
        "let message = value",
        "Missing degradation messages are used only to produce a deterministic order for malformed diagnostic values.",
    ),
    allowed(
        "NSF-GRAPH-PPR-NO-NEIGHBORS",
        "src/graph/ppr.rs",
        "edges.sort_unstable_by_key",
        "A graph node with no outgoing neighbors intentionally contributes an empty normalized edge list.",
    ),
    allowed(
        "NSF-GRAPH-PACK-DNA-NO-PPR-SEEDS",
        "src/graph/pack_dna.rs",
        "query_seed_weights.is_empty() || limit == 0",
        "Pack DNA PPR neighbors are explicitly empty when there are no valid query seeds or the caller requested a zero-neighbor limit.",
    ),
    allowed(
        "NSF-GRAPH-CAUSAL-CLOSURE-NO-SUCCESSORS",
        "src/graph/causal.rs",
        "closure\n.successors(failure_id)\n.unwrap_or_default()",
        "RETIRED TO ZERO 2026-10-11, not deleted, so the reasoning stays on the record. The site this rule was written for no longer exists: `closure.successors(..)` occurs ZERO times in this file after 543601123 scoped causal analysis to the reachable subgraph, and the only remaining `closure` mentions are a comment and a test. The surviving failure-node check collapsed onto `graph.successors(failure_id)` at causal_degradations, which NSF-CAUSAL-FAILURE-SUCCESSORS already owns with the same argument -- so repairing this fragment would create two rules for one site. Original reason, still true of that site: a failure node with no transitive causal successors intentionally has an empty ancestor list.",
    ),
    allowed_in(
        "NSF-GRAPH-CAUSAL-TERMINAL-NO-SUCCESSORS",
        "src/graph/causal.rs",
        // Key repair 2026-10-11 (bd-amhns). 543601123 collapsed the three-line
        // builder into one line and renamed the binding, so the old multi-line
        // fragment `graph\n.successors(&ancestor.memory_id)\n..` matches
        // nothing. Scoped to the function as well, because file scope is what
        // let the sibling BFS rule absorb unrelated sites below.
        "terminal_ancestors",
        ".filter(|ancestor| graph.successors(ancestor).unwrap_or_default().is_empty())",
        "A reachable ancestor with no outgoing causal successors is intentionally treated as terminal. The empty successor list is READ here, not returned: it is the predicate's own definition of terminal, so an absent adjacency entry and a genuinely childless node are the same fact for this filter.",
    ),
    allowed_in(
        "NSF-GRAPH-CAUSAL-NO-NODE-ATTRS",
        "src/graph/causal.rs",
        // File-scoped until 2026-11-26. bd-amhns relied on the `(node)`
        // spelling to pin it here, and 2076869fe broke that: it rewrote
        // reachable_causal_subgraph to copy every node with the same
        // `graph.node_attrs(node)` call, so this rule owned 2 against 1.
        "build_unit_flow_graph",
        "graph.node_attrs(node).cloned().unwrap_or_default()",
        "Causal flow projection permits nodes without optional attributes while adding required demand metadata explicitly.",
    ),
    allowed_in(
        "NSF-GRAPH-CAUSAL-BFS-NO-SUCCESSORS",
        "src/graph/causal.rs",
        // bd-amhns: this rule was FILE-scoped and owned 3 findings against a
        // declared 1, because 543601123 added an identical
        // `graph.successors(&current).unwrap_or_default()` line to
        // reachable_causal_subgraph and the +/-4 window around the node-attrs
        // copy above it reaches that line too. Measured both before deciding.
        // Adding the function scope is the fix: the absorbed sites belong to a
        // different operation and are justified separately below, rather than
        // being swept under a reason written about shortest-path traversal.
        // Owns 0 since 2076869fe: shortest_path_lengths now calls fnx's
        // single_source_shortest_path_length_directed and has no successor
        // walk of its own. Retired to zero in the counts ledger.
        "shortest_path_lengths",
        "graph.successors(&current).unwrap_or_default()",
        "Causal shortest-path traversal uses an empty successor list as the explicit leaf-node case.",
    ),
    allowed_in(
        "NSF-GRAPH-CAUSAL-SCOPED-SUBGRAPH-COPY",
        "src/graph/causal.rs",
        "reachable_causal_subgraph",
        "graph.node_attrs(",
        "Added by bd-amhns for the reachable-subgraph copy introduced in 543601123. Since 2076869fe the copy adds every reachable node, in distance order, with `graph.node_attrs(node).cloned().unwrap_or_default()`; the successor walk that follows is NSF-GRAPH-CAUSAL-SCOPED-SUBGRAPH-SUCCESSORS. The copy reproduces what the source graph holds, so an absent entry means the graph has no attributes for that node, and there is no read to fail. Node existence is not assumed: `if !graph.has_node(source)` returns the empty scoped graph before any of this, and every copied node comes from the reachability map of that graph.",
    ),
    allowed_in(
        "NSF-GRAPH-CAUSAL-SCOPED-SUBGRAPH-SUCCESSORS",
        "src/graph/causal.rs",
        // Split from SCOPED-SUBGRAPH-COPY on 2026-11-26: 2076869fe moved this
        // line out of every node_attrs line's +/-4 window, so it went
        // unclassified.
        "reachable_causal_subgraph",
        "graph.successors(current).unwrap_or_default()",
        "The successor walk of the reachable-subgraph copy. Every `current` comes from the reachability map of the same graph, so it is a known node, and an empty successor list means it has no outgoing causal edge. The edges that ARE copied fail loudly: a successor without edge attributes returns GraphError::GraphEngine (\"missing edge attributes\") rather than being skipped.",
    ),
    allowed_in(
        "NSF-GRAPH-CAUSAL-SEED-WALK-SUCCESSORS",
        "src/graph/causal_seed_walk.rs",
        "nearest_ancestors",
        "walk(source, limit, |id| graph.successors(id).unwrap_or_default())",
        "New file, added by efcce6a12 for bounded nearest-ancestor pre-warming; classified by bd-amhns. The empty successor list is the traversal's leaf case, identical in kind to NSF-GRAPH-CAUSAL-BFS-NO-SUCCESSORS, and it is supplied as a CLOSURE to walk rather than returned, so an absent adjacency entry simply ends that branch. The two cases that are NOT this one are refused explicitly on the line above: `if limit == 0 || !graph.has_node(source) { return Vec::new(); }`, so an unknown source node and a zero budget are separated from a known node with no parents. The sibling site at :177 is inside the `#[cfg(test)]` module opened at :72 and is correctly out of this gate's scope.",
    ),
    allowed(
        "NSF-OUTPUT-FIELD-SELECTOR-COMMAND",
        "src/output/mod.rs",
        "requested_fields_for_selector(command, selector)",
        "A response without a command name cannot match command-specific field selectors and is returned unchanged.",
    ),
    allowed(
        "NSF-PACK-COORDINATION-SCHEMA",
        "src/pack/mod.rs",
        "coordination_string_field(value, &[\"schema\"])",
        "A coordination snapshot without an explicit schema is treated as the current schema after the required sources array is validated.",
    ),
    allowed(
        "NSF-PACK-COORDINATION-ENTRIES",
        "src/pack/mod.rs",
        "entries.sort()",
        "A coordination source without entries intentionally contributes an empty entry list.",
    ),
    allowed(
        "NSF-PACK-COORDINATION-DEGRADATIONS",
        "src/pack/mod.rs",
        "coordination_string_field(item, &[\"repair\"])",
        "A coordination snapshot without degradation entries intentionally has no source degradations.",
    ),
    allowed(
        "NSF-CURATE-CLUSTER-DIMENSION",
        "src/curate/cluster_coherence.rs",
        "points\n.first()",
        "Cluster coherence converts an empty or zero-dimensional input into an explicit ClusterCoherenceError.",
    ),
    allowed(
        "NSF-CURATE-CLUSTER-REPRESENTATIVE",
        "src/curate/cluster_coherence.rs",
        "representative_memory_id",
        "Cluster representatives are derived after cluster membership validation and sorting.",
    ),
    allowed(
        "NSF-SERVE-DAEMON-DRY-RUN-ROWS",
        "src/serve.rs",
        "report.dry_run || run_id == \"dry-run\"",
        "A dry-run foreground daemon report intentionally produces no durable daemon job rows.",
    ),
    allowed(
        "NSF-SERVE-DAEMON-MISSING-TABLE",
        "src/serve.rs",
        "if !table_path.exists()",
        "A missing daemon job JSONL table means no daemon jobs have been recorded; existing-table read and parse errors still fail.",
    ),
    allowed(
        "NSF-MODELS-DEMO-OPTIONALS",
        "src/models/demo.rs",
        "unwrap_or_default()",
        "Demo fixtures use empty optional descriptions and values for human demonstration metadata only.",
    ),
    allowed(
        "NSF-POLICY-ENV-PROFILE",
        "src/policy/security_profile.rs",
        "read(EnvVar::SecurityProfile)",
        "Absent or invalid environment profile intentionally falls back to the default security profile.",
    ),
    allowed(
        "NSF-STEWARD-RESOURCE-SUMMARY",
        "src/steward/mod.rs",
        "consumption",
        "No recorded consumption for a budgeted resource means zero consumed, not hidden failed I/O.",
    ),
    // ---- bd-3gk66 batch 1: top-file census classification (2026-06-11) ----
    allowed(
        "NSF-INSIGHTS-GRAPH-DATA-ABSENT",
        "src/cli/insights/mod.rs",
        "let Some(data) = load_workspace_insights_graph_data(workspace, database_path)? else",
        "Absent workspace insights graph data is the documented absence protocol for section loaders; storage failures still propagate through the ? operator.",
    ),
    // SHADOWED-TRIPLE RE-AIM (bd-epvc1), the largest instance of the pattern
    // described above NSF-CORE-MEMORY-AUTO-LINK-DISABLED. Six insight loaders
    // open with the same three-guard preamble (no workspace / no database / no
    // workspace id), each guard 3 lines after the last, so every rule absorbed
    // the guard BELOW its own: ...-NO-WORKSPACE owned 15 sites including the six
    // database guards, ...-NO-DATABASE owned the six workspace-id guards, and
    // ...-NO-WORKSPACE-ID owned nothing. Twelve sites carried a reason that
    // contradicted them -- at a database guard the workspace is present, at a
    // workspace-id guard the database is already open.
    //
    // The anchors below are chosen against the OTHER TWO windows, not merely
    // against the line they describe: NO-WORKSPACE reaches back to the signature
    // (which only the first guard's window contains) and the other two carry the
    // `};` that closes the preceding guard (which the following guard's window
    // cannot reach). The middle guard of an evenly spaced triple has NO line of
    // its own -- every line of its window is shared with a neighbour -- so the
    // two-line form is what makes it addressable at all.
    allowed(
        "NSF-INSIGHTS-NO-WORKSPACE",
        "src/cli/insights/mod.rs",
        "workspace: Option<&Path>,\ndatabase_path: Option<&Path>,",
        "An omitted workspace argument yields empty insight sections by documented CLI contract; it is input absence, not a converted failure.",
    ),
    allowed(
        "NSF-INSIGHTS-NO-DATABASE",
        "src/cli/insights/mod.rs",
        "};\nlet Some(connection) = open_insights_database(Some(workspace), database_path)? else {",
        "A workspace without an openable insights database returns None by design while real open errors propagate through the ? operator.",
    ),
    allowed(
        "NSF-INSIGHTS-NO-WORKSPACE-ID",
        "src/cli/insights/mod.rs",
        "};\nlet Some(workspace_id) = insights_workspace_id(&connection, workspace)? else {",
        "An unregistered workspace resolves no workspace id and yields empty sections by design; lookup errors still propagate through the ? operator.",
    ),
    allowed(
        "NSF-INSIGHTS-NO-RUST-PATHS",
        "src/cli/insights/mod.rs",
        "if rust_paths.is_empty()",
        "A project without Rust source files has no symbol surface for blind-spot analysis; empty findings are the true result.",
    ),
    allowed(
        "NSF-INSIGHTS-OPTIONAL-GRAPH-MEMORIES",
        "src/cli/insights/mod.rs",
        ".map(|data| data.memories)",
        "Optional graph data maps to an empty memory list only when the documented absence protocol already returned None; failures propagate earlier.",
    ),
    allowed(
        "NSF-INSIGHTS-NO-LINKS",
        "src/cli/insights/mod.rs",
        "if links.is_empty()",
        "A memory graph with no edges has no proximity hotspots to rank; the empty list is the true analytical result.",
    ),
    allowed(
        "NSF-INSIGHTS-GOMORY-HU-MIN-NODES",
        "src/cli/insights/mod.rs",
        "if graph.node_count() < 2",
        "Gomory-Hu proximity needs at least two nodes; smaller graphs truly have no hotspot pairs.",
    ),
    allowed(
        "NSF-INSIGHTS-BRIDGE-MIN-NODES",
        "src/cli/insights/mod.rs",
        "if graph.node_count() < 3",
        "Articulation-point bridge analysis needs at least three nodes; smaller graphs truly have no bridges.",
    ),
    allowed(
        "NSF-INSIGHTS-NO-CONTRADICTIONS",
        "src/cli/insights/mod.rs",
        "if contradiction_links.is_empty()",
        "A graph without contradiction-marked edges has no contradiction clusters; the empty list is the true result.",
    ),
    allowed(
        "NSF-INSIGHTS-GAPS-EMPTY-GRAPH",
        "src/cli/insights/mod.rs",
        "if data.memories.is_empty() && data.links.is_empty()",
        "An empty knowledge graph has no gaps to surface; the empty list is the true result.",
    ),
    allowed(
        "NSF-INSIGHTS-BRIDGE-SPAN-COUNT",
        "src/cli/insights/mod.rs",
        "let evidence_span_count = incident_evidence",
        "A bridge memory missing from the evidence-span count map truly has zero counted spans; the map was built from the same loaded data.",
    ),
    allowed(
        "NSF-INSIGHTS-TOP-EMPTY-GRAPH",
        "src/cli/insights/mod.rs",
        "if data.memories.is_empty() || data.links.is_empty()",
        "Top-memory ranking over an empty memory or link set has nothing to rank; the empty list is the true result.",
    ),
    allowed(
        "NSF-INSIGHTS-NO-PAGERANK",
        "src/cli/insights/mod.rs",
        "if pagerank_scores.is_empty()",
        "PageRank over an empty projection yields no scores, so there are no top memories to report.",
    ),
    allowed(
        "NSF-INSIGHTS-TOP-LINK-COUNTS",
        "src/cli/insights/mod.rs",
        "let counts = link_counts",
        "A memory absent from the link-count map truly has zero links; the map was built from the same loaded link set.",
    ),
    // SHADOWED-PAIR RE-AIM (bd-epvc1). Adjacent lines of one struct literal, so
    // the two windows differ by exactly one line at each end and the anchors have
    // to be those end lines. Function-scoped because the surviving anchors --
    // `ids.into_iter()` and `.collect()` -- are ordinary iterator plumbing that
    // would match far more of this file than the two sites they are aimed at.
    allowed_in(
        "NSF-INSIGHTS-INCOMING-COUNT",
        "src/cli/insights/mod.rs",
        "top_memory_link_counts",
        "ids.into_iter()\n.map(|memory_id| {",
        "A memory with no entry in the incoming-link map truly has zero incoming links.",
    ),
    allowed_in(
        "NSF-INSIGHTS-OUTGOING-COUNT",
        "src/cli/insights/mod.rs",
        "top_memory_link_counts",
        "})\n.collect()",
        "A memory with no entry in the outgoing-link map truly has zero outgoing links.",
    ),
    allowed(
        "NSF-INSIGHTS-EMPTY-PROJECTION",
        "src/cli/insights/mod.rs",
        "if graph.node_count() == 0",
        "An empty graph projection has no items to report for load-bearing or revision-frontier sections; the empty list is the true result.",
    ),
    allowed(
        "NSF-INSIGHTS-FRONTIER-SUCCESSORS",
        "src/cli/insights/mod.rs",
        ".successors(&item.memory_id)",
        "A revision-frontier node without outgoing edges truly has no successors; graph construction failures propagate earlier.",
    ),
    allowed(
        "NSF-INSIGHTS-FRONTIER-PREDECESSORS",
        "src/cli/insights/mod.rs",
        ".predecessors(&item.memory_id)",
        "A revision-frontier node without incoming edges truly has no predecessors; graph construction failures propagate earlier.",
    ),
    allowed(
        "NSF-CLI-DEGRADED-REPAIR-TEXT",
        "src/cli/mod.rs",
        "entry.repair.as_deref().unwrap_or_default()",
        "Degradation repair hints are optional; human-facing rendering of an absent hint as empty text loses no machine-facing signal.",
    ),
    allowed(
        "NSF-CLI-RECORDER-RUN-ID-NAME",
        "src/cli/mod.rs",
        "if run_id.is_empty()",
        "A recorder run directory without a UTF-8 file name produces an empty run id that the immediate is_empty guard skips explicitly.",
    ),
    allowed(
        "NSF-CLI-DEGRADED-CODE-DEDUP",
        "src/cli/mod.rs",
        "fn push_json_degraded_unique",
        "Degraded-entry dedup keys on the code string; a non-string code becomes an empty key for deduplication only and the entry itself is preserved.",
    ),
    allowed(
        "NSF-CLI-INCIDENT-STRING-ARRAYS",
        "src/cli/mod.rs",
        "fn incident_string_array_or_empty",
        "Incident rendering treats absent optional string arrays as empty lists; the incident payload itself still renders its status and codes.",
    ),
    allowed(
        "NSF-CLI-PACK-PROFILE-LENS-DEFAULT",
        "src/cli/mod.rs",
        "args.pack_profile.or(lens_pack_profile).unwrap_or_default()",
        "Omitted pack output profile flags intentionally fall back through the lens overlay to the documented default profile.",
    ),
    allowed(
        "NSF-CLI-RESOURCE-PROFILE-LENS-DEFAULT",
        "src/cli/mod.rs",
        ".or(lens_resource_profile)",
        "Omitted resource profile flags intentionally fall back through the lens overlay to the documented default profile.",
    ),
    allowed(
        "NSF-CLI-RENDERED-MARKDOWN-OPTIONAL",
        "src/cli/mod.rs",
        "report.rendered_markdown.clone().unwrap_or_default()",
        "Rendered markdown is an optional report field for human display; structured report data remains the machine-facing surface.",
    ),
    allowed(
        "NSF-CLI-OPTIONAL-INPUT-PATH-EMPTY",
        "src/cli/mod.rs",
        "let Some(path) = path else",
        "An omitted optional input path yields an empty record list by documented behavior; read or parse failures on a provided path still error.",
    ),
    allowed(
        "NSF-CLI-BROKER-NO-SOURCES",
        "src/cli/mod.rs",
        "fn verification_broker_source_label",
        "Verification broker readers return empty evidence only when both optional source paths are omitted; provided sources still surface their failures.",
    ),
    allowed(
        "NSF-CLI-EE-ERROR-CODE-OPTIONAL",
        "src/cli/mod.rs",
        "from_ee_error(code.unwrap_or_default(), message)",
        "An absent ee error code normalizes to a code-less canonical diagnostic; the message and source are preserved.",
    ),
    allowed(
        "NSF-CLI-ENVELOPE-DEGRADED-ARRAY",
        "src/cli/mod.rs",
        ".get(\"degraded\")",
        "Response envelopes without a degraded array truly carry no degradations; the consumer-side default keeps the envelope contract stable.",
    ),
    allowed(
        "NSF-CLI-DEGRADED-TABLE-REPAIR",
        "src/cli/mod.rs",
        "entry[\"repair\"].as_str().unwrap_or_default()",
        "Degradation repair text is optional in human-facing degraded tables; machine consumers read the structured envelope instead.",
    ),
    allowed(
        "NSF-CLI-DEGRADED-LIST-REPAIR-CLONE",
        "src/cli/mod.rs",
        "entry.repair.clone().unwrap_or_default()",
        "Degradation repair hints are optional when flattening entries for the human-facing degraded table; the structured envelope keeps the full entry.",
    ),
    allowed(
        "NSF-CLI-VERIFIER-EVIDENCE-OPTIONAL",
        "src/cli/mod.rs",
        "let Some(path) = &args.verifier_evidence else",
        "An omitted optional verifier-evidence path yields an empty evidence list by documented behavior; reading a provided path still errors loudly.",
    ),
    allowed(
        "NSF-CLI-CLOSEOUT-RUNS-OPTIONAL",
        "src/cli/mod.rs",
        "verification_run_records_from_j1_jsonl(&input)",
        "Verification closeout run records are empty only when no run JSONL input was provided; a provided input still surfaces parse failures.",
    ),
    allowed(
        "NSF-CLI-SERVE-STARTUP-DEGRADED",
        "src/cli/mod.rs",
        ".pointer(\"/startup/degraded\")",
        "Serve listener metadata without a startup degraded array truly carries no startup degradations; the envelope keeps an explicit empty array.",
    ),
    allowed(
        "NSF-CLI-MAINTENANCE-DEGRADED-REPAIR",
        "src/cli/mod.rs",
        "data[\"repair\"].as_str().unwrap_or_default()",
        "Maintenance degraded-table repair text is optional human-facing detail; severity and message fall back to explicit defaults alongside.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-OUTPUT-TAILS",
        "src/core/swarm_brief.rs",
        "evidence.output.stdout_tail.clone().unwrap_or_default()",
        "Source evidence output tails are capped optional captures; an absent tail is reported as empty output for that source, not as source success.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-EPOCH-MS",
        "src/core/swarm_brief.rs",
        "duration.as_millis().try_into().unwrap_or(u64::MAX)",
        "Clock conversion saturates explicitly to u64::MAX and only defaults when the system clock itself fails; brief freshness fields stay advisory.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-BV-TOP-PICKS",
        "src/core/swarm_brief.rs",
        "item.get(\"id\").and_then(Value::as_str)",
        "A BV snapshot without recommendation ids renders an empty top-picks list; BV source health is reported separately in source status.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-OPTIONAL-STRING-ARRAYS",
        "src/core/swarm_brief.rs",
        ".filter_map(Value::as_str)",
        "Summary string arrays (degraded codes, scenario ids, evidence hashes) are optional sections; absent arrays truly mean no entries for that section.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-ARTIFACT-MODIFIED-MS",
        "src/core/swarm_brief.rs",
        "u64::try_from(duration.as_millis()).ok()",
        "Replay artifact modified-time is advisory ordering metadata; unreadable metadata already returned None before this conversion.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-INCIDENT-SCENARIOS",
        "src/core/swarm_brief.rs",
        "incident.get(\"scenarioId\").and_then(Value::as_str)",
        "Incident summaries without scenario ids render an empty list while incident counts and statuses stay explicit.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-MAIL-RESERVATIONS",
        "src/core/swarm_brief.rs",
        ".filter_map(parse_file_reservation)",
        "An Agent Mail snapshot without a reservations array truly has no reservations; snapshot staleness is reported through source freshness.",
    ),
    // SHADOWED-PAIR RE-AIM (bd-epvc1). Two `.map(...).unwrap_or_default()` chains
    // 3 lines apart, so ...-HEALTH-LEVEL absorbed the semanticStatus site and put
    // the wrong field name on it. The health-level anchor now reaches back to the
    // `agent_mail_health_level_class` call that both of its own sites share; the
    // semantic-status anchor is the message string below it, which only the
    // second window reaches.
    allowed(
        "NSF-SWARM-BRIEF-MAIL-HEALTH-LEVEL",
        "src/core/swarm_brief.rs",
        ".and_then(agent_mail_health_level_class);\nlet health_fragment = health_level",
        "Agent Mail health level is optional narrative detail in degradation messages; the degradation entry itself is always emitted.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-MAIL-SEMANTIC-STATUS",
        "src/core/swarm_brief.rs",
        "Agent Mail recovery posture is degraded{health_fragment} (mode={mode}, reason={reason}{semantic_fragment})",
        "Agent Mail semantic status is optional narrative detail in degradation messages; the degradation entry itself is always emitted.",
    ),
    allowed(
        "NSF-SWARM-BRIEF-RCH-WORKERS",
        "src/core/swarm_brief.rs",
        "rch_worker_pressure_observation(index, worker)",
        "RCH telemetry without a workers array yields no per-worker observations; RCH source status still reports availability explicitly.",
    ),
    allowed(
        "NSF-CURATE-PROMOTION-LEVEL-ARROW",
        "src/core/curate.rs",
        "format!(\" -> {level}\")",
        "The optional promotion level renders as an empty arrow suffix in human-facing candidate text; candidate data is unchanged.",
    ),
    allowed(
        "NSF-CURATE-SESSION-SPANS",
        "src/core/curate.rs",
        "spans_by_session.remove(&session.id).unwrap_or_default()",
        "A session with no entry in the span map truly contributed zero evidence spans; the map was built from the same import batch.",
    ),
    allowed(
        "NSF-CURATE-SOURCE-ID-SPLIT",
        "src/core/curate.rs",
        ".split(',')",
        "An absent candidate source id splits to an empty id set for duplicate matching; it cannot mask a stored source id.",
    ),
    allowed(
        "NSF-CURATE-PACKAGE-KEY-TARGET",
        "src/core/curate.rs",
        "candidate.target_memory_id.clone().unwrap_or_default()",
        "Non-derived candidates without a target memory id intentionally key their dedup package on the empty target.",
    ),
    allowed(
        "NSF-CURATE-CANONICAL-KEYS",
        "src/core/curate.rs",
        "canonical_json_key",
        "Canonical dedup keys serialize freshly built JSON values; the keys group candidates for review and never replace stored candidate data.",
    ),
    allowed(
        "NSF-CURATE-DERIVED-OPTIONAL-COLLECTIONS",
        "src/core/curate.rs",
        "CurateShowPlannedDerivedLink",
        "Derived-candidate optional inputs (source refs, attachments) are legitimately empty when the derivation spec omits them.",
    ),
    allowed(
        "NSF-CURATE-TAG-FILTER",
        "src/core/curate.rs",
        "!tag.is_empty()",
        "Filtering empty tag strings from an optional tag list legitimately yields an empty tag set.",
    ),
    allowed(
        "NSF-CURATE-DERIVATION-REFS-KEY",
        "src/core/curate.rs",
        "fn canonical_derivation_memory_spec_key",
        "Canonical dedup keys serialize freshly built JSON payloads for review grouping only; stored candidate data is never replaced.",
    ),
    allowed(
        "NSF-CURATE-PLANNED-ATTACHMENTS",
        "src/core/curate.rs",
        "let planned_attachments = derived",
        "Planned attachment previews are empty when the derived input carries no evidence refs; the application decision stays explicit.",
    ),
    allowed(
        "NSF-CURATE-PLANNED-APPLICATION",
        "src/core/curate.rs",
        "CurateShowPlannedApplication",
        "Planned application previews collect optional derived references that are legitimately empty when the spec omits them.",
    ),
    allowed(
        "NSF-STREAMING-TRAILER-OPTIONAL-SECTIONS",
        "src/output/streaming.rs",
        "optional_object(&pack, \"provenanceFooter\")",
        "Pack stream trailer sections are schema-optional; optional_object/array errors on malformed values still propagate and absence renders as empty sections.",
    ),
    allowed(
        "NSF-STREAMING-ITEM-OPTIONAL-SECTIONS",
        "src/output/streaming.rs",
        "optional_object(item, \"trust\")",
        "Pack stream item metadata sections are schema-optional; optional_object/array errors on malformed values still propagate and absence renders as empty sections.",
    ),
    allowed(
        "NSF-STREAMING-DEGRADED-REPAIR",
        "src/output/streaming.rs",
        "entry.repair.clone().unwrap_or_default()",
        "Degradation repair hints are optional in stream frames; the degradation code and message are always emitted.",
    ),
    allowed(
        "NSF-CONTEXT-WRITE-OVERHEAD-SATURATION",
        "src/core/context.rs",
        ".checked_sub(self.record_write + self.item_writes + self.omission_writes)",
        "Persistence overhead timing saturates to zero on underflow; it is advisory timing telemetry, not pack data.",
    ),
    // RETIRED (4fe0fe5b5): NSF-CONTEXT-MEMORY-TAGS-OPTIONAL — get_memory_tags now propagates storage_error in context_why_not.rs.
    allowed(
        "NSF-CONTEXT-L2-DIRECTORY-OPTIONAL",
        "src/core/context.rs",
        "config.directory.clone()",
        "A missing L2 cache directory configuration intentionally disables the cache path rather than failing pack assembly.",
    ),
    allowed(
        "NSF-CONTEXT-HASH-OPTIONAL-INPUTS",
        "src/core/context.rs",
        "timestamp.to_rfc3339()",
        "Optional as-of timestamps hash as the empty string deterministically; the hash input set is fixed and documented.",
    ),
    allowed(
        "NSF-CONTEXT-HASH-PPR-WEIGHT",
        "src/core/context.rs",
        "weight.to_bits().to_string()",
        "Optional PPR weights hash as the empty string deterministically; absent weights are a valid retrieval configuration.",
    ),
    allowed(
        "NSF-CONTEXT-HASH-SNAPSHOT-PATH",
        "src/core/context.rs",
        "path.to_string_lossy().into_owned()",
        "Optional coordination snapshot paths hash as the empty string deterministically; absent snapshots are a valid configuration.",
    ),
    allowed(
        "NSF-CONTEXT-READ-POOL-DEFAULT",
        "src/core/context.rs",
        "config.storage.read_pool",
        "A workspace without storage configuration uses the documented default read-pool settings; environment overrides still apply afterward.",
    ),
    allowed(
        "NSF-CONTEXT-OMISSIONS-NO-CANDIDATES",
        "src/core/context.rs",
        "if candidates.is_empty()",
        "An empty candidate list has no omissions to evaluate; policy and storage failures still propagate through ContextPackError.",
    ),
    allowed(
        "NSF-CONTEXT-WHY-NOT-TAGS",
        "src/core/context.rs",
        "connection.get_memory_tags(&memory.id).unwrap_or_default()",
        "Why-not explanations treat tags as optional descriptive metadata; the explanation itself is built from the loaded memory record.",
    ),
    allowed(
        "NSF-LAB-HOST-CLASS-UNKNOWN-OBSERVATION",
        "src/core/lab.rs",
        "observation.logical_cpu_count.unwrap_or_default()",
        "Unknown CPU or memory observations already emit swarm_replay_cpu_unknown/swarm_replay_memory_unknown degraded codes; the zero default only steers the conservative Smoke classification.",
    ),
    allowed(
        "NSF-LAB-LATENCY-EMPTY-SAMPLES",
        "src/core/lab.rs",
        "samples.last().copied().unwrap_or_default()",
        "Latency summaries over zero samples truly have zero max latency; sample counts are reported alongside.",
    ),
    allowed(
        "NSF-LAB-RATIO-DIV-ZERO",
        "src/core/lab.rs",
        ".checked_div(denominator)",
        "Basis-point ratios over a zero denominator saturate to zero explicitly; counts are reported alongside the ratio.",
    ),
    allowed(
        "NSF-LAB-REPLAY-HASH-FIRST",
        "src/core/lab.rs",
        "replay_hashes.first().cloned().unwrap_or_default()",
        "The first-replay-hash default applies only to empty run sets whose emptiness the identical-run check reports explicitly.",
    ),
    allowed(
        "NSF-LAB-NORMALIZED-RUN-FIRST",
        "src/core/lab.rs",
        "normalized_runs.first().cloned().unwrap_or_default()",
        "The first-normalized-run default applies only to empty run sets whose emptiness the identical-run check reports explicitly.",
    ),
    allowed(
        "NSF-LAB-SWAP-REVISION-DEFAULT",
        "src/core/lab.rs",
        "swap.swap_revision.unwrap_or_default()",
        "Intervention swap revisions default to the documented at-capture revision mode when the spec omits an explicit revision.",
    ),
    allowed(
        "NSF-SUPPORT-OPTIONAL-SUMMARY-ARRAYS",
        "src/core/support_bundle.rs",
        "})\n.unwrap_or_default()",
        "Support-bundle summaries collect optional redaction-safe arrays (codes, hashes, safe strings) that are legitimately empty when the underlying summary section is absent; section statuses stay explicit.",
    ),
    allowed(
        "NSF-SUPPORT-QOS-EPOCH",
        "src/core/support_bundle.rs",
        "Utc::now().timestamp_millis().try_into().unwrap_or_default()",
        "The QoS lane summary timestamp saturates to zero only if the system clock fails; lane data and statuses are reported alongside.",
    ),
    // ---- bd-3gk66 batch 2: long-tail census classification (2026-06-11) ----
    allowed(
        "NSF-SNA-CANDIDATE-STALE-REASONS",
        "src/core/swarm_next_action.rs",
        ".map(|candidate| candidate.stale_reasons.clone())",
        "A missing candidate carries no stale or missing-field reasons; the empty lists truly describe an absent candidate.",
    ),
    allowed(
        "NSF-SNA-CANDIDATE-UNSAFE-REASONS",
        "src/core/swarm_next_action.rs",
        ".map(|candidate| candidate.unsafe_reasons.clone())",
        "A missing candidate has no unsafe reasons to report; the empty list truly describes an absent candidate.",
    ),
    allowed(
        "NSF-SNA-BLOCKAGE-PATH-KEY",
        "src/core/swarm_next_action.rs",
        ".and_then(Value::as_str)",
        "An absent path normalizes to an empty dedup key for blockage reasons; the blockage entry itself is still emitted.",
    ),
    allowed(
        "NSF-SNA-KNOWN-BLOCKER-CODES",
        "src/core/swarm_next_action.rs",
        "string_array_from_keys(known_blocker,",
        "A known blocker without a degraded-codes array truly contributes no codes; other evidence sources still feed the set.",
    ),
    allowed(
        "NSF-SNA-CARD-SORT-KEY",
        "src/core/swarm_next_action.rs",
        "std::cmp::Reverse(card.candidate_id.clone().unwrap_or_default())",
        "An absent candidate id participates only as a deterministic sort key for recommendation cards.",
    ),
    allowed(
        "NSF-SNA-AFFECTED-COMMAND-KINDS",
        "src/core/swarm_next_action.rs",
        ".map(affected_command_kinds)",
        "Blocker evidence without affected commands truly affects no command kinds; the empty list is the true result.",
    ),
    // NSF-CLI-MESH-WORKSPACE-LISTS was here, and its history is the lesson.
    //
    // It lived for months as an `allowed` rule whose reason read "absent
    // workspace allow/deny lists are a valid empty discovery policy; present
    // malformed lists surface through their own parse path". The first clause
    // was true. THE SECOND DESCRIBED THE LOADER, NOT THE CALLER: load_node_key_list
    // does return Err for an io error, a TOML parse failure, a non-array
    // `node_keys` or an oversized payload -- and the caller defaulted that Err
    // away, so a present malformed list surfaced nowhere. A wrong `allowed` is
    // worse than an unclassified finding, because it has been reviewed and
    // blessed; that one confusion between the loader's behaviour and the
    // caller's is what kept it blessed.
    //
    // AmberWren reclassified it to must_fix; it is now FIXED and retired
    // (bd-xwzeh). build_tailscale_autodiscovery_report_from_local propagates
    // both loads and, having no Result to return, refuses by probing NOTHING
    // and emitting a `discovery_lists_unreadable` degradation -- instead of
    // probing the tailnet with an empty denylist, which contacted exactly the
    // peers the operator denied. That was the OUTBOUND half of bd-zjcx6.
    //
    // Its ledger row (count 1) went in the same commit.
    allowed(
        "NSF-CLI-MESH-DISCOVERY-MODE-DEFAULT",
        "src/cli/mesh.rs",
        ".or(config_modes.discovery_mode)",
        "An omitted discovery mode intentionally selects the documented default mode.",
    ),
    allowed(
        "NSF-CLI-MESH-RESPOND-MODE-DEFAULT",
        "src/cli/mesh.rs",
        ".or(config_modes.respond_mode)",
        "An omitted respond mode intentionally selects the documented default mode.",
    ),
    allowed(
        "NSF-CLI-MESH-NO-REVOCATIONS",
        "src/cli/mesh.rs",
        "return Ok(Vec::new());",
        "An empty node-key set has no peer revocations to apply; the empty result is the true outcome.",
    ),
    allowed(
        "NSF-CLI-MESH-COMMAND-MODE-DEFAULT",
        "src/cli/mesh.rs",
        ".unwrap_or(false);",
        "An omitted mesh command mode intentionally selects the documented default mode.",
    ),
    allowed(
        "NSF-MESH-AE-ACTIVE-HEADS",
        "src/mesh/anti_entropy_model.rs",
        "active_head_event_ids: heads",
        "A logical memory absent from the active-head map truly has no active head events.",
    ),
    allowed(
        "NSF-MESH-AE-LAST-EVENT-HASH",
        "src/mesh/anti_entropy_protocol.rs",
        "first_event_hash: events[0].event_hash.clone()",
        "The last-event hash defaults only for an empty event window whose emptiness the protocol frame reports explicitly.",
    ),
    allowed(
        "NSF-MESH-POLICY-OPTIONAL-PEERS",
        "src/mesh/policy.rs",
        ".unwrap_or_default()",
        "An absent peer-policy list is the documented open default; configured policies still apply verbatim.",
    ),
    allowed(
        "NSF-MESH-TS-SELF-NODE-KEY",
        "src/mesh/tailscale_autodiscovery.rs",
        "local.self_node_key.as_deref().unwrap_or_default()",
        "An absent self node key only relaxes self-filtering during peer discovery; peer records keep their own keys.",
    ),
    allowed(
        "NSF-CLI-SANDBOX-NO-BASELINE",
        "src/cli/sandbox.rs",
        "return Ok(Vec::new());",
        "A sandbox without a baseline database or workspace truly has no baseline memories to diff.",
    ),
    allowed(
        "NSF-CORE-SANDBOX-SESSION-LOAD",
        "src/core/sandbox.rs",
        "std::fs::read_to_string(path)",
        "Sandbox scratch sessions are documented to load as empty when the scratch file is absent or corrupt; sandbox state is disposable by design.",
    ),
    allowed(
        "NSF-CORE-SOURCE-RUN-STDERR-TAIL",
        "src/core/source_run.rs",
        "evidence.output.stderr_tail.as_deref().unwrap_or_default()",
        "Source-run stderr tails are capped optional captures; an absent tail renders as empty detail while the run status stays explicit.",
    ),
    allowed(
        "NSF-CORE-QOS-REGISTRY-DEFAULT",
        "src/core/qos.rs",
        "read_registry_document(&path)?.unwrap_or_default()",
        "A missing QoS registry document starts empty by design; real read failures propagate through the ? operator.",
    ),
    allowed(
        "NSF-CORE-PLAN-CLOCK-FALLBACK",
        "src/core/plan.rs",
        ".unwrap_or_default();",
        "The pseudo-random id clock fallback applies only when the system clock predates the UNIX epoch; plan identity remains locally unique.",
    ),
    allowed(
        "NSF-DOMINANCE-FRONTIER-ABSENT",
        "src/graph/dominance.rs",
        "frontiers.get(memory_id).cloned().unwrap_or_default()",
        "A node absent from the dominance-frontier map truly has an empty frontier.",
    ),
    allowed(
        "NSF-DOMINANCE-DEGREE-CHECKS",
        "src/graph/dominance.rs",
        "!graph.predecessors(node).unwrap_or_default().is_empty()",
        "Root-finding degree checks treat an absent edge list as zero edges; graph construction failures propagate earlier.",
    ),
    // RETIRED by bd-epvc1: NSF-DOMINANCE-SUCCESSOR-CHECK owned zero findings,
    // shadowed by NSF-DOMINANCE-DEGREE-CHECKS on the line above it. Redundant
    // rather than mis-anchored, for the same reason as the secret-allowlist
    // retirement: the absorbing reason is already written in the general form --
    // "an absent EDGE LIST as zero edges" -- so it covers the successor lookup as
    // written. `DiGraph::predecessors`/`successors` return `Option<Vec<&str>>`
    // (fnx-classes 0.3.0 digraph.rs:591), so `None` means the node is not in the
    // graph and there is no error type at either line to swallow; the loop walks
    // `graph.nodes_ordered()`, so it is unreachable besides.
    allowed(
        "NSF-DOMINANCE-BFS-PREDECESSORS",
        "src/graph/dominance.rs",
        "let predecessors = graph.predecessors(&node).unwrap_or_default()",
        "The frontier walk treats an absent predecessor list as a leaf node.",
    ),
    allowed(
        "NSF-WHY-REVISION-SUCCESSORS",
        "src/core/why.rs",
        "graph.successors(memory_id).unwrap_or_default().is_empty()",
        "Revision-context detection treats an absent successor list as no revision edges.",
    ),
    allowed(
        "NSF-WHY-DOMINANCE-DOWNGRADE",
        "src/core/why.rs",
        ".unwrap_or_default();",
        "Dominance computation failures downgrade the why explanation to the non-graph path; the explanation itself still reports its sources.",
    ),
    allowed(
        "NSF-WHY-FRONTIER-ABSENT",
        "src/core/why.rs",
        "frontiers.get(memory_id).cloned().unwrap_or_default()",
        "A memory absent from the frontier map truly has an empty dominance frontier.",
    ),
    allowed(
        "NSF-WHY-BFS-PREDECESSORS",
        "src/core/why.rs",
        "graph.predecessors(&id).unwrap_or_default()",
        "The ancestry walk treats an absent predecessor list as zero incoming edges.",
    ),
    allowed(
        "NSF-CAUSAL-FAILURE-SUCCESSORS",
        "src/graph/causal.rs",
        "graph.successors(failure_id).unwrap_or_default().is_empty()",
        "Causal path analysis treats an absent successor list as zero outgoing causal edges.",
    ),
    allowed(
        "NSF-COOP-REFRESH-PARTIAL-SCORES",
        "src/graph/cooperative_refresh.rs",
        ".unwrap_or_default();",
        "Cooperative refresh merges partial centrality results; an algorithm that timed out contributes no scores and the timeout is reported in refresh status.",
    ),
    allowed(
        "NSF-TAG-BITMAPS-FIRST-TAG",
        "src/search/tag_bitmaps.rs",
        "self.by_tag.get(first).cloned().unwrap_or_default()",
        "A tag absent from the bitmap index truly matches zero documents, the correct intersection base case.",
    ),
    allowed(
        "NSF-HOTSET-OPTIONAL-ARRAYS",
        "src/cache/hotset.rs",
        "return Ok(Vec::new());",
        "Hotset snapshot parsers treat absent optional arrays as empty sections; malformed present values still fail parsing.",
    ),
    allowed(
        "NSF-GRAPH-MEMORY-BUDGET-CONFIG",
        "src/core/graph_memory_budget.rs",
        ".unwrap_or_default();",
        "Graph memory budgets are advisory tuning; an absent budget configuration uses the documented defaults.",
    ),
    allowed(
        "NSF-GOVERNOR-POSITION-KEYS",
        "src/output/governor.rs",
        ".unwrap_or_default();",
        "Governor position keys default to empty placement strings for elements without positions; element payloads are not altered.",
    ),
    allowed(
        "NSF-OUTPUT-DEGRADED-REPAIR-CLONE",
        "src/output/mod.rs",
        "entry.repair.clone().unwrap_or_default()",
        "Degradation repair hints are optional in human-facing rendering; the degradation code and message are always emitted.",
    ),
    allowed(
        "NSF-OUTPUT-INTEGRITY-REPAIR",
        "src/output/mod.rs",
        "entry.repair.unwrap_or_default()",
        "Integrity degradation repair hints are optional in human-facing rendering; the entry itself is always emitted.",
    ),
    allowed(
        "NSF-OUTPUT-AUDIT-SHARD-ID",
        "src/output/mod.rs",
        ".map(|value| format!(\" shard={value}\"))",
        "Audit issue shard ids are optional display detail in the human-facing timeline.",
    ),
    allowed(
        "NSF-FOCUS-DEGRADED-REPAIR",
        "src/core/focus.rs",
        "entry.repair.clone().unwrap_or_default()",
        "Degradation repair hints are optional in focus rendering; the degradation entry is always emitted.",
    ),
    allowed(
        "NSF-FOCUS-SUGGEST-MEMORY-LINKS",
        "src/core/focus_suggest.rs",
        ".unwrap_or_default();",
        "A suggestion without memory links truly derives from zero memories; the suggestion payload stays explicit.",
    ),
    allowed(
        "NSF-SERVE-DEGRADED-CODES",
        "src/serve.rs",
        ".filter_map(|entry| entry.get(\"code\").and_then(JsonValue::as_str))",
        "Serve payloads without a degraded array truly carry no degradations; the extracted code list mirrors the envelope.",
    ),
    allowed(
        "NSF-SERVE-EXCHANGE-STATUS-LINE",
        "src/serve.rs",
        "response.lines().next().unwrap_or_default()",
        "The recorded status line comes from the server's own freshly rendered response, and every render path emits an HTTP/1.1 status line first; there is no inbound response that could be malformed here.",
    ),
    allowed(
        "NSF-SERVE-JOB-TABLE-ABSENT",
        "src/serve.rs",
        "daemon_job_table_path_is_regular_file(&table_path, \"read\")?",
        "An absent daemon job table is path-validated and yields an empty job list by design; read failures on a present table still error.",
    ),
    allowed(
        "NSF-DAEMON-OPTIONAL-CONFIG-FIELDS",
        "src/daemon/server.rs",
        ".transpose()?",
        "Optional daemon config fields default only when absent; malformed present values surface through the transpose ? operator.",
    ),
    allowed(
        "NSF-DAEMON-SOCKET-NAME",
        "src/daemon/server.rs",
        ".map(|name| name.to_os_string())",
        "Socket file-name extraction defaults to an empty component only for pathological bind paths; binding still validates the final path.",
    ),
    allowed(
        "NSF-CONFIG-LENS-OVERRIDES-ABSENT",
        "src/config/file.rs",
        "item_path(document, &[\"task_lens\"], \"overrides\")",
        "An absent task_lens.overrides table is explicit input absence; present malformed tables still return ConfigParseError.",
    ),
    allowed(
        "NSF-CONFIG-LENS-OPTIONAL-ARRAYS",
        "src/config/file.rs",
        "optional_table_string_array(table, &prefix, \"allowed_kinds\")?",
        "Optional lens string-array fields default to empty when absent; malformed present arrays still error through the ? operator.",
    ),
    allowed(
        "NSF-VERIFICATION-RCH-STATUS-NORMALIZE",
        "src/models/verification.rs",
        "raw_status.unwrap_or_default().trim().to_ascii_lowercase()",
        "RCH status normalization maps an absent status to the explicit empty-string match arm; the verdict logic handles it deliberately.",
    ),
    allowed(
        "NSF-VERIFICATION-GHA-NORMALIZE",
        "src/models/verification.rs",
        "status.unwrap_or_default().trim().to_ascii_lowercase()",
        "GitHub Actions status and conclusion normalize absent values to the explicit empty-string match arms.",
    ),
    allowed(
        "NSF-VERIFICATION-GHA-EXIT-CODE",
        "src/models/verification.rs",
        "match (status, conclusion.unwrap_or_default())",
        "The GHA exit-code mapping handles an absent conclusion through explicit match arms.",
    ),
    allowed(
        "NSF-MEMORY-ANCHOR-FIRST-TOKEN",
        "src/models/memory_anchor.rs",
        "line.split_whitespace().next().unwrap_or_default()",
        "Command-token extraction defaults to empty for blank lines, which match no anchor command patterns.",
    ),
    allowed(
        "NSF-MODELS-REFLECTION-RECOVERY",
        "src/models/mod.rs",
        ".map(derivation_reflection_recovery_actions_for_code)",
        "No inferred degradation code means no recovery actions to suggest; the reflection status stays explicit.",
    ),
    allowed(
        "NSF-HOOKS-CHAIN-CONTENT-ABSENT",
        "src/hooks/installer.rs",
        "let mut combined_content = content.unwrap_or_default()",
        "An absent chained hook file contributes empty content to the combined script; the chain target itself is still validated and written.",
    ),
    allowed(
        "NSF-DB-MIGRATE-ROW-COUNTS",
        "src/db/migrate.rs",
        "actual.get(table).copied().unwrap_or_default()",
        "Shard-migration verification treats a table absent from the count map as zero rows, which the equality check then reports honestly.",
    ),
    allowed(
        "NSF-DB-LEDGER-NOTE",
        "src/db/mod.rs",
        "note.contains(\"cross_shard_read\")",
        "An absent ledger note simply fails the substring predicate; ledger entries keep their structured fields.",
    ),
    allowed(
        "NSF-DB-MESH-FAILURE-ACTION",
        "src/db/mod.rs",
        "let failure_action = failure",
        "An absent mesh failure action fails the equality predicate explicitly rather than matching any action.",
    ),
    allowed(
        "NSF-DB-MESH-FAILURE-CODE",
        "src/db/mod.rs",
        "let failure_code = failure",
        "An absent mesh failure code fails the prefix predicate explicitly rather than matching any code class.",
    ),
    allowed(
        "NSF-DB-PROVENANCE-URI-CHECK",
        "src/db/mod.rs",
        ".provenance_uri",
        "An absent provenance URI fails the containment predicate; stored provenance is never rewritten.",
    ),
    allowed(
        "NSF-DB-SHARD-AUDIT-ROWS",
        "src/db/shard.rs",
        ".unwrap_or_default();",
        "Shard audit-row serialization contributes an empty detail section only when there are no expected rows to record.",
    ),
    allowed(
        "NSF-EVAL-EXPECTED-SCENARIOS",
        "src/eval/runner.rs",
        ".unwrap_or_default();",
        "A fixture without expectations requires zero scenarios; coverage checks then pass trivially and honestly.",
    ),
    allowed(
        "NSF-BEADS-PARSE-ERROR-LINES",
        "src/core/beads_integrity.rs",
        ".map(|error| vec![error.line])",
        "No JSONL parse error means no invalid line numbers to report; the repair context flag keys off the same option.",
    ),
    allowed(
        "NSF-BEADS-MERGE-ARTIFACTS",
        "src/core/beads_integrity.rs",
        "doctor_string_array_detail(check, &[\"files\", \"paths\", \"artifacts\"])",
        "A doctor check without artifact details truly lists no merge artifacts; check presence is evaluated separately.",
    ),
    allowed(
        "NSF-BEADS-DOCTOR-MESSAGE",
        "src/core/beads_integrity.rs",
        "fn doctor_message(check: &serde_json::Value)",
        "A doctor check without a message reads as empty text for keyword classification; the check status fields stay authoritative.",
    ),
    allowed(
        "NSF-BEADS-EXCERPT-INVARIANT",
        "src/core/beads_integrity.rs",
        ".map(|e| e.excerpt.len())",
        "An absent parse error has a zero-length excerpt for the truncation invariant; the bound only constrains present excerpts.",
    ),
    allowed(
        "NSF-DOCTOR-UNDO-LOG-READ",
        "src/core/doctor_runtime.rs",
        "fs::read_to_string(&undo_log_path)",
        "An unreadable undo log yields no already-undone sequences, so undo conservatively replays from the full action list.",
    ),
    allowed(
        "NSF-DOCTOR-DRIFT-REPORT-HASH",
        "src/core/doctor_runtime.rs",
        "DoctorRuntimeError::UndoStateDrifted",
        "The drift comparison itself uses the optional after-hash; the empty default only fills the expected-hash field of the error already being raised.",
    ),
    allowed(
        "NSF-DOCTOR-RUN-ID-CLOCK",
        "src/core/doctor_runtime.rs",
        "now.timestamp_nanos_opt().unwrap_or_default()",
        "The run-id clock component defaults only for pre-epoch clocks; the sequence counter keeps run ids unique.",
    ),
    allowed(
        "NSF-AGENTSMD-DEDUP-SIMILARITY",
        "src/core/agentsmd.rs",
        "proposal.dedup_similarity.unwrap_or_default()",
        "Dedup similarity is optional display detail in the promotion message; the target memory id is the operative content.",
    ),
    allowed(
        "NSF-PREFLIGHT-ENV-SEGMENTS",
        "src/core/preflight_guard.rs",
        "segment.get(index + 1..).unwrap_or_default()",
        "Environment-assignment splitting treats a missing trailing segment as empty text; the guard still scans the full command line.",
    ),
    allowed(
        "NSF-TAILSCALE-EE-CAPS",
        "src/core/tailscale_probe.rs",
        "ee_version: ee_version.unwrap_or_default()",
        "Peers without advertised ee capabilities are valid non-ee nodes; empty capability strings describe them truthfully.",
    ),
    allowed(
        "NSF-DOCTOR-QOS-EPOCH",
        "src/core/doctor.rs",
        "Utc::now().timestamp_millis().try_into().unwrap_or_default()",
        "The QoS timestamp saturates to zero only if the system clock fails; probe statuses are reported separately.",
    ),
    allowed(
        "NSF-HYGIENE-UTF8-RECOVERY",
        "src/core/hygiene_beads_state.rs",
        "std::str::from_utf8(&bytes[..error.valid_up_to()])",
        "Truncated-write recovery keeps the valid UTF-8 prefix; full parse failures still report a parse error.",
    ),
    allowed(
        "NSF-AUDIT-LANE-WORKSPACE-ID",
        "src/core/audit_lane.rs",
        "workspace_id: input.workspace_id.clone().unwrap_or_default()",
        "from_audit_input and to_audit_input are a lossless pair: the empty-string sentinel round-trips back to None before every audit write, so no fabricated workspace id is persisted.",
    ),
    allowed(
        "NSF-JOURNAL-FIRST-LINE",
        "src/core/journal.rs",
        "entry.body.lines().next().unwrap_or_default()",
        "Journal distillation derives display text from the first body line; an empty body yields empty display text without altering the entry.",
    ),
    allowed(
        "NSF-JOURNAL-STDERR-TAIL",
        "src/core/journal.rs",
        "distill_structured_str(entry, \"stderrTail\")",
        "A journal entry without a stderr tail embeds empty text in the deterministic refinement input.",
    ),
    allowed(
        "NSF-JOURNAL-DEDUP-SIMILARITY",
        "src/core/journal.rs",
        "proposal.dedup_similarity.unwrap_or_default()",
        "Dedup similarity is optional display detail in the proposal reason text.",
    ),
    allowed(
        "NSF-RECALL-ANCHOR-DISPLAY",
        "src/core/recall.rs",
        ".or(item.anchor.symbol.as_deref())",
        "Anchor display text is optional rendering detail when neither path nor symbol is present.",
    ),
    allowed(
        "NSF-RECALL-ANCHOR-PREFERENCE",
        "src/core/recall.rs",
        ".or_else(|| row.symbol.clone())",
        "Anchor preference uses the empty string only as a deterministic dedup tiebreaker.",
    ),
    allowed(
        "NSF-RECALL-TAGS-ABSENT",
        "src/core/recall.rs",
        ".map(|candidate| {",
        "A recall row without tags truly has no tags; the item payload stays explicit.",
    ),
    allowed(
        "NSF-RECALL-PROVENANCE-ABSENT",
        "src/core/recall.rs",
        "uri: uri.clone(),",
        "A recall row without a provenance URI renders an empty provenance array; absence is not a fetch failure.",
    ),
    allowed(
        "NSF-SEARCH-DEGRADED-REPAIR",
        "src/core/search.rs",
        "entry.repair.clone().unwrap_or_default()",
        "Degradation repair hints are optional in search degradation aggregation; codes and messages are always kept.",
    ),
    allowed(
        "NSF-SEARCH-CALIBRATION-METADATA",
        "src/core/search.rs",
        ".and_then(|value| value.as_object().cloned())",
        "Calibration metadata insertion starts from an empty object when the hit has none; the calibration fields are then added explicitly.",
    ),
    // RETIRED by bd-hz7nu: NSF-SEARCH-CALIBRATION-HASH-COMMENT owned exactly 1
    // finding, and that "finding" was a COMMENT — its own reason said so:
    // "This line is a comment documenting the deliberate empty-bytes hash
    // fallback below it." It existed only because is_high_risk_line tested the
    // raw line, so the inventory had absorbed a false positive as though it
    // were debt. The detector now reads code rather than commentary and the
    // line is no longer a finding, so the rule owns nothing and goes. Retiring
    // it is not optional bookkeeping: its ledger row declared 1, and leaving it
    // would fail the match-count arm in the same commit that fixed the
    // detector. The sibling NSF-SEARCH-CALIBRATION-HASH-BYTES below still owns
    // the real fallback that comment was describing.
    allowed(
        "NSF-SEARCH-CALIBRATION-HASH-BYTES",
        "src/core/search.rs",
        "return Ok(SearchScoreRecalibrationReport {",
        "The calibration feedback hash deliberately covers empty bytes when the file is absent or capped, as the adjacent comment documents.",
    ),
    allowed(
        "NSF-HANDOFF-ATTEST-HASHES",
        "src/core/handoff.rs",
        ".filter_map(serde_json::Value::as_str)",
        "Handoff previews render absent attestation bundle hashes as an empty list; capsule integrity fields stay explicit.",
    ),
    allowed(
        "NSF-HANDOFF-HYPOTHESIS-CODES",
        "src/core/handoff.rs",
        ".filter_map(|hypothesis| hypothesis.get(\"code\").and_then(serde_json::Value::as_str))",
        "Handoff previews render absent hypothesis codes as an empty list; the diagnostic summary status stays explicit.",
    ),
    allowed(
        "NSF-IMPACT-FALLBACK-DEGRADED",
        "src/core/impact.rs",
        "search_degraded_data_json(\"impact.search_fallback\"",
        "No fallback search report means no fallback degradations; the impact surface status is reported alongside.",
    ),
    allowed(
        "NSF-IMPACT-RESULTS-ABSENT",
        "src/core/impact.rs",
        ".unwrap_or_default();",
        "An absent results array renders zero hits; search-level failures are reported through the search report itself.",
    ),
    allowed(
        "NSF-PERF-LIVE-WORKER-HEALTH",
        "src/core/perf_live.rs",
        "infer_healthy_workers(&value)",
        "RCH worker health is advisory telemetry; absent counts render as zero while probe failures surface separately.",
    ),
    allowed(
        "NSF-PERF-LIVE-QUEUE-DEPTH",
        "src/core/perf_live.rs",
        "\"queued_count\",",
        "RCH queue depth is advisory telemetry; an absent metric renders as zero alongside the probe status.",
    ),
    allowed(
        "NSF-PRIMER-PROVENANCE-ABSENT",
        "src/core/primer.rs",
        ".unwrap_or_default(),",
        "A primer candidate without a provenance URI renders an empty provenance array; absence is not a fetch failure.",
    ),
    allowed(
        "NSF-PRIMER-CACHE-SERIALIZE",
        "src/core/primer.rs",
        ".unwrap_or_default();",
        "A primer cache payload that fails to serialize is caught by the empty-content guard and reported as a cache degradation.",
    ),
    allowed(
        "NSF-STATUS-SKYLINE-ROWS",
        "src/core/status.rs",
        ".map(|skyline| skyline.rows)",
        "An absent skyline snapshot contributes no rows; skyline availability is reported separately.",
    ),
    allowed(
        "NSF-STATUS-QOS-EPOCH",
        "src/core/status.rs",
        "Utc::now().timestamp_millis().try_into().unwrap_or_default()",
        "The QoS timestamp saturates to zero only if the system clock fails; lane summaries stay explicit.",
    ),
    allowed(
        "NSF-VERIFY-LEDGER-CODES-ABSENT",
        "src/core/verify_ledger.rs",
        ".filter(|s| !s.is_empty())",
        "A ledger row without degraded codes truly carries none; the row status stays explicit.",
    ),
    allowed(
        "NSF-VERIFY-LEDGER-CODES-PARSE",
        "src/core/verify_ledger.rs",
        "serde_json::from_str::<Vec<String>>(raw)",
        "Malformed stored degraded-code JSON degrades to an empty list that the subsequent validation pass re-derives and reports.",
    ),
    allowed(
        "NSF-CONFORMAL-SCORES-ABSENT",
        "src/core/conformal.rs",
        "load_conformal_nonconformity_scores",
        "Missing calibration residuals trigger the documented conservative quantile path.",
    ),
    allowed(
        "NSF-DOCS-BOOTSTRAP-FIRST-TOKEN",
        "src/core/docs_bootstrap.rs",
        ".unwrap_or_default()",
        "First-token extraction defaults to empty for blank input, which matches no bootstrap command.",
    ),
    allowed(
        "NSF-OUTCOME-QUARANTINE-PREVIEW",
        "src/core/outcome.rs",
        "harmful_burst_quarantine_degradation(q, &[])",
        "A dry run without a quarantine decision previews no quarantine degradations; the preview status stays explicit.",
    ),
    allowed(
        "NSF-CASS-STDOUT-DRAIN-TIMEOUT",
        "src/cass/process.rs",
        "Ok(Vec::new())",
        "The after-timeout drain only feeds outcomes that already carry timed_out=true or error paths that discard the bytes; the stderr side keeps a sentinel because its text is shown in diagnostics.",
    ),
    allowed(
        "NSF-OBS-EVIDENCE-FIELDS",
        "src/obs/verification_evidence.rs",
        ".filter_map(Value::as_str)",
        "Evidence field arrays are optional sections; absence truly means no fields for that record.",
    ),
    allowed(
        "NSF-OBS-FIRST-ERROR-LINE",
        "src/obs/verification_evidence.rs",
        ".unwrap_or_default();",
        "A first-error without a line number renders a location without one; the error text itself is preserved.",
    ),
    allowed(
        "NSF-STEWARD-DISTILL-CANDIDATES",
        "src/steward/mod.rs",
        ".map(|applied| applied.candidate_ids.clone())",
        "A distill run without applied candidates reports empty id lists; the run status stays explicit.",
    ),
    allowed(
        "NSF-STEWARD-DISTILL-AUDITS",
        "src/steward/mod.rs",
        ".map(|applied| applied.audit_ids.clone())",
        "A distill run without applied audits reports empty id lists; the run status stays explicit.",
    ),
    allowed(
        "NSF-PREFLIGHT-ENV-SEGMENT-VALUE",
        "src/core/preflight_guard.rs",
        "segment.get(index + 2..).unwrap_or_default()",
        "Environment-assignment splitting treats a missing trailing segment as empty text; the guard still scans the full command line.",
    ),
    allowed(
        "NSF-WORKSPACE-HYGIENE-MAPS",
        "src/core/workspace.rs",
        "symbols_by_path.get(path).cloned().unwrap_or_default()",
        "Hygiene lookups treat paths absent from the evidence maps as having no recorded risk entries; the maps were built from the same scan.",
    ),
    allowed(
        "NSF-AGENTSMD-MARKER-ATTR",
        "src/core/agentsmd.rs",
        "let attributes = line",
        "Marker attribute extraction yields empty attributes for non-matching prefixes; marker validation happens before extraction.",
    ),
    allowed(
        "NSF-AGENTSMD-NEXT-TOKEN",
        "src/core/agentsmd.rs",
        "tokens.get(index + 1).copied().unwrap_or_default()",
        "A missing next token reads as empty text and matches no modality keyword.",
    ),
    allowed(
        "NSF-TAILSCALE-OS-PARSE",
        "src/core/tailscale_probe.rs",
        "match value.unwrap_or_default().to_ascii_lowercase().as_str()",
        "An absent OS string classifies the peer platform as Other, the documented unknown bucket.",
    ),
    allowed(
        "NSF-ENV-ATTEST-PROCESS-COUNT",
        "src/core/environment_attestation.rs",
        ".unwrap_or_default();",
        "The local-cargo process count is advisory metadata; the scan status field reports probe health separately.",
    ),
    allowed(
        "NSF-HYGIENE-PATTERNS-ABSENT",
        "src/core/hygiene_classifier.rs",
        "return Ok(Vec::new());",
        "An absent hygiene pattern configuration yields the empty pattern set; present malformed values still fail parsing.",
    ),
    allowed(
        "NSF-DOMINANCE-REVISION-DEGREE",
        "src/graph/dominance.rs",
        "if !graph.has_node(memory_id)",
        "Revision-chain membership checks treat absent edge lists as zero edges for a node already verified present.",
    ),
    allowed(
        "NSF-DB-MIGRATE-COPY-COUNTS",
        "src/db/migrate.rs",
        "before.get(table).copied().unwrap_or_default()",
        "Copy-count derivation treats a table absent from the before map as zero rows; the saturating subtraction reports the honest delta.",
    ),
    allowed(
        "NSF-WORKSPACE-HYGIENE-ACTIVITY",
        "src/core/workspace.rs",
        "let agent_name_hashes = activity_by_path",
        "A path absent from the activity map truly has no recorded agent activity; the map was built from the same scan.",
    ),
    allowed(
        "NSF-WORKSPACE-HYGIENE-SYMBOL-EVIDENCE",
        "src/core/workspace.rs",
        "let symbol_evidence = evidence_by_symbol",
        "A symbol absent from the evidence map truly has no recorded evidence; the map was built from the same scan.",
    ),
    // bd-apvhh burn-down, tranche 5 (2026-09-18): the findings in files that
    // ALREADY CARRY RULES. Everything before this point was a file with no rule
    // at all; from here the dominant effect is classify_finding's
    // first-match-wins, which is the condition that produced bd-epvc1's six
    // shadowed entries.
    //
    // APPENDED AT THE END OF THE LIST, DELIBERATELY, AND THAT IS THE WHOLE
    // TRANCHE-5 DISCIPLINE. Earlier tranches inserted near the front, which was
    // harmless while every target file had no other rule. Here it is not: a new
    // rule placed ahead of an existing one can STEAL findings the existing rule
    // owns, silently lowering its count and re-aiming a rule nobody reviewed.
    // At the end, a new rule can only pick up findings that no earlier rule
    // matches -- which is exactly the set that is currently unclassified. The
    // ordering makes the safety structural instead of something to re-verify by
    // hand on every addition.
    //
    // src/core/verify_ledger.rs already carried two FILE-SCOPED rules
    // (NSF-VERIFY-LEDGER-CODES-ABSENT, NSF-VERIFY-LEDGER-CODES-PARSE), so it is
    // a live instance of that hazard rather than a hypothetical one.
    allowed_in(
        "NSF-VERIFY-LEDGER-RECURRENCE-CODES",
        "src/core/verify_ledger.rs",
        "classify_rch_verify_recurrence",
        "let blocker_string = first_line_with_any_code(row.stderr_tail.as_deref(), &error_codes)",
        "A ledger row whose error-code column is absent or does not parse yields no codes, and the only consumer is first_line_with_any_code over the stdout/stderr tails -- with no codes nothing matches, so the blocker string stays None. The direction is toward claiming LESS about a row than the evidence supports, which is the correct bias for a recurrence classifier that exists to avoid inventing blockers.",
    ),
    allowed_in(
        "NSF-VERIFY-LEDGER-CLOSED-REMEDIATION-REFS",
        "src/core/verify_ledger.rs",
        "classify_rch_verify_recurrence",
        ".filter(|bead| closed_remediation_beads.iter().any(|closed| closed == bead))",
        "The empty vector means the row's remediation bead is not in the closed set, which the `.filter` on the line this fragment names has just decided. It feeds `recurs_closed_remediation = row.status == \"blocked\" && !closed_remediation_refs.is_empty()`, so an empty list declines to claim a recurrence-after-close. Declining to raise a finding you cannot substantiate is the honest direction here, and the opposite of it -- defaulting to a bead id -- would fabricate the very evidence this report exists to present.",
    ),
    allowed_in(
        "NSF-VERIFY-LEDGER-ERROR-CODES-FROM",
        "src/core/verify_ledger.rs",
        "error_codes_from",
        "codes.sort();",
        "The shared helper behind the recurrence classifier: a row with no error-code payload produces no codes. Sorting and deduping an empty vector is still an empty vector, and every caller treats \"no codes\" as \"nothing to match against\" rather than as a wildcard.",
    ),
    allowed_in(
        "NSF-VERIFY-LEDGER-COMBINED-TAIL",
        "src/core/verify_ledger.rs",
        "combined_tail",
        "stdout_tail.unwrap_or_default(),",
        "Two sites, multiplicity 2. An absent stdout or stderr tail contributes an empty string to a two-element join, which renders as a leading or trailing newline rather than as fabricated output. The function's whole job is to concatenate whatever tails exist, and a missing tail genuinely contributes nothing.",
    ),
    // src/cli/mod.rs, the densest file in the burn-down: 30 unclassified
    // findings against 37 RESIDENT rules, every one of them FILE-SCOPED, some
    // with fragments as generic as `strings.sort()`, `parse_filters` and
    // `if !path.exists()`. Appended at the end for the reason given above, and
    // here the reason is load-bearing rather than tidy: an insertion ahead of
    // those residents would contest their findings on a 98,000-line file where
    // a generic fragment can reach almost anywhere.
    allowed_in(
        "NSF-CLI-PACK-LEDGER-ITEM-PROJECTION",
        "src/cli/mod.rs",
        "context_delta_item_snapshot_from_pack_ledger",
        ".cloned()",
        "Ten optional projection fields of a verified prior-pack ledger item, carried as one group with multiplicity 10. Each is `Option<&serde_json::Value>` cloned into a default, and serde_json::Value's Default is Value::Null -- so absence is PRESERVED as null rather than replaced by a fabricated zero, rank, or empty string. That type-determined distinction is the whole justification, and it is the same one already accepted for the sibling projection in src/cli/context_delta_evidence.rs from_ledger. The REQUIRED field does not take this path: memoryId uses ok_or_else and returns \"verified prior pack item omitted memoryId\" when absent, so a malformed item is an error rather than a snapshot full of nulls. FRAGMENT IS DELIBERATELY GENERIC -- `.cloned()` reaches all ten context windows across a 35-line span, which no single statement fragment can -- and it is safe ONLY because the rule is function-scoped; as a file-scoped rule in this file it would be catastrophic.",
    ),
    allowed_in(
        "NSF-CLI-HELP-ARG-OPTIONAL-TEXT",
        "src/cli/mod.rs",
        "cli_help_argument",
        ".or_else(|| arg.get_help())",
        "An argument that declares neither long help nor short help has no description, and the introspection surface reports an empty string. get_long_help/get_help are pure accessors over an already-parsed command tree; there is no fallible read here to swallow. SPLIT FROM THE ALIAS RULE AFTER MEASURING: one rule covering all three sites owned only 2, because the fragment I first chose sat at L675, outside the L667 context window. They are also two different concepts, so two rules is the better shape as well as the working one.",
    ),
    allowed_in(
        "NSF-CLI-HELP-ARG-ALIASES",
        "src/cli/mod.rs",
        "cli_help_argument",
        "short_aliases: arg",
        "Two sites, multiplicity 2: long aliases and short aliases. An argument that declares no aliases has none, and clap's accessors return None for exactly that case rather than for a failure.",
    ),
    allowed_in(
        "NSF-CLI-HELP-COMMAND-ABOUT",
        "src/cli/mod.rs",
        "collect_cli_help",
        "description: command",
        "A command that declares no `about` has no description, and the help projection says so with an empty string rather than inventing one. Same pure-accessor argument as the argument-level rule.",
    ),
    allowed_in(
        "NSF-CLI-HOOK-HARNESS-MATCHER-SUFFIX",
        "src/cli/mod.rs",
        "render_hook_harness_human",
        ".map(|matcher| format!(\" ({matcher})\"))",
        "The default is an empty SUFFIX for a snippet with no matcher, not an erased value. The `.map` builds a parenthesised fragment only when a matcher exists, so absence renders as nothing appended.",
    ),
    allowed_in(
        "NSF-CLI-SPLIT-TAGS-ABSENT",
        "src/cli/mod.rs",
        "split_tags",
        ".filter(|tag| !tag.is_empty())",
        "Splitting an absent tag string yields no tags. The inner chain already drops empty entries, so an absent input and an input of separators produce the same empty vector by construction rather than by this default.",
    ),
    allowed_in(
        "NSF-CLI-HOTSET-BEADS-SIGNAL-LINES",
        "src/cli/mod.rs",
        "hotset_stream_beads_signals",
        ".take(6)",
        "A bounded projection of at most six signal lines; when the source produced none there are none to take. The bound itself is the interesting part and it is preserved -- an absent source cannot widen the slice.",
    ),
    allowed_in(
        "NSF-CLI-HOTSET-GIT-STDOUT",
        "src/cli/mod.rs",
        "collect_hotset_git_source",
        "for line in stdout.lines().take(HOTSET_GIT_MAX_LINES)",
        "Reached only inside `match evidence.status { SourceRunStatus::Passed => .. }`, so this is a probe that SUCCEEDED and produced no stdout -- which means no dirty paths, the honest reading. A failed or degraded probe takes a different arm entirely and never reaches this default.",
    ),
    allowed_in(
        "NSF-CLI-HOTSET-BV-STDOUT",
        "src/cli/mod.rs",
        "collect_hotset_bv_source",
        "let stdout = evidence.output.stdout_tail.clone().unwrap_or_default();",
        "Same shape and the same guard as the git source: only a PASSED probe reaches it, so an empty tail is a successful probe with nothing to say rather than a swallowed failure.",
    ),
    allowed_in(
        "NSF-CLI-CONTEXT-SHOW-LEDGER-ARRAYS",
        "src/cli/mod.rs",
        "handle_context_show",
        "let items_json = crate::db::pack_ledger_core_array(&public_ledger, \"selectedItems\")",
        "A pack ledger that carries no selectedItems/omittedItems array describes a pack that selected or omitted nothing, and the renderer shows that rather than failing. WORTH KNOWING FOR bd-epvc1: this file already carries NSF-CLI-PACK-REPLAY-SELECTED-ITEMS and NSF-CLI-PACK-REPLAY-OMITTED-ITEMS for the SAME concept, and neither reaches here because their fragments spell the argument `ledger_core_array(value, \"selectedItems\")` while this call site passes `&public_ledger`. A fragment that hardcodes a caller's variable name is one rename away from owning nothing.",
    ),
    allowed_in(
        "NSF-CLI-ORIENT-FAST-JOINED-STRINGS",
        "src/cli/mod.rs",
        "render_orient_fast_content_human",
        ".filter_map(serde_json::Value::as_str)",
        "A JSON field that is absent, or present but not an array of strings, contributes no members to a comma join, and an empty join is an empty string. This is a human renderer over an already-retrieved payload; nothing here is a fallible read.",
    ),
    allowed_in(
        "NSF-CLI-ORIENT-FAST-PROVENANCE-URIS",
        "src/cli/mod.rs",
        "render_orient_fast_content_human",
        ".filter_map(|entry| entry.get(\"uri\").and_then(serde_json::Value::as_str))",
        "The provenance join in the same renderer, and a SEPARATE rule rather than a second site of the one above because the two chains differ: this one filter_maps over entries reaching for a `uri` field, the other over plain string values. Grouping them under the first rule's fragment left this site unowned, which the ownership delta caught. An item with no provenance entries, or entries without uris, contributes nothing to the join.",
    ),
    allowed_in(
        "NSF-CLI-PUBLIC-DEGRADATION-VALUES",
        "src/cli/mod.rs",
        "public_degradation_values",
        "let mut projected = serde_json::Value::Array(values.to_vec());",
        "UNREACHABLE. `projected` is constructed as Value::Array two lines above, and redact_public_projection_strings redacts in place without changing the variant, so `as_array()` is always Some by construction.",
    ),
    allowed_in(
        "NSF-CLI-RECALL-FALLBACK-MESSAGE",
        "src/cli/mod.rs",
        "handle_recall",
        "let entry = daemon_memory_read_fallback(&reason);",
        "`entry` is built by daemon_memory_read_fallback on the line this fragment names, so its \"message\" field is always present and the default cannot be observed. Note the asymmetry one line below -- `repair` keeps its Option through `.map(str::to_owned)` -- which is the clearer spelling of the same absence.",
    ),
    allowed_in(
        "NSF-CLI-USAGE-ERROR-NO-REPAIR",
        "src/cli/mod.rs",
        "usage_parts",
        "DomainError::Usage { message, repair } =>",
        "RETIRED to 0 by bd-eoqlf: the site is test code and is no longer scanned. `usage_parts` is a helper inside `#[cfg(test)] mod memory_link_arg_shape_tests`, which the scanner read as production only because the test-module exclusion matched the literal name `tests`. The reason this row carried was itself the tell -- it argued from the helper panicking on any other DomainError variant, which is assertion behaviour, not product behaviour. Kept as a 0 row rather than removed so the ledger records the retirement.",
    ),
    allowed_in(
        "NSF-CLI-CLAIM-GATE-DEGRADED-REPAIR-JSON",
        "src/cli/mod.rs",
        "swarm_work_packet_claim_gate_degraded_json",
        "degradation.repair.clone().unwrap_or_default(),",
        "A degradation with no repair command aggregates as an empty repair string. The repair field is advisory guidance for an operator; its absence is not a failure to read anything. This is the third spelling of this same concept in this file, after NSF-CLI-DEGRADED-REPAIR-TEXT and NSF-CLI-DEGRADED-LIST-REPAIR-CLONE.",
    ),
    allowed_in(
        "NSF-CLI-CLAIM-GATE-ONLY-DEGRADED-REPAIR",
        "src/cli/mod.rs",
        "claim_gate_only_degraded_input",
        "DegradationAggregationInput::new(source, code, severity, message, repair.unwrap_or_default())",
        "The fourth spelling. Same justification: an absent repair hint is absent, and every branch above this line supplies its own message and code explicitly, so nothing about the degradation itself is being defaulted.",
    ),
    allowed_in(
        "NSF-CLI-EVAL-ASK-NO-SIDES",
        "src/cli/mod.rs",
        "run_eval_ask_queries",
        "let sides = report.sides.as_deref().unwrap_or_default();",
        "An ask report with no recorded sides has none, and the eval actual records an empty slice. The report itself is already in hand here -- the ask has run and returned -- so this is reading an optional field of a successful result, not recovering from a failed one.",
    ),
    // src/core/memory.rs and src/core/curate.rs. Both carry only FILE-SCOPED
    // resident rules (7 and 11), so these are appended like the rest.
    //
    // A pattern worth naming: almost every site in these two files feeds a
    // guard within one or two lines -- `if x.is_empty() { return Err(..) }`, a
    // parser that rejects the empty string, a hash comparison, a match whose
    // fallback errors. The default exists to reach the check, not to stand in
    // for a value.
    allowed_in(
        "NSF-CORE-MEMORY-GIT-COMMIT-REF",
        "src/core/memory.rs",
        "remember_git_capture_commit_input",
        "\"resolve commit ref\",",
        "Empty git output yields no first line. The default exists only to reach the guard three lines below -- `if commit_sha.is_empty() { return Err(remember_usage_error(\"git did not resolve commit ref\")) }` -- so a git invocation that produced nothing is reported rather than treated as a commit.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-GIT-ROOT",
        "src/core/memory.rs",
        "remember_git_root",
        "let root = root.lines().next().unwrap_or_default().trim();",
        "Same shape and the same immediate guard on the very next line: `if root.is_empty() { return Err(..) }`. An empty rev-parse result becomes a usage error, never a workspace root.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-GIT-SYMBOL",
        "src/core/memory.rs",
        "sanitize_git_capture_symbol",
        ".split(['(', '<', '{', ':', '='])",
        "UNREACHABLE and guarded anyway: str::split always yields at least one element, so `.next()` is always Some, and `if symbol.is_empty()` immediately below catches the empty case regardless.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-GLOBAL-SCOPE-TAGS",
        "src/core/memory.rs",
        "remember_tags_with_global_scope",
        ".filter(|tag| !tag.is_empty())",
        "A remember call with no tags has no tags. The chain already drops empty entries, so an absent list and a list of blanks collapse to the same empty vector by construction rather than by this default.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-BATCH-NO-TYPED-FIELDS",
        "src/core/memory.rs",
        "remember_batch_typed_field_assignments",
        "let Some(value) = object.get(\"fields\") else {",
        "Two sites, multiplicity 2: `fields` absent, and `fields` explicitly null. Both mean the batch line declares no typed field assignments. The MALFORMED case is separated out and reaches neither -- a `fields` value that is neither null nor an object returns RememberBatchLineError with remember_invalid_json.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-BATCH-EMPTY-FIELDS",
        "src/core/memory.rs",
        "remember_batch_typed_field_assignments",
        "if fields.is_empty() {",
        "The third case in the same function and a SEPARATE rule rather than a third site of the one above, because the window between them does not overlap and because it is a different input: `fields` present and a valid object, but carrying no entries. Same conclusion -- no typed field assignments -- reached after the object shape has already been validated.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-LIST-UNTAGGED",
        "src/core/memory.rs",
        "list_memories",
        "let tags = tags_by_memory.get(&m.id).cloned().unwrap_or_default();",
        "A map miss is an untagged memory. The load failure takes a different path entirely: `match conn.get_memory_tags_batch(&page_ids)` returns MemoryListReport::error on Err, so the batch error is surfaced to the caller rather than degrading into an empty tag map. This function returns a report rather than a Result, which is why it is a `match` and not `?`.",
    ),
    allowed_in(
        "NSF-CURATE-RECIPE-NO-PROPOSED-CONTENT",
        "src/core/curate.rs",
        "apply_curation_candidate_with_recipe",
        "crate::core::plan::recipe_text(",
        "A candidate with no proposed content produces no recipe text. recipe_text is redact_content over the input, and redacting nothing yields nothing -- no value is invented for the empty case.",
    ),
    allowed_in(
        "NSF-CURATE-AUDIT-DETAILS-PARSE",
        "src/core/curate.rs",
        // 8a7516a59 moved the body of audited_source_memory_ids_for_rule_candidate
        // into this function unchanged; the wrapper now only passes `false`.
        // Same for the two rules below.
        "source_memory_ids_for_rule_candidate_with_audits",
        "serde_json::from_str(entry.details.as_deref().unwrap_or_default())",
        "The default feeds a PARSER THAT REJECTS IT. serde_json::from_str(\"\") is an error, mapped immediately to invalid(\"malformed audit details\")?, so an audit row with no details fails the verification instead of passing it with an empty document.",
    ),
    allowed_in(
        "NSF-CURATE-AUDIT-CONTENT-HASH",
        "src/core/curate.rs",
        "source_memory_ids_for_rule_candidate_with_audits",
        "!= blake3::hash(",
        "Absent proposed content hashes as empty, and that hash is COMPARED against the recorded proposedContentHash; a mismatch returns invalid(\"audit does not describe this proposal\"). The empty hash cannot falsely verify a proposal that had content, and when the recorded hash is itself the hash of empty the two agree correctly.",
    ),
    allowed_in(
        "NSF-CURATE-DERIVATION-REF-HASH",
        "src/core/curate.rs",
        "source_memory_ids_for_rule_candidate_with_audits",
        "reference[\"contentHash\"].as_str().unwrap_or_default(),",
        "The reference's IDENTITY is validated strictly on the two lines above -- a missing `id` is invalid(\"missing memory ID\"), and a non-memory kind or unparseable MemoryId is invalid(\"invalid memory reference\"). Only the supplementary content hash defaults, and an empty string is not a valid blake3 hash, so it records \"this audit reference carried no content hash\" rather than a value that could falsely match one.",
    ),
    allowed_in(
        "NSF-CURATE-LINK-PAYLOAD-MEMORY-IDS",
        "src/core/curate.rs",
        "parse_suggested_link_payload",
        "let memory_b = parsed",
        "Two sites, multiplicity 2. Both defaults exist to reach the explicit pair guard below: `if memory_a.is_empty() || memory_b.is_empty() || memory_a == memory_b { return Err(validation_issue(\"link_candidate_pair_invalid\", ..)) }`. A payload missing either id is rejected with a named validation issue and a repair command.",
    ),
    allowed_in(
        "NSF-CURATE-LINK-PAYLOAD-RELATION",
        "src/core/curate.rs",
        "parse_suggested_link_payload",
        "let relation = match relation_raw {",
        "The empty string reaches a match over the three known relations and falls to the `other` arm, which returns validation_issue(\"link_candidate_relation_invalid\") naming the offending value. An absent relation is refused, never defaulted to `related`.",
    ),
    allowed_in(
        "NSF-CLI-MESH-LANE-GRANT-BINDINGS",
        "src/cli/mesh.rs",
        "prepare_lane_grant_preview_for_state",
        "let bindings = config",
        "A workspace with no peer-group bindings configured has none, and the preview computes over an empty slice. This reads an Option FIELD of an already-parsed config; no fallible load is involved, so there is no error being merged into the empty case.",
    ),
    allowed_in(
        "NSF-CLI-MESH-PROBE-SELF-IDENTITY",
        "src/cli/mesh.rs",
        "build_tailscale_autodiscovery_report_from_local",
        "let requester_tags = local",
        "Two sites, multiplicity 2: our own node key and advertised tags, taken from the local tailscale probe report. Both default when `local` is None, which means the local probe did not run -- and that case is already declared downstream, where autodiscover_tailscale_peers returns a degraded report reading \"Tailscale peer list was unavailable because the local probe did not run\". The direction is also safe on the wire: an empty node key cannot appear in any peer's respond-allowlist, so an identity-less probe is refused by the receiver rather than admitted. NOT to be confused with the denylist in the same function, which is bd-xwzeh and is a must_fix.",
    ),
    allowed_in(
        "NSF-CLI-MESH-IMPORT-BINDINGS",
        "src/cli/mesh.rs",
        "import_mesh_artifact_with_final_config_check_hook",
        "let bindings = config.mesh.peer_group_bindings.clone().unwrap_or_default();",
        "Same config field as the lane-grant preview, same argument: absent bindings are no bindings, read from a config already in hand. An import with no group bindings resolves no peer group, and the decision path that follows denies rather than assumes one -- see the sibling denial record in denied_import_event.",
    ),
    allowed_in(
        "NSF-CLI-MESH-DENIED-EVENT-PRODUCER",
        "src/cli/mesh.rs",
        "denied_import_event",
        "workspace_scope_decision: MeshImportDecisionKind::Deny,",
        "The default fills a field of a record whose decision is ALREADY Deny with allowed: false. It records which producer was denied; an event carrying no producer id records none. Nothing about the denial depends on this value, so the empty string cannot widen a permission.",
    ),
    allowed_in(
        "NSF-DAEMON-MEMORY-READ-WORKSPACE",
        "src/daemon/server.rs",
        "dispatch_memory_read",
        "let workspace = fs::canonicalize(request.workspace_id.as_deref().unwrap_or_default())",
        "The default is handed straight to fs::canonicalize, which fails on the empty path, and the failure is mapped to \"Workspace is unavailable\" and returned with `?`. A request with no workspace id is rejected on this very line rather than resolved against some default directory. The comment above states the surrounding contract: authorization has already checked the envelope's workspace and all filesystem input is resolved from it.",
    ),
    allowed_in(
        "NSF-DAEMON-AMBIENT-CONTEXT-TEXT",
        "src/daemon/server.rs",
        "dispatch_memory_read",
        ".pointer(\"/data/ambientContext/text\")",
        "A response carrying no ambient-context text yields no markdown. This is a rendering field read out of a response that has already succeeded, not a recovery from one that failed.",
    ),
    allowed_in(
        "NSF-DAEMON-SEARCH-RELEVANCE-RANGE",
        // bd-amhns: was "src/daemon/server.rs". `validate_canonical_search_result`
        // was extracted into its own module; server.rs no longer contains this
        // site (checked: zero occurrences there). The reason below still holds
        // VERBATIM because the guard it cites moved with the function -- the
        // `for field in ["score", "relevanceScore"]` loop with its ok_or_else(..)?
        // and is_finite() checks sits immediately above the site, and the
        // 0.0..=1.0 range check immediately below. Repairing the key, not the
        // judgement.
        "src/daemon/search_result_contract.rs",
        "validate_canonical_search_result",
        "let relevance = result[\"relevanceScore\"].as_f64().unwrap_or_default();",
        "UNREACHABLE, and the guard is four lines above: `for field in [\"score\", \"relevanceScore\"]` requires each to be present and numeric via ok_or_else(..)? and then finite. By this line relevanceScore is guaranteed a finite number. Worth stating because the default would otherwise be dangerous rather than merely wrong -- 0.0 sits INSIDE the 0.0..=1.0 range checked on the next line, so a missing score would have validated instead of failing. The required-field loop is what makes that unreachable.",
    ),
    allowed_in(
        "NSF-DAEMON-TXN-BATCH-EMPTY",
        "src/daemon/server.rs",
        "execute_daemon_txn_batch",
        "let Some(first) = entries.first() else {",
        "An empty batch has no results. Every entry is parsed with parse_daemon_txn_batch_entry(operation)? BEFORE this point, so a batch that is non-empty but malformed returns an error rather than reaching this early return; the empty case is genuinely empty input.",
    ),
    // bd-8a19j: retired after resolved_search_fusion_weights became fallible.
    // Production, diagnostic search, and shadow tuning now propagate config
    // failures instead of treating them as absent ranking configuration.
    allowed_in(
        "NSF-CORE-INDEX-RULE-PER-RULE-MAPS",
        "src/core/index.rs",
        "rule_documents",
        "let tags = tags_by_rule.remove(&rule.id).unwrap_or_default();",
        "Two adjacent per-rule lookups, multiplicity 2, and the same construction already accepted for ask_corpus: both maps come from list_rule_tags_for_workspace / list_rule_source_memory_ids_for_workspace whose errors are propagated by `?` before the loop, and both are keyed by rule id over the same workspace, so a miss is a rule with no tags or no sources.",
    ),
    allowed_in(
        "NSF-CORE-INDEX-EMBEDDER-LOG-DIMENSION",
        "src/core/index.rs",
        "active_remote_embedder",
        "\"remote embedding backend active\"",
        "A tracing::info! FIELD, not a value any decision reads. An embedder whose settings declare no dimension logs 0. Recorded rather than waved through because a 0 in a log line does read as a measurement -- the mitigation is that this line fires only on Ok(Some(embedder)), so it reports an ACTIVE backend whose dimension is simply unset, and nothing downstream consumes the logged number.",
    ),
    allowed_in(
        "NSF-CORE-INDEX-DEGRADED-CODE-OPTIONAL",
        "src/core/index.rs",
        "from_json",
        ".get(\"degradedCode\")",
        "A record with no degradedCode has none. Note the deliberate contrast two lines above: requestCount uses `.unwrap_or(1)`, an explicit non-default choice, so this file distinguishes \"absent means empty\" from \"absent means one\" rather than defaulting reflexively.",
    ),
    allowed_in(
        "NSF-CORE-RESUME-DECISION-TOPIC",
        "src/core/resume.rs",
        "collect_revisit_decisions",
        "let topic = typed_fields.as_ref().map_or_else(",
        "An untyped decision memory with no `Topic:` line has no topic, and the revisit entry renders it empty rather than inventing one. Note the TYPED branch three lines below falls back to the memory content instead, so the two branches disagree deliberately: a typed decision always has something to show, an untyped one without the line has nothing.",
    ),
    allowed_in(
        "NSF-CORE-RESUME-DECISION-CHOSEN",
        "src/core/resume.rs",
        "collect_revisit_decisions",
        "let chosen = typed_fields.as_ref().map_or_else(",
        "Two sites, multiplicity 2: `chosen` read from an untyped memory's `Chosen:` line and from a typed sidecar field. LEFT AS DEBT IN TRANCHE 3, where the open question was whether an empty `chosen` reads as a decision that chose nothing. Resolved: collect_revisit_decisions builds a REVISIT list, whose purpose is to surface decisions needing another look, so a decision whose choice cannot be read belongs in it and the empty string is not load-bearing for any action. Separated from the topic rule because their context windows do not overlap and because they are different fields.",
    ),
    allowed_in(
        "NSF-CORE-RESUME-ADMISSION-TAGS",
        // bd-amhns: was "src/core/resume.rs" / `build_resume_report`. The site
        // moved to src/core/resume_snapshot.rs:148 inside `load_with_boundary`,
        // where the fragment below appears verbatim. The reason is unchanged and
        // still holds -- it argues about what ResumeAdmissionBoundary::admit
        // does with an empty tag slice, which the move does not affect. Key
        // repair, both halves of it.
        "src/core/resume_snapshot.rs",
        "load_with_boundary",
        "let memory_tags = tags.get(&memory.id).map(Vec::as_slice).unwrap_or_default();",
        "ALSO LEFT AS DEBT IN TRANCHE 3, where I could not prove the fail-open direction. Proved now: the empty slice reaches ResumeAdmissionBoundary::admit, which returns None unless scope.memory_in_scope_with_tags holds, and tags matter in exactly one branch -- MemoryScope::Global, where it is memory_tags_include_global_scope(tags). Empty tags make that FALSE, so an untagged memory is EXCLUDED from the resume, not admitted. Under Swarm and Workspace scope the branch returns true regardless of tags, so the empty slice changes nothing. Fail-closed either way. The tags map's own load error is propagated before this point.",
    ),
    allowed_in(
        "NSF-SWARM-AUTHORITY-SNAPSHOT-HASH",
        "src/core/swarm_next_action.rs",
        "work_packet_source_authority_snapshot_from_gate",
        "let hash = blake3::hash(&hash_input).to_hex().to_string();",
        "serde_json::to_vec over a tuple of plain data references. Serialization of these types cannot fail in practice -- there is no custom Serialize that errors and the writer is a Vec -- so the default is unreachable. Stated rather than assumed because the consequence WOULD be sharp if it were reachable: every failure would hash the same empty byte string, so two different snapshots would share a provenance hash.",
    ),
    allowed_in(
        "NSF-SWARM-AUTHORITY-DROPPED-SECTIONS",
        "src/core/swarm_next_action.rs",
        "source_authority_requested_candidate_beads_record",
        "dropped_sections: (!matches!(state, \"ready\" | \"stale_fallback\"))",
        "The default is the empty list produced when the state IS ready or stale_fallback -- i.e. nothing was dropped. `.then(..)` builds the list only for the not-ready case, so the empty vector is the true answer rather than a stand-in.",
    ),
    allowed_in(
        "NSF-SWARM-AUTHORITY-CONTRADICTION-ID",
        "src/core/swarm_next_action.rs",
        "source_authority_contradictions",
        "let candidate_id = candidate_evidence",
        "UNREACHABLE: the enclosing block is entered only when `candidate_evidence.is_some_and(|evidence| evidence.lookup_outcome == \"candidate_contradicted\")`, so candidate_evidence is Some here and the map yields a value. Worth noting because the id is hashed immediately, and a default would have hashed the empty string into a contradiction record.",
    ),
    allowed_in(
        "NSF-SWARM-REPAIR-PLAN-PROVENANCE-HASH",
        "src/core/swarm_next_action.rs",
        "swarm_repair_plan_provenance_hash",
        "let bytes = serde_json::to_vec(&material).unwrap_or_default();",
        "UNREACHABLE BY TYPE: `material` is a serde_json::Value built by the json! macro, and serializing a Value cannot fail -- its Serialize impl has no error path and the writer is a Vec. If it could, every failure would hash identical empty bytes and distinct plans would share a provenance hash, which is why this is recorded rather than passed over.",
    ),
    allowed_in(
        "NSF-CORE-DOCTOR-INSTALL-PATH-SUFFIX",
        "src/core/doctor.rs",
        "ee_install_path_version_summary",
        ".map(|path| format!(\" at {path}\"))",
        "Two sites, multiplicity 2: an install entry with no path contributes no \" at <path>\" suffix. The sibling field on the very next line uses `.unwrap_or(\"unknown\")` for a missing version, so this function already distinguishes a field whose absence needs a NAME from one whose absence needs nothing.",
    ),
    allowed_in(
        "NSF-CORE-DOCTOR-ERROR-REPAIR-TEXT",
        "src/core/doctor.rs",
        "check_database",
        "\"{} Read recovery: {}\",",
        "An error that carries no repair hint contributes no repair text. The diagnostic still names the error itself via error.message(), so the absent hint costs a suggestion rather than the finding.",
    ),
    allowed_in(
        "NSF-CORE-MODEL-DEGRADATION-REPAIR",
        "src/core/model.rs",
        "model_degradations_data_json",
        "entry.repair.unwrap_or_default(),",
        "A degradation with no repair command aggregates as an empty repair string; the code, severity and message are all supplied explicitly on the lines above. Same reading as the CLI degradation-repair rules.",
    ),
    allowed_in(
        "NSF-CORE-MODEL-INDEX-PROBE-METADATA",
        "src/core/model.rs",
        // bd-amhns: was `build_model_lifecycle_report`. Now wrapped as
        // `..._with_index_status`; the fragment is present verbatim at
        // model.rs:1090 and the reason still describes it. Key repair only.
        "build_model_lifecycle_report_with_index_status",
        "let mut index_metadata = index_status",
        "Two `.ok()` calls collapse here, and they are honest ONLY because the line this fragment names captures the error first: index_probe_error holds the probe failure as a string and is reported separately, so the empty metadata is accompanied by a stated reason rather than standing in for one. Delete that capture and this becomes a silent fallback.",
    ),
    allowed_in(
        "NSF-CORE-MODEL-CONTENT-HASH-PREFIX",
        "src/core/model.rs",
        "fetch_bundled_embedding_model",
        ".and_then(|hash| hash.strip_prefix(\"blake3:\"))",
        "A registry entry with no content hash, or one not carrying the blake3: prefix, yields an empty hash string. An empty string is not a valid blake3 digest, so it cannot falsely match a computed one -- the failure direction is a comparison that does not hold, not a verification that wrongly passes.",
    ),
    allowed_in(
        "NSF-CORE-SEARCH-ATTRIBUTION-SUFFIX",
        "src/core/search.rs",
        "human_summary_with_preview",
        "let attribution = team_search_attribution_suffix(hit).unwrap_or_default();",
        "A hit with no team attribution contributes no suffix to the human line. Rendering only; the structured surfaces carry attribution as its own field.",
    ),
    allowed_in(
        "NSF-CORE-SEARCH-PACK-SECTION-DEFAULT",
        "src/core/search.rs",
        "search_pack_section",
        "pack_section_for_level_and_kind(level.unwrap_or_default(), kind.unwrap_or_default())",
        "A hit with no level or kind matches none of the specific arms and falls to the catch-all `_ => PackSection::Artifacts`, which is the general bucket the match was written to end in. The empty strings route to the default section rather than claiming a specific one such as Failures or Evidence.",
    ),
    // The seven two-finding files. FRAGMENTS PICKED FROM THE COMPUTED +/-4
    // WINDOW rather than by reading the surrounding code -- see the note in the
    // match-count ledger. src/mesh/team.rs is deliberately absent: its two
    // findings are bd-coxn1 and stay as debt while the trace is unfinished.
    allowed_in(
        "NSF-CLI-PLAN-RECIPE-SAVED-ID",
        "src/cli/mod.rs",
        "handle_plan_recipe_save",
        "\"Saved draft recipe {}. Steps were retained without execution.\\n\",",
        "A human confirmation line rendered from `data` that this command just produced. The branch is reached only after a save, and the machine surface built two lines below from the same `data` carries the recipe object unmodified -- so if an id were ever absent it is visible there rather than hidden by this line.",
    ),
    allowed_in(
        "NSF-CLI-ASK-QUESTION-REQUIRED",
        "src/cli/mod.rs",
        "handle_ask",
        "args.question.clone().unwrap_or_default()",
        "LEFT AS DEBT IN TRANCHE 5 and resolved here: the default is guarded three lines below by `if question.trim().is_empty()`, which returns DomainError::Usage. An ask with no question is rejected, never sent as an empty query.",
    ),
    allowed_in(
        "NSF-CORE-DECIDE-CHOSEN-FIELD",
        "src/core/decide.rs",
        "decision_fields_from_memory",
        "let chosen = string_field(&fields, \"chosen\").unwrap_or_default();",
        "LEFT AS DEBT IN TRANCHE 2. A decision memory with no typed sidecar, or a sidecar without `chosen`, has no recorded choice. The empty string is not load-bearing downstream: its only use is `alternatives`, which filters options unequal to it, so an empty chosen simply filters nothing. Resolved on the same reading as the resume revisit list -- a decision whose choice cannot be read is reported as unreadable rather than as a decision that chose nothing.",
    ),
    allowed_in(
        "NSF-CORE-DECIDE-RATIONALE-FIELD",
        "src/core/decide.rs",
        "decision_fields_from_memory",
        "rationale: string_field(&fields, \"rationale\").unwrap_or_default(),",
        "The same absence one field over, and a SEPARATE rule because the two windows do not overlap. Note the two fields immediately below it, `supersedes` and `revisit_by`, keep their Option -- so this struct distinguishes fields whose absence must stay visible from ones rendered as empty text.",
    ),
    allowed_in(
        "NSF-CORE-HANDOFF-TOPOLOGY-POSTURE-SUFFIX",
        "src/core/handoff.rs",
        "add_proof_broker_summary_to_resume",
        ".and_then(proof_broker_topology_resume_posture)",
        "An empty SUFFIX appended to a status line when the summary carries no topology-recurrence posture. The `.map` builds \" {posture}\" only when one exists, so absence appends nothing.",
    ),
    allowed_in(
        "NSF-CORE-HANDOFF-KNOWN-BLOCKERS",
        "src/core/handoff.rs",
        "proof_broker_topology_resume_posture",
        "let known_blockers = if known_blockers.is_empty() {",
        "The default feeds the emptiness test on the line this fragment names, which renders the explicit sentinel \"none\". Absent blocker evidence is reported as \"none\" rather than as an empty field the reader must interpret.",
    ),
    allowed_in(
        "NSF-CORE-LAB-SCALE-FIXTURE-INDEX",
        "src/core/lab.rs",
        "scale_fixture_record",
        "let topic = SCALE_ENVELOPE_TOPICS[topic_index].to_owned();",
        "Two sites, multiplicity 2. UNREACHABLE: each value is `usize::try_from((ordinal - 1) % CONST.len() as u64)`, and a modulo by a non-zero constant length is always less than that length, so it always fits a usize. Both results are then used only to index the same constant arrays they were derived from, so even a zero would be a valid index rather than an out-of-range one.",
    ),
    allowed_in(
        "NSF-CORE-SUPPORT-TRIPWIRE-COUNT",
        "src/core/support_bundle.rs",
        "local_cargo_tripwire_blocking_count",
        "let explicit_count = process_scan",
        "A process scan carrying no `count` field contributes no explicit count -- and crucially this does NOT blind the tripwire, because blocking_rows is computed independently from the detectedLocalBuilds array on the lines below, filtering out the informational policy statuses. The two sources are combined, so an absent count still leaves the row-derived count to fire.",
    ),
    allowed_in(
        "NSF-CORE-SUPPORT-PACK-REPLAY-ID",
        "src/core/support_bundle.rs",
        "pack_replay_record_summary",
        "let raw_pack_id = row_text(row, 0).unwrap_or_default();",
        "A row with no pack id in column 0 yields an empty id, which is then passed to get_pack_record and matched -- an empty id finds no record and takes the not-found arm rather than resolving to some other pack.",
    ),
    allowed_in(
        "NSF-MESH-FOREGROUND-CONTACT-FALLBACK-HELLO",
        "src/mesh/foreground_cli.rs",
        "contact_peer",
        "Err(_) => match exchange_bootstrap_hello(address, self.timeout, {",
        "The fallback arm after the primary sync failed: a payload that does not deserialise yields a DEFAULT hello, used only to establish whether the peer is reachable. The Ok arm records nothing but `contacted: true` -- no events are imported and no identity is asserted -- and a default hello carries no credential a peer could authenticate, so it cannot gain access it would otherwise be refused.",
    ),
    allowed_in(
        "NSF-MESH-FOREGROUND-SYNC-BINDINGS",
        "src/mesh/foreground_cli.rs",
        "persist_sync_round_events",
        "let bindings = workspace_config(std::path::Path::new(&snapshot.workspace_path))",
        "A workspace with no peer-group bindings configured has none. Reading an Option field of a config, not a fallible load. Note the comment directly below, added when bd-1jpg7 was fixed in this function: the own-origin id is now resolved once and FAILS CLOSED if the members table cannot be read -- so the genuinely dangerous default in this function is gone and this one is a config absence.",
    ),
    // The singles. EVERY fragment below is the finding's own line, chosen by the
    // anchor rule in the match-count ledger rather than by reading the code.
    allowed_in(
        "NSF-CORE-AGENTSMD-ABBREVIATION-WORD",
        "src/core/agentsmd.rs",
        "ends_with_abbreviation",
        ".unwrap_or_default();",
        "UNREACHABLE: str::rsplit always yields at least one element. The empty string would also be harmless -- it has length 0 so the single-uppercase-letter test fails, and it matches none of the abbreviation literals.",
    ),
    allowed_in(
        "NSF-CORE-ASK-NEAREST-EVIDENCE-SAMPLE",
        "src/core/ask.rs",
        "evaluate_ask_inner",
        ".unwrap_or_default();",
        "UNREACHABLE: this is the `else` of `if nearest_evidence.is_empty()`, and the empty case has its own message (\"no memory mentions X; the corpus has no stored evidence\"). So `.first()` is Some here, and the hint never renders an empty sample beside the words \"nearest evidence\".",
    ),
    allowed_in(
        "NSF-CORE-CONFORMAL-CALIBRATION-SCORES",
        "src/core/conformal.rs",
        "load_conformal_nonconformity_scores",
        "read_conformal_calibration(file, CONFORMAL_CALIBRATION_MAX_BYTES).unwrap_or_default()",
        "A read failure yields no residuals, the same as the absent-file path two lines above. That merge is acceptable ONLY because the consumer declares it: why_conformal_confidence_intervals counts the residuals and, below MIN_WHY_CONFORMAL_CALIBRATION_SAMPLES, reports status \"conservative_insufficient_calibration\" with quantile 1.0 -- the widest interval. So an unreadable calibration file produces a conservative, explicitly-labelled answer rather than a confident wrong one. RESIDUAL, stated rather than hidden: an operator cannot distinguish \"no calibration file\" from \"calibration file unreadable\", since both report insufficient calibration.",
    ),
    allowed_in(
        "NSF-CORE-CONTEXT-ZERO-LIMIT",
        "src/core/context.rs",
        "admit_recent_context_memories_with_connection",
        "return Ok(Vec::new());",
        "A caller asking for zero memories gets zero. The guard is the explicit `if limit == 0` directly above, so this is a requested empty result and not a failed query.",
    ),
    allowed_in(
        "NSF-CORE-JSONL-IMPORT-NO-LINKS",
        "src/core/jsonl_import.rs",
        "prepare_links",
        "return Ok(Vec::new());",
        "An import with no links prepares none, guarded by the explicit `if parsed.links.is_empty()` above. A malformed link takes a different path entirely -- this function returns Vec<JsonlImportError> on the error side.",
    ),
    allowed_in(
        "NSF-CORE-LEARN-PROPOSED-CONTENT-HASH",
        "src/core/learn.rs",
        // bd-amhns: was `propose_experiments`. The site did not move and the
        // reason below is unchanged -- the enclosing function is
        // `propose_experiments_with_boundary` (declared at learn.rs:2981), so
        // the scope key had drifted and this rule matched nothing while its
        // site reported as unclassified. Repairing the key, not the judgement.
        "propose_experiments_with_boundary",
        "\"proposedContentHash\": blake3::hash(input.proposed_content.as_deref().unwrap_or_default()",
        "A proposal with no content hashes as empty, and that is CONSISTENT rather than fabricated: the verifier recomputes the identical expression (curate's audited_source_memory_ids_for_rule_candidate compares against blake3::hash(stored.proposed_content.as_deref().unwrap_or_default())), so writer and reader agree on what the hash of an absent body is. The hash is a binding between the audit row and the proposal, not an assertion that content existed.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-DEBT-UNPARSEABLE-AGE",
        "src/core/memory_debt.rs",
        "detect_contradicted",
        ".unwrap_or_default();",
        "A memory whose updated_at will not parse yields age 0, and the guard below (`if age_days < CONTRADICTION_WINDOW_DAYS { return; }`) then SKIPS it. So an undateable memory is not flagged as contradiction debt. The direction is to claim less than the evidence supports, which is the right bias for a debt detector that would otherwise assert staleness it cannot date.",
    ),
    allowed_in(
        "NSF-CORE-OUTCOME-NO-QUARANTINE",
        "src/core/outcome.rs",
        "record_outcome_inner",
        ".unwrap_or_default();",
        "No quarantine means no quarantine degradations to report. The `.map` builds the degradation vector only when a (cause, summary) exists, so the empty vector is the true state rather than a swallowed one. The comment above notes this is the dry-run path, which reports the same shape without persisting candidate ids.",
    ),
    allowed_in(
        "NSF-CORE-PLAN-RECIPE-NAME-FIRST-LINE",
        "src/core/plan.rs",
        "procedural_rule_entry",
        ".unwrap_or_default()",
        "The recipe name is the first line of the rule content, truncated to 120 chars. A rule with empty content has no first line and gets an empty name -- str::lines() yields nothing for an empty string, which is the only way to reach this.",
    ),
    allowed_in(
        "NSF-CORE-TAILSCALE-CHUNK-SIZE-TOKEN",
        "src/core/tailscale_probe.rs",
        "decode_chunked_body",
        "let size_token = size_line.split(';').next().unwrap_or_default().trim();",
        "UNREACHABLE (str::split always yields one element) and safe regardless: the token goes to from_str_radix, whose failure rejects the chunk. The same construct and the same argument as the responder broker's chunk decoder.",
    ),
    allowed_in(
        "NSF-CORE-WORKSPACE-RESERVATION-EXPIRY",
        "src/core/workspace.rs",
        "beads_reservations_from_agent_mail_input",
        "expires_ts_rfc3339: reservation.expires_at.clone().unwrap_or_default(),",
        "A reservation that agent-mail reports without an expiry is projected with an empty expiry string, which reads as \"no expiry recorded\". It is a projection of an upstream record into the beads shape; nothing here computes expiry or compares timestamps, so an empty value cannot make a lease look live.",
    ),
    allowed_in(
        "NSF-DB-PACK-HISTORY-RECOVERY-KEYS",
        "src/db/mod.rs",
        "insert_pack_history_rows_for_recovery",
        "Value::Text(baseline.task_key.clone().unwrap_or_default()), Value::Text(baseline.pack_id",
        "A recovery insert writes the baseline's optional keys as empty text when the baseline carries none. This is the RECOVERY path reconstructing history rows from whatever a damaged baseline still has; writing an empty key preserves the row and its other columns rather than dropping the record, and an empty task key cannot collide with a real one in a lookup.",
    ),
    allowed_in(
        "NSF-HOOKS-HARNESS-COMMAND-TEMPLATE",
        "src/hooks/installer.rs",
        "harness_conformance_event_payload",
        "let command = case.input.command_template.clone().unwrap_or_default();",
        "A conformance case that declares no command template has none, and the payload records that. This builds a describing payload for a harness case, not a command to execute.",
    ),
    allowed_in(
        "NSF-MESH-RESPONDER-AUDIT-EVENTS-LOCK",
        "src/mesh/responder_broker.rs",
        "recent_audit_events",
        ".unwrap_or_default()",
        "The default fires when the runtime mutex is POISONED -- i.e. a thread panicked while holding it -- and returns no recent audit events. Recorded plainly rather than waved through: this UNDER-REPORTS, and a reader of an empty audit list cannot tell a quiet broker from a poisoned one. It is accepted because the accessor returns Vec with no error channel and a poisoned lock is already a reported-elsewhere catastrophic state, but it is the weakest allow in this file.",
    ),
    allowed_in(
        "NSF-MODELS-VERIFICATION-EXECUTABLE-HASH",
        "src/models/verification.rs",
        "validate_v2_artifact_manifest_bindings",
        "executable.unwrap_or_default(),",
        "An absent executable hashes to something that cannot match the advertised command hash, and the result is `.ok_or_else(|| mismatch(..))?`. The advertised hash itself is separately REQUIRED three lines above with ok_or_else(mismatch(\"command_hash is missing\")), so the validator refuses rather than passing on an empty binding.",
    ),
    allowed_in(
        "NSF-OUTPUT-WHY-DEGRADED-REPAIR",
        "src/output/mod.rs",
        "why_degraded_json",
        "entry.repair.as_deref().unwrap_or_default(),",
        "A degradation with no repair command renders an empty repair string; code, severity and message are all supplied explicitly on the lines above. Same reading as the CLI and model degradation-repair rules.",
    ),
    allowed_in(
        "NSF-PACK-CACHED-EMBED-BACKEND",
        "src/pack/mod.rs",
        "from_cached_json_with_command",
        ".unwrap_or_default()",
        "A cached context whose payload carries no embed_backend, or one that does not parse as a known backend, reports the default backend. The `.parse().ok()` does discard a parse failure, which is why this is worth stating: the value is a descriptive label on a CACHED response and nothing selects an embedder from it -- the live path reads its backend from configuration, not from the cache.",
    ),
    allowed_in(
        "NSF-SERVE-RESPONSE-STATUS-LINE",
        "src/serve.rs",
        "serve_single_connection_exchange_with_state",
        "let response_status_line = rendered.wire.lines().next().unwrap_or_default().to_owned();",
        "The status line recorded for the exchange log is the first line of the rendered wire bytes. An empty wire has no first line, and the response itself is written from `rendered` on the next statement regardless -- so this affects what is logged, never what is sent.",
    ),
    // THE LAST THREE. Both remaining traces finished; neither turned out to be a
    // defect, and in both cases the empty value is a SENTINEL the consumer
    // explicitly tests for rather than a value that silently flows on.
    allowed_in(
        "NSF-MESH-TEAM-INVITE-ORIGIN-WORKSPACE",
        "src/mesh/team.rs",
        "mint_team_invite_with_store",
        "let origin_workspace_id = self_workspace_id(connection)?.unwrap_or_default();",
        "bd-coxn1, RESOLVED. self_workspace_id's db error propagates through `?`, so the default means only \"no team member row is marked is_self yet\" -- the real state of a node that has not registered itself. The empty string is then an EXPLICIT SENTINEL at the consumer: join_team_with_code_on_store passes `if granted.origin_workspace_id.is_empty() { parsed.origin_workspace_id } else { granted.origin_workspace_id }` into enroll_team_pair_peer, so the mint-side value from the invite code is used when the redeem-side value is absent. Two independent sources, non-empty preferred. THE FILING CONCERN WAS ALSO RULED OUT: this value cannot reach the mesh cache's withdrawal equality -- team.rs never hands the cache an origin id and MeshWithdrawalPurgeInput has no producer outside cache.rs. RESIDUAL, named rather than hidden: if BOTH sources are empty the peer enrols with an empty origin id, and the sibling representation in anti_entropy_protocol.rs is Option<String> matched on, which remains the cleaner spelling.",
    ),
    allowed_in(
        "NSF-MESH-TEAM-REDEEM-ORIGIN-WORKSPACE",
        "src/mesh/team.rs",
        "redeem_team_invite",
        "origin_workspace_id: self_workspace_id(connection)?.unwrap_or_default(),",
        "The redeem-side half of the same pair, and the half the explicit is_empty() check at the consumer is written for -- when this one is empty the invite code's value is substituted. Separate rule rather than a multiplicity-2 group because the two sites are 600 lines apart and play different roles: one supplies the fallback, the other is the value that may need it.",
    ),
    allowed_in(
        "NSF-STEWARD-PACK-L2-ROOT-SENTINEL",
        "src/steward/mod.rs",
        "steward_pack_l2_config",
        ".unwrap_or_default();",
        "An empty PathBuf is the sentinel for \"no L2 cache root configured\", and the sole consumer tests for it directly: steward_pack_l2_cache does `if config.root.as_os_str().is_empty() { steward_pack_l2_default_root() } else { config.root }`. This is why the line below can use an explicit `unwrap_or(DEFAULT_MAX_BYTES)` while this one defaults to empty -- the byte cap is a constant available at config-build time, the default root is computed and is resolved at use. That asymmetry was what made this worth tracing rather than assuming.",
    ),
    // ----------------------------------------------------------------------
    // bd-amhns, 2026-10-11. The judged remainder of the unclassified
    // population. APPENDED AT THE END ON PURPOSE: classify_finding is
    // first-match-wins, so appending makes these lowest priority and none of
    // them can contest a finding an existing rule already owns. Every (site,
    // fragment) pair below was verified mechanically against a
    // reimplementation of context_window() rather than by eye -- that check
    // caught two fragments I had chosen just outside their window.
    //
    // Headline from judging all 39: ZERO were correctness or safety defects.
    // The three that discard a Result's REASON while keeping safe behaviour
    // are bd-p42mq. The former load_team_members classification was removed
    // when bd-m3fe7 began preserving and reporting roster read failures.
    // ----------------------------------------------------------------------
    allowed_in(
        "NSF-DB-EVIDENCE-READER-VIEWS",
        "src/db/evidence_reader_projection.rs",
        "derive",
        "let (reader_body, reader_text) = if structured_cass {",
        "materialized_reader_views returns Option<(String, String)>, NOT Result, so there is no error here to discard. Every None means \"no materializable reader view\": project_transcript declines a non-transcript excerpt, append_bounded declines one past its size bound, and the final `(!body.is_empty()).then_some(..)` declines an empty projection. Mapping that to empty views is the documented contract three lines above -- \"A refusal is a materialized empty view\" -- and no bytes are lost either way, because span.excerpt remains the stored value and the non-CASS arm returns it verbatim. RECORDED BECAUSE I GOT IT WRONG FIRST: this site was investigated AS a suspected defect on the stated premise that the default applied to a Result. It does not.",
    ),
    allowed_in(
        "NSF-CORE-SUBSCRIBE-DELTA-TAGS",
        "src/core/subscribe_poll.rs",
        "hydrate_tags_observed",
        "delta.tags = tags.get(&delta.memory_id).cloned().unwrap_or_default();",
        "An Option from a map lookup, not a swallowed failure. get_memory_tags_batch's own error is propagated by `.map_err(storage_error)?` two lines above, so by this point the batch read has SUCCEEDED and a missing key means the memory genuinely carries no tags. The bulk reader returns rows only for memories that have tags, so absence is the ordinary case for an untagged memory and the empty Vec is its correct value rather than a fabricated one. Same construct and same reasoning as the already-accepted NSF-CORE-RESUME-ADMISSION-TAGS.",
    ),
    allowed_in(
        "NSF-CLI-CONTEXT-DELTA-RULE-PROJECTION",
        "src/cli/context_delta_evidence.rs",
        "from_rule_ledger",
        ".unwrap_or_default()",
        "Eight optional projection fields of a verified prior-pack RULE item, carried as one group with multiplicity 8. Direct parallel of NSF-CLI-CONTEXT-DELTA-EVIDENCE-PROJECTION in this same file, which is function-scoped to the sibling from_ledger with the same fragment and the same count: from_rule_ledger is near line-for-line identical to it. Each value is an Option<&serde_json::Value> cloned into a default, and serde_json::Value's Default is Value::Null, so absence is PRESERVED as null rather than replaced by a fabricated zero, rank, or empty string. The REQUIRED fields do not take this path: rule_id uses ok_or_else(invalid)? and entityRevision is additionally validated as a canonical blake3 hash, so a malformed item is an error rather than a snapshot full of nulls.",
    ),
    allowed_in(
        "NSF-CORE-RULE-ADMISSION-RELATIONS",
        "src/core/search_rule_admission.rs",
        "projections_for_workspace",
        "relations.tags.remove(&canonical).unwrap_or_default();",
        "Two sites, multiplicity 2 -- the tags map and the sources map, read one line apart. Safe because the authority-read FAILURE is handled ten lines above with an early `return BTreeMap::new();` under the comment \"Never fall back to indexed tags or source IDs\", so by this point relations was read successfully and a missing key means the rule genuinely has no tags or no sources. One fragment covers both sites: the two lines are adjacent, so line 201 falls inside the +/-4 window of each.",
    ),
    allowed_in(
        "NSF-CORE-SCOPE-RULE-SOURCE-TAGS",
        "src/core/context.rs",
        "filter_native_rule_sources_by_scope",
        "Ok(mut tags) => tags.remove(id).unwrap_or_default(),",
        "The error is NOT swallowed, and the proof is the very next line: `Err(_) => return false,`. The default applies only inside the Ok arm, to a map lookup where a memory having no tags is the ordinary case. Fragment is the full match arm, which is unique in this 98,000-line file, so the generic-fragment hazard that NSF-CLI-PACK-LEDGER-ITEM-PROJECTION warns about does not apply here.",
    ),
    allowed_in(
        "NSF-CORE-INCIDENT-FIX-ANCHORS",
        "src/core/incident_card.rs",
        "explains_a_fix",
        "let anchors = symptom.map(anchor_terms).unwrap_or_default();",
        "No error exists anywhere on this path: `symptom: Option<&str>` is a PARAMETER whose absence is a documented input state -- the doc comment says anchors come from the failure's symptom line \"when there is one\". Empty anchors are strictly CONSERVATIVE, which was measured in sentence_score rather than assumed: anchors contribute only a `+3` bonus, so losing them can only LOWER a sentence's score and never raise it, meaning a card with no symptom line can never be judged as explaining a fix more easily than one with a symptom. It is not a dead branch either -- the predicate still functions on FIX_WORDS alone, which scores 2 against a threshold of 1.",
    ),
    allowed_in(
        "NSF-CORE-PACK-FLOOR-NOT-REQUESTED",
        "src/core/context.rs",
        "filter_context_pack_candidates_by_relevance_floor",
        "let Some(floor) = relevance_floor else {",
        "relevance_floor is a PARAMETER, and this function's return type is the list of omissions the floor CAUSED. No floor requested means zero floor-omissions, which is the honest answer rather than a fallback. A MALFORMED floor takes a different path entirely: validate_relevance_floor() maps to ContextPackError::Pack and returns with `?` two lines above.",
    ),
    allowed_in(
        "NSF-CORE-PACK-EVIDENCE-SECTION-NOT-REQUESTED",
        "src/core/context.rs",
        "collect_direct_evidence_pack_candidates_with_probe",
        "if !request.sections.is_empty() && !request.sections.contains(&PackSection::Evidence) {",
        "Not a fallback at all: this honors an EXPLICIT caller filter that excluded the Evidence section, and returning evidence candidates here would violate the request. The empty-sections case is deliberately excluded from the condition, so \"no sections named\" still means \"all sections\". As above, a malformed relevance floor errors out with `?` before this point.",
    ),
    // RETIRED (bd-p42mq): NSF-CORE-PACK-EVIDENCE-BULK-HYDRATION — get_evidence_spans_with_sessions failure now pushes context_evidence_hit_unhydrated degradation instead of .unwrap_or_default().
    allowed_in(
        "NSF-CORE-PACK-EVIDENCE-PROVENANCE-CLAUSE",
        "src/core/context.rs",
        "direct_evidence_pack_candidate",
        ".map(|turn| format!(\" through its source turn {turn}\"))",
        "An optional clause in a provenance sentence. matched_through absent means the phrase \" through its source turn N\" is omitted from the why-string; no error exists on this path and nothing is fabricated in its place. The surrounding sentence is assembled from values already validated by the caller.",
    ),
    allowed_in(
        "NSF-POLICY-DOWNLOAD-SHELL-PROGRAM",
        "src/policy/mod.rs",
        "download_executed_by_shell",
        ".split(|ch: char| ch.is_whitespace() || ch == '|')",
        "PROVABLY UNREACHABLE: str::split always yields at least one item -- even the empty string splits to a single empty element -- so `.next()` is always Some and the default never applies. THE DIRECTION IS RECORDED ANYWAY, because this is a security predicate and the polarity is unforgiving: if a refactor ever made the default reachable, an empty program name makes DOWNLOAD_SHELLS.contains(&\"\") false, which means NO detection. The default sits on the FAIL-OPEN side. Justified because unreachable; written down because the next person to touch this line needs to know which way it falls.",
    ),
    allowed_in(
        "NSF-CORE-REMOTE-EMBED-ZERO-INPUTS",
        "src/core/remote_embed.rs",
        "parse_embeddings_response",
        "if data.is_empty() {",
        "Airtight by ordering: the `data.len() != expected_count` guard eight lines above returns RemoteEmbedError::MalformedResponse, so reaching this line PROVES expected_count == 0 -- the caller asked for zero embeddings and got zero. A short, long, or partially-indexed response is a different path, and the comment just below states the rule that governs it: positional compatibility holds only when the entire response omits indexes, and a partially indexed one must never be repaired by guessing.",
    ),
    allowed_in(
        "NSF-CORE-GLOBAL-FALLBACK-PRECONDITION",
        "src/core/search.rs",
        "global_store_fallback_memories",
        "if !global_store_participates_in_scope(options.memory_scope)",
        "Two explicit, deterministic preconditions read from the request: the scope does not include the global store, or the query is empty after trimming. Neither is a failure, and neither consults the store. The fragment recurs once more in this file, inside global_store_frankensearch_hits, but this rule is function-scoped and cannot reach it.",
    ),
    allowed_in(
        "NSF-CORE-GLOBAL-FALLBACK-ADMISSION",
        "src/core/search.rs",
        // Owns 0 since f53320496: the function now returns
        // `Ok((Vec::new(), None))` after each degraded.push, and the
        // `.map(..).unwrap_or_default()` this key named is gone. Retired to
        // zero in the counts ledger; the reasoning below still describes it.
        "global_store_fallback_memories",
        ".map(|(_, memories, feedback)| (memories, Some(feedback)))",
        "EXEMPLARY, and the positive control cited by bd-p42mq. The callee returns Option, not Result, and every None return is immediately preceded by a degraded.push -- scope_metadata_unavailable, global_memory_disabled, global_lane_migration_required, and scope_metadata_unavailable again. The REASON travels out through the degraded channel; only the VALUE falls back, which is exactly what a fail-soft default should look like. The genuinely untrustworthy case is separated and fails hard instead: workspace_memory_policy(..)? propagates one line above, matching the doc comment's promise that an untrustworthy privacy policy fails the request rather than enabling the lane.",
    ),
    allowed_in(
        "NSF-CORE-ASK-TARGETS-NO-PATHS",
        "src/core/ask_corpus.rs",
        "normalize_ask_targets",
        "if paths.is_empty() {",
        "No paths supplied means no normalized targets, read straight off the argument before any store access. The storage path below is a different one and propagates: get_workspace failures become corpus_storage_error through map_err(..)?.",
    ),
    allowed_in(
        "NSF-CORE-ASK-ADMISSION-EMPTY-PAGE",
        "src/core/ask_memory_admission.rs",
        "load_selected_revisions",
        "after_metadata_page(0);",
        "metadata_page(..)? has ALREADY propagated on the line above, so the read succeeded and the page is genuinely empty. The fragment deliberately names the observer call rather than the return: the zero is reported to the caller through after_metadata_page, which makes this empty result explicitly OBSERVABLE rather than silent -- the distinction the whole contract is about.",
    ),
    allowed_in(
        "NSF-DB-MEMORY-RECENT-ZERO-LIMIT",
        "src/db/memory_temporal.rs",
        "recent_with_boundary",
        "if limit == 0 {",
        "The caller asked for zero rows and gets zero. ORDER IS THE JUSTIFICATION HERE: reference(as_of)? validates the timestamp on the line BEFORE this check, so a malformed as_of is an error rather than an empty list -- had the shortcut come first, a bad timestamp with limit 0 would have been silently reported as \"no recent memories\".",
    ),
    allowed_in(
        "NSF-CORE-LEXICAL-STOPWORD-EVIDENCE-TEXT",
        "src/core/search.rs",
        "drop_stopword_only_lexical_hits",
        "(row.span.id, document.content().to_owned())",
        "Conservative in the correct direction for a FILTER, which is what makes it safe: when the text is missing, the retain predicate hits `let Some(content) = content else { return true; }` and the hit is RETAINED. The function exists to DROP stopword-only hits, so failing to read a hit's text means it cannot prove the hit is stopword-only and therefore keeps it -- it under-filters and never over-filters, so no legitimate result is silently removed. The count it does drop is reported as SearchDegradation::lexical_stopword_only_filtered. This is the third and mildest instance of the discarded-Result-reason class noted on bd-p42mq: here the fallback costs nothing at all.",
    ),
    allowed_in(
        "NSF-CORE-CASS-ERROR-NO-STABLE-CODE",
        "src/core/cass_error_recall.rs",
        "structured_error_diagnostics",
        "vec![from_ee_error(&error.code, &message)]",
        "An Option filtered on two explicit admission conditions -- a stable error code AND a non-empty message -- so no QUALIFYING error means no diagnostics, which is precisely this function's return type. The absent-envelope case is a separate early return above. The message is also redacted before use, so the empty result cannot be a redaction artifact leaking through.",
    ),
    allowed_in(
        "NSF-CORE-CURATE-CORROBORATION-NO-SOURCES",
        "src/core/curate_corroboration.rs",
        "freeze_existing",
        "candidate.source_ids = stored",
        "A None source_id becomes \"\", which splits to a single empty element that the following `.filter(|id| !id.is_empty())` removes -- so no source IDs means no source IDs, and the filter also makes the result robust to stray commas in a stored list. The default is applied to an Option<String> field, not to a read.",
    ),
    allowed_in(
        "NSF-CLI-PACK-RECORD-TASK-PATHS",
        "src/cli/mod.rs",
        "pack_record_task_path_hashes",
        "pack_record_request_value(ledger, \"taskPaths\")",
        "A DOCUMENTED COMPATIBILITY CONTRACT, stated in the comment directly above the function: \"treat old ledgers without task paths as the historical empty target set\". Absence is a ledger vintage, not a failure. The same comment records that this runs only after the central replay gate admitted both records, so validation has already happened upstream.",
    ),
    allowed_in(
        "NSF-CORE-CURATE-PLANNED-NO-DERIVED",
        "src/core/curate.rs",
        "planned_application_from_decision",
        "let shared_evidence_spans = derived",
        "An Option-driven projection: no derived input means no planned evidence attachments. The statement named by the fragment is the next one, which applies the identical pattern to shared_evidence_spans from the same Option -- so the shape is the function's established idiom rather than a one-off default. Fragment sits one line below the finding because the collect chain above it is generic.",
    ),
    allowed_in(
        "NSF-DAEMON-COMMITTED-DEGRADED-INIT",
        "src/daemon/server.rs",
        "daemon_committed_memory_json",
        "and_then(|value| value.get(\"degraded\"))",
        "ACCUMULATOR INITIALIZATION: an empty vector is the correct starting point for a list that `degraded.extend(..)` appends to immediately below, and absence of prior degradations genuinely means there were none. The report's own error path is handled further up, where it pushes a degradation of its own and yields None.",
    ),
    allowed_in(
        "NSF-CLI-EVIDENCE-WITHDRAW-XOR-GUARDED",
        "src/cli/evidence.rs",
        "handle_withdraw",
        "evidence_id: args.evidence_id.as_deref().unwrap_or_default(),",
        "UNREACHABLE: `if args.evidence_id.is_some() == args.session.is_some()` returns DomainError::Usage above, and `if let Some(session_id) = args.session.as_deref()` returns on the session branch before this line, so `args.evidence_id` is guaranteed Some here.",
    ),
    allowed_in(
        "NSF-CLI-CASS-IMPORT-REVIEW-DEGRADATIONS",
        "src/cli/mod.rs",
        "cass_import_response_v2",
        ".map(CassImportReviewReport::degradations)",
        "An optional `review: Option<&CassImportReviewReport>` contributes no review degradations when corroboration review was not requested; history and import degradations are still chained alongside.",
    ),
    allowed_in(
        "NSF-CLI-INDEX-BACKFILL-NEXT-AFTER",
        "src/cli/mod.rs",
        "handle_index_backfill_anchors",
        "report.next_after.as_deref().unwrap_or_default(),",
        "In the compact pipe-delimited summary line `INDEX_BACKFILL_ANCHORS|...|next_after`, an absent pagination cursor when the scan finished in one page renders as an empty trailing field while the JSON surface preserves `next_after: null`.",
    ),
    allowed_in(
        "NSF-CLI-OBSERVED-ASSET-GENERATIONS",
        "src/cli/mod.rs",
        "observed_store_generations",
        ".map(|generation| vec![(\"search\".to_owned(), generation)])",
        "When `status.index_generation` is None, no search-asset generation was observed, so `asset_generations` is empty rather than fabricating a generation equal to the database generation.",
    ),
    allowed_in(
        "NSF-CLI-RESOLVE-GENERATIONS-UNAVAILABLE",
        "src/cli/mod.rs",
        "resolve_store_integrity_generations",
        "supplied_assets.unwrap_or_default(),",
        "When live store generations cannot be observed, `GenerationSource::Unavailable` is returned explicitly alongside whatever caller-supplied asset generations exist.",
    ),
    allowed_in(
        "NSF-CORE-CONFLICT-PROPOSAL-NO-ADD-TAGS",
        "src/core/conflict_proposal.rs",
        "create_in_transaction",
        "let receipt = ProposalReceipt {",
        "When the planned conflict-resolution actions include no `AddTags` action for a memory, its proposal receipt records an empty added-tags list.",
    ),
    allowed_in(
        "NSF-CORE-WHY-NOT-ENTITY-REASON-CODES",
        "src/core/context_why_not.rs",
        "entity_report",
        ".map(|cause| vec![cause.code().to_owned()])",
        "An unselected entity observation with no structured omission cause yields an empty `reason_codes` vector while `message` carries the human explanation.",
    ),
    allowed_in(
        "NSF-CORE-WHY-NOT-ENTITY-PROVENANCE",
        "src/core/context_why_not.rs",
        "entity_report",
        ".map(|details| details.provenance)",
        "An entity observation without native retrieval details carries no native provenance entries; absence is preserved rather than invented.",
    ),
    allowed_in(
        "NSF-CORE-ERROR-RECALL-EVIDENCE-NO-TARGETS",
        "src/core/error_recall_evidence.rs",
        "read_with",
        "if repairs.is_empty() && proofs.is_empty() {",
        "When an error fingerprint has neither helpful repairs nor proof links after filtering harmful repairs, zero evidence cards is the true result before opening a snapshot.",
    ),
    allowed_in(
        "NSF-CORE-ERROR-RECALL-MEMORY-NO-SELECTED",
        "src/core/error_recall_memory.rs",
        "read_observed",
        "if selected.is_empty() {",
        "When no target IDs parse as canonical `MemoryId`s, returns empty before building an empty SQL IN-list.",
    ),
    allowed_in(
        "NSF-CORE-ERROR-RECALL-MEMORY-ALL-WITHHELD",
        "src/core/error_recall_memory.rs",
        "read_observed",
        "if ids.is_empty() {",
        "After `withheld_ids(connection, workspace, &ids)?` propagates any query error, if all candidate memories were withheld by scope or redaction policy, returns empty before batch hydration.",
    ),
    allowed_in(
        "NSF-CORE-ERROR-RECALL-RULES-NO-SELECTED",
        "src/core/error_recall_rules.rs",
        "read_observed",
        "if selected.is_empty() {",
        "When no target IDs parse as canonical `RuleId`s, returns empty before building an empty SQL IN-list.",
    ),
    allowed_in(
        "NSF-CORE-ERROR-RECALL-RULES-NONE-ADMITTED",
        "src/core/error_recall_rules.rs",
        "read_observed",
        "if ids.is_empty() {",
        "After the pre-admission rule query succeeded with `?`, if no candidate rules were admitted, returns empty before loading relations.",
    ),
    allowed_in(
        "NSF-CORE-ERROR-RECALL-RULES-RELATIONS",
        "src/core/error_recall_rules.rs",
        "read_observed",
        "relations.tags.remove(id).unwrap_or_default(),",
        "Two adjacent sites, multiplicity 2: `relations.tags` and `relations.sources` after `load_relations` succeeded with `?`. A map miss means the rule genuinely has no tags or source memory IDs.",
    ),
    allowed_in(
        "NSF-CORE-HANDOFF-RESERVATION-DEGRADED-CODES",
        "src/core/handoff.rs",
        "agent_mail_reservation_section",
        "\"degradedCodes\": source.map(|source| source.degraded.iter().map(|entry| &entry.code).collect::<Vec<_>>()).unwrap_or_default(),",
        "When no coordination source wrapper was provided, `degradedCodes` is empty while the section's `verified` confidence and unverified-evidence guidance stay explicit.",
    ),
    allowed_in(
        "NSF-CORE-IMPACT-GRAPH-ANCHOR-BUDGET",
        "src/core/impact_graph.rs",
        "anchors",
        "self.phase.truncated = true;",
        "When the per-phase source row budget (`SOURCE_LIMIT`) is exhausted, `self.phase.truncated = true` records the truncation explicitly before returning no further rows.",
    ),
    allowed_in(
        "NSF-CORE-INDEX-EMPTY-VERIFIED-REVISION",
        "src/core/index.rs",
        "build_empty_index",
        "delta::verified_embedder_identity(",
        "Two sites, multiplicity 2 (fast and quality vector tiers). As documented in the comment above, an unverified producer may represent an empty vector index header while delta reuse requires a complete verified identity before appending any vectors.",
    ),
    allowed_in(
        "NSF-CORE-INDEX-DELTA-EMPTY-TEXTS",
        "src/core/index_delta_batch.rs",
        "infer_inputs",
        "if texts.is_empty() {",
        "Guarded after `validate_producer(cx, embedder, expected_identity, tier)?`, so producer validation still runs and an empty input slice yields zero embeddings without invoking the provider.",
    ),
    allowed_in(
        "NSF-CORE-MEMORY-REMEMBER-DEFERRED-NEIGHBORS",
        "src/core/memory.rs",
        "propose_curation_candidate_for_remember",
        "&& potential_cluster_size > REMEMBER_CURATION_NEIGHBOR_LIMIT + 1",
        "Tag clustering still runs when publication is deferred or every neighbor fits. Only truncation needs the search ordering. A failed lookup reports a degradation below.",
    ),
    allowed_in(
        "NSF-CORE-RULE-PLAYBOOK-COMMAND-PATTERN",
        "src/core/rule.rs",
        "extract_playbook_lessons",
        "let command_pattern = extract_command_pattern(statement).unwrap_or_default();",
        "Two sites, multiplicity 2. Playbook sentences without an extracted shell command pattern carry an empty command pattern and must qualify through `is_explicit_playbook_directive(statement)` instead.",
    ),
    allowed_in(
        "NSF-CORE-SEARCH-CALIBRATION-CACHE-HASH",
        "src/core/search.rs",
        "search_score_calibration_jsonl_cache_fingerprint",
        "content_hash: load.jsonl_hash.clone().unwrap_or_default(),",
        "Reached only in the `Present` branch after `unreadable_reason`, `!load.exists`, and `load.too_large` have all been handled by earlier arms, where `jsonl_hash` is populated from the read bytes.",
    ),
    allowed_in(
        "NSF-CORE-SUBSCRIBE-LINKS-EMPTY-PENDING",
        "src/core/subscribe_links.rs",
        "notices",
        "if pending.is_empty() {",
        "A poll with no pending memory changes has no link-endpoint invalidations to replay; checking `pending.is_empty()` avoids opening link storage unnecessarily.",
    ),
    allowed_in(
        "NSF-DAEMON-JOURNAL-DRY-RUN-ROWS",
        "src/daemon/job_journal.rs",
        "record_daemon_foreground_report",
        "if report.dry_run || run_id == \"dry-run\" {",
        "A dry-run foreground daemon report intentionally writes and returns no durable daemon job rows.",
    ),
    allowed_in(
        "NSF-DAEMON-JOURNAL-MISSING-TABLE",
        "src/daemon/job_journal.rs",
        "load_daemon_job_rows",
        "let Some(mut file) = open_existing(&path, false)? else {",
        "When the daemon job journal file does not exist yet, `open_existing` returns `Ok(None)` while symlink or I/O errors propagate through `?`.",
    ),
    allowed_in(
        "NSF-DAEMON-CONTEXT-STRING-LIST-ABSENT",
        "src/daemon/server.rs",
        "context_string_list_any",
        "let Some(key) = keys.iter().find(|key| object.contains_key(**key)) else {",
        "When none of the optional alias keys (`taskPaths` / `task_paths`) are present in the request object, returns an empty list; present malformed or blank values return `Err(invalid())` below.",
    ),
    allowed_in(
        "NSF-DB-MEMORY-TEMPORAL-RULE-RELATIONS",
        "src/db/memory_temporal.rs",
        "visit_index_rules_in_current_snapshot",
        "let rule_tags = tags.remove(&rule.id).unwrap_or_default();",
        "Two adjacent sites, multiplicity 2 (`tags` and `sources`). Both batch queries over the page's rule IDs have already propagated errors via `?`, so a map miss means the rule has no tags or source memory IDs.",
    ),
    allowed_in(
        "NSF-DB-TEST-QUERY-SQL-CAPTURE",
        "src/db/mod.rs",
        "capture_query_sql_for_test",
        "let captured = QUERY_SQL_LOG.with(|log| log.borrow_mut().take().unwrap_or_default());",
        "Test-only helper (`#[cfg(test)] fn capture_query_sql_for_test`) that initializes `QUERY_SQL_LOG` to `Some(Vec::new())` two lines above before taking the captured vector.",
    ),
    allowed_in(
        "NSF-DB-CASS-RESCREEN-STORED-METADATA",
        "src/db/mod.rs",
        "cass_evidence_rescreen_decision",
        "serde_json::from_str(span.metadata_json.as_deref().unwrap_or_default())",
        "FAILS CLOSED: the default feeds `serde_json::from_str(\"\")`, which immediately errors and maps to `malformed_evidence_input(\"invalid stored evidence security metadata\")?`.",
    ),
    allowed_in(
        "NSF-DB-CODE-ANCHOR-SOURCES-MAP-MISS",
        "src/db/mod.rs",
        "list_memory_code_anchor_sources",
        ".unwrap_or_default()",
        "After `list_memory_code_anchor_sources_batch(&[memory_id])?` succeeds, a map miss means that memory has no durable code-anchor source rows. The batch propagates schema and binding-read failures; pre-V133 stores have no source table and return an empty successful map without migration.",
    ),
    allowed_in(
        "NSF-DB-ANCHOR-REFRESH-DURABLE-BINDINGS",
        "src/db/mod.rs",
        "refresh_memory_anchor_index_batch",
        "let durable = bindings.remove(memory_id).unwrap_or_default();",
        "After `code_anchor_sources_for_memories` succeeded with `?`, a memory absent from `bindings` has no durable code-anchor bindings to merge with text-extracted anchors.",
    ),
    allowed_in(
        "NSF-DB-PREPARE-INDEX-CANONICAL-FRESHNESS",
        "src/db/mod.rs",
        "prepare_memory_index_metadata",
        "let canonical = canonical_freshness.remove(&memory_id).unwrap_or_default();",
        "After the canonical anchor query succeeded with `?`, a memory absent from `canonical_freshness` has no existing anchor rows.",
    ),
    allowed_in(
        "NSF-DB-CONSOLIDATION-METADATA-UNTAGGED",
        "src/db/mod.rs",
        "memory_consolidation_metadata_in_current_snapshot",
        "tags: tags.remove(id).unwrap_or_default(),",
        "After the `memory_tags` batch query succeeded with `?` in the current snapshot, a map miss is an untagged memory.",
    ),
    allowed_in(
        "NSF-DB-MEMORIES-BY-TAG-ZERO-LIMIT",
        "src/db/mod.rs",
        "list_memories_by_tag_bounded",
        "if limit == 0 {",
        "A caller requesting `limit == 0` gets zero rows before any SQL query is issued.",
    ),
    allowed_in(
        "NSF-EVAL-LIST-FIXTURES-MISSING-DEFAULT",
        "src/eval/runner.rs",
        "list_fixtures_allowing_missing_default",
        "if allow_missing_default && !fixture_dir.exists() {",
        "After symlink validation (`?`), when the caller explicitly opts into `allow_missing_default` for an uninitialized default fixture directory, returns an empty fixture list; existing directories propagate `discover_fixtures(fixture_dir)?`.",
    ),
    allowed_in(
        "NSF-GRAPH-SNAPSHOT-INSPECT-DEFAULT-PROJECTION",
        "src/graph/mod.rs",
        "inspect_memory_link_sources",
        "let projection = projection.unwrap_or_default();",
        "Reached only after `if let Some(snapshot) = snapshot && projection.is_none()` returned early with `source_selection_known: false`, so either `projection` is `Some` or no stored snapshot exists and the default projection thresholds are validated below.",
    ),
    allowed_in(
        "NSF-GRAPH-PACK-DNA-NEIGHBORS-ZERO-LIMIT",
        "src/graph/pack_dna_neighbors.rs",
        "select_with_checkpoint",
        "if limit == 0 {",
        "After `checkpoint(0)?`, a caller asking for zero PPR neighbors gets an empty vector without allocating a heap.",
    ),
    allowed_in(
        "NSF-OUTPUT-DOCTOR-LENS-SOURCE-MODES",
        "src/output/mod.rs",
        "gather_doctor_config_lint_findings",
        ".map(|mode| (lens.id.clone(), mode.clone()))",
        "When workspace config has no lens overrides with a `source_mode`, `lens_source_modes` is empty for lint correlation while config load/parse issues are surfaced by dedicated doctor checks.",
    ),
    allowed_in(
        "NSF-SERVE-SEARCH-DEDUPE-DEFAULT",
        "src/serve.rs",
        "serve_search_options",
        "\"/v1/search query parameter `dedupe` must be doc_id or mi.\"",
        "Omitted `dedupe` query parameter uses `SearchDedupMode::default()` while present malformed values fail closed through `serve_usage_error` and `.transpose()?`.",
    ),
    allowed_in(
        "NSF-SERVE-CONTEXT-TASK-PATHS-ABSENT",
        "src/serve.rs",
        "serve_context_options",
        "let task_paths = request.query.get(\"taskPath\").cloned().unwrap_or_default();",
        "Omitted `taskPath` query parameter yields no task paths, while present blank values are rejected on the next line by `is_effectively_empty_query_value`.",
    ),
    allowed_in(
        "NSF-SERVE-PARSE-OPTIONAL-QUERY-PARAMS",
        "src/serve.rs",
        "parse",
        ".transpose()?",
        "Three optional query parameters in `parse` (`speed`, `sourceMode`, `memoryScope`), multiplicity 3: omitted parameters take their documented defaults while malformed present values fail closed through `serve_usage_error` and `.transpose()?`.",
    ),
    // 2026-11-26: sixteen sites added since this gate last ran on the lane,
    // each read at its source before it was admitted here.
    allowed_in(
        "NSF-CLI-PLAN-GOAL-HUMAN-TEXT",
        "src/cli/mod.rs",
        "render_goal_plan_human",
        "value.as_str().unwrap_or_default().to_owned()",
        "The renderer's only caller, handle_plan_goal, passes the `data` object that GoalPlan::data_json built a few lines earlier. planId, goalInput, recipeId and profile, and each step's command, effectClass and description, are Rust `String`s or `as_str()` labels there, so every field it reads is a JSON string and the empty default cannot be reached from that caller. The JSON, TOON and compact renderers emit the same object directly, without this helper.",
    ),
    allowed_in(
        "NSF-CORE-PACK-DRIFT-ANCHOR-BATCH-ABSENT",
        "src/core/context.rs",
        "push_selected_context_memory_drift_degradations",
        "anchors.remove(*memory_id).unwrap_or_default(),",
        "Two sites, multiplicity 2: canonical anchors and durable code-source bindings are defaulted only after BOTH batch reads succeeded. Each map contains a memory only when it has rows, so a missing entry means no matching anchors or locators. If EITHER batch fails, every memory takes memory_drift_selection_hint_for_memory instead; isolated read errors stay per-item diagnostics and healthy memories keep their hints.",
    ),
    allowed_in(
        "NSF-CORE-PACK-CANDIDATE-SEAL-BATCH-FALLBACK",
        "src/core/context.rs",
        "candidates_from_search_for_task_paths",
        "(id.clone(), admission)",
        "A failed seal batch yields an EMPTY map, and an empty map withholds nothing. Every candidate then misses `candidate_seals` and is filled by `.entry(..).or_insert_with(|| context_memory_seal_admission(..))`, an isolated get_effective_memory_seal read that excludes the candidate fail closed with context_candidate_memory_batch_unavailable when it cannot be read. rule_sources_admission takes the same map and fills it the same way. The batch only saves reads; its failure costs reads, not seal enforcement.",
    ),
    allowed_in(
        "NSF-SEARCH-REVALIDATE-NO-LOCAL-PRELOAD",
        "src/core/search.rs",
        "revalidate_with_feedback",
        ".map(|snapshot| snapshot.global.local_memories.clone())",
        "`validated` is None only from the #[cfg(test)] `revalidate` wrapper. The production caller in src/core/context.rs reaches revalidate_with_feedback only with a validated snapshot; when validation fails it drops the handoff and reruns the canonical pack path. Without a snapshot there are no preloaded rows to reuse, so the map starts empty and every local hit is revalidated against `connection`.",
    ),
    allowed_in(
        "NSF-SEARCH-REVALIDATE-NO-GLOBAL-HITS",
        "src/core/search.rs",
        "revalidate_with_feedback",
        ".take_global_hits(options, &mut hits, &mut memories)",
        "The same None case as NSF-SEARCH-REVALIDATE-NO-LOCAL-PRELOAD, reachable only from the #[cfg(test)] wrapper. With no validated global snapshot no hit is admitted as global, so none can be mistaken for a locally owned row: a `mem_` hit that is not in the local store is dropped by the `retain` below.",
    ),
    allowed_in(
        "NSF-SEARCH-TOMBSTONE-SNAPSHOT-EMPTY",
        "src/core/search.rs",
        // Ahead of the DEGRADED rule below: the first site's window also
        // reaches that rule's fragment.
        "tombstone_snapshot_hits",
        "if memories.is_empty()",
        "Two sites, multiplicity 2, each a true empty result: the workspace has no tombstoned memories within the retrieval bounds, or revision admission at the reference time admitted none of them (admit_local_memory_ids pushes its own degradation when it cannot read). This retrieval only SUPPLEMENTS the main search with historical hits, so finding none adds nothing.",
    ),
    allowed_in(
        "NSF-SEARCH-TOMBSTONE-SNAPSHOT-DEGRADED",
        "src/core/search.rs",
        "tombstone_snapshot_hits",
        "degraded.push(unavailable(",
        "Five sites, multiplicity 5: no lexical backend in this build, no pinned read-only source snapshot, a retired corpus over the retrieval limit, a failed read of the retired rows, and a failed in-memory lexical query. Each pushes search_tombstone_snapshot_unavailable (warning) naming its cause on the line before it returns, and the two failures also log the error with tracing::warn. The empty Vec is the absence of a SUPPLEMENTAL result; the main search's hits are untouched.",
    ),
    allowed_in(
        "NSF-SWARM-BRIEF-RESERVATION-OPTIONAL-FIELDS",
        "src/core/swarm_brief_delta.rs",
        "from_json_value",
        ".get(\"pathPattern\")",
        "Two sites, multiplicity 2: a reservation's holder and path pattern are optional in the snapshot JSON, and an absent one parses as empty. That matches the in-process conversion above, which also builds the id as `{holder}:{path}` and skips a reservation when both are empty. Here a reservation with neither an explicit id nor a holder or path (id empty or `:`) is skipped by the `continue` below.",
    ),
    allowed_in(
        "NSF-SWARM-BRIEF-EVIDENCE-HASH-OPTIONAL",
        "src/core/swarm_brief_delta.rs",
        "from_json_value",
        ".get(\"evidenceHash\")",
        "An absent evidence hash parses as empty: the entry recorded none. A verification entry is identified by its command fingerprint, and one without a fingerprint is skipped by the `continue` above; status defaults explicitly to \"unknown\". The delta compares evidence hashes, so an empty hash against a recorded one still reports a change.",
    ),
    allowed_in(
        "NSF-DAEMON-KEYED-ACK-DEGRADED-COPY",
        "src/daemon/server.rs",
        "daemon_keyed_memory_ack_json",
        ".and_then(|report| report.get(\"degraded\"))",
        "When the remember report is absent, this empty default never ships: `if !complete` replaces `degraded` with daemon_write_followup_failed (medium), and reportStatus says unavailable. When the report is present its own `degraded` array is copied, and a report without one has no degradations to carry. Either way the acknowledgement keeps the exact outcome and the idempotency key.",
    ),
    allowed_in(
        "NSF-CLI-ANCHOR-ABSENT-COMMIT",
        "src/cli/mod.rs",
        "handle_memory_anchors",
        "path.previous_commit.as_deref().unwrap_or_default(),",
        "A path without a previous commit has an empty display column. The previous state and change flag are still printed, and the reviewed record retains its optional commit.",
    ),
    allowed_in(
        "NSF-CLI-SENTINEL-NO-WORKSPACE-ROW",
        "src/cli/mod.rs",
        "sentinel_check_data",
        "Failed to load workspace sentinel specs",
        "Only a missing workspace row gives an empty stored-spec set. Owner mismatch is denied above and the transposed query error returns a storage failure before the default.",
    ),
    allowed_in(
        "NSF-BACKUP-ZERO-CAPTURED-ROWS",
        "src/core/backup.rs",
        "reconcile_derived_recovery_inventory",
        ".get(entry.table.as_str())",
        "An absent table in the capture contributes zero rows. The equality check therefore marks every nonempty missing table uncovered and includes it in the subsequent inventory check.",
    ),
    allowed_in(
        "NSF-LEGACY-OPTIONAL-TAGS",
        "src/core/legacy_memory_export.rs",
        "parse_legacy_tags",
        "let Some(raw) = raw else {",
        "Omitted optional tag metadata means no tags. Present values still go through the size and decoding checks, which can reject the record.",
    ),
    allowed_in(
        "NSF-MEMORY-HELD-WORKFLOW-LINKS",
        "src/core/memory.rs",
        "create_auto_links_for_remember",
        "if held.contains(memory_id) {",
        "A trigger pending review may create no workflow links. Review lookup errors propagate before this guard.",
    ),
    allowed_in(
        "NSF-MEMORY-HELD-COTAG-LINKS",
        "src/core/memory.rs",
        "persist_high_confidence_cotag_links",
        "if held.contains(memory_id) {",
        "Review status was fetched successfully. The held trigger cannot create co-tag links, so the created set must be empty.",
    ),
    allowed_in(
        "NSF-MEMORY-WITHHELD-CLUSTER",
        "src/core/memory.rs",
        "remember_candidate_cluster",
        "if withheld.contains(memory_id) {",
        "A withheld trigger supplies no candidate cluster. Even a cluster of its neighbors could otherwise derive a proposal from its sealed content or tags.",
    ),
    allowed_in(
        "NSF-MEMORY-HELD-LINK-SUGGESTIONS",
        "src/core/memory.rs",
        "suggest_links_for_remember_with_batch_session",
        "if held.contains(memory_id) {",
        "Both the bounded first read and the expanded read check the trigger after a fallible review query. A held trigger can supply no suggestions on either path.",
    ),
    allowed_in(
        "NSF-DRIFT-SPARSE-ANCHOR-BATCH",
        "src/core/memory_drift.rs",
        "memory_drift_report_all_memories",
        "anchors.remove(&memory.id).unwrap_or_default(),",
        "Both batch queries must succeed. A memory can lack anchors, bound sources, or both. Each missing map entry contributes an empty collection to the same per-memory report.",
    ),
    allowed_in(
        "NSF-SWARM-CONSERVATIVE-PREFIX",
        "src/core/swarm_next_action.rs",
        "reviewed_path_reserved",
        ".split(['*', '?', '[', '{'])",
        "Split always supplies its first field. An empty literal prefix matches every path, conservatively treating an ambiguous reservation as a conflict.",
    ),
    allowed_in(
        "NSF-DB-INDEX-ORDER-ROWID",
        "src/db/mod.rs",
        "summary",
        "self.table_rowid.unwrap_or_default()",
        "IndexPrecedesTable is built only in the Some(table_rowid) branch. A missing table produces a different issue kind. This expression formats the diagnostic after detection.",
    ),
    allowed_in(
        "NSF-DB-EMPTY-CALIBRATION-TARGETS",
        "src/db/mod.rs",
        "list_feedback_calibration_audits",
        "if target_ids.is_empty() {",
        "The target kind is validated above. An empty target set matches no audit rows and must never expand into an unrestricted query.",
    ),
    allowed_in(
        "NSF-DB-FEEDBACK-DATE-PREFILTER",
        "src/db/mod.rs",
        "parse",
        ".filter(|date| (0..=9999).contains(&date.year()))",
        "An unrepresentable prior date disables only the SQL text shortcut. The exact parsed instant still filters every candidate. Invalid timestamps already returned an error.",
    ),
    allowed_in(
        "NSF-DB-ANCHOR-CARRY-NO-BINDINGS",
        "src/db/mod.rs",
        "carry_memory_code_anchor_sources",
        ".remove(original_id)",
        "The batch read propagates storage failures. A source with no code bindings has no provenance rows to copy.",
    ),
    allowed_in(
        "NSF-DB-REVALIDATE-ABSENT-BINDING",
        "src/db/mod.rs",
        "revalidate_bound_code_path",
        ".remove(memory_id)",
        "A missing source gives an empty iterator, so the required canonical match fails and returns the explicit conflict before any update.",
    ),
    allowed_in(
        "NSF-DB-RETENTION-ZERO-LIMIT",
        "src/db/mod.rs",
        "list_active_journal_entries_for_retention",
        "if limit == 0 {",
        "A zero result limit requests no journal entries and is equivalent to a zero-row query.",
    ),
    allowed_in(
        "NSF-DB-RETENTION-EMPTY-BATCH",
        "src/db/mod.rs",
        "tombstone_journal_entries_with_audit",
        "if entries.is_empty() {",
        "No entries were supplied for mutation. Returning zero changed rows before the transaction also avoids recording a nonexistent tombstone.",
    ),
    allowed_in(
        "NSF-DB-RECORDER-LINKS-BEFORE-V135",
        "src/db/mod.rs",
        "list_recorder_links_filtered",
        "if self.schema_version()?.unwrap_or(0) < V135_RECORDER_LINKS.version() {",
        "Snapshots before V135 cannot contain recorder links. Schema lookup errors propagate and newer schemas use the fallible table query.",
    ),
    allowed_in(
        "NSF-STEWARD-SPEC-PACK-DEFAULT-CONFIG",
        "src/steward/mod.rs",
        "execute_spec_pack",
        "let config = self.options.spec_pack_config.clone().unwrap_or_default();",
        "The caller may omit the spec pack override to select standard limits. Ring resolution and read errors already return explicit job failures.",
    ),
];

const MANUAL_FINDINGS: &[ManualFinding] = &[];

const REQUIRED_SURFACE_FILES: &[&str] = &[
    "src/cass/process.rs",
    "src/db/mod.rs",
    "src/output/mod.rs",
    "src/hooks/installer.rs",
    "src/models/jsonl.rs",
];

/// THE `follow_up` BEAD IS PROVENANCE, NOT OWNERSHIP (bd-epvc1, ruled
/// 2026-09-18). It records WHERE this class of fallback was identified, not who
/// is scheduled to fix this site. The bead being CLOSED is therefore normal and
/// means nothing is wrong: bd-sos5.4 for instance closed on a complete,
/// correctly scoped claim — it converted the JSONL export builders to fallible
/// ones — and never claimed to have eradicated the class from the tree. The
/// RULE is what watches the site; the bead is a citation.
///
/// So do NOT make this gate assert that a follow-up bead is open. That was
/// proposed and withdrawn after measurement: all 24 must_fix rules named closed
/// beads, 16 of them owning 36 live findings, so the assertion would have
/// reddened main on rules that were working correctly. The defect signal for a
/// must_fix is OWNS ZERO — a rule watching nothing while a bead reference makes
/// it look tracked — and that is already enforced by the match-count ledger.
#[allow(dead_code)]
const fn must_fix(
    id: &'static str,
    file: &'static str,
    fragment: &'static str,
    provenance: &'static str,
    follow_up: &'static str,
    reason: &'static str,
) -> InventoryRule {
    InventoryRule {
        id,
        file,
        function: None,
        fragment,
        disposition: Disposition::MustFix,
        provenance: Some(provenance),
        follow_up: Some(follow_up),
        reason,
    }
}

/// `allowed`, scoped to one enclosing function (bd-apvhh).
///
/// Prefer this over `allowed` for new entries. A file-scoped rule classifies
/// every matching finding anywhere in the file; a function-scoped one cannot
/// reach outside the function it names, so its blast radius is bounded by
/// something a reviewer can see. The match-count ledger then carries
/// multiplicity WITHIN that function and fails in both directions.
const fn allowed_in(
    id: &'static str,
    file: &'static str,
    function: &'static str,
    fragment: &'static str,
    reason: &'static str,
) -> InventoryRule {
    InventoryRule {
        id,
        file,
        function: Some(function),
        fragment,
        disposition: Disposition::Allowed,
        provenance: None,
        follow_up: None,
        reason,
    }
}

const fn allowed(
    id: &'static str,
    file: &'static str,
    fragment: &'static str,
    reason: &'static str,
) -> InventoryRule {
    InventoryRule {
        id,
        file,
        function: None,
        fragment,
        disposition: Disposition::Allowed,
        provenance: None,
        follow_up: None,
        reason,
    }
}

const UNCLASSIFIED_BASELINE_FIXTURE: &str =
    "tests/fixtures/contracts/no_silent_fallback_unclassified_baseline.txt";

const RULE_MATCH_COUNTS_FIXTURE: &str =
    "tests/fixtures/contracts/no_silent_fallback_rule_match_counts.txt";

/// Declared blast radius per rule: how many findings each one OWNS.
///
/// `classify_finding` takes the FIRST rule whose fragment appears in a
/// finding's +/-4 context window, so a rule's reach is invisible from its text.
/// A fragment owning 3 sites today and 30 next month has silently become a
/// different rule (bd-apvhh).
fn rule_match_counts() -> Result<BTreeMap<String, usize>, String> {
    let raw = include_str!("../fixtures/contracts/no_silent_fallback_rule_match_counts.txt");
    let mut declared = BTreeMap::new();

    for (index, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let (count, id) = trimmed.split_once('\t').ok_or_else(|| {
            format!(
                "{RULE_MATCH_COUNTS_FIXTURE}:{}: expected `<count>\\t<rule id>`",
                index + 1
            )
        })?;
        let count = count.trim().parse::<usize>().map_err(|error| {
            format!(
                "{RULE_MATCH_COUNTS_FIXTURE}:{}: bad count `{count}`: {error}",
                index + 1
            )
        })?;
        if declared.insert(id.trim().to_owned(), count).is_some() {
            return Err(format!(
                "{RULE_MATCH_COUNTS_FIXTURE}:{}: duplicate rule id `{}`",
                index + 1,
                id.trim()
            ));
        }
    }

    Ok(declared)
}

/// Which findings each rule actually owns, under `classify_finding`'s
/// first-match-wins semantics.
fn owned_counts(findings: &[SourceFinding]) -> BTreeMap<String, usize> {
    let mut owned: BTreeMap<String, usize> = BTreeMap::new();
    for finding in findings {
        if let Some(rule) = classify_finding(finding) {
            *owned.entry(rule.id.to_owned()).or_insert(0) += 1;
        }
    }
    owned
}

fn unclassified_baseline() -> Result<BTreeMap<String, usize>, String> {
    let raw = include_str!("../fixtures/contracts/no_silent_fallback_unclassified_baseline.txt");
    let mut baseline = BTreeMap::new();

    for (index, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let (count, file) = trimmed.split_once('\t').ok_or_else(|| {
            format!(
                "{UNCLASSIFIED_BASELINE_FIXTURE}:{}: expected `<count>\\t<path>`",
                index + 1
            )
        })?;
        let count = count.trim().parse::<usize>().map_err(|error| {
            format!(
                "{UNCLASSIFIED_BASELINE_FIXTURE}:{}: bad count `{count}`: {error}",
                index + 1
            )
        })?;
        if baseline.insert(file.trim().to_owned(), count).is_some() {
            return Err(format!(
                "{UNCLASSIFIED_BASELINE_FIXTURE}:{}: duplicate path `{}`",
                index + 1,
                file.trim()
            ));
        }
    }

    Ok(baseline)
}

fn unclassified_by_file(findings: &[SourceFinding]) -> BTreeMap<String, usize> {
    let mut observed: BTreeMap<String, usize> = BTreeMap::new();
    for finding in findings {
        if classify_finding(finding).is_none() {
            *observed.entry(finding.file.clone()).or_default() += 1;
        }
    }
    observed
}

/// Shrink-only ratchet over unclassified silent-fallback findings.
///
/// This test used to assert that every high-risk line under `src/` carried an
/// inventory entry. That assertion had decayed past usefulness: 289 of the 328
/// rules were `Allowed` and 184 findings were uncovered, so the gate was
/// permanently red and its only landable repair was appending more allowlist
/// rows. An inventory that is 88% allowlist asserts that somebody looked, not
/// that nothing is wrong.
///
/// What it asserts now: uncovered findings may only ever DECREASE, per file.
/// Introducing a new silent default fails, because that file's count rose.
/// Fixing one also fails until the baseline row is lowered to match — without
/// that second direction a stale row decays into exactly the permanent
/// ignore-list this replaced.
///
/// Whole-tree coverage is deliberately retained. Scoping the check to the
/// serialization surfaces in `REQUIRED_SURFACE_FILES` would have gone green
/// immediately (those files hold 7 of the 184) by abandoning `src/core`,
/// `src/cli` and `src/mesh`, where the other 177 live.
/// A file compiled ONLY for tests must not be scanned as product code.
///
/// `ignored_test_module_lines` sees `#[cfg(test)] mod tests { … }` inside one
/// file. It cannot see a whole file gated from elsewhere, so
/// `src/core/ask_privacy_tests.rs` — included by `src/core/ask_corpus.rs:263`
/// behind `#[cfg(test)]` — was scanned as product, and an `assert!` in a test
/// at its :127 counted as a silent-fallback finding.
///
/// Paired deliberately. The positive arm alone would pass against a detector
/// that skipped every file; the negative arm is what proves real product code
/// is still scanned after the exclusion.
/// GUARD 1 (bd-apvhh, ruled 2026-09-17): the allowlist ratio must be PRINTED,
/// not merely true.
///
/// 289 of 313 rules are `allowed` — 92%. A gate whose inventory is mostly
/// "this is fine" is most of the way to not being a gate, and that number
/// should have raised an alarm long before 179 findings accumulated
/// unclassified. It could not, because nothing ever stated it.
///
/// This asserts the ratio is reported on every run and that it stays inside a
/// declared ceiling, so the next person to widen the allowlist sees the number
/// move.
#[test]
fn allowlist_ratio_is_reported_and_ratcheted() -> TestResult {
    let allowed = INVENTORY_RULES
        .iter()
        .filter(|rule| rule.disposition == Disposition::Allowed)
        .count();
    let must_fix = INVENTORY_RULES
        .iter()
        .filter(|rule| rule.disposition == Disposition::MustFix)
        .count();
    let total = allowed + must_fix;
    let mut problems = Vec::new();

    if total == 0 {
        problems.push("inventory is empty; this check would be vacuous".to_owned());
    }

    // Printed on every run, so the ratio is visible without reading the source.
    let percent = (allowed * 100).checked_div(total).unwrap_or(0);
    println!(
        "no_silent_fallback inventory: {allowed} allowed, {must_fix} must_fix ({percent}% allowlist)"
    );

    // The allowlist may not GROW without a stated reason per entry.
    //
    // A percentage ceiling was the obvious shape and is a weak one: integer
    // percent barely moves. 289 of 313 is 92%, and so is 300 of 324 — eleven
    // more exemptions would not register. The per-entry requirement is what
    // actually costs something to add, because it makes each exemption carry an
    // argument a reviewer can disagree with.
    const MIN_REASON_CHARS: usize = 24;
    for rule in INVENTORY_RULES {
        if rule.disposition != Disposition::Allowed {
            continue;
        }
        let reason = rule.reason.trim();
        if reason.len() < MIN_REASON_CHARS {
            problems.push(format!(
                "{} is `allowed` with a {}-character reason ({reason:?}). An exemption \
                 needs an argument, not a label; say why the fallback is safe at that \
                 site.",
                rule.id,
                reason.len()
            ));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// GUARD 2 (bd-apvhh, ruled 2026-09-17): every rule declares how many findings
/// it OWNS, and the gate fails in both directions.
///
/// A rule's blast radius is invisible from its text because `classify_finding`
/// matches a +/-4 context window and takes the first hit. Measured when this
/// landed: 9 rules own 5 or more sites, the widest owning 15, and 33 rules own
/// NOTHING because an earlier rule wins every finding they would match.
///
/// Growth means a rule silently absorbed sites nobody reviewed. Shrink means
/// the declaration is stale. Both fail, because one arm alone lets the ledger
/// decay into decoration.
#[test]
fn every_rule_declares_the_number_of_findings_it_owns() -> TestResult {
    let findings = scan_source_findings()?;
    let owned = owned_counts(&findings);
    let declared = rule_match_counts()?;
    let mut problems = Vec::new();

    for rule in INVENTORY_RULES {
        let live = owned.get(rule.id).copied().unwrap_or(0);
        let Some(expected) = declared.get(rule.id).copied() else {
            problems.push(format!(
                "{} owns {live} finding(s) but declares no count in \
                 {RULE_MATCH_COUNTS_FIXTURE}",
                rule.id
            ));
            continue;
        };
        if live > expected {
            problems.push(format!(
                "{} now owns {live} finding(s), declared {expected}. It absorbed \
                 {} site(s) nobody reviewed — widen the reason or split the rule.",
                rule.id,
                live - expected
            ));
        } else if live < expected {
            problems.push(format!(
                "{} owns {live} finding(s) but declares {expected}. Lower the row in \
                 {RULE_MATCH_COUNTS_FIXTURE}; a stale count overstates this rule's reach.",
                rule.id
            ));
        }
    }

    for id in declared.keys() {
        if !INVENTORY_RULES.iter().any(|rule| rule.id == id) {
            problems.push(format!(
                "{RULE_MATCH_COUNTS_FIXTURE} declares `{id}`, which is no longer an \
                 inventory rule; drop the row"
            ));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

#[test]
fn cfg_test_only_files_are_not_scanned_as_product_code() -> TestResult {
    let gated = cfg_test_only_files()?;
    let findings = scan_source_findings()?;
    let mut problems = Vec::new();

    if !gated.contains("src/core/ask_privacy_tests.rs") {
        problems.push(
            "src/core/ask_privacy_tests.rs is included behind #[cfg(test)] from \
             src/core/ask_corpus.rs and must be recognised as test-only"
                .to_owned(),
        );
    }
    // The include! shape: pasted in from inside curate.rs's cfg(test) module.
    if !gated.contains("src/core/curate_source_admission_tests.rs") {
        problems.push(
            "src/core/curate_source_admission_tests.rs is include!d inside \
             #[cfg(test)] mod tests in src/core/curate.rs and must be recognised \
             as test-only"
                .to_owned(),
        );
    }
    if gated.len() < 5 {
        problems.push(format!(
            "only {} cfg(test)-only files detected; a near-empty set would make \
             this check vacuous while the blind spot stayed open",
            gated.len()
        ));
    }

    // The negative arm. Both of these are included with NO cfg(test) --
    // `mod context_delta_evidence;` (src/cli/mod.rs) and
    // `#[path = "ask_candidates.rs"] mod selection;` (src/core/ask.rs) -- and
    // both really do carry findings, so excluding them would silently shrink
    // the gate's subject rather than sharpen it.
    for product in [
        "src/cli/context_delta_evidence.rs",
        "src/core/ask_candidates.rs",
        "src/cli/mod.rs",
    ] {
        if gated.contains(product) {
            problems.push(format!(
                "{product} is product code and must still be scanned"
            ));
        }
    }

    if findings
        .iter()
        .any(|finding| finding.file == "src/core/ask_privacy_tests.rs")
    {
        problems.push(
            "a finding was reported from a cfg(test)-only file; an assert! inside \
             a test is not a silent fallback"
                .to_owned(),
        );
    }
    if findings.len() < 400 {
        problems.push(format!(
            "only {} findings scanned; the exclusion must remove test-only files, \
             not most of the tree",
            findings.len()
        ));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

#[test]
fn no_silent_fallback_unclassified_findings_only_shrink() -> TestResult {
    let findings = scan_source_findings()?;
    let observed = unclassified_by_file(&findings);
    let baseline = unclassified_baseline()?;
    let mut problems = Vec::new();

    for (file, count) in &observed {
        let allowed = baseline.get(file).copied().unwrap_or(0);
        if *count > allowed {
            // bd-amhns: NAME THE SITES, do not merely count them. A per-file
            // count tells a reader how much work there is and nothing about
            // where, so burning this down meant re-deriving the sites by hand
            // from the inventory -- across 26 files, with the rules keyed on
            // (file, function, fragment-in-context) rather than on lines. Each
            // site needs a FIX or a written justification, and both start by
            // reading the line, so the line belongs in the failure.
            let sites = findings
                .iter()
                .filter(|finding| &finding.file == file && classify_finding(finding).is_none())
                .map(|finding| {
                    format!(
                        "\n    {}:{} in {} -- {}",
                        finding.file,
                        finding.line,
                        finding.function.as_deref().unwrap_or("<module scope>"),
                        finding.text
                    )
                })
                .collect::<String>();
            problems.push(format!(
                "{file}: {count} unclassified fallback(s), baseline allows {allowed}. \
                 Return a contextual error or degradation, or add a justified \
                 inventory entry with a follow-up bead.{sites}"
            ));
        }
    }

    for (file, allowed) in &baseline {
        let count = observed.get(file).copied().unwrap_or(0);
        if count < *allowed {
            problems.push(format!(
                "{file}: {count} unclassified fallback(s) but the baseline still \
                 allows {allowed}. Lower that row to {count} in \
                 {UNCLASSIFIED_BASELINE_FIXTURE} (drop the row entirely at 0); a \
                 stale baseline row is a permanent allowlist."
            ));
        }
    }

    if problems.is_empty() {
        return Ok(());
    }

    problems.sort();

    // A per-file list alone cannot distinguish "one file's debt moved" from
    // "this tree is not the tree the baseline was taken on". The totals do:
    // if the scanned high-risk count differs from what the baseline was built
    // against, the disagreement is about which sources were seen, not about
    // classification, and chasing individual rows wastes the run.
    let observed_total: usize = observed.values().sum();
    let baseline_total: usize = baseline.values().sum();
    let summary = format!(
        "no_silent_fallback ratchet: scanned {} high-risk line(s); {} unclassified across {} file(s); \
         baseline allows {} across {} file(s).",
        findings.len(),
        observed_total,
        observed.len(),
        baseline_total,
        baseline.len(),
    );

    Err(format!("{summary}\n{}", problems.join("\n")))
}

fn check_follow_up_beads_open_in_jsonl(jsonl: &str, rules: &[InventoryRule]) -> Result<(), String> {
    let mut statuses: BTreeMap<String, String> = BTreeMap::new();
    for (line_idx, line) in jsonl.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
            format!(
                "failed to parse .beads/issues.jsonl line {}: {err}",
                line_idx + 1
            )
        })?;
        if let (Some(id), Some(status)) = (
            value.get("id").and_then(serde_json::Value::as_str),
            value.get("status").and_then(serde_json::Value::as_str),
        ) {
            statuses.insert(id.to_owned(), status.to_owned());
        }
    }

    let mut problems = Vec::new();
    for rule in rules {
        if rule.disposition != Disposition::MustFix {
            continue;
        }
        let Some(follow_up) = rule.follow_up else {
            problems.push(format!(
                "{} is missing a follow_up scheduling bead",
                rule.id
            ));
            continue;
        };
        match statuses.get(follow_up).map(String::as_str) {
            Some("open") | Some("in_progress") => {}
            Some(other) => problems.push(format!(
                "{} schedules remediation under `{follow_up}`, whose tracker status is `{other}` \
                 (must be `open` or `in_progress`, never closed; see bd-vylt2)",
                rule.id
            )),
            None => problems.push(format!(
                "{} schedules remediation under `{follow_up}`, which does not exist in \
                 .beads/issues.jsonl (see bd-vylt2)",
                rule.id
            )),
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

#[test]
fn no_silent_fallback_must_fix_entries_have_follow_up_beads() -> TestResult {
    let mut missing = Vec::new();

    for rule in INVENTORY_RULES {
        if rule.disposition == Disposition::MustFix {
            match rule.provenance {
                Some(bead) if PROVENANCE_BEADS.contains(&bead) => {}
                Some(bead) => missing.push(format!(
                    "{} references unknown provenance `{bead}`: {}",
                    rule.id, rule.reason
                )),
                None => missing.push(format!(
                    "{} has no provenance bead: {}",
                    rule.id, rule.reason
                )),
            }
            match rule.follow_up {
                Some(bead) if FOLLOW_UP_BEADS.contains(&bead) => {}
                Some(bead) => missing.push(format!(
                    "{} references unknown follow-up `{bead}`: {}",
                    rule.id, rule.reason
                )),
                None => missing.push(format!(
                    "{} has no follow-up bead: {}",
                    rule.id, rule.reason
                )),
            }
        }
    }

    for finding in MANUAL_FINDINGS {
        if !FOLLOW_UP_BEADS.contains(&finding.follow_up) {
            missing.push(format!(
                "{} references unknown follow-up `{}`: {}",
                finding.id, finding.follow_up, finding.reason
            ));
        }
    }

    if !missing.is_empty() {
        return Err(missing.join("\n"));
    }

    let issues_path = repo_path(".beads/issues.jsonl");
    if issues_path.is_file() {
        let jsonl = fs::read_to_string(&issues_path)
            .map_err(|err| format!("failed to read {}: {err}", issues_path.display()))?;
        check_follow_up_beads_open_in_jsonl(&jsonl, INVENTORY_RULES)?;
    }

    Ok(())
}

#[test]
fn follow_up_liveness_guard_rejects_closed_or_missing_scheduling_beads() -> TestResult {
    let sample_rules = [InventoryRule {
        id: "NSF-TEST-SAMPLE",
        file: "src/core/backup.rs",
        function: None,
        fragment: "unwrap_or_default()",
        disposition: Disposition::MustFix,
        provenance: Some("bd-sos5.4"),
        follow_up: Some("bd-n950f"),
        reason: "Sample must_fix rule for liveness guard test.",
    }];

    let open_jsonl = r#"{"id":"bd-n950f","status":"open"}"#;
    check_follow_up_beads_open_in_jsonl(open_jsonl, &sample_rules)?;

    let in_progress_jsonl = r#"{"id":"bd-n950f","status":"in_progress"}"#;
    check_follow_up_beads_open_in_jsonl(in_progress_jsonl, &sample_rules)?;

    let closed_jsonl = r#"{"id":"bd-n950f","status":"closed"}"#;
    let closed_err = check_follow_up_beads_open_in_jsonl(closed_jsonl, &sample_rules)
        .expect_err("closed scheduling bead must be rejected");
    if !closed_err.contains("status is `closed`") {
        return Err(format!("unexpected closed error: {closed_err}"));
    }

    let missing_jsonl = r#"{"id":"bd-other","status":"open"}"#;
    let missing_err = check_follow_up_beads_open_in_jsonl(missing_jsonl, &sample_rules)
        .expect_err("missing scheduling bead must be rejected");
    if !missing_err.contains("does not exist in .beads/issues.jsonl") {
        return Err(format!("unexpected missing error: {missing_err}"));
    }

    Ok(())
}

/// A `must_fix` row asserts an outstanding defect. When its site is repaired
/// and the row stays behind, the inventory reports debt that no longer exists.
/// Fourteen of thirty-nine rows did exactly that before this check existed,
/// overstating real must-fix debt by better than a third, and nothing noticed:
/// `..._have_follow_up_beads` verifies a row cites a known bead, not that it
/// still describes live code.
///
/// Only `MustFix` rows are checked. A stale `Allowed` row matches nothing and
/// so grants no exemption to anything; a stale `MustFix` row makes the gate
/// lie about how much is left to do.
///
/// Matching mirrors `classify_finding`, which tests the fragment against a
/// window of TRIMMED source lines. The haystack here is therefore the file's
/// trimmed lines joined, not its raw text: several fragments span lines, and
/// against raw text those would report a false absence.
#[test]
fn no_silent_fallback_must_fix_entries_still_describe_real_code() -> TestResult {
    let mut stale = Vec::new();

    for rule in INVENTORY_RULES {
        if rule.disposition != Disposition::MustFix {
            continue;
        }

        let path = repo_path(rule.file);
        let Ok(source) = fs::read_to_string(&path) else {
            stale.push(format!("{}: file {} no longer exists", rule.id, rule.file));
            continue;
        };

        let trimmed = source.lines().map(str::trim).collect::<Vec<_>>().join("\n");
        if !trimmed.contains(rule.fragment) {
            stale.push(format!(
                "{}: `{}` no longer appears in {}. If the defect is fixed, drop this row; \
                 if it moved, point the fragment at where it went.",
                rule.id, rule.fragment, rule.file
            ));
        }
    }

    if stale.is_empty() {
        Ok(())
    } else {
        Err(stale.join("\n"))
    }
}

#[test]
fn no_silent_fallback_inventory_covers_required_surfaces() -> TestResult {
    let mut missing = Vec::new();
    for required in REQUIRED_SURFACE_FILES {
        if !INVENTORY_RULES.iter().any(|rule| rule.file == *required) {
            missing.push(*required);
        }
    }

    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "required no-silent-fallback inventory surface(s) missing: {}",
            missing.join(", ")
        ))
    }
}

#[test]
fn no_silent_fallback_manual_findings_still_point_at_real_code() -> TestResult {
    let mut missing = Vec::new();
    for finding in MANUAL_FINDINGS {
        let path = repo_path(finding.file);
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        if !source.contains(finding.fragment) {
            missing.push(format!(
                "{} missing `{}` in {}",
                finding.id, finding.fragment, finding.file
            ));
        }
    }

    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing.join("\n"))
    }
}

#[test]
fn no_silent_fallback_guard_rejects_new_unclassified_renderer_default() -> TestResult {
    let synthetic = SourceFinding {
        file: "src/output/new_renderer.rs".to_owned(),
        line: 1,
        text: "serde_json::to_string(report).unwrap_or_default()".to_owned(),
        context: "serde_json::to_string(report).unwrap_or_default()".to_owned(),
        // Module scope: this synthetic finding must not accidentally satisfy a
        // function-scoped rule, and None cannot match any `Some(fn)` scope.
        function: None,
    };

    if classify_finding(&synthetic).is_none() {
        Ok(())
    } else {
        Err("synthetic unclassified renderer fallback was unexpectedly allowlisted".to_owned())
    }
}

#[test]
fn no_silent_fallback_guard_rejects_new_unclassified_empty_vec() -> TestResult {
    let synthetic = SourceFinding {
        file: "src/db/new_repository.rs".to_owned(),
        line: 42,
        text: "return Ok(Vec::new());".to_owned(),
        context: "return Ok(Vec::new());".to_owned(),
        function: None,
    };

    if classify_finding(&synthetic).is_none() {
        Ok(())
    } else {
        Err("synthetic unclassified empty-vector fallback was unexpectedly allowlisted".to_owned())
    }
}

/// bd-hz7nu: the comment split must DISCRIMINATE, proved in both directions.
///
/// A detector change that stops finding what it already found is worse than the
/// bug it fixes, so the positive controls come first and are not negotiable: a
/// bare statement, a statement with a TRAILING comment, and — the case a naive
/// `split("//")` loses — a statement on a line that also carries a URL inside a
/// string literal. Only then the negatives.
#[test]
fn code_only_lines_removes_commentary_without_blinding_the_detector() -> TestResult {
    let mut problems = Vec::new();

    let must_still_fire = [
        ("bare statement", "    let x = y.unwrap_or_default();"),
        (
            "statement with a trailing line comment",
            "    let x = y.unwrap_or_default(); // explains the default",
        ),
        (
            "statement after a URL in a string literal",
            "    let u = \"http://host/path\"; let x = y.unwrap_or_default();",
        ),
        (
            "statement after a char literal holding a quote",
            "    let q = '\"'; let x = y.unwrap_or_default();",
        ),
        (
            "statement with a trailing block comment",
            "    let x = y.unwrap_or_default(); /* explains the default */",
        ),
        ("empty-vector return", "        return Ok(Vec::new());"),
    ];
    for (label, line) in must_still_fire {
        let code = code_only_lines(line);
        if !is_high_risk_line(&code[0]) {
            problems.push(format!(
                "POSITIVE CONTROL FAILED ({label}): the detector no longer sees a real finding in {line:?} -> {:?}",
                code[0]
            ));
        }
    }

    let must_not_fire = [
        ("line comment", "    // .unwrap_or_default() is the shape"),
        (
            "doc comment quoting the literal",
            "/// that value with `.ok()...unwrap_or_default()`, which collapsed",
        ),
        (
            "inner doc comment",
            "//! see `Ok(Vec::new())` for the shape",
        ),
        (
            "single-line block comment",
            "    /* .unwrap_or_default() explained */",
        ),
    ];
    for (label, line) in must_not_fire {
        let code = code_only_lines(line);
        if is_high_risk_line(&code[0]) {
            problems.push(format!(
                "NEGATIVE FAILED ({label}): commentary still counted as product code: {line:?} -> {:?}",
                code[0]
            ));
        }
    }

    // Block-comment state must carry ACROSS lines, which is the half a
    // per-line predicate cannot do at all.
    let block = code_only_lines(
        "let a = 1;\n/* opening\n   .unwrap_or_default() inside a block\n*/\nlet x = y.unwrap_or_default();",
    );
    if is_high_risk_line(&block[2]) {
        problems.push(format!(
            "NEGATIVE FAILED (block body): {:?} still counted",
            block[2]
        ));
    }
    if !is_high_risk_line(&block[4]) {
        problems.push(format!(
            "POSITIVE CONTROL FAILED (after block close): real finding lost after `*/`: {:?}",
            block[4]
        ));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// bd-nar12: an ORDINARY string that spans lines must stay open across the
/// newline, exactly as a raw string or block comment does.
///
/// `in_string` used to be declared per-line, so the continuation lines of a
/// multi-line string were scanned as code. The visible consequence is below: a
/// `//` occurring INSIDE such a string was read as a comment opener, and
/// everything after it on that line was discarded -- including real code that
/// follows the string's closing quote.
///
/// This arm REDS without the fix, which is the only reason it is worth having.
#[test]
fn code_only_lines_keeps_an_ordinary_string_open_across_a_line_break() -> TestResult {
    let mut problems = Vec::new();

    // Backslash continuation, the form this tree actually uses for long
    // assertion messages. The continuation line carries `//` (inside the
    // string) and then a REAL finding after the closing quote.
    let continued = concat!(
        "let msg = \"start \\\n",
        "    see http://host\"; let x = y.unwrap_or_default();\n",
    );
    let code = code_only_lines(continued);
    if !is_high_risk_line(&code[1]) {
        problems.push(format!(
            "POSITIVE CONTROL FAILED (backslash continuation): code after the string's closing quote was discarded, almost certainly by reading `//` inside the string as a comment: {:?}",
            code[1]
        ));
    }

    // A literal newline inside quotes is also legal Rust and must behave the
    // same way.
    let literal_newline = concat!(
        "let msg = \"start\n",
        "    see http://host\"; let x = y.unwrap_or_default();\n",
    );
    let code = code_only_lines(literal_newline);
    if !is_high_risk_line(&code[1]) {
        problems.push(format!(
            "POSITIVE CONTROL FAILED (literal newline in string): {:?}",
            code[1]
        ));
    }

    // ANTI-WEAKENING: a genuine line comment must STILL truncate. Without this,
    // "never treat // as a comment" passes both arms above and silently
    // reintroduces bd-hz7nu, where documenting a fallback created fallback debt.
    let genuine_comment = "let ok = 1; // .unwrap_or_default() is the shape\n";
    let code = code_only_lines(genuine_comment);
    if is_high_risk_line(&code[0]) {
        problems.push(format!(
            "ANTI-WEAKENING FAILED: a real line comment no longer truncates, so commentary counts as product code again: {:?}",
            code[0]
        ));
    }

    // And a string closed on its own line must not leave the scanner open, or
    // every later line in the file would be swallowed as string content.
    let balanced = concat!(
        "let a = \"closed here\";\n",
        "let x = y.unwrap_or_default();\n",
    );
    let code = code_only_lines(balanced);
    if !is_high_risk_line(&code[1]) {
        problems.push(format!(
            "POSITIVE CONTROL FAILED (balanced string): the scanner stayed open past a closed string: {:?}",
            code[1]
        ));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// bd-nar12: an ignore span must END where the module ends, not where a brace
/// inside a literal says it does.
///
/// Every arm written before this one pinned where a span OPENS. Nothing pinned
/// where it CLOSES, which is why 10 of 387 modules could mis-close unnoticed.
#[test]
fn ignore_span_ends_at_the_real_close_not_at_a_brace_in_a_literal() -> TestResult {
    let mut problems = Vec::new();

    // Braces opened inside literals and never closed there. A plain string, a
    // raw string, AND a byte raw string, because the two desyncs this bead
    // uncovered were a per-line `in_string` reset and an unrecognised `br#"`.
    let planted = concat!(
        "fn product() {\n",
        "    let x = y.unwrap_or_default();\n",
        "}\n",
        "#[cfg(test)]\n",
        "mod tests {\n",
        "    const OPENER: &str = \"{\";\n",
        "    const RAW: &str = r#\"{ \"k\": 1 }\"#;\n",
        "    const BYTES: &[u8] = br#\"{ \"k\": 1 }\"#;\n",
        "    fn inner() { let _ = OPENER; }\n",
        "}\n",
        "fn after_the_module() {\n",
        "    let z = w.unwrap_or_default();\n",
        "}\n",
    );
    let (code, deltas) = scan_code_and_brace_deltas(planted);
    let ignored = ignored_test_module_lines(&code, &deltas);
    let lines = planted.lines().collect::<Vec<_>>();

    // THE END PIN. Index 9 is the module's closing brace, so 10 onward is
    // product code again.
    for index in 10..lines.len() {
        if ignored[index] {
            problems.push(format!(
                "END PIN FAILED: line {} is after the module close but is ignored: {:?}",
                index + 1,
                lines[index]
            ));
        }
    }
    // POSITIVE CONTROL: the fallback after the module must be DETECTED. The
    // boolean alone proves nothing.
    if ignored[11] || !is_high_risk_line(&code[11]) {
        problems.push(format!(
            "POSITIVE CONTROL FAILED: the fallback after the module is not a finding: ignored={} line={:?}",
            ignored[11], lines[11]
        ));
    }

    // ANTI-WEAKENING, sharing the mechanism: an ordinary `mod tests` with no
    // literal braces must STILL be ignored, or "ignore nothing, ever" passes
    // every arm above.
    let ordinary = concat!(
        "#[cfg(test)]\n",
        "mod tests {\n",
        "    fn inner() { let _ = f().unwrap_or_default(); }\n",
        "}\n",
    );
    let (ordinary_code, ordinary_deltas) = scan_code_and_brace_deltas(ordinary);
    let ordinary_ignored = ignored_test_module_lines(&ordinary_code, &ordinary_deltas);
    // 1..=3 is `mod tests {` through its closing brace. Index 0 is the
    // `#[cfg(test)]` attribute, which this scanner deliberately does NOT mark.
    if !ordinary_ignored[1..=3].iter().all(|flag| *flag) {
        problems.push(format!(
            "ANTI-WEAKENING FAILED: an ordinary `mod tests` body is no longer ignored: {ordinary_ignored:?}"
        ));
    }

    // MECHANISM PIN: the fixture must actually exercise literal braces. If the
    // naive counter and the scanner's deltas agreed, every arm above could pass
    // while the bug was untouched -- the silent zero a negative control cannot
    // catch.
    let naive_total: i32 = planted.lines().map(brace_delta).sum();
    let scanned_total: i32 = deltas.iter().sum();
    if naive_total == scanned_total {
        problems.push(format!(
            "MECHANISM PIN FAILED: fixture does not exercise literal braces; naive and scanned both {naive_total}"
        ));
    }
    if scanned_total != 0 {
        problems.push(format!(
            "MECHANISM PIN FAILED: scanned deltas should balance this fixture, got {scanned_total}"
        ));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

/// bd-at4i5: `enclosing_functions` must share the literal-safe per-line brace
/// deltas produced by `scan_code_and_brace_deltas`, so an unbalanced brace in a
/// string literal or comment inside a function body cannot pop the function off
/// the stack early or hold it open late.
#[test]
fn enclosing_functions_ignores_braces_in_literals_and_comments() -> TestResult {
    let planted = concat!(
        "fn outer_fn() {\n",
        "    let closing_in_string = \"}\";\n",
        "    let closing_in_raw = r#\"}\"#;\n",
        "    // }\n",
        "    let x = y.unwrap_or_default();\n",
        "}\n",
        "let outside = z.unwrap_or_default();\n",
    );
    let lines = planted.lines().collect::<Vec<_>>();
    let (_, scanned_deltas) = scan_code_and_brace_deltas(planted);
    let naive_deltas = lines.iter().copied().map(brace_delta).collect::<Vec<_>>();

    // Negative control: feeding the naive per-line brace deltas pops `outer_fn`
    // at line 1 (`let closing_in_string = "}";`) and misattributes line 4 (`let x = ...`)
    // to `None`.
    let naive_attributed = enclosing_functions(&lines, &naive_deltas);
    if naive_attributed[4].is_some() {
        return Err(format!(
            "NEGATIVE CONTROL FAILED: naive brace deltas should have popped outer_fn before line 5, got {:?}",
            naive_attributed
        ));
    }

    // Positive arm: feeding the literal-safe deltas keeps `outer_fn` on the stack
    // for line 4 and pops it at line 5 (`}`).
    let attributed = enclosing_functions(&lines, &scanned_deltas);
    if attributed[4].as_deref() != Some("outer_fn") {
        return Err(format!(
            "expected line 5 inside outer_fn to attribute to Some(\"outer_fn\"), got {:?}",
            attributed[4]
        ));
    }
    if attributed[6].is_some() {
        return Err(format!(
            "expected line 7 after outer_fn closing brace to attribute to None, got {:?}",
            attributed[6]
        ));
    }
    Ok(())
}

/// bd-nar12: the BYTE raw-string forms `br"` and `br#"` must open a raw string.
///
/// The boundary check rejected them because the `b` sits where an identifier
/// tail would, so `br#"…"#` was scanned as ordinary code plus a plain string.
/// Found on src/cass/import.rs:3618 and :3665 (`let input = br#"{`), which are
/// multi-line JSON fixtures.
#[test]
fn code_only_lines_treats_byte_raw_strings_as_raw() -> TestResult {
    let mut problems = Vec::new();

    // THE DECISIVE ARM, and it REDS without the fix.
    //
    // The literal carries an ODD number of quotes (`a "b`), so a scanner that
    // misses the `br#"` opener desynchronises: it closes a plain string at the
    // inner quote, reopens at the next, and is therefore still "inside a
    // string" when it reaches the `//`. The comment is then PRESERVED instead of
    // truncating the line, and `.unwrap_or_default()` quoted inside that comment
    // becomes a FABRICATED finding -- bd-hz7nu's defect, reintroduced by a
    // lexing bug rather than by a missing comment check.
    let fixture = "let input = br#\"a \"b\"#; let ok = 1; // .unwrap_or_default() in prose\n";
    let code = code_only_lines(fixture);
    if is_high_risk_line(&code[0]) {
        problems.push(format!(
            "BYTE RAW STRING NOT RECOGNISED: the trailing comment survived stripping, so prose became a finding. Got {:?}",
            code[0]
        ));
    }

    // ANTI-WEAKENING: the boundary check must still do its job. `b` is allowed
    // immediately before the `r` only when the `b` is itself at a token
    // boundary, so an identifier ENDING in `br` must not open a literal.
    for (label, line) in [
        (
            "identifier ending in br",
            "let numbr = 1; // .unwrap_or_default() in prose\n",
        ),
        (
            "the word for",
            "for x in y { } // .unwrap_or_default() in prose\n",
        ),
        (
            "identifier ending in r",
            "let char = 1; // .unwrap_or_default() in prose\n",
        ),
    ] {
        let code = code_only_lines(line);
        if is_high_risk_line(&code[0]) {
            problems.push(format!(
                "ANTI-WEAKENING FAILED ({label}): a non-opener was treated as a raw string, so the comment survived: {:?}",
                code[0]
            ));
        }
    }

    // POSITIVE CONTROL: plain raw strings must keep working, and real code after
    // one must still be detectable -- otherwise "never open a raw string" passes
    // the arms above.
    let plain = "let q = r#\"a \"b\"#; let x = y.unwrap_or_default();\n";
    let code = code_only_lines(plain);
    if !is_high_risk_line(&code[0]) {
        problems.push(format!(
            "POSITIVE CONTROL FAILED: a real finding after a plain raw string was lost: {:?}",
            code[0]
        ));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

fn classify_finding(finding: &SourceFinding) -> Option<&'static InventoryRule> {
    INVENTORY_RULES.iter().find(|rule| {
        rule.file == finding.file && rule.scopes(finding) && finding.context.contains(rule.fragment)
    })
}

impl InventoryRule {
    /// Whether this rule's function scope admits `finding`.
    ///
    /// `None` means file scope, which is how every rule written before
    /// bd-apvhh behaves and remains valid. A rule that DOES name a function
    /// only classifies findings inside it, so a group key cannot silently
    /// absorb an occurrence elsewhere in the file — which is the
    /// over-exemption that per-site keying exists to prevent.
    fn scopes(&self, finding: &SourceFinding) -> bool {
        match self.function {
            None => true,
            Some(expected) => finding.function.as_deref() == Some(expected),
        }
    }
}

/// Files under `src/` that are compiled ONLY for tests, because some other file
/// includes them behind `#[cfg(test)]`.
///
/// `ignored_test_module_lines` recognises `#[cfg(test)]` followed by
/// `mod tests {` WITHIN one file. It cannot see this shape, which gates a whole
/// file from somewhere else:
///
/// ```ignore
/// // src/core/ask_corpus.rs
/// #[cfg(test)]
/// #[path = "ask_privacy_tests.rs"]
/// mod privacy_tests;
/// ```
///
/// The included file therefore got scanned as product code, and an `assert!`
/// inside a test counted as a silent-fallback finding
/// (`src/core/ask_privacy_tests.rs:127`). Thirteen files under `src/` are
/// included this way; measured when this was written, ZERO of the baselined
/// findings sat in any of them, so this closes a latent hole rather than
/// rewriting live debt — which is the cheap moment to close it, before a
/// spurious entry gets baselined and has to be unpicked.
///
/// A third shape pastes the file in with `include!`, from inside a module that
/// is already behind `#[cfg(test)]`, so the included file carries no cfg of
/// its own:
///
/// ```ignore
/// // src/core/curate.rs
/// #[cfg(test)]
/// mod tests {
///     mod source_admission_tests {
///         include!("curate_source_admission_tests.rs");
///     }
/// }
/// ```
///
/// Measured 2026-11-26, a test helper in that file
/// (`src/core/curate_source_admission_tests.rs:854`) was the only finding in
/// any file included this way, and it turned the unclassified ratchet red. An
/// `include!` counts only from inside a `#[cfg(test)]` span or from a file that
/// is already test-only, so `include!("context_test_module.rs")` at the top
/// level of src/core/context.rs gates nothing; that file opens its own
/// `#[cfg(test)]` module.
fn cfg_test_only_files() -> Result<BTreeSet<String>, String> {
    let mut files = Vec::new();
    collect_rust_files(&repo_path("src"), &mut files)?;
    let mut gated = BTreeSet::new();
    // (includer, included, whether the `include!` sits in a cfg(test) span)
    let mut includes: Vec<(String, String, bool)> = Vec::new();

    for path in &files {
        let source = fs::read_to_string(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let lines = source.lines().collect::<Vec<_>>();
        let parent = path
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", path.display()))?;

        let (code, deltas) = scan_code_and_brace_deltas(&source);
        let ignored = ignored_test_module_lines(&code, &deltas);
        let includer = relative_path(path)?;
        for (index, line) in code.iter().enumerate() {
            let Some(rest) = line.trim().strip_prefix("include!(\"") else {
                continue;
            };
            if let Some(name) = rest.split('"').next() {
                let candidate = parent.join(name);
                if candidate.is_file() {
                    includes.push((
                        includer.clone(),
                        relative_path(&candidate)?,
                        ignored.get(index) == Some(&true),
                    ));
                }
            }
        }

        for (index, line) in lines.iter().enumerate() {
            if line.trim() != "#[cfg(test)]" {
                continue;
            }
            // `#[path = "X.rs"] mod y;` — the include names the file directly.
            // `mod y;` — the sibling `y.rs` is the file.
            let mut included: Option<String> = None;
            for follow in lines.iter().skip(index + 1).take(3) {
                let trimmed = follow.trim();
                if let Some(rest) = trimmed.strip_prefix("#[path = \"") {
                    if let Some(name) = rest.split('"').next() {
                        included = Some(name.to_owned());
                    }
                } else if let Some(rest) = trimmed.strip_prefix("mod ") {
                    if let Some(name) = rest.strip_suffix(';') {
                        if included.is_none() {
                            included = Some(format!("{name}.rs"));
                        }
                    }
                    break;
                } else if !trimmed.starts_with('#') {
                    break;
                }
            }

            if let Some(name) = included {
                let candidate = parent.join(name);
                if candidate.is_file() {
                    gated.insert(relative_path(&candidate)?);
                }
            }
        }
    }

    for (_, included, in_test_span) in &includes {
        if *in_test_span {
            gated.insert(included.clone());
        }
    }
    // A file pasted into a test-only file is test-only too, at any depth.
    loop {
        let before = gated.len();
        for (includer, included, _) in &includes {
            if gated.contains(includer) {
                gated.insert(included.clone());
            }
        }
        if gated.len() == before {
            break;
        }
    }

    Ok(gated)
}

/// Enclosing function per source line, resolved by brace depth.
///
/// A function stays PENDING until its body brace opens. Without that, a
/// multi-line signature — `pub fn parse_view_json_summary(` with its `{`
/// several lines down — is popped before its body starts, because the depth has
/// not risen yet when the pop condition is tested. Measured while building this:
/// the naive version left 339 of 597 findings with no resolvable function, 57%,
/// and this codebase uses long parameter lists heavily. With the pending state,
/// 0 of 597 are unresolved.
fn enclosing_functions(lines: &[&str], deltas: &[i32]) -> Vec<Option<String>> {
    let mut out = vec![None; lines.len()];
    let mut stack: Vec<(i32, String, bool)> = Vec::new();
    let mut depth = 0_i32;

    for (index, line) in lines.iter().enumerate() {
        if let Some(name) = function_name(line) {
            stack.push((depth, name, false));
        }
        out[index] = stack.last().map(|(_, name, _)| name.clone());

        depth += deltas.get(index).copied().unwrap_or(0);
        if let Some(top) = stack.last_mut() {
            if !top.2 && depth > top.0 {
                top.2 = true;
            }
        }
        while stack
            .last()
            .is_some_and(|(at, _, opened)| *opened && depth <= *at)
        {
            stack.pop();
            out[index] = stack.last().map(|(_, name, _)| name.clone());
        }
    }

    out
}

/// The function name declared on this line, if any.
fn function_name(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let mut rest = trimmed;
    for prefix in [
        "pub(crate) ",
        "pub(super) ",
        "pub ",
        "const ",
        "async ",
        "unsafe ",
    ] {
        while let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped;
        }
    }
    let rest = rest.strip_prefix("fn ")?;
    let name: String = rest
        .chars()
        .take_while(|character| character.is_alphanumeric() || *character == '_')
        .collect();
    if name.is_empty() { None } else { Some(name) }
}

fn scan_source_findings() -> Result<Vec<SourceFinding>, String> {
    let mut files = Vec::new();
    collect_rust_files(&repo_path("src"), &mut files)?;
    files.sort();
    let test_only = cfg_test_only_files()?;

    let mut findings = Vec::new();
    for path in files {
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let relative = relative_path(&path)?;
        // Test-only by inclusion, not by an in-file module. See
        // `cfg_test_only_files`.
        if test_only.contains(&relative) {
            continue;
        }
        // bd-nar12: one scan yields both the code lines and the brace deltas, so
        // ignore-span tracking and detection cannot disagree about where a
        // literal or comment began.
        // bd-hz7nu: detect on the CODE, record the ORIGINAL. A doc comment that
        // quotes a fallback documents one; it does not perform one.
        let (code, brace_deltas) = scan_code_and_brace_deltas(&source);
        let ignored = ignored_test_module_lines(&code, &brace_deltas);
        let lines = source.lines().collect::<Vec<_>>();
        // bd-at4i5: `enclosing_functions` reads raw lines for `function_name`
        // detection and shares the literal-safe `brace_deltas` produced by
        // `scan_code_and_brace_deltas` so unbalanced braces in strings/comments
        // cannot desync function attribution.
        let functions = enclosing_functions(&lines, &brace_deltas);

        for (index, line) in lines.iter().enumerate() {
            let detectable = code.get(index).map_or(*line, String::as_str);
            if ignored[index] || !is_high_risk_line(detectable) {
                continue;
            }
            findings.push(SourceFinding {
                file: relative.clone(),
                line: index + 1,
                text: line.trim().to_owned(),
                context: context_window(&lines, index),
                function: functions.get(index).cloned().flatten(),
            });
        }
    }

    Ok(findings)
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in
        fs::read_dir(dir).map_err(|error| format!("failed to read {}: {error}", dir.display()))?
    {
        let entry = entry.map_err(|error| format!("failed to read dir entry: {error}"))?;
        let path = entry.path();
        if path.is_dir() {
            if is_temp_sync_dir(&path) {
                continue;
            }
            collect_rust_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("._"))
        {
            files.push(path);
        }
    }
    Ok(())
}

fn is_temp_sync_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".tmp-sync"))
}

/// Which lines fall inside a `#[cfg(test)]` module.
///
/// bd-nar12: takes the CODE lines and the per-line brace DELTAS that
/// `scan_code_and_brace_deltas` produced together, so depth is counted from
/// ordinary-code braces only. A brace inside a string, raw string, char literal
/// or comment cannot move a span's end, and there is no second parse to
/// disagree with the first.
///
/// Using the code lines for the DECLARATION checks also means a doc comment
/// mentioning `mod tests {` cannot open a span, which raw source allowed.
fn ignored_test_module_lines(code: &[String], deltas: &[i32]) -> Vec<bool> {
    let mut ignored = vec![false; code.len()];
    let mut pending_cfg_test = false;
    let mut in_test_module = false;
    let mut brace_depth = 0_i32;

    for (index, line) in code.iter().enumerate() {
        let trimmed = line.trim();
        let delta = deltas.get(index).copied().unwrap_or(0);

        if in_test_module {
            ignored[index] = true;
            brace_depth += delta;
            if brace_depth <= 0 {
                in_test_module = false;
            }
            continue;
        }

        // bd-eoqlf: ANY `#[cfg(test)]` module, not only one named `tests`.
        //
        // The name test used to be `starts_with("mod tests")`, which scanned
        // every differently-named inline test module as production code. The
        // comment that stood here refused to broaden it, because the brace
        // tracking of the day counted braces in STRING LITERALS and so
        // mis-closed 15 of the 387 modules it already recognised -- admitting
        // more of them would have ignored thousands of further lines. That
        // reasoning was sound when written and is now spent: bd-nar12 attempt 4
        // (02e0abb37) moved this function onto the per-line `deltas` computed by
        // `scan_code_and_brace_deltas`, where a brace inside a string, raw
        // string, char literal or comment cannot move a span's end, and
        // `ignore_span_ends_at_the_real_close_not_at_a_brace_in_a_literal` pins
        // it. The blocker was removed twelve hours before this change; the
        // warning simply outlived the revert it was restored by.
        //
        // Measured at 74e7f6d37, over the whole scanned population:
        //
        //     scanned high-risk sites, `mod tests` only     622
        //     scanned high-risk sites, any `#[cfg(test)] mod` 621
        //     sites entering the population                   0
        //     files whose ignore span now reaches EOF         0
        //
        // 8475 lines of genuine test code leave the production denominator --
        // `src/cass/refresh.rs` alone contributes 792 of its 1493 -- and only
        // ONE of them is a high-risk line today: `src/cli/mod.rs:40743`, inside
        // `mod memory_link_arg_shape_tests`, whose sibling match arm is
        // `panic!("expected a usage error, got {other:?}")`. That one site's
        // rule is retired to a 0 row in the same commit, because this ratchet
        // fails on a stale count as readily as on a rising one.
        //
        // The zero in the last row is the load-bearing number. An over-ignoring
        // regression here does not show up as a site appearing; it shows up as
        // a span running to end of file, so that is what is counted.
        if pending_cfg_test && test_module_declaration(trimmed) {
            ignored[index] = true;
            in_test_module = true;
            brace_depth = delta;
            pending_cfg_test = false;
            if brace_depth <= 0 {
                in_test_module = false;
            }
            continue;
        }

        if trimmed == "#[cfg(test)]" {
            pending_cfg_test = true;
        } else if pending_cfg_test
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && !trimmed.starts_with("//")
        {
            pending_cfg_test = false;
        }
    }

    ignored
}

/// Whether the `r` at `index` begins a raw-string literal rather than ending an
/// identifier (bd-nar12).
///
/// Plain forms (`r"`, `r#"`) require the character before the `r` to be a token
/// boundary, so `for` and `char` do not open literals. The BYTE forms (`br"`,
/// `br#"`) put a `b` there, and `b` is alphanumeric, so a naive boundary check
/// rejects them -- which is the bug this function exists to fix. A `b` is
/// therefore permitted, but only when the `b` is ITSELF at a token boundary;
/// otherwise `abr#"` or `numbr#"` would open a raw string.
/// A `mod <name> {` declaration line, under any visibility (bd-eoqlf).
///
/// Deliberately requires the opening brace ON this line. `mod y;` is an
/// out-of-line module, and a `#[cfg(test)]` one is handled by
/// `cfg_test_only_files`, which gates the whole included FILE; treating the
/// `;` form as a span opener here would start a span that never closes.
fn test_module_declaration(trimmed: &str) -> bool {
    let after_visibility = trimmed
        .strip_prefix("pub")
        .map_or(trimmed, |after_pub| match after_pub.strip_prefix('(') {
            // `pub(crate) mod`, `pub(super) mod`, `pub(in path) mod`.
            Some(scoped) => scoped.split_once(')').map_or(after_pub, |(_, tail)| tail),
            None => after_pub,
        })
        .trim_start();
    let Some(after_mod) = after_visibility.strip_prefix("mod ") else {
        return false;
    };
    let name = after_mod.trim_start();
    let name_end = name
        .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .unwrap_or(name.len());
    name_end != 0 && name[name_end..].trim_start().starts_with('{')
}

fn raw_opener_at_token_boundary(chars: &[char], index: usize) -> bool {
    let boundary = |character: Option<&char>| -> bool {
        character.is_none_or(|value| !value.is_alphanumeric() && *value != '_' && *value != '\'')
    };
    match index
        .checked_sub(1)
        .and_then(|previous| chars.get(previous))
    {
        None => true,
        Some('b') => boundary(index.checked_sub(2).and_then(|before| chars.get(before))),
        previous => boundary(previous),
    }
}

fn brace_delta(line: &str) -> i32 {
    line.chars().fold(0_i32, |depth, ch| match ch {
        '{' => depth + 1,
        '}' => depth - 1,
        _ => depth,
    })
}

fn is_high_risk_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains(".unwrap_or_default()")
        || trimmed.contains("Ok(Vec::new())")
        || (trimmed.starts_with("let _ =") && trimmed.contains("read_to_end"))
        || trimmed.contains("join().unwrap_or_default()")
}

/// The CODE portion of every line, with comment text removed (bd-hz7nu).
///
/// `is_high_risk_line` tests a raw line, so a doc comment QUOTING
/// `.unwrap_or_default()` was counted as a silent fallback in product code.
/// Documenting a fallback therefore created fallback debt, which is an
/// incentive pointed exactly the wrong way in a file whose every rule is a
/// prose justification. It reddened main once (the bd-1jpg7 fix explained the
/// construct it removed and pushed src/mesh/team.rs over its baseline) and was
/// worked around twice — once by contorting the prose, once by admitting
/// `NSF-SEARCH-CALIBRATION-HASH-COMMENT`, a rule whose only job was to classify
/// a comment.
///
/// WHY THIS IS NOT `starts_with("//")`. That misses `code(); // note`, misses
/// block comments entirely, and — the direction that actually loses findings —
/// naively cutting at the first `//` truncates `let u = "http://host";` and
/// would blind the detector to a real finding later on that line. So this is a
/// small scanner that tracks string literals, char literals, and block-comment
/// state across lines, and removes only what the compiler would also ignore.
///
/// Only DETECTION uses this. `SourceFinding::text` and `context` keep the
/// original source, so inventory fragments still match what is written in the
/// file, including fragments that name a comment.
fn code_only_lines(source: &str) -> Vec<String> {
    scan_code_and_brace_deltas(source).0
}

/// The code-only lines AND each line's brace delta, from ONE pass.
///
/// bd-nar12. Earlier attempts produced a string with literal bodies blanked and
/// handed it to `brace_delta`, a second, stateless parser. That is correct only
/// if this scanner is synchronised everywhere, because blanking DELETES
/// characters: one desync and a real brace vanishes from the count. Counting
/// here removes the failure mode instead of narrowing it -- a brace is counted
/// only at the single place this loop emits an ORDINARY code character, so a
/// brace inside a string, raw string, char literal or comment is never counted,
/// and nothing is destroyed to arrange that.
///
/// Two desyncs had to be fixed before this could be trusted, each visible only
/// once the other was gone: `in_string` resetting per line (ac7ff8cce), and the
/// byte raw-string forms never opening a literal (1721b7b16). Both have tests
/// that red without their fix.
///
/// Returns one entry per `source.lines()` entry in both vectors, so callers may
/// index them together.
fn scan_code_and_brace_deltas(source: &str) -> (Vec<String>, Vec<i32>) {
    let mut deltas = Vec::new();
    let mut out = Vec::new();
    let mut in_block = false;
    // Raw strings carry across lines like block comments, and this codebase is
    // full of them: src/db/mod.rs alone opens 260 `r#"` SQL literals. Without
    // this, the scanner desynchronised there and blanked whole regions —
    // fifteen REAL findings vanished on the first attempt, which the population
    // delta caught before it could be committed.
    let mut in_raw: Option<usize> = None;
    // bd-nar12: ORDINARY strings carry across lines too, so this must live out
    // here beside `in_raw` and `in_block`. Rust permits both a literal newline
    // inside quotes and a trailing-backslash continuation, and this tree uses
    // the backslash form heavily for long assertion messages --
    // src/mesh/responder_broker.rs has six inside one test module.
    //
    // Declared per-line, it reset on every newline, so the continuation lines
    // of such a string were scanned as CODE. That is survivable for comment
    // stripping, which is all this scanner originally fed: the characters are
    // pushed through either way, so a real brace still reaches the caller. It
    // is NOT survivable for anything that must count braces, because a desync
    // there silently drops real code from the count. That is exactly how the
    // first attempt at bd-nar12 came to scan responder_broker.rs:5055 -- a line
    // inside `mod tests` -- as product debt, and why it was reverted.
    let mut in_string = false;

    for line in source.lines() {
        let chars = line.chars().collect::<Vec<_>>();
        let mut code = String::with_capacity(line.len());
        let mut index = 0;
        // Per line, because callers consume the deltas per line. The literal and
        // comment state above is deliberately NOT per line.
        let mut delta = 0_i32;

        while index < chars.len() {
            let current = chars[index];

            if let Some(hashes) = in_raw {
                code.push(current);
                if current == '"'
                    && (1..=hashes).all(|offset| chars.get(index + offset) == Some(&'#'))
                {
                    in_raw = None;
                    index += hashes + 1;
                    continue;
                }
                index += 1;
                continue;
            }

            if in_block {
                if current == '*' && chars.get(index + 1) == Some(&'/') {
                    in_block = false;
                    index += 2;
                } else {
                    index += 1;
                }
                continue;
            }

            if in_string {
                code.push(current);
                if current == '\\' {
                    if let Some(escaped) = chars.get(index + 1) {
                        code.push(*escaped);
                        index += 2;
                        continue;
                    }
                }
                if current == '"' {
                    in_string = false;
                }
                index += 1;
                continue;
            }

            // A raw-string opener: `r"`, `r#"`, `r##"` … and the BYTE forms
            // `br"` and `br#"`. The `r` must not be the tail of an identifier
            // (`for`, `char`), which is what the boundary check is for.
            //
            // bd-nar12: this comment used to claim the `br#"` form worked
            // because "the `b` falls through as ordinary code first". That is
            // exactly BACKWARDS -- the `b` then becomes the preceding character
            // for the `r`, and `b` is alphanumeric, so the boundary check
            // REJECTED every `br#"` opener and the literal was scanned as
            // ordinary code.
            //
            // Measured on src/cass/import.rs:3618 and :3665, both
            // `let input = br#"{`, where the brace INSIDE the byte raw string
            // was counted as a code brace. Those are multi-line JSON fixtures,
            // so once `in_string` correctly persists across lines the body's own
            // quotes desynchronise the scanner for the rest of the literal.
            //
            // A stated assumption in a comment is not a test, and this one was
            // false for as long as it has been written down.
            if current == 'r' && raw_opener_at_token_boundary(&chars, index) {
                let mut hashes = 0;
                while chars.get(index + 1 + hashes) == Some(&'#') {
                    hashes += 1;
                }
                if chars.get(index + 1 + hashes) == Some(&'"') {
                    in_raw = Some(hashes);
                    for offset in 0..=(1 + hashes) {
                        if let Some(character) = chars.get(index + offset) {
                            code.push(*character);
                        }
                    }
                    index += hashes + 2;
                    continue;
                }
            }

            if current == '"' {
                in_string = true;
                code.push(current);
                index += 1;
                continue;
            }

            // A char literal may contain `"` or `/`; a lifetime may not be
            // closed at all. Consume `'x'` and `'\x'` as literals and leave a
            // lifetime tick to fall through as ordinary code.
            if current == '\'' {
                let literal = if chars.get(index + 1) == Some(&'\\') {
                    chars
                        .get(index + 3)
                        .is_some_and(|character| *character == '\'')
                        .then_some(4)
                } else {
                    chars
                        .get(index + 2)
                        .is_some_and(|character| *character == '\'')
                        .then_some(3)
                };
                if let Some(width) = literal {
                    for offset in 0..width {
                        if let Some(character) = chars.get(index + offset) {
                            code.push(*character);
                        }
                    }
                    index += width;
                    continue;
                }
            }

            if current == '/' && chars.get(index + 1) == Some(&'/') {
                break;
            }
            if current == '/' && chars.get(index + 1) == Some(&'*') {
                in_block = true;
                index += 2;
                continue;
            }

            // THE ONLY PLACE A BRACE IS COUNTED. Every literal and comment
            // branch above continues or breaks before reaching here, so a brace
            // inside a string, raw string, char literal or comment can never
            // arrive at this line -- and nothing had to be deleted to arrange
            // it.
            if current == '{' {
                delta += 1;
            } else if current == '}' {
                delta -= 1;
            }
            code.push(current);
            index += 1;
        }

        out.push(code);
        deltas.push(delta);
    }

    (out, deltas)
}

fn context_window(lines: &[&str], index: usize) -> String {
    let start = index.saturating_sub(4);
    let end = (index + 5).min(lines.len());
    lines[start..end]
        .iter()
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join("\n")
}

fn repo_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn relative_path(path: &Path) -> Result<String, String> {
    let root = repo_path("");
    let relative = path
        .strip_prefix(&root)
        .map_err(|error| format!("failed to relativize {}: {error}", path.display()))?;
    Ok(relative.to_string_lossy().replace('\\', "/"))
}
